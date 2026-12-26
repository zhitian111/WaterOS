//! 每组共享成员由一个仍存活的任务持有命名空间槽。所有者退出前必须迁移该槽，
//! 保证复用旧任务编号时不会隐式继承不相关的挂载表。

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::sync::Arc;

use super::mount_table::MountNamespace;

/// 全局 per-task mount namespace 表。
pub struct PerTaskMountNsRegistry {
    namespaces : BTreeMap<task::TaskId, Arc<MountNamespace>>,
    owners : BTreeMap<task::TaskId, task::TaskId>,
    ref_counts : BTreeMap<task::TaskId, usize>,
}

impl PerTaskMountNsRegistry {
    pub const fn new() -> Self {
        Self { namespaces : BTreeMap::new(),
               owners : BTreeMap::new(),
               ref_counts : BTreeMap::new() }
    }

    fn ensure_owner(&mut self, task_id : task::TaskId) -> task::TaskId {
        let owner = *self.owners
                         .entry(task_id)
                         .or_insert(task_id);
        self.ref_counts
            .entry(owner)
            .or_insert(1);
        owner
    }

    fn effective_owner(&self, task_id : task::TaskId) -> task::TaskId {
        self.owners
            .get(&task_id)
            .copied()
            .unwrap_or(task_id)
    }

    fn release_owner(&mut self, task_id : task::TaskId) -> Option<task::TaskId> {
        let owner = self.owners
                        .remove(&task_id)?;
        if let Some(count) = self.ref_counts
                                 .get_mut(&owner)
        {
            // 重复退出清理不允许使共享 namespace 引用计数下溢。
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.ref_counts
                    .remove(&owner);
            }
        }
        Some(owner)
    }

    /// 初始化任务挂载命名空间（继承 bootstrap 快照）。
    pub fn init_task_mount_ns(&mut self, task_id : task::TaskId) {
        let owner = self.ensure_owner(task_id);
        self.namespaces
            .entry(owner)
            .or_insert_with(|| crate::mount_table::bootstrap_mount_namespace_snapshot());
    }

    /// 只读访问任务挂载命名空间；未初始化时 `None`。
    pub fn namespace_for(&self, task_id : task::TaskId) -> Option<&Arc<MountNamespace>> {
        let owner = self.effective_owner(task_id);
        self.namespaces
            .get(&owner)
    }

    /// 发布挂载或换根时在同一个 registry 临界区内比较并替换已经验证过的快照。
    pub(crate) fn namespace_slot_mut(&mut self,
                                     task_id : task::TaskId)
                                     -> Option<&mut Arc<MountNamespace>> {
        let owner = self.effective_owner(task_id);
        self.namespaces
            .get_mut(&owner)
    }

    pub fn drop_task(&mut self, task_id : task::TaskId) {
        // 先将同组其它成员转交给新所有者，再删除本任务的独立槽。
        if self.owners
               .get(&task_id) ==
           Some(&task_id)
        {
            self.unshare_mount_ns(task_id);
        }
        let Some(owner) = self.release_owner(task_id) else {
            return;
        };
        if self.ref_counts
               .get(&owner)
               .copied()
               .unwrap_or(0) ==
           0
        {
            self.namespaces
                .remove(&owner);
        }
    }

    /// CLONE_NEWNS 先复制只读快照，后续修改只发布到子任务自己的槽。
    pub fn copy_mount_ns_from_parent(&mut self, child : task::TaskId, parent : task::TaskId) {
        let parent_ns = self.namespace_for(parent)
                            .cloned()
                            .unwrap_or_else(crate::mount_table::bootstrap_mount_namespace_snapshot);
        if self.owners
               .contains_key(&child)
        {
            self.drop_task(child);
        }
        let child_owner = self.ensure_owner(child);
        self.namespaces
            .insert(child_owner, parent_ns);
    }

    pub fn share_mount_ns_from_parent(&mut self, child : task::TaskId, parent : task::TaskId) {
        self.init_task_mount_ns(parent);
        if child == parent {
            return;
        }
        if self.owners
               .contains_key(&child)
        {
            self.drop_task(child);
        }
        let owner = self.effective_owner(parent);
        self.owners
            .insert(child, owner);
        let count = self.ref_counts
                        .entry(owner)
                        .or_insert(0);
        *count = count.saturating_add(1);
    }

    /// `unshare(CLONE_NEWNS)`：若与父/兄弟共享命名空间则复制一份。
    pub fn unshare_mount_ns(&mut self, task_id : task::TaskId) {
        let owner = self.effective_owner(task_id);
        let count = self.ref_counts
                        .get(&owner)
                        .copied()
                        .unwrap_or(1);
        if count <= 1 {
            return;
        }
        let ns = self.namespaces
                     .get(&owner)
                     .cloned()
                     .unwrap_or_default();

        if task_id != owner {
            self.owners
                .insert(task_id, task_id);
            self.ref_counts
                .insert(owner, count - 1);
            self.ref_counts
                .insert(task_id, 1);
            self.namespaces
                .insert(task_id, ns);
            return;
        }

        // 让剩余成员接管共享槽，本任务仍保留原快照。
        let new_owner = self.owners
                            .iter()
                            .find_map(|(tid, current_owner)| {
                                (*tid != task_id && *current_owner == owner).then_some(*tid)
                            })
                            .expect("shared mount namespace must have another member");
        for (tid, current_owner) in self.owners
                                        .iter_mut()
        {
            if *tid != task_id && *current_owner == owner {
                *current_owner = new_owner;
            }
        }
        self.namespaces
            .insert(new_owner, ns.clone());
        self.ref_counts
            .insert(new_owner, count - 1);
        self.ref_counts
            .insert(task_id, 1);
        self.namespaces
            .insert(task_id, ns);
    }
}

