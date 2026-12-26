//! 挂载命名空间的身份和发布。读者持有不可变快照，写者在独立副本上修改。
//! 目录检查可以进入 FS，不能持有注册表锁。提交只比较快照并替换 Arc。
//! 需要两把锁时先锁任务注册表，再锁 bootstrap 槽，例如首次继承与 switch_root。

use crate::mount_ns::PerTaskMountNsRegistry;
use alloc::{string::String, sync::Arc, vec::Vec};
use api_v0::{VfsError, VfsResult};
use base::sync::MultiprocessorSafeCell;
use core::sync::atomic::{AtomicU64, Ordering};
use fs::{SharedFs, SharedRwFs};
use spin::Mutex;

mod inspect;
mod operations;
mod route;
mod switch_root;
#[cfg(feature = "self_test")]
mod tests;

pub(crate) use inspect::mount_statfs_magic;
pub use inspect::{is_mount_point, is_proc_mounted_at, list_proc_mount_lines};
pub(crate) use operations::{
    mount_aux_at_ro, mount_aux_at_rw, mount_bind_at, mount_bootstrap_tmpfs_at, mount_cgroup_at,
    mount_securityfs_at, mount_tmpfs_at, mount_tmpfs_at_with_limit, move_mount_at,
    remount_aux_readonly, set_mount_propagation, unmount_aux_at,
};
pub use operations::{
    mount_aux_proc_at, mount_aux_sys_at, mount_bootstrap_proc_at, mount_bootstrap_sys_at,
};
pub use route::assert_path_writable;
use route::{
    assert_mount_point_directory_in, join_mount_path, rel_under_mount, resolve_material_route,
};
pub(crate) use route::{resolve_route, FsRoute};
pub use switch_root::switch_root;
#[cfg(feature = "self_test")]
pub(crate) use switch_root::switch_root_self_test;
#[cfg(feature = "self_test")]
pub(crate) use tests::mount_table_self_test;

/// 辅助挂载句柄：RW、RO、procfs/sysfs/securityfs 伪挂载或 bind 别名。
#[derive(Clone)]
enum AuxMount {
    Rw(SharedRwFs),
    Ro(SharedFs),
    PseudoProc,
    PseudoSys,
    PseudoSecurity,
    Bind { source : String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountPropagation {
    /// 挂载事件不向其它挂载点传播（默认）。
    Private,
    /// 记录共享传播属性，目前没有实现共享组事件分发。
    Shared,
    /// 记录从属传播属性，目前没有接收主挂载事件。
    Slave,
    /// 不参与 bind 与传播。
    Unbindable,
}

impl Default for MountPropagation {
    fn default() -> Self { Self::Private }
}

#[derive(Clone)]
struct MountEntry {
    mount_point : String,
    /// 块卷的 devfs 路径，移动挂载时保持不变。
    device : String,
    fs : AuxMount,
    identity : MountIdentity,
    readonly : bool,
    fstype : &'static str,
    /// 初始为 Private，后续由 set_mount_propagation 修改。
    propagation : MountPropagation,
}

/// 单个挂载命名空间内的辅助卷表。
#[derive(Clone, Default)]
pub(crate) struct MountNamespace {
    entries : Vec<MountEntry>,
    /// MS_MOVE 到 / 时保留源卷身份，已有 fd 与新打开的文件应观察到相同的挂载。
    promoted_root : Option<MountIdentity>,
}

static DEVICE_IDS : Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());
static NEXT_DEVICE_MINOR : AtomicU64 = AtomicU64::new(1);
static NEXT_MOUNT_ID : AtomicU64 = AtomicU64::new(2);

/// 内核 bring-up / 无当前任务时的挂载表（`procfs` 等在 spawn 用户任务前挂载）。
static BOOTSTRAP_MOUNT_NS : Mutex<Option<Arc<MountNamespace>>> = Mutex::new(None);

pub(crate) fn bootstrap_mount_namespace_snapshot() -> Arc<MountNamespace> {
    BOOTSTRAP_MOUNT_NS.lock()
                      .get_or_insert_with(|| Arc::new(MountNamespace::default()))
                      .clone()
}

static MOUNT_NS_REGISTRY : MultiprocessorSafeCell<PerTaskMountNsRegistry> =
    MultiprocessorSafeCell::new(PerTaskMountNsRegistry::new());

pub fn init_task_mount_ns(task_id : task::TaskId) {
    MOUNT_NS_REGISTRY.exclusive_access()
                     .init_task_mount_ns(task_id);
}

pub fn copy_mount_ns_from_parent(child : task::TaskId, parent : task::TaskId) {
    MOUNT_NS_REGISTRY.exclusive_access()
                     .copy_mount_ns_from_parent(child, parent);
}

pub fn share_mount_ns_from_parent(child : task::TaskId, parent : task::TaskId) {
    MOUNT_NS_REGISTRY.exclusive_access()
                     .share_mount_ns_from_parent(child, parent);
}

pub fn unshare_mount_ns(task_id : task::TaskId) {
    MOUNT_NS_REGISTRY.exclusive_access()
                     .unshare_mount_ns(task_id);
}

pub fn drop_task_mount_ns(task_id : task::TaskId) {
    MOUNT_NS_REGISTRY.exclusive_access()
                     .drop_task(task_id);
}

/// 普通挂载从调用者的任务槽读取。启动期无当前任务时只访问 bootstrap 槽。
#[derive(Clone, Copy)]
enum NamespaceTarget {
    Bootstrap,
    Task(task::TaskId),
}

impl NamespaceTarget {
    fn current() -> Self { task::current_task_id().map_or(Self::Bootstrap, Self::Task) }

