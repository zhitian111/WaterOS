//! `socket(2)`：创建 socket 并分配 fd。

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use network::SocketRef;

const AF_INET : usize = 2;
const AF_UNIX : usize = 1;
const SOCK_STREAM : usize = 1;
const SOCK_DGRAM : usize = 2;
const SOCK_RAW : usize = 3;
const SOCK_SEQPACKET : usize = 5;
const SOCK_NONBLOCK : usize = 0o4000;
const SOCK_CLOEXEC : usize = 0o2000000;
const IPPROTO_TCP : usize = 6;
const IPPROTO_UDP : usize = 17;

pub(crate) fn sys_socket(args : SyscallArgs) -> UserRet {
    let domain = args.arg(0);
    let mut typ = args.arg(1);
    let protocol = args.arg(2);

    if typ & !(0xF | SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    if domain == AF_UNIX {
        let cloexec = typ & SOCK_CLOEXEC != 0;
        let status_flags = if typ & SOCK_NONBLOCK != 0 {
            SOCK_NONBLOCK
        } else {
            0
        };
        typ &= !(SOCK_NONBLOCK | SOCK_CLOEXEC);
        if !matches!(typ,
                     SOCK_STREAM | SOCK_DGRAM | SOCK_SEQPACKET) ||
           protocol != 0
        {
            return UserRet::from_error(ErrNo::EINVAL);
        }
        let io_handle = match crate::unix_sock::alloc_unix_socket(typ, status_flags) {
            Ok(v) => v,
            Err(e) => return UserRet::from_error(e),
        };
        return crate::vfs_util::install_fd(io_handle, cloexec);
    }

    if domain != AF_INET {
        return UserRet::from_error(ErrNo::EAFNOSUPPORT);
    }

    let cloexec = typ & SOCK_CLOEXEC != 0;
    let status_flags = if typ & SOCK_NONBLOCK != 0 {
        SOCK_NONBLOCK
    } else {
        0
    };
    typ &= !(SOCK_NONBLOCK | SOCK_CLOEXEC);

    let socket_result = match (typ, protocol) {
        (SOCK_STREAM, 0 | IPPROTO_TCP) => SocketRef::new_tcp(status_flags),
        (SOCK_DGRAM, 0 | IPPROTO_UDP) => SocketRef::new_udp(status_flags),
        (SOCK_STREAM | SOCK_DGRAM, _) => return UserRet::from_error(ErrNo::EPROTONOSUPPORT),
        (SOCK_RAW, _) => return UserRet::from_error(ErrNo::EPROTONOSUPPORT),
        _ => return UserRet::from_error(ErrNo::EINVAL),
    };

    let socket_ref = match socket_result {
        Ok(socket) => socket,
        Err(_) => return UserRet::from_error(ErrNo::ENOMEM),
    };

    let io_handle = match socket_ref.into_vfs_handle() {
        Ok(handle) => handle,
        Err(_) => return UserRet::from_error(ErrNo::ENOTSOCK),
    };

    crate::vfs_util::install_fd(io_handle, cloexec)
}
