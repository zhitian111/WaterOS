//! 将内核地址空间句柄绑定到当前选择的页表后端。非零句柄必须由 MM 发布，不能来自用户输入。

extern crate alloc;
use crate::active_mm_impl::{ActiveAddressSpace, UserAddressSpace};
use api_v0::error::MmResult;
pub use impl_common::handle_tlb_shootdown_ipi;

/// 锁定地址空间并执行闭包。只读操作或自行处理 TLB 的调用方使用本入口。
pub fn with_user_aspace_mut<R>(handle : usize,
                               f : impl FnOnce(&mut ActiveAddressSpace) -> MmResult<R>)
                               -> MmResult<R> {
    UserAddressSpace::with_user_aspace_mut(handle, f)
}

/// 闭包结束后无条件失效本地与远端转换。
pub fn with_user_aspace_mut_and_flush<R>(handle : usize,
                                         f : impl FnOnce(&mut ActiveAddressSpace) -> MmResult<R>)
                                         -> MmResult<R> {
    UserAddressSpace::with_user_aspace_mut_and_flush(handle, f)
}

/// 闭包报告页表变化或返回错误时失效本地与远端转换。
pub fn with_user_aspace_mut_and_flush_if_changed<R>(handle : usize,
                                                    f : impl FnOnce(&mut ActiveAddressSpace)
                                                           -> MmResult<(R, bool)>)
                                                    -> MmResult<R> {
    UserAddressSpace::with_user_aspace_mut_and_flush_if_changed(handle, f)
}

/// 成功时始终失效本地指定页，闭包报告变更才向其他 CPU 发送请求。
pub fn with_user_aspace_mut_and_page_flush<R>(handle : usize,
                                              page : usize,
                                              f : impl FnOnce(&mut ActiveAddressSpace)
                                                     -> MmResult<(R, bool)>)
                                              -> MmResult<R> {
    UserAddressSpace::with_user_aspace_mut_and_page_flush(handle, page, f)
}

/// 返回映射快照。闭包之外不会持有 VMA 或页表锁。
pub fn snapshot_user_mappings(
    handle : usize)
    -> MmResult<alloc::vec::Vec<api_v0::user_mapping::UserMappingSnapshot>> {
    UserAddressSpace::snapshot_user_mappings(handle)
}

/// 调度器切入时记录可能缓存该地址空间的 CPU。
pub fn mark_active(handle : usize, cpu : impl_common::CpuId) {
    UserAddressSpace::mark_active(handle, cpu)
}

/// 切出时保留缓存 CPU 掩码，直到销毁并使 TLB 失效。
pub fn mark_inactive(handle : usize, cpu : impl_common::CpuId) {
    UserAddressSpace::mark_inactive(handle, cpu)
}

/// 为组件自检创建独占的临时地址空间。闭包返回时撤销句柄，调用方不得继续使用它。
#[cfg(feature = "self_test")]
pub fn with_test_aspace<R>(f : impl FnOnce(usize) -> R) -> R {
    let space = ActiveAddressSpace::new().expect("self-test requires a temporary address space");
    let handle = UserAddressSpace::into_handle(space).expect("self-test requires an MM handle");
    let result = f(handle);
    UserAddressSpace::destroy(handle);
    result
}
