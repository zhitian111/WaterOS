//! 把 MM 的映射错误转为 errno，并解析当前任务的地址空间句柄。
//! 用户缓冲区的 InvalidAddress 对应 EFAULT，独立由 user_copy 处理。

use api_v0::ErrNo;

pub(crate) fn mm_err_to_errno(e : mm::api::error::MmError) -> ErrNo {
    use mm::api::error::MmError;
    match e {
        MmError::OutOfMemory | MmError::FrameAlloc(_) => ErrNo::ENOMEM,
        MmError::InvalidAddress | MmError::AlreadyMapped | MmError::NotMapped => ErrNo::EINVAL,
        MmError::AccessViolation => ErrNo::EFAULT,
        MmError::Unsupported => ErrNo::ENOSYS,
    }
}

pub(crate) fn current_user_aspace_handle() -> Option<usize> {
    let p = task::current_task_user_aspace_ptr();
    if p == 0 {
        None
    } else {
        Some(p)
    }
}

/// 要求当前任务已建立用户地址空间；无则记录 warn 并返回 `-ENOSYS`。
pub(crate) fn require_user_aspace(syscall : &str) -> Result<usize, ErrNo> {
    current_user_aspace_handle().ok_or_else(|| {
                                    log::warn!("[syscall] {syscall} no user_aspace_ptr");
                                    ErrNo::ENOSYS
                                })
}
