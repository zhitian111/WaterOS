//! `listen(2)`：标记 TCP socket 为监听状态。

use crate::socket_fd;
use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use network::NetworkError;

pub(crate) fn sys_listen(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let backlog = args.arg(1);

    if let Some(unix) = crate::unix_sock::lookup(fd) {
        return match crate::unix_sock::listen(unix, backlog) {
            Ok(()) => UserRet::from_success(0),
            Err(e) => UserRet::from_error(e),
        };
    }

    let socket = match socket_fd::lookup_or_errno(fd) {
        Ok(s) => s,
        Err(e) => return UserRet::from_error(e),
    };

    match socket.listen(backlog) {
        Ok(()) => UserRet::from_success(0),
        Err(e) => {
            log::warn!("[syscall] listen failed fd={} err={:?}",
                       fd,
                       e);
            match e {
                NetworkError::WrongSocketType | NetworkError::Unsupported => {
                    UserRet::from_error(ErrNo::EOPNOTSUPP)
                }
                _ => UserRet::from_error(ErrNo::EINVAL),
            }
        }
    }
}
