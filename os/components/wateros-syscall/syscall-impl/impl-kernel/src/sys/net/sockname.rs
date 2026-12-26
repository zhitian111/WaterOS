//! `getsockname(2)` / `getpeername(2)` — 获取 socket 地址。

use crate::socket_fd;
use super::address::AddressOutput;
use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;

pub(crate) fn sys_getsockname(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let addr_ptr = args.arg(1);
    let addrlen_ptr = args.arg(2);

    if let Some(unix) = crate::unix_sock::lookup(fd) {
        return match crate::unix_sock::getsockname(unix, addr_ptr, addrlen_ptr) {
            Ok(()) => UserRet::from_success(0),
            Err(e) => UserRet::from_error(e),
        };
    }

    let socket = match socket_fd::lookup_or_errno(fd) {
        Ok(s) => s,
        Err(e) => return UserRet::from_error(e),
    };

    let endpoint = match socket.local_endpoint() {
        Ok(endpoint) => endpoint,
        Err(_) => return UserRet::from_error(ErrNo::ENOTSOCK),
    };

    match AddressOutput::read(addr_ptr, addrlen_ptr).and_then(|out| out.write(endpoint.address, endpoint.port)) {
        Ok(()) => UserRet::from_success(0),
        Err(error) => UserRet::from_error(error),
    }
}

pub(crate) fn sys_getpeername(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let addr_ptr = args.arg(1);
    let addrlen_ptr = args.arg(2);

    if let Some(unix) = crate::unix_sock::lookup(fd) {
        return match crate::unix_sock::getpeername(unix, addr_ptr, addrlen_ptr) {
            Ok(()) => UserRet::from_success(0),
            Err(e) => UserRet::from_error(e),
        };
    }

    let socket = match socket_fd::lookup_or_errno(fd) {
        Ok(s) => s,
        Err(e) => return UserRet::from_error(e),
    };

    let endpoint = match socket.peer_endpoint() {
        Ok(endpoint) => endpoint,
        Err(_) => return UserRet::from_error(ErrNo::ENOTCONN),
    };

    match AddressOutput::read(addr_ptr, addrlen_ptr).and_then(|out| out.write(endpoint.address, endpoint.port)) {
        Ok(()) => UserRet::from_success(0),
        Err(error) => UserRet::from_error(error),
    }
}
