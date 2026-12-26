//! 文件权限、所有者与时间属性系统调用。

use crate::alloc::string::ToString;
use crate::sys::path_at::{resolve_path_at, resolve_symlinks, AT_FDCWD};
use crate::sys::stat_times::{self, StatTime};
use crate::user_copy::{copy_from_user_struct, copy_user_path_cstr};
use crate::vfs_util::vfs_error_to_errno;
use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use cred::api::{Gid, ProcessCredentials, Uid};
use super::permission::{allowed, check_parent_search, owner_or_fowner, W_OK};
use vfs::active_impl;
use vfs::api::{FinalSymlink, VfsError, VfsMetadata, VfsNodeType};
use vfs::SingleRootReadView;

const FCHOWNAT_VALID_FLAGS : u32 = 0x1000 | 0x100; // AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW
const AT_EMPTY_PATH : u32 = 0x1000;
const AT_SYMLINK_NOFOLLOW : u32 = 0x100;
const UTIMENSAT_VALID_FLAGS : u32 = AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW;
const UTIME_NOW : isize = (1 << 30) - 1;
const UTIME_OMIT : isize = (1 << 30) - 2;
const CHOWN_OMIT_ID : u32 = !0u32 as u32;

#[repr(C)]
#[derive(Clone, Copy)]
struct UserTimespec {
    sec : isize,
    nsec : isize,
}

pub(crate) fn sys_fchmodat(args : SyscallArgs) -> UserRet {
    let dirfd = args.arg(0) as isize;
    let path_ptr = args.arg(1);
    let mut mode = (args.arg(2) as u32) & 0o7777;
    // Linux `fchmodat(2)`（调用号 53）只有三个参数。调用方不必初始化 a3，
    // 不能把残留值误当 flags，否则普通 chmod 会错误返回 EINVAL；带 flags 的
    // 语义属于独立的 fchmodat2 系统调用。

    let path = match copy_user_path_cstr(path_ptr,
                                         crate::user_copy::USER_PATH_MAX)
    {
        Ok(p) => p,
        Err(e) => return UserRet::from_error(e),
    };
    let resolved = match resolve_path_at(dirfd, path.as_str()) {
        Ok(p) => p,
        Err(e) => return UserRet::from_error(e),
    };
    let resolved = match resolve_symlinks(resolved.as_str(), FinalSymlink::Follow) {
        Ok(path) => path,
        Err(e) => return UserRet::from_error(e),
    };
    let cred = cred::current_credentials();
    if let Err(error) = check_parent_search(resolved.as_str(), &cred) {
        return UserRet::from_error(error);
    }

    let meta = match active_impl::backend().metadata(resolved.as_str()) {
        Ok(meta) => meta,
        Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
    };
    if !owner_or_fowner(&cred, &meta) {
        return UserRet::from_error(ErrNo::EPERM);
    }
    mode = adjust_chmod_mode(mode, &meta, &cred);

    match vfs::chmod_absolute(resolved.as_str(), mode) {
        Ok(()) => {
            super::inotify::notify_attrib(resolved.as_str(),
                                          meta.node_type == VfsNodeType::Directory);
            UserRet::from_success(0)
        }
        Err(VfsError::Unsupported) => UserRet::from_error(ErrNo::EPERM),
        Err(e) => UserRet::from_error(vfs_error_to_errno(e)),
    }
}

// 本方法代码由AI完成
pub(crate) fn sys_fchmod(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let mut mode = (args.arg(1) as u32) & 0o7777;

    match vfs::fd::is_path_only_fd(fd) {
        Ok(true) => return UserRet::from_error(ErrNo::EBADF),
        Ok(false) => {}
        Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
    }

    let (path, meta) = match vfs::fd::with_current_io(fd, |handle| {
              let path = handle.backing_path()
                               .map(ToString::to_string)
                               .or_else(|| handle.linked_tmpfile_path())
                               .ok_or(vfs::api::VfsError::Unsupported)?;
              let meta = handle.metadata()?;
              Ok((path, meta))
          }) {
        Ok(v) => v,
        Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
    };

    let cred = cred::current_credentials();
    if !owner_or_fowner(&cred, &meta) {
        return UserRet::from_error(ErrNo::EPERM);
    }
    mode = adjust_chmod_mode(mode, &meta, &cred);

    match vfs::chmod_absolute(path.as_str(), mode) {
        Ok(()) => {
            super::inotify::notify_attrib(path.as_str(),
                                          meta.node_type == VfsNodeType::Directory);
            UserRet::from_success(0)
        }
        Err(VfsError::Unsupported) => UserRet::from_error(ErrNo::EPERM),
        Err(e) => UserRet::from_error(vfs_error_to_errno(e)),
    }
}

