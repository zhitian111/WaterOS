//! `pipe2(2)`：创建 pipe fd 对；支持 `O_NONBLOCK` / `O_DIRECT` 状态位。

use alloc::boxed::Box;

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;

pub(crate) const O_NONBLOCK: usize = 0o0004000;
const O_DIRECT: usize = 0o00040000;
const O_CLOEXEC: usize = 0o2000000;

pub(crate) fn sys_pipe2(args: SyscallArgs) -> UserRet {
    let pipefd_ptr = args.arg(0);
    let flags = args.arg(1);
    if pipefd_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    if flags & !(O_NONBLOCK | O_DIRECT | O_CLOEXEC) != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let nonblocking = flags & O_NONBLOCK != 0;
    let direct = flags & O_DIRECT != 0;
    let (read_end, write_end) = vfs::pipe_handle_pair_with_flags(nonblocking, direct);
    crate::vfs_util::install_fd_pair(Box::new(read_end),
                                     Box::new(write_end),
                                     flags & O_CLOEXEC != 0,
                                     pipefd_ptr)
}
