//! 文件 I/O 操作：`read`/`readv`、`write`/`writev`、`pread64`/`pwrite64`/`preadv`/`pwritev`/`lseek`。

extern crate alloc;
use crate::fallible_buf::{try_kbuf, SYSCALL_IO_MAX};
use crate::socket_block::drive_network_stack;
use crate::socket_block::socket_blocking_tick;
use crate::socket_fd;
use crate::user_copy::UserIoVec;
use crate::user_copy::{
    copy_from_user, copy_from_user_array, copy_to_user_progress, UserWriteProgress,
};
use crate::vfs_util::vfs_error_to_errno;
use alloc::boxed::Box;
use alloc::vec::Vec;
use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use network::SocketKind;
use socket::{write_tcp_socket_blocking, write_udp_socket_blocking};
use vfs::api::{VfsCopyProgress, VfsError, VfsReadFinish, VfsReadLease, VfsSeekWhence};

mod positioned;
mod socket;
pub(crate) use positioned::{
    sys_lseek, sys_pread64, sys_preadv, sys_preadv2, sys_pwrite64, sys_pwritev, sys_pwritev2,
};

const MAX_IO : usize = 0x7FFFF000;
const IOV_MAX : usize = 1024;

struct ImportedIoVecs {
    entries : Vec<UserIoVec>,
    total_len : usize,
}

pub(crate) fn sys_read(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let ptr = args.arg(1);
    let len = args.arg(2);
    let fd_lease = match vfs::fd::current_io_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(vfs_error_to_errno(error)),
    };
    if let Err(err) = validate_read_lease(&fd_lease) {
        return UserRet::from_error(err);
    }
    if let Err(error) = check_tty_foreground_lease(&fd_lease, false) {
        return UserRet::from_error(error);
    }
    if len == 0 {
        return UserRet::from_success(0);
    }
    if ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    let transfer_len = transfer_len(len);
    let lease = match acquire_read_lease(&fd_lease, transfer_len) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(error),
    };
    let progress = copy_to_user_progress(ptr, lease.bytes());
    finish_scattered_read(lease, progress)
}

fn acquire_read_lease(fd_lease : &vfs::fd::FdIoLease,
                      transfer_len : usize)
                      -> Result<Box<dyn VfsReadLease>, ErrNo> {
    let socket_wait = socket_fd::lookup_lease(fd_lease).map(|socket| {
                          (socket_fd::is_nonblocking_socket(&socket),
                           task::current_task_id().unwrap_or(0))
                      });
    let lease = loop {
        if socket_wait.is_some() {
            drive_network_stack();
        }
        let prepared = match fd_lease.prepare_read(transfer_len) {
            Ok(prepared) => prepared,
            Err(VfsError::Busy) => {
                wait_for_read_retry(socket_wait)?;
                continue;
            }
            Err(error) => return Err(vfs_error_to_errno(error)),
        };
        match prepared.acquire() {
            Ok(lease) => break lease,
            Err(VfsError::Busy) => wait_for_read_retry(socket_wait)?,
            Err(error) => return Err(vfs_error_to_errno(error)),
        }
    };
    Ok(lease)
}

fn wait_for_read_retry(socket_wait : Option<(bool, usize)>) -> Result<(), ErrNo> {
    if let Some((nonblocking, task_id)) = socket_wait {
        socket_blocking_tick(nonblocking, task_id)
    } else {
        task::yield_now();
        Ok(())
    }
}

fn finish_scattered_read(lease : Box<dyn VfsReadLease>, progress : UserWriteProgress) -> UserRet {
    let finish = lease.finish(VfsCopyProgress { copied : progress.copied,
                                                complete : progress.error
                                                                   .is_none() })
                      .map_err(vfs_error_to_errno);
    match finish {
        Ok(VfsReadFinish::Bytes(copied))
            if copied > 0 ||
               progress.error
                       .is_none() =>
        {
            UserRet::from_success(copied)
        }
        Ok(VfsReadFinish::Bytes(_)) | Ok(VfsReadFinish::Fault) => {
            UserRet::from_error(progress.error
                                        .unwrap_or(ErrNo::EFAULT))
        }
        Err(error) => UserRet::from_error(error),
    }
}

fn validate_read_lease(lease : &vfs::fd::FdIoLease) -> Result<(), ErrNo> {
    if lease.is_path_only() {
        return Err(ErrNo::EBADF);
    }
    if lease.resource_kind() == vfs::api::VfsResourceKind::Socket {
        return Ok(());
    }
    lease.with_io(|handle| handle.validate_read_access())
         .map_err(vfs_error_to_errno)
}

