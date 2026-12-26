//! `socketpair(2)`：创建一对已连接的 AF_UNIX stream-compatible socket fd。

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;

const AF_UNIX: usize = 1;
const AF_INET: usize = 2;
const SOCK_STREAM: usize = 1;
const SOCK_DGRAM: usize = 2;
const SOCK_RAW: usize = 3;
const SOCK_SEQPACKET: usize = 5;
const SOCK_NONBLOCK: usize = 0o4000;
const SOCK_CLOEXEC: usize = 0o2000000;
const IPPROTO_TCP: usize = 6;
const IPPROTO_UDP: usize = 17;

pub(crate) fn sys_socketpair(args: SyscallArgs) -> UserRet {
    let domain = args.arg(0);
    let mut typ = args.arg(1);
    let protocol = args.arg(2);
    let sv_ptr = args.arg(3);

    let cloexec = typ & SOCK_CLOEXEC != 0;
    let nonblocking = typ & SOCK_NONBLOCK != 0;
    typ &= !(SOCK_NONBLOCK | SOCK_CLOEXEC);

    if !matches!(typ, SOCK_STREAM | SOCK_DGRAM | SOCK_RAW | SOCK_SEQPACKET) {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    if domain != AF_UNIX {
        if domain == AF_INET {
            let protocol_matches = match typ {
                SOCK_STREAM => protocol == 0 || protocol == IPPROTO_TCP,
                SOCK_DGRAM => protocol == 0 || protocol == IPPROTO_UDP,
                _ => false,
            };
            return if protocol_matches {
                UserRet::from_error(ErrNo::EOPNOTSUPP)
            } else {
                UserRet::from_error(ErrNo::EPROTONOSUPPORT)
            };
        }
        return UserRet::from_error(ErrNo::EAFNOSUPPORT);
    }
    if typ == SOCK_RAW || protocol != 0 {
        return UserRet::from_error(ErrNo::EPROTONOSUPPORT);
    }
    if sv_ptr == 0 || sv_ptr % core::mem::align_of::<i32>() != 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }

    let (end0, end1) = if typ == SOCK_DGRAM {
        crate::unix_sock::alloc_unix_dgram_pair(nonblocking)
    } else {
        crate::unix_sock::alloc_unix_stream_pair(nonblocking)
    };
    crate::vfs_util::install_fd_pair(end0, end1, cloexec, sv_ptr)
}
