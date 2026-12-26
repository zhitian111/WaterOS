//! 共享 `poll` / `ppoll` / `pselect6` / `select` / `epoll` 就绪扫描与阻塞等待。

extern crate alloc;

use api_v0::ErrNo;
use api_v0::UserRet;
use ipc::signal::SignalSet;
use network::{stack, SocketKind, SocketState};
use platform::wall_clock;
use wateros_base_config::task::SCHED_TIMER_PERIOD_MS;
use zerocopy::IntoBytes;

use crate::socket_fd;
use crate::user_copy::{
    copy_from_user_array, copy_from_user_struct, copy_to_user_struct, UserTimeVal, UserTimespec,
};

pub(crate) const POLLIN : i16 = 0x001;
pub(crate) const POLLOUT : i16 = 0x004;
pub(crate) const POLLPRI : i16 = 0x002;
pub(crate) const POLLRDHUP : i16 = 0x2000;
pub(crate) const POLLERR : i16 = 0x008;
pub(crate) const POLLHUP : i16 = 0x010;
pub(crate) const POLLNVAL : i16 = 0x020;

pub(crate) const FD_SETSIZE : usize = 1024;
const FD_SET_WORDS : usize = FD_SETSIZE / 64;

#[repr(C)]
#[derive(Copy, Clone, Default, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
pub(crate) struct PollFd {
    /// 被监视的文件描述符。
    pub fd : i32,
    /// 调用方请求的事件位图。
    pub events : i16,
    /// 内核返回的实际事件位图。
    pub revents : i16,
}

pub(crate) type FdSet = [u64; FD_SET_WORDS];

pub(crate) struct PollDeadline {
    /// 单调时钟纳秒绝对截止时间；`None` 表示无限等待。
    expire_ns : Option<u128>,
}

/// 将纳秒时长向上取整为调度 tick。
pub(crate) fn ns_duration_to_ticks(total_ns : u128) -> u64 {
    if total_ns == 0 {
        return 0;
    }
    let tick_ns = (SCHED_TIMER_PERIOD_MS as u128).max(1) * 1_000_000;
    let ticks = total_ns.saturating_add(tick_ns - 1) / tick_ns;
    u64::try_from(ticks).unwrap_or(u64::MAX)
                        .max(1)
}

impl PollDeadline {
    fn now_ns() -> u128 {
        wall_clock::monotonic_ns().unwrap_or_else(|_| {
                                      (task::current_tick() as u128) *
                                      (SCHED_TIMER_PERIOD_MS as u128) *
                                      1_000_000
                                  })
    }

    pub(crate) fn infinite() -> Self { Self { expire_ns : None } }

    pub(crate) fn from_timespec_ptr(ptr : usize) -> Result<Self, ErrNo> {
        if ptr == 0 {
            return Ok(Self::infinite());
        }
        let ts = copy_from_user_struct::<UserTimespec>(ptr)?;
        Self::from_timespec(ts)
    }

    pub(crate) fn from_timespec(ts : UserTimespec) -> Result<Self, ErrNo> {
        let duration_ns = ts.duration_ns()?;
        Ok(Self { expire_ns : Some(Self::now_ns().saturating_add(duration_ns)) })
    }

    pub(crate) fn from_poll_millis(timeout_ms : isize) -> Result<Self, ErrNo> {
        if timeout_ms < 0 {
            return Ok(Self::infinite());
        }
        if timeout_ms == 0 {
            return Ok(Self { expire_ns : Some(Self::now_ns()) });
        }
        let timeout_ns = (timeout_ms as u128).saturating_mul(1_000_000);
        Ok(Self { expire_ns : Some(Self::now_ns().saturating_add(timeout_ns)) })
    }

    pub(crate) fn from_timeval_ptr(ptr : usize) -> Result<Self, ErrNo> {
        if ptr == 0 {
            return Ok(Self::infinite());
        }
        let tv = copy_from_user_struct::<UserTimeVal>(ptr)?;
        let duration_ns = tv.duration_ns()?;
        Ok(Self { expire_ns : Some(Self::now_ns().saturating_add(duration_ns)) })
    }

    pub(crate) fn expired(&self) -> bool {
        match self.expire_ns {
            Some(exp) => Self::now_ns() >= exp,
            None => false,
        }
    }

