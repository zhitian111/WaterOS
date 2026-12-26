//! 指定偏移的标量和向量 I/O，以及共享 OFD 文件位置的 lseek。
//! RWF 中本文件或内核暂不支持的位统一返回 EOPNOTSUPP，供调用者选择回退路径。

use super::super::inotify;
use super::{
    acquire_write_lease, gather_imported_iovecs, import_iovecs, sys_readv, sys_writev,
    transfer_len, IovScatterCursor,
};
use crate::fallible_buf::{try_kbuf, SYSCALL_IO_MAX};
use crate::user_copy::{copy_from_user, copy_to_user_progress};
use crate::vfs_util::{vfs_error_to_errno, vfs_io_at_error_to_errno};
use api_v0::{ErrNo, SyscallArgs, UserRet};
use vfs::api::{VfsError, VfsSeekWhence};

const IO_CHUNK : usize = 64 * 1024;
const SEEK_SET : u32 = 0;
const SEEK_CUR : u32 = 1;
const SEEK_END : u32 = 2;

fn offset_from_arg(raw : usize) -> Result<u64, ErrNo> { offset_from_bits(raw as u64) }

/// Linux asm-generic 的 `preadv*`/`pwritev*` 把 `loff_t` 拆成两个
/// 32 位槽位，低位在前、高位在后。显式截成 `u32` 也可正确处理调用方
/// 对负值参数做了机器字宽符号扩展的情况。
fn split_offset_bits(low : usize, high : usize) -> u64 {
    u64::from(low as u32) | (u64::from(high as u32) << 32)
}

fn split_offset_from_args(low : usize, high : usize) -> Result<u64, ErrNo> {
    offset_from_bits(split_offset_bits(low, high))
}

fn offset_from_bits(raw : u64) -> Result<u64, ErrNo> {
    let off = raw as i64;
    if off < 0 {
        return Err(ErrNo::EINVAL);
    }
    Ok(off as u64)
}

fn validate_pread_lease(lease : &vfs::fd::FdIoLease) -> Result<(), ErrNo> {
    if lease.resource_kind() == vfs::api::VfsResourceKind::Socket {
        return Err(ErrNo::ESPIPE);
    }
    if lease.is_path_only() {
        return Err(ErrNo::EBADF);
    }
    lease.with_io(|handle| {
             handle.validate_read_access()?;
             let mut empty = [];
             handle.read_at(0, &mut empty)
                   .map(|_| ())
         })
         .map_err(vfs_io_at_error_to_errno)
}

// 本方法代码由AI完成
pub(crate) fn sys_pread64(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let ptr = args.arg(1);
    let len = args.arg(2);
    let fd_lease = match vfs::fd::current_io_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(vfs_error_to_errno(error)),
    };
    if let Err(error) = validate_pread_lease(&fd_lease) {
        return UserRet::from_error(error);
    }
    let offset = match offset_from_arg(args.arg(3)) {
        Ok(offset) => offset,
        Err(error) => return UserRet::from_error(error),
    };
    if len == 0 {
        return UserRet::from_success(0);
    }
    if ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    let transfer_len = transfer_len(len);
    let mut kbuf = match try_kbuf(transfer_len, SYSCALL_IO_MAX) {
        Ok(kbuf) => kbuf,
        Err(error) => return UserRet::from_error(error),
    };
    let n = match fd_lease.with_io(|handle| handle.read_at(offset, &mut kbuf)) {
        Ok(n) => n,
        Err(err) => return UserRet::from_error(vfs_io_at_error_to_errno(err)),
    };
    if n == 0 {
        return UserRet::from_success(0);
    }
    let progress = copy_to_user_progress(ptr, &kbuf[..n]);
    if progress.copied > 0 ||
       progress.error
               .is_none()
    {
        UserRet::from_success(progress.copied)
    } else {
        UserRet::from_error(ErrNo::EFAULT)
    }
}

