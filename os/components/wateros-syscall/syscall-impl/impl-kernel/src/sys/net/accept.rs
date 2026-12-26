//! `accept4(2)`：接受 TCP 连接并返回新 fd。

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use network::stack;
use network::{NetworkError, SocketKind};

use crate::socket_block::socket_blocking_tick;
use crate::socket_fd;
use super::address::AddressOutput;

const SOCK_NONBLOCK : usize = 0o0004000;
const SOCK_CLOEXEC : usize = 0o2000000;

pub(crate) fn sys_accept4(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let addr_ptr = args.arg(1);
    let addrlen_ptr = args.arg(2);
    let flags = args.arg(3);
    accept_inner(fd, addr_ptr, addrlen_ptr, flags)
}

pub(crate) fn sys_accept(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let addr_ptr = args.arg(1);
    let addrlen_ptr = args.arg(2);
    accept_inner(fd, addr_ptr, addrlen_ptr, 0)
}

fn accept_inner(fd : usize, addr_ptr : usize, addrlen_ptr : usize, flags : usize) -> UserRet {
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    if vfs::fd::is_path_only_fd(fd).unwrap_or(false) {
        return UserRet::from_error(ErrNo::EBADF);
    }

    if let Some(unix) = crate::unix_sock::lookup(fd) {
        return accept_unix(unix, flags);
    }

    let socket = match socket_fd::lookup(fd) {
        Some(s) => s,
        None => {
            if vfs::fd::with_current_io(fd, |_| Ok(())).is_ok() {
                return UserRet::from_error(ErrNo::ENOTSOCK);
            }
            return UserRet::from_error(ErrNo::EBADF);
        }
    };

    match socket.kind() {
        Ok(SocketKind::Udp) => return UserRet::from_error(ErrNo::EOPNOTSUPP),
        Ok(SocketKind::Tcp) => {}
        Err(_) => return UserRet::from_error(ErrNo::ENOTSOCK),
    }

    let nonblocking =
        (flags & SOCK_NONBLOCK) != 0 || socket_fd::is_nonblocking_socket(&socket);
    let task_id = task::current_task_id().unwrap_or(0);

    let status_flags = if flags & SOCK_NONBLOCK != 0 {
        SOCK_NONBLOCK
    } else {
        0
    };
    let output = match AddressOutput::optional(addr_ptr, addrlen_ptr) {
        Ok(output) => output,
        Err(error) => return UserRet::from_error(error),
    };
    let (established_socket, peer) = loop {
        drive_network_stack();
        match socket.accept(status_flags) {
            Ok(accepted) => break accepted,
            Err(NetworkError::NoPendingConnection) => {
                if nonblocking {
                    return UserRet::from_error(ErrNo::EAGAIN);
                }
                if let Err(errno) = socket_blocking_tick(false, task_id) {
                    return UserRet::from_error(errno);
                }
            }
            Err(NetworkError::NotListening) => return UserRet::from_error(ErrNo::EINVAL),
            Err(_) => return UserRet::from_error(ErrNo::ENOTSOCK),
        }
    };

    // 输出失败时连接尚未发布到 FD 表，由局部所有者清理。
    if let Some(output) = output && let Err(error) = output.write(peer.address, peer.port) {
        return UserRet::from_error(error);
    }
    let io_handle = match established_socket.into_vfs_handle() {
        Ok(handle) => handle,
        Err(_) => return UserRet::from_error(ErrNo::ENOTSOCK),
    };
    let new_fd = match vfs::fd::alloc_fd_with_flags(io_handle, flags & SOCK_CLOEXEC != 0, false) {
        Ok(fd) => fd,
        Err(e) => return UserRet::from_error(crate::vfs_util::vfs_error_to_errno(e)),
    };
    UserRet::from_success(new_fd)
}

fn accept_unix(unix : crate::unix_sock::UnixSockRef, flags : usize) -> UserRet {
    let io_handle = match crate::unix_sock::accept(unix, flags & SOCK_NONBLOCK != 0) {
        Ok(v) => v,
        Err(e) => return UserRet::from_error(e),
    };
    crate::vfs_util::install_fd(io_handle, flags & SOCK_CLOEXEC != 0)
}

fn drive_network_stack() {
    match platform::timer::now_duration() {
        Ok(now) => {
            let millis = now.as_millis()
                            .min(i64::MAX as u128) as i64;
            stack::poll_at_millis(millis);
        }
        Err(_) => stack::poll(),
    }
    stack::poll_socket_events();
}