    pub(crate) fn remaining_ticks(&self) -> u64 {
        match self.expire_ns {
            Some(exp) => ns_duration_to_ticks(exp.saturating_sub(Self::now_ns())),
            None => u64::MAX,
        }
    }

    /// 一次全量扫描后至多等待一个 tick。当前调度器一次只能挂接一个等待目标，
    /// 其他 fd 依靠下一轮全量扫描。禁止在 scheduler 的条件闭包中再次扫描或用户复制。
    pub(crate) fn wait_next(&self,
                            targets : impl Iterator<Item = (vfs::fd::FdIoLease, i16)>)
                            -> Result<(), ErrNo> {
        let ticks = self.remaining_ticks()
                        .min(1);
        if ticks == 0 {
            return Ok(());
        }
        let task_id = task::current_task_id().ok_or(ErrNo::ESRCH)?;
        if ipc::signal::has_interrupting_signal(task_id).unwrap_or(false) {
            return Err(ErrNo::EINTR);
        }
        for (target, events) in targets {
            if events & (POLLIN | POLLOUT) == 0 ||
               target.resource_kind() == vfs::api::VfsResourceKind::Socket
            {
                continue;
            }
            if self.expired() {
                return Ok(());
            }
            // 只能持有独立的临时句柄跨调度。未提供对象等待的类型由下方限时睡眠覆盖。
            let before = task::current_tick();
            match target.with_io_detached(|handle| {
                            handle.poll_wait_for_ticks(events, ticks, &mut || true)
                        }) {
                // 有些只支持单方向的旧句柄会在未尝试等待时直接返回成功。
                // 若没有经过 tick 且仍未就绪，尝试下一个对象，避免原地反复扫描。
                Ok(())
                    if task::current_tick() != before ||
                       poll_revents_lease(&target, events) != 0 =>
                {
                    return Ok(())
                }
                Ok(()) => continue,
                Err(vfs::api::VfsError::Interrupted) => return Err(ErrNo::EINTR),
                Err(vfs::api::VfsError::Unsupported | vfs::api::VfsError::BadFd) => continue,
                Err(error) => return Err(crate::vfs_util::vfs_error_to_errno(error)),
            }
        }
        if !self.expired() &&
           ipc::waitqueue::sleep_interruptible_for_ticks(task_id, ticks) ==
           task::TaskWaitResult::Interrupted
        {
            return Err(ErrNo::EINTR);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_ticks_round_up() {
        let tick_ns = (SCHED_TIMER_PERIOD_MS as u128) * 1_000_000;
        assert_eq!(ns_duration_to_ticks(0), 0);
        assert_eq!(ns_duration_to_ticks(1), 1);
        assert_eq!(ns_duration_to_ticks(tick_ns), 1);
        assert_eq!(ns_duration_to_ticks(tick_ns + 1), 2);
    }
}

struct PollSet {
    user_ptr : usize,
    entries : alloc::vec::Vec<PollFd>,
}

impl PollSet {
    fn import(fds_ptr : usize, nfds : usize) -> Result<Self, ErrNo> {
        if nfds == 0 {
            return Ok(Self { user_ptr : fds_ptr,
                             entries : alloc::vec::Vec::new() });
        }
        if fds_ptr == 0 {
            return Err(ErrNo::EFAULT);
        }
        if nfds > 1024 {
            return Err(ErrNo::EINVAL);
        }
        let entries = copy_from_user_array::<PollFd>(fds_ptr, nfds)?;
        Ok(Self { user_ptr : fds_ptr,
                  entries })
    }
}

pub(crate) fn drive_network_stack() {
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

fn poll_socket_revents_for_ref(socket : &network::SocketRef, events : i16) -> i16 {
    let mut revents = 0i16;
    let Ok(snapshot) = socket.poll_snapshot() else {
        return POLLNVAL;
    };

    match snapshot.kind {
        SocketKind::Tcp => match snapshot.state {
            SocketState::Listening { .. } => {
                if events & POLLIN != 0 && snapshot.has_pending_accept {
                    revents |= POLLIN;
                }
            }
            SocketState::Connecting => {
                // EINPROGRESS 只表示握手尚未完成，不能把等待状态误报成挂断。
                // 每轮 poll/epoll 扫描都会先驱动网络栈，状态变化后再在下面报告。
            }
            SocketState::Connected => {
                let peer_read_closed = !snapshot.may_recv;
                if events & POLLRDHUP != 0 && peer_read_closed {
                    revents |= POLLRDHUP;
                }
                if events & POLLIN != 0 && (snapshot.can_recv || peer_read_closed) {
                    revents |= POLLIN;
                }
                if events & POLLOUT != 0 && snapshot.may_send && snapshot.send_capacity > 0 {
                    revents |= POLLOUT;
                }
                if !snapshot.is_connected {
                    revents |= POLLHUP;
                }
            }
            SocketState::Closed => {
                if events & POLLRDHUP != 0 {
                    revents |= POLLRDHUP;
                }
                if snapshot.connect_error
                           .is_some()
                {
                    // connect 失败也属于一次“可写完成”；select 依赖 POLLOUT，
                    // poll/epoll 则通过 POLLERR 唤醒并继续读取 SO_ERROR。
                    if events & POLLOUT != 0 {
                        revents |= POLLOUT;
                    }
                    revents |= POLLERR;
                }
                revents |= POLLHUP;
            }
            _ => {}
        },
        SocketKind::Udp => {
            if events & POLLOUT != 0 {
                revents |= POLLOUT;
            }
            if events & POLLIN != 0 && snapshot.can_recv {
                revents |= POLLIN;
            }
        }
    }
    revents
}

pub(crate) fn poll_snapshot_lease(lease : &vfs::fd::FdIoLease,
                                  events : i16)
                                  -> vfs::api::VfsPollSnapshot {
    if let Some(socket) = socket_fd::lookup_lease(lease) {
        return vfs::api::VfsPollSnapshot { revents : poll_socket_revents_for_ref(&socket,
                                                                                 events),
                                           ..Default::default() };
    }
    lease.with_io(|handle| handle.poll_snapshot(events))
         .unwrap_or(vfs::api::VfsPollSnapshot { revents : POLLNVAL,
                                                ..Default::default() })
}

pub(crate) fn poll_revents_lease(lease : &vfs::fd::FdIoLease, events : i16) -> i16 {
    poll_snapshot_lease(lease, events).revents
}

fn poll_revents_fd_with_socket(fd : usize,
                               events : i16,
                               socket : Option<network::SocketRef>)
                               -> i16 {
    if let Some(socket) = socket {
        return poll_socket_revents_for_ref(&socket, events);
    }
    match vfs::fd::with_current_io(fd, |handle| handle.poll_revents(events)) {
        Ok(r) => r,
        Err(_) => POLLNVAL,
    }
}

fn scan_pollfds(pollfds : &mut PollSet) -> usize {
    let mut ready_count = 0;
    let mut network_driven = false;
    for pfd in &mut pollfds.entries {
        pfd.revents = 0;
        if pfd.fd < 0 {
            continue;
        }
        let fd = pfd.fd as usize;
        let socket = socket_fd::lookup(fd);
        if !network_driven && socket.is_some() {
            drive_network_stack();
            network_driven = true;
        }
        let revents = poll_revents_fd_with_socket(fd, pfd.events, socket);
        pfd.revents = revents & (pfd.events | POLLHUP | POLLERR | POLLNVAL);
        if pfd.revents != 0 {
            ready_count += 1;
        }
    }
    ready_count
}

fn poll_until_ready(mut pollfds : PollSet, deadline : PollDeadline) -> Result<usize, ErrNo> {
    loop {
        let ready = scan_pollfds(&mut pollfds);
        if ready != 0 || deadline.expired() {
            // 只在返回时写回 revents，负 fd 与未就绪项也必须清零。
            for (index, pfd) in pollfds.entries
                                       .iter()
                                       .enumerate()
            {
                let ptr =
                    index.checked_mul(core::mem::size_of::<PollFd>())
                         .and_then(|offset| {
                             offset.checked_add(core::mem::offset_of!(PollFd, revents))
                         })
                         .and_then(|offset| {
                             pollfds.user_ptr
                                    .checked_add(offset)
                         })
                         .ok_or(ErrNo::EFAULT)?;
                copy_to_user_struct(ptr, &pfd.revents)?;
            }
            return Ok(ready);
        }
        deadline.wait_next(pollfds.entries
                                  .iter()
                                  .filter_map(|pfd| {
                                      let fd = usize::try_from(pfd.fd).ok()?;
                                      Some((vfs::fd::current_io_lease(fd).ok()?, pfd.events))
                                  }))?;
    }
}

pub(crate) fn do_poll_with_deadline(fds_ptr : usize,
                                    nfds : usize,
                                    deadline : PollDeadline)
                                    -> UserRet {
    match PollSet::import(fds_ptr, nfds).and_then(|pollfds| poll_until_ready(pollfds, deadline)) {
        Ok(ready) => UserRet::from_success(ready),
        Err(error) => UserRet::from_error(error),
    }
}

pub(crate) fn validate_sigmask(sigmask_ptr : usize, sigsetsize : usize) -> Result<(), ErrNo> {
    if sigmask_ptr == 0 {
        return Ok(());
    }
    if sigsetsize != 8 {
        return Err(ErrNo::EINVAL);
    }
    Ok(())
}

/// `ppoll` / `pselect6` 期间临时替换线程信号掩码。
///
/// 正常完成时立即恢复；若 syscall 因当前临时 mask 下的信号返回 EINTR，则把恢复
/// 延迟到 signal frame/sigreturn，保证该信号仍可被真正投递。
pub(crate) struct PollSigmaskGuard {
    task_id : usize,
    active : bool,
}

impl PollSigmaskGuard {
    pub(crate) fn finish(mut self, interrupted : bool) {
        let defer_to_signal_frame =
            interrupted && ipc::signal::has_interrupting_signal(self.task_id).unwrap_or(false);
        if !defer_to_signal_frame {
            let _ = ipc::signal::end_poll_sigmask(self.task_id);
        }
        self.active = false;
    }
}

impl Drop for PollSigmaskGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = ipc::signal::end_poll_sigmask(self.task_id);
        }
    }
}