/// 内核缓冲区有独立上限；大 `count` 通过合法短读分批完成，不能返回 `EINVAL`。
fn transfer_len(requested : usize) -> usize {
    requested.min(MAX_IO)
             .min(SYSCALL_IO_MAX)
}

fn import_iovecs(iov_ptr : usize, iovcnt : usize) -> Result<ImportedIoVecs, ErrNo> {
    if iovcnt > IOV_MAX {
        return Err(ErrNo::EINVAL);
    }
    if iovcnt > 0 && iov_ptr == 0 {
        return Err(ErrNo::EFAULT);
    }
    let entries = copy_from_user_array::<UserIoVec>(iov_ptr, iovcnt)?;
    let mut total_len = 0usize;
    for iov in &entries {
        if iov.len > 0 && iov.base == 0 {
            return Err(ErrNo::EFAULT);
        }
        total_len = total_len.checked_add(iov.len)
                             .ok_or(ErrNo::EINVAL)?;
        if total_len > isize::MAX as usize {
            return Err(ErrNo::EINVAL);
        }
    }
    Ok(ImportedIoVecs { entries, total_len })
}

struct IovScatterCursor<'a> {
    entries : &'a [UserIoVec],
    index : usize,
    offset : usize,
    copied : usize,
}

impl<'a> IovScatterCursor<'a> {
    fn new(entries : &'a [UserIoVec]) -> Self {
        Self { entries,
               index : 0,
               offset : 0,
               copied : 0 }
    }

    fn write(&mut self, data : &[u8]) -> UserWriteProgress {
        let start = self.copied;
        let mut source_offset = 0usize;
        while source_offset < data.len() {
            while self.index < self.entries.len() && self.offset == self.entries[self.index].len {
                self.index += 1;
                self.offset = 0;
            }
            let Some(iov) = self.entries
                                .get(self.index)
                                .copied()
            else {
                return UserWriteProgress { copied : self.copied - start,
                                           error : Some(ErrNo::EFAULT) };
            };
            let chunk = (iov.len - self.offset).min(data.len() - source_offset);
            let destination = match iov.base
                                       .checked_add(self.offset)
            {
                Some(destination) => destination,
                None => {
                    return UserWriteProgress { copied : self.copied - start,
                                               error : Some(ErrNo::EFAULT) };
                }
            };
            let progress = copy_to_user_progress(destination,
                                                 &data[source_offset..source_offset + chunk]);
            source_offset += progress.copied;
            self.offset += progress.copied;
            self.copied += progress.copied;
            if progress.error
                       .is_some()
            {
                return UserWriteProgress { copied : self.copied - start,
                                           error : Some(ErrNo::EFAULT) };
            }
            if progress.copied != chunk {
                return UserWriteProgress { copied : self.copied - start,
                                           error : Some(ErrNo::EFAULT) };
            }
        }
        UserWriteProgress { copied : self.copied - start,
                            error : None }
    }
}

fn scatter_progress(iovecs : &[UserIoVec], data : &[u8]) -> UserWriteProgress {
    IovScatterCursor::new(iovecs).write(data)
}

// 本方法代码由AI完成
pub(crate) fn sys_readv(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let iov_ptr = args.arg(1);
    let iovcnt = args.arg(2);
    let fd_lease = match vfs::fd::current_io_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(vfs_error_to_errno(error)),
    };
    if let Err(error) = validate_read_lease(&fd_lease) {
        return UserRet::from_error(error);
    }
    if let Err(error) = check_tty_foreground_lease(&fd_lease, false) {
        return UserRet::from_error(error);
    }
    let iovecs = match import_iovecs(iov_ptr, iovcnt) {
        Ok(iovecs) => iovecs,
        Err(error) => return UserRet::from_error(error),
    };
    if iovecs.total_len == 0 {
        return UserRet::from_success(0);
    }
    let lease = match acquire_read_lease(&fd_lease,
                                         transfer_len(iovecs.total_len))
    {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(error),
    };
    let progress = scatter_progress(&iovecs.entries, lease.bytes());
    finish_scattered_read(lease, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_len_preserves_small_requests() {
        assert_eq!(transfer_len(4096), 4096);
    }

    #[test]
    fn transfer_len_turns_large_requests_into_short_reads() {
        assert_eq!(transfer_len(SYSCALL_IO_MAX + 1),
                   SYSCALL_IO_MAX);
        assert_eq!(transfer_len(usize::MAX), SYSCALL_IO_MAX);
    }
}

