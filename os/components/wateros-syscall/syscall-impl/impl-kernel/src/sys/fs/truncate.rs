//! `truncate(2)`：按路径调整普通文件长度。
//! 本模块代码由AI完成

extern crate alloc;

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use super::permission::{allowed, check_parent_search, W_OK};
use vfs::active_impl;
use vfs::api::{SingleRootReadView, VfsError, VfsNodeType};

use super::path_at::{resolve_path_at, resolve_symlinks, AT_FDCWD};
use crate::user_copy::copy_user_path_cstr;
use crate::vfs_util::vfs_error_to_errno;
use vfs::api::FinalSymlink;

pub(crate) const RLIMIT_FSIZE : usize = 1;

// 本方法代码由AI完成
pub(crate) fn sys_truncate(args : SyscallArgs) -> UserRet {
    let path_ptr = args.arg(0);
    let raw_len = args.arg(1);

    if path_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    if (raw_len as isize) < 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let len = raw_len as u64;
    if exceeds_fsize_rlimit(len) {
        return UserRet::from_error(ErrNo::EFBIG);
    }

    let path = match copy_user_path_cstr(path_ptr,
                                         crate::user_copy::USER_PATH_MAX)
    {
        Ok(p) => p,
        Err(e) => return UserRet::from_error(e),
    };

    let resolved = match resolve_path_at(AT_FDCWD, path.as_str()) {
        Ok(p) => p,
        Err(e) => return UserRet::from_error(e),
    };
    let resolved = match resolve_symlinks(resolved.as_str(), FinalSymlink::Follow) {
        Ok(p) => p,
        Err(e) => return UserRet::from_error(e),
    };

    let cred = cred::current_credentials();
    if let Err(e) = check_parent_search(resolved.as_str(), &cred) {
        return UserRet::from_error(e);
    }
    match active_impl::backend().metadata(resolved.as_str()) {
        Ok(meta) => {
            if meta.node_type == VfsNodeType::Directory {
                return UserRet::from_error(ErrNo::EISDIR);
            }
            if meta.node_type != VfsNodeType::File {
                return UserRet::from_error(ErrNo::EINVAL);
            }
            if !allowed(&cred, &meta, W_OK) {
                return UserRet::from_error(ErrNo::EACCES);
            }
        }
        Err(VfsError::NotAFile) => return UserRet::from_error(ErrNo::ENOTDIR),
        Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
    }

    match vfs::truncate_absolute(resolved.as_str(), len) {
        Ok(()) => {
            super::inotify::notify_modify(resolved.as_str());
            UserRet::from_success(0)
        }
        Err(VfsError::NotAFile) => UserRet::from_error(ErrNo::EISDIR),
        Err(e) => UserRet::from_error(vfs_error_to_errno(e)),
    }
}

fn exceeds_fsize_rlimit(len : u64) -> bool {
    let Some(pid) = task::current_process_task_snapshot().map(|snapshot| snapshot.pid) else {
        return false;
    };
    let Some(limit) = task::process_resource_limit(pid, RLIMIT_FSIZE) else {
        return false;
    };
    len > limit.cur
}

pub(crate) fn sys_ftruncate(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let len = args.arg(1);

    if (len as isize) < 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    let lease = match vfs::fd::current_io_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(vfs_error_to_errno(error)),
    };
    let result = loop {
        let result = lease.with_io(|handle| {
            const O_ACCMODE : u32 = 3;
            const O_RDONLY : u32 = 0;
            if handle.open_accmode() & O_ACCMODE == O_RDONLY {
                return Err(vfs::api::VfsError::Unsupported);
            }
            handle.truncate(len as u64)
        });
        if result != Err(vfs::api::VfsError::Busy) {
            break result;
        }
        task::yield_now();
    };
    match result {
        Ok(()) => {
            super::inotify::notify_fd_modify(&lease);
            UserRet::from_success(0)
        }
        Err(vfs::api::VfsError::Unsupported) => UserRet::from_error(ErrNo::EINVAL),
        Err(e) => UserRet::from_error(vfs_error_to_errno(e)),
    }
}
