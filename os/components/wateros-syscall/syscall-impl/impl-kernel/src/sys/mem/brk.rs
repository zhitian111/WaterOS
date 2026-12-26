//! 原始 brk(2) 接口。堆端点完全由调用进程的地址空间维护。

use crate::mm_util::{mm_err_to_errno, require_user_aspace};
use api_v0::UserRet;

pub(crate) fn sys_brk(addr : usize) -> UserRet {
    let handle = match require_user_aspace("brk") {
        Ok(handle) => handle,
        Err(error) => return UserRet::from_error(error),
    };
    use mm::api::addr::VirtAddr;
    use mm::api::brk::HeapBrk;
    use mm::frame_alloctor::GlobalPhysFrameAllocator;
    match mm::user_aspace::with_user_aspace_mut_and_flush(handle, |aspace| {
              let mut alloc = GlobalPhysFrameAllocator;
              if addr == 0 {
                  return Ok(HeapBrk::brk_region(aspace).current_end
                                                       .0);
              }
              match HeapBrk::brk(aspace, &mut alloc, VirtAddr(addr)) {
                  Ok(new) => Ok(new.0),
                  Err(error) => {
                      // Linux 的原始 brk(2) ABI 不返回负 errno。扩展失败时仍返回
                      // 旧 break；glibc/musl 通过“返回值小于请求值”转换成 ENOMEM。
                      let current = HeapBrk::brk_region(aspace).current_end
                                                               .0;
                      // brk 失败是正常的原始 syscall ABI：libc 会转为 ENOMEM 并回退
                      // mmap。仅保留 debug 级诊断，避免 malloc 压力下污染串口。
                      log::debug!("[brk] rejected requested={:#x} current={:#x} start={:#x} \
                                   max={:#x} error={:?}",
                                  addr,
                                  current,
                                  HeapBrk::brk_region(aspace).start
                                                             .0,
                                  HeapBrk::brk_region(aspace).max
                                                             .0,
                                  error);
                      Ok(current)
                  }
              }
          }) {
        Ok(v) => UserRet::from_success(v),
        // 地址空间句柄本身失效属于内核内部错误，和 brk 区间拒绝不同。
        Err(e) => UserRet::from_error(mm_err_to_errno(e)),
    }
}