pub(crate) fn install_poll_sigmask(sigmask_ptr : usize,
                                   sigsetsize : usize)
                                   -> Result<Option<PollSigmaskGuard>, ErrNo> {
    if sigmask_ptr == 0 {
        return Ok(None);
    }
    validate_sigmask(sigmask_ptr, sigsetsize)?;
    let bits = copy_from_user_struct::<u64>(sigmask_ptr)?;
    let task_id = task::current_task_id().ok_or(ErrNo::ESRCH)?;
    ipc::signal::begin_poll_sigmask(task_id, SignalSet::from_bits(bits)).map_err(|_| {
                                                                            ErrNo::EINVAL
                                                                        })?;
    Ok(Some(PollSigmaskGuard { task_id,
                               active:
                                   true }))
}

pub(crate) fn fd_set_get(set : &FdSet, fd : usize) -> bool {
    if fd >= FD_SETSIZE {
        return false;
    }
    let word = fd / 64;
    let bit = fd % 64;
    (set[word] >> bit) & 1 != 0
}

pub(crate) fn fd_set_set(set : &mut FdSet, fd : usize) {
    if fd >= FD_SETSIZE {
        return;
    }
    let word = fd / 64;
    let bit = fd % 64;
    set[word] |= 1u64 << bit;
}

