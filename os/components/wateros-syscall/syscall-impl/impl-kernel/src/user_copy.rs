//! 当前或已捕获地址空间的字节读写及 MM 错误映射。
//! 结构读写在 value 中检查完整长度。流式 I/O 可按 UserWriteProgress 提交已复制前缀。
//! 带显式句柄的调用可用于调度器锁内，因此错误路径也不可再向 task 查询当前线程。

extern crate alloc;

use alloc::string::String;

use api_v0::ErrNo;
#[cfg(feature = "user-copy-diagnostics")]
use log::{trace, warn};
use mm::api::addr::VirtAddr;
use mm::api::user_access::{FutexMappingIdentity, UserMemoryOps};
use mm::ActiveUserMemoryOps;

use crate::mm_util::{current_user_aspace_handle, mm_err_to_errno};

mod abi;
mod path;
mod value;
pub(crate) use abi::{UserIoVec, UserSigInfo, UserTimeVal, UserTimespec};
pub(crate) use value::{
    copy_from_user_array, copy_from_user_struct, copy_from_user_struct_in_aspace,
    copy_to_user_struct, copy_to_user_struct_in_aspace,
};

pub(crate) const USER_PATH_MAX : usize = 4096;


fn mm_user_copy_errno(e : mm::api::error::MmError) -> ErrNo {
    match e {
        mm::api::error::MmError::InvalidAddress => ErrNo::EFAULT,
        other => mm_err_to_errno(other),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UserWriteProgress {
    pub copied : usize,
    pub error : Option<ErrNo>,
}

fn user_aspace_required() -> Result<ActiveUserMemoryOps, ErrNo> {
    let handle = current_user_aspace_handle().ok_or(ErrNo::EFAULT)?;
    Ok(ActiveUserMemoryOps::new(handle))
}

pub(crate) fn copy_from_user(buf : &mut [u8], ptr : usize) -> Result<usize, ErrNo> {
    if buf.is_empty() {
        return Ok(0);
    }
    if ptr == 0 {
        return Err(ErrNo::EFAULT);
    }
    let ops = user_aspace_required()?;
    ops.copy_from_user(buf, VirtAddr(ptr))
       .map_err(|e| {
           trace_user_copy_failure("copy_from_user", ptr, buf.len(), e);
           mm_user_copy_errno(e)
       })
}

/// 使用调用方已经捕获的地址空间读取用户内存。
///
/// 适用于持有 scheduler 锁的条件复查路径，避免再次通过 task API 查询当前
/// 地址空间而重入 scheduler 锁。
fn copy_from_user_in_aspace(handle : usize, buf : &mut [u8], ptr : usize) -> Result<usize, ErrNo> {
    if buf.is_empty() {
        return Ok(0);
    }
    if handle == 0 || ptr == 0 {
        return Err(ErrNo::EFAULT);
    }
    ActiveUserMemoryOps::new(handle).copy_from_user(buf, VirtAddr(ptr))
                                    // 此函数允许在 scheduler 锁内调用；错误路径也不能查询当前 task。
                                    .map_err(mm_user_copy_errno)
}

pub(crate) fn atomic_load_user_u32_in_aspace(handle : usize, ptr : usize) -> Result<u32, ErrNo> {
    if handle == 0 || ptr == 0 {
        return Err(ErrNo::EFAULT);
    }
    ActiveUserMemoryOps::new(handle).atomic_load_u32(VirtAddr(ptr))
                                    .map_err(mm_err_to_errno)
}

pub(crate) fn atomic_compare_exchange_user_u32_in_aspace(handle : usize,
                                                         ptr : usize,
                                                         expected : u32,
                                                         desired : u32)
                                                         -> Result<u32, ErrNo> {
    if handle == 0 || ptr == 0 {
        return Err(ErrNo::EFAULT);
    }
    ActiveUserMemoryOps::new(handle).atomic_compare_exchange_u32(VirtAddr(ptr), expected, desired)
                                    .map_err(mm_err_to_errno)
}

pub(crate) fn futex_mapping_identity_u32_in_aspace(handle : usize,
                                                   ptr : usize)
                                                   -> Result<FutexMappingIdentity, ErrNo> {
    if handle == 0 || ptr == 0 {
        return Err(ErrNo::EFAULT);
    }
    ActiveUserMemoryOps::new(handle).futex_mapping_identity_u32(VirtAddr(ptr))
                                    .map_err(mm_err_to_errno)
}

pub(crate) fn copy_to_user(ptr : usize, buf : &[u8]) -> Result<usize, ErrNo> {
    let progress = copy_to_user_progress(ptr, buf);
    match progress.error {
        Some(error) => Err(error),
        None => Ok(progress.copied),
    }
}

pub(crate) fn copy_to_user_progress(ptr : usize, buf : &[u8]) -> UserWriteProgress {
    if buf.is_empty() {
        return UserWriteProgress { copied : 0,
                                   error : None };
    }
    if ptr == 0 {
        return UserWriteProgress { copied : 0,
                                   error : Some(ErrNo::EFAULT) };
    }
    let Some(handle) = current_user_aspace_handle() else {
        return UserWriteProgress { copied : 0,
                                   error : Some(ErrNo::EFAULT) };
    };
    #[cfg(feature = "user-copy-diagnostics")]
    {
        let task_snap = task::current_task_snapshot();
        let task_satp = task_snap.map_or(0, |snap| snap.user_address_space_token);
        let trap_satp = task_snap.map_or(0, |snap| {
                                     snap.trap_return_address_space_token
                                 });
        if handle != 0 && task_satp != 0 && trap_satp != 0 && task_satp != trap_satp {
            warn!("[user-copy] satp mismatch task={:#x} trap={:#x} handle={:#x} va={:#x}",
                  task_satp, trap_satp, handle, ptr);
        }
    }
    let ops = ActiveUserMemoryOps::new(handle);
    let progress = ops.copy_to_user_progress(VirtAddr(ptr), buf);
    let error = progress.error
                        .map(|error| {
                            trace_user_copy_failure("copy_to_user", ptr, buf.len(), error);
                            mm_user_copy_errno(error)
                        });
    UserWriteProgress { copied : progress.copied,
                        error }
}

#[cfg(feature = "user-copy-diagnostics")]
fn trace_user_copy_failure(op : &str, va : usize, len : usize, err : mm::api::error::MmError) {
    let handle = current_user_aspace_handle().unwrap_or(0);
    let task_snap = task::current_task_snapshot();
    let task_satp = task_snap.map_or(0, |snap| snap.user_address_space_token);
    let trap_satp = task_snap.map_or(0, |snap| {
                                 snap.trap_return_address_space_token
                             });
    #[cfg(debug_assertions)]
    let probe = mm::user_access::debug_probe_user_virt(handle, VirtAddr(va));
    #[cfg(not(debug_assertions))]
    let probe = "disabled";
    trace!("[user-copy] {op} fail va={va:#x} len={len} err={err:?} handle={handle:#x} \
            task_satp={task_satp:#x} trap_satp={trap_satp:#x} probe={probe:?}");
}

#[cfg(not(feature = "user-copy-diagnostics"))]
#[inline(always)]
fn trace_user_copy_failure(_op : &str, _va : usize, _len : usize, _err : mm::api::error::MmError) {}

/// 读取以 NUL 结尾的用户路径（上限 `max` 字节，含终止符空间）。
pub(crate) fn copy_user_path_cstr(ptr : usize, max : usize) -> Result<String, ErrNo> {
    if ptr == 0 {
        return Err(ErrNo::EFAULT);
    }
    if max == 0 {
        return Err(ErrNo::EINVAL);
    }
    let ops = user_aspace_required()?;
    path::copy_cstr_in_chunks(ptr, max, |buf, address| {
        ops.copy_from_user(buf, VirtAddr(address))
           .map_err(mm_user_copy_errno)
    })
}