fn adjust_chmod_mode(mut mode : u32, meta : &VfsMetadata, cred : &ProcessCredentials) -> u32 {
    if mode & 0o2000 != 0 && !cred::has_cap(cred, cred::Capability::Fsetid) && !cred.in_group(Gid(meta.gid)) {
        mode &= !0o2000;
    }
    mode
}

pub(crate) fn sys_fchownat(args : SyscallArgs) -> UserRet {
    let dirfd = args.arg(0) as isize;
    let path_ptr = args.arg(1);
    let uid = parse_chown_id(args.arg(2));
    let gid = parse_chown_id(args.arg(3));
    let flags = args.arg(4) as u32;

    if flags & !FCHOWNAT_VALID_FLAGS != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    let path = match copy_user_path_cstr(path_ptr,
                                         crate::user_copy::USER_PATH_MAX)
    {
        Ok(p) => p,
        Err(e) => return UserRet::from_error(e),
    };

    // `fchownat(fd, "", …, AT_EMPTY_PATH)` 等价 `fchown(fd)`：对 fd 指向的
    // 文件本身操作（O_TMPFILE 已链接文件同样适用）。
    if flags & AT_EMPTY_PATH != 0 && path.is_empty() {
        let fd = dirfd;
        if fd < 0 {
            return UserRet::from_error(ErrNo::EBADF);
        }
        let target = match vfs::fd::with_current_io(fd as usize, |handle| {
                  handle.backing_path()
                        .map(|p| p.to_string())
                        .or_else(|| handle.linked_tmpfile_path())
                        .ok_or(VfsError::Unsupported)
              }) {
            Ok(p) => p,
            Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
        };
        return chown_path(target.as_str(), uid, gid);
    }

    let final_mode = if flags & AT_SYMLINK_NOFOLLOW != 0 {
        FinalSymlink::NoFollow
    } else {
        FinalSymlink::Follow
    };

    let resolved = match resolve_path_at(dirfd, path.as_str()) {
        Ok(p) => p,
        Err(e) => return UserRet::from_error(e),
    };
    let resolved = match resolve_symlinks(resolved.as_str(), final_mode) {
        Ok(path) => path,
        Err(e) => return UserRet::from_error(e),
    };
    if let Err(error) = check_parent_search(resolved.as_str(),
                                            &cred::current_credentials())
    {
        return UserRet::from_error(error);
    }

    chown_path(resolved.as_str(), uid, gid)
}

pub(crate) fn sys_fchown(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let uid = parse_chown_id(args.arg(1));
    let gid = parse_chown_id(args.arg(2));

    match vfs::fd::is_path_only_fd(fd) {
        Ok(true) => return UserRet::from_error(ErrNo::EBADF),
        Ok(false) => {}
        Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
    }

    let path = match vfs::fd::with_current_io(fd, |handle| {
              handle.backing_path()
                    .map(|path| path.to_string())
                    .or_else(|| handle.linked_tmpfile_path())
                    .ok_or(VfsError::Unsupported)
          }) {
        Ok(path) => path,
        Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
    };

    chown_path(path.as_str(), uid, gid)
}

fn chown_path(path : &str, uid : Option<u32>, gid : Option<u32>) -> UserRet {
    if uid.is_some() || gid.is_some() {
        let meta = match active_impl::backend().metadata(path) {
            Ok(meta) => meta,
            Err(VfsError::NotAFile) => return UserRet::from_error(ErrNo::ENOTDIR),
            Err(e) => return UserRet::from_error(vfs_error_to_errno(e)),
        };
        if let Err(e) = check_writable_mount(path, &meta) {
            return UserRet::from_error(e);
        }
        let cred = cred::current_credentials();
        if !cred::may_chown(&cred,
                            Uid(meta.uid),
                            Gid(meta.gid),
                            uid,
                            gid)
        {
            return UserRet::from_error(ErrNo::EPERM);
        }

        return match vfs::chown_absolute(path, uid, gid) {
            Ok(()) => match apply_chown_mode_fixup(path, &meta) {
                Ok(()) => {
                    super::inotify::notify_attrib(path,
                                                  meta.node_type == VfsNodeType::Directory);
                    UserRet::from_success(0)
                }
                Err(e) => UserRet::from_error(e),
            },
            Err(VfsError::Unsupported) => UserRet::from_error(ErrNo::EPERM),
            Err(e) => UserRet::from_error(vfs_error_to_errno(e)),
        };
    }

    match vfs::chown_absolute(path, uid, gid) {
        Ok(()) => {
            let is_dir = active_impl::backend().metadata(path)
                                               .map(|meta| meta.node_type == VfsNodeType::Directory)
                                               .unwrap_or(false);
            super::inotify::notify_attrib(path, is_dir);
            UserRet::from_success(0)
        }
        Err(VfsError::Unsupported) => UserRet::from_error(ErrNo::EPERM),
        Err(e) => UserRet::from_error(vfs_error_to_errno(e)),
    }
}

