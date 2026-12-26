//! 进程持有地址空间的强引用。对外的 AddressSpaceRef 仅是硬件 token 和软件句柄快照。

use alloc::sync::Arc;
use api_v0::AddressSpaceRef;

// SHM 附件的寿命覆盖在途 MM 访问，因此回调由 MM 在最后一次使用结束时执行。
pub use mm_api::user_aspace_lifecycle::register_address_space_cleanup;

/// 只由进程注册表创建。普通 fork 采用新对象，CLONE_VM 克隆同一个 Arc。
#[derive(Debug)]
pub struct AddressSpaceOwner(AddressSpaceRef);

impl AddressSpaceOwner {
    pub(crate) fn new(view : AddressSpaceRef) -> Arc<Self> { Arc::new(Self(view)) }

    pub(crate) fn snapshot(&self) -> AddressSpaceRef { self.0 }
}

impl Drop for AddressSpaceOwner {
    fn drop(&mut self) {
        mm_api::user_aspace_lifecycle::drop_user_aspace_on_task_exit(self.0
                                                                         .user_aspace_ptr());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::ProcessRegistry;
    use api_v0::AddressSpaceHandle;

    #[test]
    fn exec_releases_shared_space_only_after_the_last_pcb_is_reaped() {
        let mut registry = ProcessRegistry::new();
        let view = AddressSpaceRef::new(AddressSpaceHandle::from_raw(0x1000), 1);
        let parent = registry.create_process_for_task(10, None, Some(view))
                             .unwrap();
        let child = registry.create_process_like_fork(parent, 10, 11, Some(view))
                            .unwrap();

        // CLONE_VM 的两个 PCB 共用一个 owner。exec 只换出本进程的强引用。
        let replacement = AddressSpaceRef::new(AddressSpaceHandle::from_raw(0x2000), 2);
        let old = registry.replace_address_space(parent, replacement)
                          .unwrap()
                          .unwrap();
        let shared = Arc::downgrade(&old);
        drop(old);
        assert_eq!(shared.strong_count(), 1);

        registry.mark_task_exited(11, 0, 1)
                .unwrap();
        let (retired, _) = registry.detach_waited_child(parent, child)
                                   .unwrap();
        assert_eq!(shared.strong_count(), 1);
        drop(retired);
        assert!(shared.upgrade()
                      .is_none());
        assert_eq!(registry.process_snapshot(parent)
                           .unwrap()
                           .address_space,
                   Some(replacement));
    }
}