pub(crate) fn sys_write(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let ptr = args.arg(1);
    let len = args.arg(2);
    let lease = match acquire_write_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(error),
    };
    if let Err(error) = check_tty_foreground_lease(&lease, true) {
        return UserRet::from_error(error);
    }
    if len == 0 {
        return UserRet::from_success(0);
    }
    if ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    let transfer_len = transfer_len(len);
    if let Err(error) = check_fsize_rlimit(&lease, transfer_len) {
        return UserRet::from_error(error);
    }
    let mut kbuf = match try_kbuf(transfer_len, SYSCALL_IO_MAX) {
        Ok(buf) => buf,
        Err(err) => return UserRet::from_error(err),
    };
    match copy_from_user(&mut kbuf, ptr) {
        Ok(n) if n == transfer_len => {}
        _ => return UserRet::from_error(ErrNo::EFAULT),
    }
    finish_write(&lease, &kbuf)
}

/// Linux `RLIMIT_FSIZE`：写后文件结束偏移超过软限制时，若 `SIGXFSZ`
/// 被忽略/捕获则返回 `EFBIG`（LTP llseek01）。默认限制为无穷大时该
/// 检查零开销跳过。
fn check_fsize_rlimit(lease : &vfs::fd::FdIoLease, write_len : usize) -> Result<(), ErrNo> {
    let Some(pid) = task::current_process_task_snapshot().map(|snapshot| snapshot.pid) else {
        return Ok(());
    };
    let Some(limit) = task::process_resource_limit(pid, super::truncate::RLIMIT_FSIZE) else {
        return Ok(());
    };
    if limit.cur == u64::MAX {
        return Ok(());
    }
    // 当前文件偏移（`SEEK_CUR` + 0 不改动位置）；pipe/socket 等不支持
    // seek，视为无文件大小限制。
    let offset = match lease.with_io_detached(|handle| handle.seek(0, VfsSeekWhence::Cur)) {
        Ok(offset) => offset,
        Err(_) => return Ok(()),
    };
    if offset.saturating_add(write_len as u64) > limit.cur {
        return Err(ErrNo::EFBIG);
    }
    Ok(())
}

// 本方法代码由AI完成
pub(crate) fn sys_writev(args : SyscallArgs) -> UserRet {
    let fd = args.arg(0);
    let iov_ptr = args.arg(1);
    let iovcnt = args.arg(2);
    let lease = match acquire_write_lease(fd) {
        Ok(lease) => lease,
        Err(error) => return UserRet::from_error(error),
    };
    if let Err(error) = check_tty_foreground_lease(&lease, true) {
        return UserRet::from_error(error);
    }
    let iovecs = match import_iovecs(iov_ptr, iovcnt) {
        Ok(iovecs) => iovecs,
        Err(error) => return UserRet::from_error(error),
    };
    let out = match gather_imported_iovecs(&iovecs) {
        Ok(out) => out,
        Err(error) => return UserRet::from_error(error),
    };


    finish_write(&lease, &out)
}

fn finish_write(lease : &vfs::fd::FdIoLease, buf : &[u8]) -> UserRet {
    match write_fd(lease, buf) {
        Ok(n) => UserRet::from_success(n),
        Err(ErrNo::EPIPE) => {
            let _ = crate::sys::ipc::signal::raise_current_thread(ipc::signal::SIGPIPE);
            UserRet::from_error(ErrNo::EPIPE)
        }
        Err(err) => UserRet::from_error(err),
    }
}

fn write_fd(lease : &vfs::fd::FdIoLease, buf : &[u8]) -> Result<usize, ErrNo> {
    if let Some(socket) = socket_fd::lookup_lease(lease) {
        return match socket.kind() {
            Ok(SocketKind::Tcp) => write_tcp_socket_blocking(&socket, buf),
            Ok(SocketKind::Udp) => write_udp_socket_blocking(&socket, buf),
            Err(_) => Err(ErrNo::ENOTSOCK),
        };
    }
    loop {
        // pipe/socketpair 写满时会进入等待队列；使用独立临时句柄，避免睡眠时
        // 占住共享 fd 槽锁并与同进程的读/poll 线程形成单核死锁。
        match lease.with_io_detached(|handle| handle.write(buf)) {
            Err(VfsError::Busy) => task::yield_now(),
            Ok(written) => {
                dispatch_pty_control_events(lease);
                if written != 0 {
                    super::inotify::notify_fd_modify(lease);
                }
                return Ok(written);
            }
            Err(error) => return Err(vfs_error_to_errno(error)),
        }
    }
}

