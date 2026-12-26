//! `dup`/`dup3` 系统调用实现。

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;

use crate::vfs_util::vfs_error_to_errno;

/// Linux `O_CLOEXEC`（`dup3` flags）。
const O_CLOEXEC: usize = 0o2000000;

/// 复制共享的打开文件描述，在新槽上清除 CLOEXEC。
pub(crate) fn sys_dup(args: SyscallArgs) -> UserRet {
    match vfs::fd::dup_fd(args.arg(0), 0) {
        Ok(fd) => UserRet::from_success(fd),
        Err(e) => UserRet::from_error(vfs_error_to_errno(e)),
    }
}

/// `dup3(oldfd, newfd, flags)`：复制到指定编号；替换旧 fd 后再投递 PTY 挂断事件。
pub(crate) fn sys_dup3(args: SyscallArgs) -> UserRet {
    let oldfd = args.arg(0);
    let newfd = args.arg(1);
    let flags = args.arg(2);
    if flags & !O_CLOEXEC != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    if oldfd == newfd {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let cloexec = (flags & O_CLOEXEC) != 0;
    match vfs::fd::dup3_fd(oldfd, newfd, cloexec) {
        Ok(terminal) => {
            super::close::dispatch_terminal_events(terminal.as_slice());
            UserRet::from_success(newfd)
        }
        Err(e) => UserRet::from_error(vfs_error_to_errno(e)),
    }
}