#[cfg(feature = "self_test")]
pub(crate) fn self_test() {
    tests::copied_namespace_is_lazy_cow();
    tests::shared_namespace_keeps_one_owner_slot();
    tests::unshare_detaches_member_and_owner();
    tests::dropping_last_shared_member_reclaims_owner_slot();
    tests::reused_owner_id_gets_fresh_binding();
}

#[cfg(any(test, feature = "self_test"))]
mod tests {
    use super::PerTaskMountNsRegistry;
    use alloc::sync::Arc;

    fn replace_snapshot(registry : &mut PerTaskMountNsRegistry, task : task::TaskId) {
        let slot = registry.namespace_slot_mut(task)
                           .unwrap();
        *slot = Arc::new((**slot).clone());
    }

    #[cfg_attr(test, test)]
    pub(super) fn copied_namespace_is_lazy_cow() {
        let mut registry = PerTaskMountNsRegistry::new();
        registry.init_task_mount_ns(1);
        registry.copy_mount_ns_from_parent(2, 1);
        assert!(Arc::ptr_eq(registry.namespace_for(1)
                                    .unwrap(),
                            registry.namespace_for(2)
                                    .unwrap()));

        replace_snapshot(&mut registry, 2);
        assert!(!Arc::ptr_eq(registry.namespace_for(1)
                                     .unwrap(),
                             registry.namespace_for(2)
                                     .unwrap()));
    }

    #[cfg_attr(test, test)]
    pub(super) fn shared_namespace_keeps_one_owner_slot() {
        let mut registry = PerTaskMountNsRegistry::new();
        registry.init_task_mount_ns(1);
        registry.share_mount_ns_from_parent(2, 1);
        replace_snapshot(&mut registry, 2);
        assert!(Arc::ptr_eq(registry.namespace_for(1)
                                    .unwrap(),
                            registry.namespace_for(2)
                                    .unwrap()));
    }

    #[cfg_attr(test, test)]
    pub(super) fn unshare_detaches_member_and_owner() {
        let mut registry = PerTaskMountNsRegistry::new();
        registry.init_task_mount_ns(1);
        registry.share_mount_ns_from_parent(2, 1);
        registry.share_mount_ns_from_parent(3, 1);

        registry.unshare_mount_ns(2);
        replace_snapshot(&mut registry, 2);
        assert!(!Arc::ptr_eq(registry.namespace_for(1)
                                     .unwrap(),
                             registry.namespace_for(2)
                                     .unwrap()));
        assert!(Arc::ptr_eq(registry.namespace_for(1)
                                    .unwrap(),
                            registry.namespace_for(3)
                                    .unwrap()));

        registry.unshare_mount_ns(1);
        replace_snapshot(&mut registry, 1);
        assert!(!Arc::ptr_eq(registry.namespace_for(1)
                                     .unwrap(),
                             registry.namespace_for(3)
                                     .unwrap()));
        assert_eq!(registry.effective_owner(3), 3);
    }

    #[cfg_attr(test, test)]
    pub(super) fn dropping_last_shared_member_reclaims_owner_slot() {
        let mut registry = PerTaskMountNsRegistry::new();
        registry.init_task_mount_ns(1);
        registry.share_mount_ns_from_parent(2, 1);
        registry.drop_task(1);
        assert!(registry.namespace_for(2)
                        .is_some());
        registry.drop_task(2);
        assert!(registry.namespaces
                        .is_empty());
        assert!(registry.ref_counts
                        .is_empty());
    }

    #[cfg_attr(test, test)]
    pub(super) fn reused_owner_id_gets_fresh_binding() {
        let mut registry = PerTaskMountNsRegistry::new();
        registry.init_task_mount_ns(1);
        registry.share_mount_ns_from_parent(2, 1);
        registry.share_mount_ns_from_parent(3, 2);
        replace_snapshot(&mut registry, 1);
        let old = registry.namespace_for(2)
                          .unwrap()
                          .clone();
        registry.drop_task(1);
        assert!(registry.namespace_for(1)
                        .is_none());
        registry.init_task_mount_ns(1);
        assert!(!Arc::ptr_eq(registry.namespace_for(1)
                                     .unwrap(),
                             &old));
        assert!(Arc::ptr_eq(registry.namespace_for(2)
                                    .unwrap(),
                            &old));
        assert!(Arc::ptr_eq(registry.namespace_for(3)
                                    .unwrap(),
                            &old));
        registry.drop_task(2);
        registry.drop_task(3);
        assert!(registry.namespace_for(1)
                        .is_some());
        registry.drop_task(1);
        assert!(registry.namespaces
                        .is_empty() &&
                registry.ref_counts
                        .is_empty());
    }
}