/// master 输入产生的 Ctrl-C/Ctrl-Z 等事件在 PTY 锁外投递。
fn dispatch_pty_control_events(lease : &vfs::fd::FdIoLease) {
    let Ok(Some(endpoint)) = lease.pty_endpoint() else {
        return;
    };
    for event in tty::take_control_events(endpoint.id()) {
        crate::sys::ipc::signal::send_kernel_signal_to_process_group(
            task::ProcessId::from_raw(event.process_group), event.signal);
    }
}

/// 从权限检查到通知均使用同一个 OFD。用户拷贝和等待期间，其他线程可以复用原编号。
fn acquire_write_lease(fd : usize) -> Result<vfs::fd::FdIoLease, ErrNo> {
    let lease = vfs::fd::current_io_lease(fd).map_err(vfs_error_to_errno)?;
    if socket_fd::lookup_lease(&lease).is_some() {
        return Ok(lease);
    }
    if lease.is_path_only() {
        return Err(ErrNo::EBADF);
    }
    lease.with_io(|handle| {
             const O_ACCMODE : u32 = 3;
             const O_RDONLY : u32 = 0;
             if handle.open_accmode() & O_ACCMODE == O_RDONLY {
                 Err(VfsError::BadFd)
             } else {
                 Ok(())
             }
         })
         .map_err(vfs_error_to_errno)?;
    Ok(lease)
}

/// Enforce controlling-terminal foreground process-group rules before user
/// memory is copied. Terminal-generated signals use the kernel delivery path,
/// then the interrupted syscall returns `EINTR`; the trap layer already knows
/// how to restart read/write when the installed action has `SA_RESTART`.
fn check_tty_foreground_state(pty : Option<tty::PtyEndpointHandle>,
                              writing : bool)
                              -> Result<(), ErrNo> {
    // PTY master 是终端模拟器的数据端，不是受前台进程组限制的控制终端端点。
    if pty.as_ref()
          .is_some_and(|endpoint| endpoint.endpoint() == tty::TerminalEndpoint::PtyMaster)
    {
        return Ok(());
    }
    let stops_background = pty.as_ref()
                              .map_or_else(tty::output_stops_background,
                                           tty::PtyEndpointHandle::output_stops_background);
    if writing && !stops_background {
        return Ok(());
    }
    let foreground = pty.as_ref()
                        .map_or_else(tty::foreground_pgid,
                                     tty::PtyEndpointHandle::foreground_pgid);
    if foreground == 0 {
        return Ok(());
    }
    let Some(process) = task::current_process_snapshot() else {
        return Ok(());
    };
    let controlling_sid = pty.as_ref()
                             .map_or_else(tty::controlling_sid,
                                          tty::PtyEndpointHandle::controlling_sid);
    // 只有把该 terminal 作为控制终端的会话才受前后台作业控制约束。
    // 通过 fd 传递拿到别的会话 PTY 时，不能误向当前进程组发送 SIGTTIN/SIGTTOU。
    if controlling_sid == 0 || controlling_sid != process.sid.raw() {
        return Ok(());
    }
    if process.pgid.raw() == foreground {
        return Ok(());
    }
    let signal = if writing {
        ipc::signal::SIGTTOU
    } else {
        ipc::signal::SIGTTIN
    };
    crate::sys::ipc::signal::send_kernel_signal_to_process_group(process.pgid, signal);
    Err(ErrNo::EINTR)
}

fn check_tty_foreground_lease(lease : &vfs::fd::FdIoLease, writing : bool) -> Result<(), ErrNo> {
    if lease.resource_kind() != vfs::api::VfsResourceKind::Terminal {
        return Ok(());
    }
    check_tty_foreground_state(lease.pty_endpoint()
                                    .ok()
                                    .flatten(),
                               writing)
}

fn gather_imported_iovecs(iovecs : &ImportedIoVecs) -> Result<Vec<u8>, ErrNo> {
    let mut out = Vec::new();
    for iov in &iovecs.entries {
        if iov.len == 0 {
            continue;
        }
        let remaining = SYSCALL_IO_MAX - out.len();
        if remaining == 0 {
            break;
        }
        let segment_len = iov.len
                             .min(remaining);
        let new_len = out.len() + segment_len;
        let old_len = out.len();
        out.try_reserve_exact(segment_len)
           .map_err(|_| ErrNo::ENOMEM)?;
        out.resize(new_len, 0);
        match copy_from_user(&mut out[old_len..], iov.base) {
            Ok(n) if n == segment_len => {}
            _ => return Err(ErrNo::EFAULT),
        }
        if segment_len < iov.len {
            break;
        }
    }
    Ok(out)
}