fn parse_chown_id(arg : usize) -> Option<u32> {
    let id = arg as u32;
    if id == CHOWN_OMIT_ID {
        None
    } else {
        Some(id)
    }
}

fn check_writable_mount(path : &str, meta : &VfsMetadata) -> Result<(), ErrNo> {
    match vfs::chmod_absolute(path, (meta.mode as u32) & 0o7777) {
        Ok(()) => Ok(()),
        Err(VfsError::Unsupported) => Err(ErrNo::EPERM),
        Err(e) => Err(vfs_error_to_errno(e)),
    }
}

fn apply_chown_mode_fixup(path : &str, meta : &VfsMetadata) -> Result<(), ErrNo> {
    if meta.node_type != VfsNodeType::File {
        return Ok(());
    }
    let original = (meta.mode as u32) & 0o7777;
    let mut mode = original & !0o4000;
    if mode & 0o0010 != 0 {
        mode &= !0o2000;
    }
    if mode == original {
        return Ok(());
    }
    match vfs::chmod_absolute(path, mode) {
        Ok(()) => Ok(()),
        Err(VfsError::Unsupported) => Err(ErrNo::EPERM),
        Err(e) => Err(vfs_error_to_errno(e)),
    }
}

pub(crate) fn sys_utimensat(args : SyscallArgs) -> UserRet {
    let dirfd = args.arg(0) as isize;
    let path_ptr = args.arg(1);
    let times_ptr = args.arg(2);
    let flags = args.arg(3) as u32;
    if flags & !UTIMENSAT_VALID_FLAGS != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    let now = match current_realtime() {
        Ok(now) => now,
        Err(error) => return UserRet::from_error(error),
    };
    let (atime, mtime, times_are_now) = match read_requested_times(times_ptr, now) {
        Ok(times) => times,
        Err(error) => return UserRet::from_error(error),
    };
    let final_symlink = if flags & AT_SYMLINK_NOFOLLOW != 0 {
        FinalSymlink::NoFollow
    } else {
        FinalSymlink::Follow
    };
    let (_path, meta) = match resolve_utimens_target(dirfd, path_ptr, flags, final_symlink) {
        Ok(target) => target,
        Err(error) => return UserRet::from_error(error),
    };

    if let Err(error) = vfs::assert_path_writable(_path.as_str()) {
        return UserRet::from_error(vfs_error_to_errno(error));
    }
    if let Err(error) = check_utimens_permission(&meta, times_are_now) {
        return UserRet::from_error(error);
    }
    if atime.is_none() && mtime.is_none() {
        return UserRet::from_success(0);
    }

    // VFS metadata does not yet expose writable timestamps. Keep the values in
    // the existing inode-keyed syscall sidecar so stat/statx observe Linux
    // utimensat semantics without coupling this syscall to an ext4 backend.
    stat_times::set(&meta, atime, mtime);
    super::inotify::notify_attrib(_path.as_str(),
                                  meta.node_type == VfsNodeType::Directory);
    UserRet::from_success(0)
}

fn current_realtime() -> Result<StatTime, ErrNo> {
    let ns = platform::wall_clock::realtime_ns().map_err(|_| ErrNo::EIO)?;
    Ok(StatTime { sec : (ns / 1_000_000_000) as i64,
                  nsec : (ns % 1_000_000_000) as i64 })
}