// 本方法代码由AI完成
pub(crate) fn sys_pwrite64(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let ptr = args.arg(1);
    let len = args.arg(2);
    const O_APPEND : u32 = 0o2000;
    let lease = match acquire_write_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(error),
    };
    if len == 0 {
        return UserRet::from_success(0);
    }
    if ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    let offset = match offset_from_arg(args.arg(3)) {
        Ok(v) => v,
        Err(e) => return UserRet::from_error(e),
    };

    let transfer_len = transfer_len(len);
    let mut kbuf = match try_kbuf(transfer_len, SYSCALL_IO_MAX) {
        Ok(buf) => buf,
        Err(err) => return UserRet::from_error(err),
    };
    match copy_from_user(&mut kbuf, ptr) {
        Ok(n) if n == transfer_len => {}
        _ => return UserRet::from_error(ErrNo::EFAULT),
    }
    let append = match lease.with_io(|handle| Ok(handle.open_status_flags() & O_APPEND != 0)) {
        Ok(value) => value,
        Err(err) => return UserRet::from_error(vfs_io_at_error_to_errno(err)),
    };
    let write_offset = if append {
        match lease.with_io(|handle| {
                       handle.metadata()
                             .map(|meta| meta.size)
                   }) {
            Ok(size) => size,
            Err(err) => return UserRet::from_error(vfs_io_at_error_to_errno(err)),
        }
    } else {
        offset
    };
    match lease.with_io(|handle| handle.write_at(write_offset, &kbuf)) {
        Ok(n) => {
            if n != 0 {
                inotify::notify_fd_modify(&lease);
            }
            UserRet::from_success(n)
        }
        Err(err) => UserRet::from_error(vfs_io_at_error_to_errno(err)),
    }
}

// 本方法代码由AI完成
pub(crate) fn sys_preadv(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let iov_ptr = args.arg(1);
    let iovcnt = args.arg(2);
    let offset = match split_offset_from_args(args.arg(3), args.arg(4)) {
        Ok(offset) => offset,
        Err(error) => return UserRet::from_error(error),
    };
    let fd_lease = match vfs::fd::current_io_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(vfs_error_to_errno(error)),
    };
    preadv_at(&fd_lease, iov_ptr, iovcnt, offset)
}

/// 执行已经完成 Linux 分槽 ABI 解码的向量定位读。
fn preadv_at(fd_lease : &vfs::fd::FdIoLease,
             iov_ptr : usize,
             iovcnt : usize,
             offset : u64)
             -> UserRet {
    if let Err(error) = validate_pread_lease(fd_lease) {
        return UserRet::from_error(error);
    }
    let iovecs = match import_iovecs(iov_ptr, iovcnt) {
        Ok(iovecs) => iovecs,
        Err(error) => return UserRet::from_error(error),
    };
    if iovecs.total_len == 0 {
        return UserRet::from_success(0);
    }
    let want = transfer_len(iovecs.total_len);
    let mut kbuf = match try_kbuf(want.min(IO_CHUNK), IO_CHUNK) {
        Ok(kbuf) => kbuf,
        Err(error) => return UserRet::from_error(error),
    };
    let mut file_off = offset;
    let mut remaining = want;
    let mut cursor = IovScatterCursor::new(&iovecs.entries);
    while remaining > 0 {
        let chunk = remaining.min(kbuf.len());
        let n = match fd_lease.with_io(|handle| handle.read_at(file_off, &mut kbuf[..chunk])) {
            Ok(n) => n,
            Err(error) => {
                return if cursor.copied > 0 {
                    UserRet::from_success(cursor.copied)
                } else {
                    UserRet::from_error(vfs_io_at_error_to_errno(error))
                };
            }
        };
        if n == 0 {
            break;
        }
        let progress = cursor.write(&kbuf[..n]);
        if let Some(error) = progress.error {
            return if cursor.copied > 0 {
                UserRet::from_success(cursor.copied)
            } else {
                UserRet::from_error(error)
            };
        }
        file_off = match file_off.checked_add(n as u64) {
            Some(v) => v,
            None => {
                return if cursor.copied > 0 {
                    UserRet::from_success(cursor.copied)
                } else {
                    UserRet::from_error(ErrNo::EINVAL)
                };
            }
        };
        remaining -= n;
        if n < chunk {
            break;
        }
    }
    UserRet::from_success(cursor.copied)
}