fn copy_fd_set_from_user(ptr : usize, nfds : usize) -> Result<Option<FdSet>, ErrNo> {
    if ptr == 0 || nfds == 0 {
        return Ok(None);
    }
    let mut set = [0u64; FD_SET_WORDS];
    let bytes = nfds.div_ceil(64) * core::mem::size_of::<u64>();
    let slice = set.as_mut_bytes()
                   .get_mut(..bytes)
                   .ok_or(ErrNo::EINVAL)?;
    match crate::user_copy::copy_from_user(slice, ptr) {
        Ok(n) if n == bytes => Ok(Some(set)),
        _ => Err(ErrNo::EFAULT),
    }
}

fn copy_fd_set_to_user(ptr : usize, set : &FdSet, nfds : usize) -> Result<(), ErrNo> {
    if ptr == 0 {
        return Ok(());
    }
    let bytes = nfds.div_ceil(64) * core::mem::size_of::<u64>();
    let slice = set.as_bytes()
                   .get(..bytes)
                   .ok_or(ErrNo::EINVAL)?;
    match crate::user_copy::copy_to_user(ptr, slice) {
        Ok(n) if n == bytes => Ok(()),
        _ => Err(ErrNo::EFAULT),
    }
}

struct FdSetInputs {
    nfds : usize,
    read_ptr : usize,
    write_ptr : usize,
    except_ptr : usize,
    read : Option<FdSet>,
    write : Option<FdSet>,
    except : Option<FdSet>,
}