fn read_requested_times(times_ptr : usize,
                        now : StatTime)
                        -> Result<(Option<StatTime>, Option<StatTime>, bool), ErrNo> {
    if times_ptr == 0 {
        return Ok((Some(now), Some(now), true));
    }
    let atime = copy_from_user_struct::<UserTimespec>(times_ptr)?;
    let mtime =
        copy_from_user_struct::<UserTimespec>(times_ptr + core::mem::size_of::<UserTimespec>())?;
    let atime = parse_requested_time(atime, now)?;
    let mtime = parse_requested_time(mtime, now)?;
    let times_are_now = matches!(atime,
                                 RequestedTime::Now(_) | RequestedTime::Omit) &&
                        matches!(mtime,
                                 RequestedTime::Now(_) | RequestedTime::Omit);
    Ok((atime.value(), mtime.value(), times_are_now))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestedTime {
    Value(StatTime),
    Now(StatTime),
    Omit,
}

impl RequestedTime {
    fn value(self) -> Option<StatTime> {
        match self {
            Self::Value(value) => Some(value),
            Self::Now(value) => Some(value),
            Self::Omit => None,
        }
    }
}

fn parse_requested_time(value : UserTimespec, now : StatTime) -> Result<RequestedTime, ErrNo> {
    match value.nsec {
        UTIME_NOW => Ok(RequestedTime::Now(now)),
        UTIME_OMIT => Ok(RequestedTime::Omit),
        0..=999_999_999 => Ok(RequestedTime::Value(StatTime { sec : value.sec as i64,
                                                              nsec : value.nsec as i64 })),
        _ => Err(ErrNo::EINVAL),
    }
}

fn resolve_utimens_target(dirfd : isize,
                          path_ptr : usize,
                          flags : u32,
                          final_symlink : FinalSymlink)
                          -> Result<(alloc::string::String, VfsMetadata), ErrNo> {
    if path_ptr == 0 {
        if dirfd == AT_FDCWD {
            return Err(ErrNo::EFAULT);
        }
        if flags != 0 {
            return Err(ErrNo::EINVAL);
        }
        if dirfd < 0 {
            return Err(ErrNo::EBADF);
        }
        return vfs::fd::with_current_io(dirfd as usize, |handle| {
                   let path = handle.backing_path()
                                    .map(ToString::to_string)
                                    .or_else(|| handle.linked_tmpfile_path())
                                    .ok_or(VfsError::Unsupported)?;
                   Ok((path, handle.metadata()?))
               }).map_err(vfs_error_to_errno);
    }
    let path = copy_user_path_cstr(path_ptr,
                                   crate::user_copy::USER_PATH_MAX)?;
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(ErrNo::ENOENT);
        }
        if dirfd < 0 {
            return Err(ErrNo::EBADF);
        }
        return vfs::fd::with_current_io(dirfd as usize, |handle| {
                   let path = handle.backing_path()
                                    .map(ToString::to_string)
                                    .or_else(|| handle.linked_tmpfile_path())
                                    .ok_or(VfsError::Unsupported)?;
                   Ok((path, handle.metadata()?))
               }).map_err(vfs_error_to_errno);
    }

    let resolved = resolve_path_at(dirfd, path.as_str())?;
    let resolved = resolve_symlinks(resolved.as_str(), final_symlink)?;
    let meta = active_impl::backend().metadata(resolved.as_str())
                                     .map_err(vfs_error_to_errno)?;
    Ok((resolved, meta))
}

fn check_utimens_permission(meta : &VfsMetadata, times_are_now : bool) -> Result<(), ErrNo> {
    let credentials = cred::current_credentials();
    if owner_or_fowner(&credentials, meta) {
        return Ok(());
    }
    if !times_are_now {
        return Err(ErrNo::EPERM);
    }
    if allowed(&credentials, meta, W_OK) {
        Ok(())
    } else {
        Err(ErrNo::EACCES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW : StatTime = StatTime { sec : 123,
                                      nsec : 456 };

    #[test]
    fn utimens_time_markers_are_parsed_without_using_tv_sec() {
        assert_eq!(parse_requested_time(UserTimespec { sec : -1,
                                                       nsec : UTIME_NOW },
                                        NOW),
                   Ok(RequestedTime::Now(NOW)));
        assert_eq!(parse_requested_time(UserTimespec { sec : -1,
                                                       nsec : UTIME_OMIT },
                                        NOW),
                   Ok(RequestedTime::Omit));
    }

    #[test]
    fn utimens_explicit_time_accepts_negative_seconds_and_validates_nanoseconds() {
        assert_eq!(parse_requested_time(UserTimespec { sec : -10,
                                                       nsec : 999_999_999 },
                                        NOW),
                   Ok(RequestedTime::Value(StatTime { sec : -10,
                                                      nsec : 999_999_999 })));
        assert_eq!(parse_requested_time(UserTimespec { sec : 0, nsec : -1 }, NOW),
                   Err(ErrNo::EINVAL));
        assert_eq!(parse_requested_time(UserTimespec { sec : 0,
                                                       nsec : 1_000_000_000 },
                                        NOW),
                   Err(ErrNo::EINVAL));
    }
}
