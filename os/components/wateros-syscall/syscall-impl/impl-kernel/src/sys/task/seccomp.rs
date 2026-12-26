//! WaterOS 早期的进程级调用限制。操作号是本项目扩展，未实现 Linux BPF 过滤器。

use api_v0::{ErrNo, SyscallArgs, UserRet};

const STRICT_FAIL : usize = 0x100;
const WHITELIST : usize = 0x101;

/// rt_sigreturn 由 trap 在恢复信号现场时单独处理。
pub(crate) fn syscall_allowed(nr : usize) -> bool {
    matches!(nr, api_v0::READ | api_v0::WRITE | api_v0::EXIT | api_v0::RT_SIGRETURN) ||
        task::current_strict_syscalls() == Some(false)
}

pub(crate) fn sys_seccomp(args : SyscallArgs) -> UserRet {
    if args.arg(1) != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    match args.arg(0) {
        STRICT_FAIL => {
            let Some((pid, _)) = task::current_process_identity() else {
                return UserRet::from_error(ErrNo::ESRCH);
            };
            match task::enable_strict_syscalls(pid) {
                Ok(()) => UserRet(0),
                Err(task::ProcessError::ProcessNotFound) => UserRet::from_error(ErrNo::ESRCH),
                Err(_) => UserRet::from_error(ErrNo::EINVAL),
            }
        }
        // 旧接口从未安装过调用列表。不要为未实现的模式读用户缓冲区。
        WHITELIST => UserRet::from_error(ErrNo::EOPNOTSUPP),
        _ => UserRet::from_error(ErrNo::EINVAL),
    }
}
