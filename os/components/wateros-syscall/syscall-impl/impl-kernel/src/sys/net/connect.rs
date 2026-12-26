//! `connect(2)`：发起 TCP 连接。

use super::address::SockAddrIn;
use api_v0::ErrNo;
use crate::socket_block::drive_network_stack;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use network::{Ipv4Endpoint, SocketConnectError, SocketKind, SocketRef, SocketState};

use crate::socket_block::wait_for_socket;
use crate::socket_fd;
use crate::user_copy::copy_from_user_struct;

/// 兜底避免设备丢包或协议状态异常导致阻塞 connect 永久挂起。
/// 调度 tick 当前为 10ms，约对应 30 秒。
const TCP_CONNECT_WAIT_TICKS : usize = 3_000;

pub(crate) fn sys_connect(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let addr_ptr = args.arg(1);
    let addrlen = args.arg(2);

    if addrlen < 2 || addr_ptr == 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    if let Some(unix) = crate::unix_sock::lookup(fd) {
        return match crate::unix_sock::connect(unix, addr_ptr, addrlen) {
            Ok(()) => UserRet::from_success(0),
            Err(e) => UserRet::from_error(e),
        };
    }

    if addrlen < core::mem::size_of::<SockAddrIn>() {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    let addr : SockAddrIn = match copy_from_user_struct(addr_ptr) {
        Ok(a) => a,
        Err(e) => return UserRet::from_error(e),
    };

    if addr.sin_family != 2 {
        return UserRet::from_error(ErrNo::EAFNOSUPPORT);
    }

    let port = u16::from_be(addr.sin_port);
    let ip = addr.sin_addr;

    let socket = match socket_fd::lookup_or_errno(fd) {
        Ok(s) => s,
        Err(e) => return UserRet::from_error(e),
    };

    let kind = match socket.kind() {
        Ok(kind) => kind,
        Err(_) => return UserRet::from_error(ErrNo::ENOTSOCK),
    };

    // Linux 对已经建立连接的 stream socket 再次 connect 返回 EISCONN。
    // 先观察状态，避免后端的宽泛 InvalidState 被错误翻译成 ECONNREFUSED。
    if matches!(kind, SocketKind::Tcp) &&
       socket.poll_snapshot()
             .is_ok_and(|snapshot| snapshot.is_connected)
    {
        return UserRet::from_error(ErrNo::EISCONN);
    }

    match socket.connect(Ipv4Endpoint { address : ip, port }) {
        Ok(()) if matches!(kind, SocketKind::Udp) => UserRet::from_success(0),
        Ok(()) if socket_fd::is_nonblocking_socket(&socket) => {
            UserRet::from_error(ErrNo::EINPROGRESS)
        }
        Ok(()) => wait_connected(&socket),
        Err(_) => UserRet::from_error(ErrNo::ECONNREFUSED),
    }
}

fn wait_connected(socket : &SocketRef) -> UserRet {
    let end = task::current_tick().saturating_add(TCP_CONNECT_WAIT_TICKS as u64);
    loop {
        let observed = ipc::waitqueue::IO_CHANGES.observe();
        drive_network_stack();
        let snapshot = match socket.poll_snapshot() {
            Ok(snapshot) => snapshot,
            Err(_) => return UserRet::from_error(ErrNo::ENOTSOCK),
        };
        if snapshot.is_connected && snapshot.may_send {
            return UserRet::from_success(0);
        }
        if snapshot.state == SocketState::Closed {
            let errno = match snapshot.connect_error {
                Some(SocketConnectError::TimedOut) => ErrNo::ETIMEDOUT,
                Some(SocketConnectError::ConnectionRefused) | None => ErrNo::ECONNREFUSED,
            };
            return UserRet::from_error(errno);
        }
        let ticks = end.saturating_sub(task::current_tick());
        if ticks == 0 {
            return UserRet::from_error(ErrNo::ETIMEDOUT);
        }
        if let Err(errno) = wait_for_socket(observed, false, Some(ticks)) {
            return UserRet::from_error(errno);
        }
    }
}