/// `preadv2(2)`：零 flags 复用完整的 `preadv` 路径；offset=-1 按 Linux
/// 语义使用并推进文件描述符当前位置。高级 RWF 能力尚无后端时返回
/// `EOPNOTSUPP`，未知位返回 `EINVAL`。
pub(crate) fn sys_preadv2(args : SyscallArgs) -> UserRet {
    // Linux 的原始 ABI 是
    // (fd, iov, iovcnt, offset_low, offset_high, flags)，即便在 64 位
    // asm-generic 架构上 offset 也占两个参数槽。不能把 offset_high 当 flags。
    let flags = args.arg(5);
    if flags != 0 {
        return UserRet::from_error(ErrNo::EOPNOTSUPP);
    }
    let raw_offset = split_offset_bits(args.arg(3), args.arg(4));
    if raw_offset == u64::MAX {
        return sys_readv(args);
    }
    let offset = match offset_from_bits(raw_offset) {
        Ok(offset) => offset,
        Err(error) => return UserRet::from_error(error),
    };
    let fd_lease = match vfs::fd::current_io_lease(args.arg(0)) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(vfs_error_to_errno(error)),
    };
    preadv_at(&fd_lease,
              args.arg(1),
              args.arg(2),
              offset)
}

// 本方法代码由AI完成
pub(crate) fn sys_pwritev(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let iov_ptr = args.arg(1);
    let iovcnt = args.arg(2);
    let offset = match split_offset_from_args(args.arg(3), args.arg(4)) {
        Ok(offset) => offset,
        Err(error) => return UserRet::from_error(error),
    };
    pwritev_at(fd, iov_ptr, iovcnt, offset)
}

/// 执行已经完成 Linux 分槽 ABI 解码的向量定位写。
fn pwritev_at(fd : usize, iov_ptr : usize, iovcnt : usize, offset : u64) -> UserRet {
    let lease = match acquire_write_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(error),
    };
    let iovecs = match import_iovecs(iov_ptr, iovcnt) {
        Ok(iovecs) => iovecs,
        Err(error) => return UserRet::from_error(error),
    };
    let data = match gather_imported_iovecs(&iovecs) {
        Ok(v) => v,
        Err(e) => return UserRet::from_error(e),
    };
    if data.is_empty() {
        return UserRet::from_success(0);
    }
    match lease.with_io(|handle| handle.write_at(offset, &data)) {
        Ok(n) => {
            if n != 0 {
                inotify::notify_fd_modify(&lease);
            }
            UserRet::from_success(n)
        }
        Err(err) => UserRet::from_error(vfs_io_at_error_to_errno(err)),
    }
}

/// `pwritev2(2)` 的基础兼容实现，规则与 [`sys_preadv2`] 对称。
pub(crate) fn sys_pwritev2(args : SyscallArgs) -> UserRet {
    let flags = args.arg(5);
    if flags != 0 {
        return UserRet::from_error(ErrNo::EOPNOTSUPP);
    }
    let raw_offset = split_offset_bits(args.arg(3), args.arg(4));
    if raw_offset == u64::MAX {
        return sys_writev(args);
    }
    let offset = match offset_from_bits(raw_offset) {
        Ok(offset) => offset,
        Err(error) => return UserRet::from_error(error),
    };
    pwritev_at(args.arg(0),
               args.arg(1),
               args.arg(2),
               offset)
}

pub(crate) fn sys_lseek(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let offset = args.arg(1) as i64;
    let whence = args.arg(2);

    let whence = match whence as u32 {
        SEEK_SET => VfsSeekWhence::Set,
        SEEK_CUR => VfsSeekWhence::Cur,
        SEEK_END => VfsSeekWhence::End,
        _ => return UserRet::from_error(ErrNo::EINVAL),
    };

    let lease = match vfs::fd::current_io_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(vfs_error_to_errno(error)),
    };
    let result = loop {
        match lease.with_io(|handle| handle.seek(offset, whence)) {
            Err(VfsError::Busy) => task::yield_now(),
            result => break result,
        }
    };
    match result {
        Ok(pos) => UserRet::from_success(pos as usize),
        Err(e) => {
            // Linux 语义：对不可 seek 的句柄（pipe/socket/fifo、解压流等）
            // 调用 lseek 必须返回 ESPIPE，调用方（如 dpkg 跳过 tar padding）
            // 依赖该 errno 回退为流式读取；若返回 EOPNOTSUPP 会被误判为硬错误。
            let errno = match e {
                VfsError::Unsupported => ErrNo::ESPIPE,
                other => match vfs_error_to_errno(other) {
                    ErrNo::EINVAL => ErrNo::ESPIPE,
                    errno => errno,
                },
            };
            UserRet::from_error(errno)
        }
    }
}
