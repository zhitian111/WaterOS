//! 进程持有地址空间的强引用。对外的 AddressSpaceRef 仅是硬件 token 和软件句柄快照。

use alloc::sync::Arc;
use api_v0::AddressSpaceRef;

static CLEANUP : spin::Once<fn(usize)> = spin::Once::new();

/// 注册地址空间最后一次释放时的附属资源清理函数。应在建立第一个附属映射前安装。
/// 回调在 process registry 锁外、销毁页表之前执行，不得保留句柄。
pub fn register_address_space_cleanup(cleanup : fn(usize)) {
    CLEANUP.call_once(|| cleanup);
}

/// 只由进程注册表创建。普通 fork 采用新对象，CLONE_VM 克隆同一个 Arc。
#[derive(Debug)]
pub struct AddressSpaceOwner(AddressSpaceRef);

impl AddressSpaceOwner {
    pub(crate) fn new(view : AddressSpaceRef) -> Arc<Self> { Arc::new(Self(view)) }

    pub(crate) fn snapshot(&self) -> AddressSpaceRef { self.0 }
}

impl Drop for AddressSpaceOwner {
    fn drop(&mut self) {
        let handle = self.0.user_aspace_ptr();
        if handle == 0 {
            return;
        }
        if let Some(cleanup) = CLEANUP.get() {
            cleanup(handle);
        }
        mm_api::user_aspace_lifecycle::drop_user_aspace_on_task_exit(handle);
    }
}