impl FdSetInputs {
    fn import(nfds : usize,
              read_ptr : usize,
              write_ptr : usize,
              except_ptr : usize)
              -> Result<Self, ErrNo> {
        if nfds > FD_SETSIZE {
            return Err(ErrNo::EINVAL);
        }
        Ok(Self { nfds,
                  read_ptr,
                  write_ptr,
                  except_ptr,
                  read : copy_fd_set_from_user(read_ptr, nfds)?,
                  write : copy_fd_set_from_user(write_ptr, nfds)?,
                  except : copy_fd_set_from_user(except_ptr, nfds)? })
    }
}

fn scan_fd_sets(inputs : &FdSetInputs, deadline : &PollDeadline) -> Result<Option<usize>, ErrNo> {
    let mut read_out = [0u64; FD_SET_WORDS];
    let mut write_out = [0u64; FD_SET_WORDS];
    let mut except_out = [0u64; FD_SET_WORDS];
    let mut ready_count = 0usize;
    let mut network_driven = false;

    for fd in 0..inputs.nfds {
        let events = fd_monitored_in_sets(fd, inputs);
        if events == 0 {
            continue;
        }
        let socket = socket_fd::lookup(fd);
        if !network_driven && socket.is_some() {
            drive_network_stack();
            network_driven = true;
        }
        let revents = poll_revents_fd_with_socket(fd, events, socket);
        if revents & POLLNVAL != 0 {
            return Err(ErrNo::EBADF);
        }
        // select 统计各集合的就绪位总数。挂断允许读者观察 EOF。
        if events & POLLIN != 0 && revents & (POLLIN | POLLHUP | POLLERR) != 0 {
            fd_set_set(&mut read_out, fd);
            ready_count += 1;
        }
        if events & POLLOUT != 0 && revents & (POLLOUT | POLLERR) != 0 {
            fd_set_set(&mut write_out, fd);
            ready_count += 1;
        }
        if events & POLLPRI != 0 && revents & POLLPRI != 0 {
            fd_set_set(&mut except_out, fd);
            ready_count += 1;
        }
    }
    if ready_count == 0 && !deadline.expired() {
        return Ok(None);
    }
    if inputs.read
             .is_some()
    {
        copy_fd_set_to_user(inputs.read_ptr, &read_out, inputs.nfds)?;
    }
    if inputs.write
             .is_some()
    {
        copy_fd_set_to_user(inputs.write_ptr,
                            &write_out,
                            inputs.nfds)?;
    }
    if inputs.except
             .is_some()
    {
        copy_fd_set_to_user(inputs.except_ptr,
                            &except_out,
                            inputs.nfds)?;
    }
    Ok(Some(ready_count))
}

fn fd_monitored_in_sets(fd : usize, inputs : &FdSetInputs) -> i16 {
    let mut events = 0i16;
    if inputs.read
             .as_ref()
             .is_some_and(|s| fd_set_get(s, fd))
    {
        events |= POLLIN;
    }
    if inputs.write
             .as_ref()
             .is_some_and(|s| fd_set_get(s, fd))
    {
        events |= POLLOUT;
    }
    if inputs.except
             .as_ref()
             .is_some_and(|s| fd_set_get(s, fd))
    {
        events |= POLLPRI;
    }
    events
}

pub(crate) fn do_pselect_with_deadline(nfds : usize,
                                       readfds_ptr : usize,
                                       writefds_ptr : usize,
                                       exceptfds_ptr : usize,
                                       deadline : PollDeadline)
                                       -> UserRet {
    let inputs = match FdSetInputs::import(nfds,
                                           readfds_ptr,
                                           writefds_ptr,
                                           exceptfds_ptr)
    {
        Ok(inputs) => inputs,
        Err(e) => return UserRet::from_error(e),
    };
    loop {
        match scan_fd_sets(&inputs, &deadline) {
            Ok(Some(n)) => return UserRet::from_success(n),
            Ok(None) => {}
            Err(error) => return UserRet::from_error(error),
        }
        let targets = (0..inputs.nfds).filter_map(|fd| {
                                          let events = fd_monitored_in_sets(fd, &inputs);
                                          if events == 0 {
                                              return None;
                                          }
                                          Some((vfs::fd::current_io_lease(fd).ok()?, events))
                                      });
        if let Err(error) = deadline.wait_next(targets) {
            return UserRet::from_error(error);
        }
    }
}
