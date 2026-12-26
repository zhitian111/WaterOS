//! `faccessat(2)` / `faccessat2(2)`：检查相对目录路径是否存在/可访问。
//!
//! Linux `faccessat(48)` 为三参数 syscall，内核固定 `flags=0`、忽略用户态 a3。
//! `faccessat2(439)` 才携带 flags；`AT_SYMLINK_NOFOLLOW` 已生效（不 follow 末端 symlink）。

use super::permission::{allowed, check_parent_search, R_OK, W_OK, X_OK};
use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use vfs::active_impl;
use vfs::api::{SingleRootReadView, VfsError};

use super::path_at::{resolve_path_at, resolve_symlinks};
use crate::user_copy::copy_user_path_cstr;
use crate::vfs_util::vfs_error_to_errno;
use vfs::api::FinalSymlink;

const AT_SYMLINK_NOFOLLOW : u32 = 0x100;
const AT_EACCESS : u32 = 0x200;
const AT_EMPTY_PATH : u32 = 0x1000;

const FACCESSAT2_VALID_FLAGS : u32 = AT_SYMLINK_NOFOLLOW | AT_EACCESS | AT_EMPTY_PATH;

/// Linux `faccessat(48)`：不读取第 4 个参数（flags 恒为 0）。
// 本方法代码由AI完成
pub(crate) fn sys_faccessat(args : SyscallArgs) -> UserRet {
    do_faccessat(args.arg(0) as isize,
                 args.arg(1),
                 args.arg(2) as u32,
                 0)
}

/// Linux `faccessat2(439)`：完整 flags 参数。
// 本方法代码由AI完成
pub(crate) fn sys_faccessat2(args : SyscallArgs) -> UserRet {
    let flags = args.arg(3) as u32;
    if flags & !FACCESSAT2_VALID_FLAGS != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    do_faccessat(args.arg(0) as isize,
                 args.arg(1),
                 args.arg(2) as u32,
                 flags)
}

fn do_faccessat(dirfd : isize, path_ptr : usize, mode : u32, flags : u32) -> UserRet {
    if mode & !(R_OK | W_OK | X_OK) != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    let mut cred = cred::current_credentials();
    if flags & AT_EACCESS == 0 {
        cred = cred::real_access_credentials(cred);
    }
    let nofollow = flags & AT_SYMLINK_NOFOLLOW != 0;

    let metadata = if path_ptr == 0 && (flags & AT_EMPTY_PATH) != 0 && dirfd >= 0 {
        match vfs::fd::with_current_io(dirfd as usize, |handle| {
                  handle.metadata()
              }) {
            Ok(meta) => meta,
            Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
        }
    } else {
        let path = match copy_user_path_cstr(path_ptr,
                                             crate::user_copy::USER_PATH_MAX)
        {
            Ok(p) => p,
            Err(e) => return UserRet::from_error(e),
        };
        if path.is_empty() && (flags & AT_EMPTY_PATH) != 0 && dirfd >= 0 {
            match vfs::fd::with_current_io(dirfd as usize, |handle| {
                      handle.metadata()
                  }) {
                Ok(meta) => meta,
                Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
            }
        } else {
            if path.is_empty() {
                return UserRet::from_error(ErrNo::ENOENT);
            }
            let resolved = match resolve_path_at(dirfd, path.as_str()) {
                Ok(p) => p,
                Err(e) => return UserRet::from_error(e),
            };
            let final_symlink = if nofollow {
                FinalSymlink::NoFollow
            } else {
                FinalSymlink::Follow
            };
            let resolved = match resolve_symlinks(resolved.as_str(), final_symlink) {
                Ok(path) => path,
                Err(e) => return UserRet::from_error(e),
            };
            if let Err(e) = check_parent_search(resolved.as_str(), &cred) {
                return UserRet::from_error(e);
            }
            if mode & W_OK != 0 {
                if let Err(e) = vfs::assert_path_writable(resolved.as_str()) {
                    return UserRet::from_error(vfs_error_to_errno(e));
                }
            }
            match active_impl::backend().metadata(resolved.as_str()) {
                Ok(meta) => meta,
                Err(VfsError::NotAFile) => return UserRet::from_error(ErrNo::ENOTDIR),
                Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
            }
        }
    };

    if allowed(&cred, &metadata, mode) {
        UserRet::from_success(0)
    } else {
        UserRet::from_error(ErrNo::EACCES)
    }
}