    fn snapshot(self) -> Arc<MountNamespace> {
        match self {
            Self::Bootstrap => bootstrap_mount_namespace_snapshot(),
            Self::Task(task_id) => {
                let mut reg = MOUNT_NS_REGISTRY.exclusive_access();
                if reg.namespace_for(task_id)
                      .is_none()
                {
                    reg.init_task_mount_ns(task_id);
                }
                reg.namespace_for(task_id)
                   .expect("initialized mount namespace")
                   .clone()
            }
        }
    }

    /// 先在独立快照上完成所有校验。包括递归 bind 在内的失败都不能留下部分条目。
    /// 旧快照一直保留到锁外。并发写者已经替换同一个槽时返回 Busy，不覆盖其结果。
    fn update(self, change : impl FnOnce(&mut MountNamespace) -> VfsResult<()>) -> VfsResult<()> {
        let previous = self.snapshot();
        let next = previous.changed(change)?;
        match self {
            Self::Bootstrap => {
                let mut slot = BOOTSTRAP_MOUNT_NS.lock();
                previous.publish(slot.as_mut()
                                     .ok_or(VfsError::NoTask)?,
                                 &next)
            }
            Self::Task(task_id) => {
                let mut reg = MOUNT_NS_REGISTRY.exclusive_access();
                previous.publish(reg.namespace_slot_mut(task_id)
                                    .ok_or(VfsError::NoTask)?,
                                 &next)
            }
        }
    }
}

fn mount_namespace_snapshot() -> Arc<MountNamespace> { NamespaceTarget::current().snapshot() }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MountIdentity {
    pub device_major : u32,
    pub device_minor : u32,
    pub mount_id : u64,
}

fn device_minor_for(key : &str) -> u32 {
    let mut devices = DEVICE_IDS.lock();
    if let Some((_, minor)) = devices.iter()
                                     .find(|(known, _)| known == key)
    {
        return *minor;
    }
    let minor =
        u32::try_from(NEXT_DEVICE_MINOR.fetch_add(1, Ordering::Relaxed)).expect("VFS device id \
                                                                                 exhausted");
    devices.push((String::from(key), minor));
    minor
}

fn new_mount_identity(device_key : &str) -> MountIdentity {
    MountIdentity { device_major : 0,
                    device_minor : device_minor_for(device_key),
                    mount_id : NEXT_MOUNT_ID.fetch_add(1, Ordering::Relaxed) }
}

fn root_identity() -> MountIdentity {
    let device = root_mount_device();
    MountIdentity { device_major : 0,
                    device_minor : device_minor_for(device.as_str()),
                    mount_id : 1 }
}

fn root_mount_device() -> String {
    if fs::rootfs::active_impl::is_ramfs_root() {
        return String::from("rootfs");
    }
    // 分区根应显示实际挂载的设备路径；未挂载时不把默认探测候选当成根设备。
    fs::rootfs::active_impl::current_root_device_path().unwrap_or_else(|| String::from("/dev/root"))
}

impl MountNamespace {
    fn changed(&self, change : impl FnOnce(&mut Self) -> VfsResult<()>) -> VfsResult<Arc<Self>> {
        let mut next = self.clone();
        change(&mut next)?;
        Ok(Arc::new(next))
    }

    fn publish(self: &Arc<Self>, slot : &mut Arc<Self>, next : &Arc<Self>) -> VfsResult<()> {
        if !Arc::ptr_eq(self, slot) {
            return Err(VfsError::Busy);
        }
        *slot = next.clone();
        Ok(())
    }

    /// 路径段必须完整匹配，/mnt/a 不能截获 /mnt/ab。
    fn longest_match(&self, abs : &str) -> Option<&MountEntry> {
        self.entries
            .iter()
            .filter(|entry| self.is_under_mount(abs, &entry.mount_point))
            .max_by_key(|entry| {
                entry.mount_point
                     .len()
            })
    }

    fn exact_mount(&self, mount_point : &str) -> Option<&MountEntry> {
        self.entries
            .iter()
            .find(|e| e.mount_point == mount_point)
    }

    fn exact_mount_mut(&mut self, mount_point : &str) -> Option<&mut MountEntry> {
        self.entries
            .iter_mut()
            .find(|e| e.mount_point == mount_point)
    }

    fn is_mount_point(&self, abs : &str) -> bool {
        self.exact_mount(abs)
            .is_some()
    }

    fn is_under_mount(&self, abs : &str, mount_point : &str) -> bool {
        abs == mount_point ||
        abs.starts_with(mount_point) &&
        abs.as_bytes()
           .get(mount_point.len()) ==
        Some(&b'/')
    }

    fn propagation_at(&self, abs : &str) -> MountPropagation {
        self.longest_match(abs)
            .map(|ent| ent.propagation)
            .unwrap_or(MountPropagation::Private)
    }

    fn bind_forbidden(&self, source : &str) -> bool {
        matches!(self.propagation_at(source),
                 MountPropagation::Unbindable)
    }
}
