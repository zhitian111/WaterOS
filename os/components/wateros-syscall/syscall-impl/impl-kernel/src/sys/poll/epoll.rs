//! `epoll_create1` / `epoll_ctl` / `epoll_wait` / `epoll_pwait` / `epoll_pwait2`。

extern crate alloc;

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use task::TaskTick;

use crate::epoll_fd::{
    self, epoll_to_poll_events, poll_to_epoll_events, EpollEvent, EpollHandle, EPOLLERR, EPOLLET,
    EPOLLHUP, EPOLLONESHOT, EPOLLOUT, EPOLL_CLOEXEC, EPOLL_CTL_ADD, EPOLL_CTL_DEL, EPOLL_CTL_MOD,
    EPOLL_VALID_EVENTS,
};
use crate::poll_engine::{
    install_poll_sigmask, poll_revents_lease, PollDeadline, POLLIN, POLLNVAL, POLLOUT, POLLPRI,
};
use crate::user_copy::{copy_from_user, copy_to_user};


pub(crate) fn sys_epoll_create1(args : SyscallArgs) -> UserRet {
    let flags = args.arg(0);
    if flags & !EPOLL_CLOEXEC != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    crate::vfs_util::install_fd(alloc::boxed::Box::new(EpollHandle::new()),
                                flags & EPOLL_CLOEXEC != 0)
}

pub(crate) fn sys_epoll_ctl(args : SyscallArgs) -> UserRet {
    let op = args.arg(1);
    let target_fd = args.arg(2);
    let instance = match epoll_fd::lookup(args.arg(0)) {
        Ok(instance) => instance,
        Err(e) => return UserRet::from_error(e),
    };
    let event = match op {
        EPOLL_CTL_DEL => EpollEvent::default(),
        EPOLL_CTL_ADD | EPOLL_CTL_MOD => match read_epoll_event(args.arg(3)) {
            Ok(event) if event.events & !EPOLL_VALID_EVENTS == 0 => event,
            Ok(_) => return UserRet::from_error(ErrNo::EINVAL),
            Err(e) => return UserRet::from_error(e),
        },
        _ => return UserRet::from_error(ErrNo::EINVAL),
    };
    let target = match vfs::fd::current_io_lease(target_fd) {
        Ok(lease) if !lease.is_path_only() => lease,
        _ => return UserRet::from_error(ErrNo::EBADF),
    };
    if target.resource_kind() != vfs::api::VfsResourceKind::Epoll &&
       poll_revents_lease(&target, POLLIN | POLLOUT | POLLPRI) == POLLNVAL
    {
        return UserRet::from_error(ErrNo::EPERM);
    }
    match epoll_fd::control(&instance, op, target_fd, &target, event) {
        Ok(()) => UserRet::from_success(0),
        Err(e) => UserRet::from_error(e),
    }
}

pub(crate) fn sys_epoll_wait(args : SyscallArgs) -> UserRet {
    let epfd = args.arg(0);
    let events_ptr = args.arg(1);
    let maxevents = args.arg(2) as isize;
    let timeout_ms = args.arg(3) as isize;
    let deadline = match PollDeadline::from_poll_millis(timeout_ms) {
        Ok(deadline) => deadline,
        Err(error) => return UserRet::from_error(error),
    };
    do_epoll_wait(epfd, events_ptr, maxevents, deadline)
}

pub(crate) fn sys_epoll_pwait(args : SyscallArgs) -> UserRet {
    let sigmask_guard = match install_poll_sigmask(args.arg(4), args.arg(5)) {
        Ok(guard) => guard,
        Err(error) => return UserRet::from_error(error),
    };
    let result = sys_epoll_wait(args);
    if let Some(guard) = sigmask_guard {
        guard.finish(result.0 == ErrNo::EINTR.user_ret());
    }
    result
}

pub(crate) fn sys_epoll_pwait2(args : SyscallArgs) -> UserRet {
    let sigmask_guard = match install_poll_sigmask(args.arg(4), args.arg(5)) {
        Ok(guard) => guard,
        Err(error) => return UserRet::from_error(error),
    };
    let deadline = match PollDeadline::from_timespec_ptr(args.arg(3)) {
        Ok(deadline) => deadline,
        Err(error) => return UserRet::from_error(error),
    };
    let epfd = args.arg(0);
    let events_ptr = args.arg(1);
    let maxevents = args.arg(2) as isize;
    let result = do_epoll_wait(epfd, events_ptr, maxevents, deadline);
    if let Some(guard) = sigmask_guard {
        guard.finish(result.0 == ErrNo::EINTR.user_ret());
    }
    result
}

fn do_epoll_wait(epfd : usize,
                 events_ptr : usize,
                 maxevents : isize,
                 deadline : PollDeadline)
                 -> UserRet {
    if maxevents <= 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let maxevents = maxevents as usize;
    if events_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }

    let instance = match epoll_fd::lookup(epfd) {
        Ok(instance) => instance,
        Err(e) => return UserRet::from_error(e),
    };

    loop {
        match scan_epoll_ready(&instance, events_ptr, maxevents) {
            Ok(0) => {}
            Ok(n) => return UserRet::from_success(n),
            Err(e) => return UserRet::from_error(e),
        }

        if deadline.expired() {
            return UserRet::from_success(0);
        }
        if deadline.remaining_ticks() == 0 {
            return UserRet::from_success(0);
        }

        match epoll_wait_interests(&instance, &deadline) {
            Ok(true) => continue,
            Ok(false) => {
                if task::sleep_for_ticks(1.min(deadline.remaining_ticks()) as TaskTick) ==
                   task::TaskWaitResult::Interrupted
                {
                    return UserRet::from_error(ErrNo::EINTR);
                }
            }
            Err(e) => return UserRet::from_error(e),
        }
    }
}

fn read_epoll_event(ptr : usize) -> Result<EpollEvent, ErrNo> {
    let mut bytes = [0; EpollEvent::ABI_SIZE];
    let copied = copy_from_user(&mut bytes, ptr)?;
    if copied != bytes.len() {
        return Err(ErrNo::EFAULT);
    }
    Ok(EpollEvent::from_abi_bytes(&bytes))
}

fn current_out_events(target : &vfs::fd::FdIoLease, events : u32) -> Option<u32> {
    let poll_events = epoll_to_poll_events(events);
    let revents = poll_revents_lease(target, poll_events);
    if revents & POLLNVAL != 0 {
        return None;
    }
    let mut out_events = poll_to_epoll_events(revents);
    out_events &= events | EPOLLERR | EPOLLHUP;
    if events & EPOLLET != 0 && events & EPOLLOUT != 0 {
        let pipe_len = target.with_io(|handle| Ok(handle.pipe_buffer_len()))
                             .ok()
                             .flatten();
        if let Some(len) = pipe_len {
            if len != 0 {
                out_events &= !EPOLLOUT;
            }
        }
    }
    Some(out_events)
}

fn scan_epoll_ready(instance : &epoll_fd::Instance,
                    events_ptr : usize,
                    maxevents : usize)
                    -> Result<usize, ErrNo> {
    crate::poll_engine::drive_network_stack();
    let interests = instance.lock()
                            .snapshot();
    let mut ready = 0usize;
    for (key, mut interest) in interests {
        if ready == maxevents {
            break;
        }
        if !interest.oneshot_armed {
            continue;
        }
        let Some(target) = interest.target
                                   .upgrade()
        else {
            continue;
        };
        let Some(events) = current_out_events(&target, interest.events) else {
            continue;
        };
        let edge = interest.events & EPOLLET != 0;
        if events == 0 {
            if edge && interest.edge_ready {
                interest.edge_ready = false;
                instance.lock()
                        .commit(key, &interest);
            }
            continue;
        }
        if edge && interest.edge_ready {
            continue;
        }
        let out = EpollEvent { events,
                               data : interest.data }.to_abi_bytes();
        let ptr = events_ptr.checked_add(ready * EpollEvent::ABI_SIZE)
                            .ok_or(ErrNo::EFAULT)?;
        if !matches!(copy_to_user(ptr, &out), Ok(n) if n == out.len()) {
            return if ready == 0 {
                Err(ErrNo::EFAULT)
            } else {
                Ok(ready)
            };
        }
        ready += 1;
        // 仅在事件完整交给用户后消耗 one-shot 或边沿。
        interest.edge_ready = edge;
        interest.oneshot_armed = interest.events & EPOLLONESHOT == 0;
        instance.lock()
                .commit(key, &interest);
    }
    Ok(ready)
}

fn epoll_wait_interests(instance : &epoll_fd::Instance,
                        deadline : &PollDeadline)
                        -> Result<bool, ErrNo> {
    let ticks = deadline.remaining_ticks()
                        .min(1);
    if ticks == 0 {
        return Ok(false);
    }
    let interests = instance.lock()
                            .snapshot();
    for (_, interest) in interests {
        if !interest.oneshot_armed {
            continue;
        }
        let Some(target) = interest.target
                                   .upgrade()
        else {
            continue;
        };
        if target.resource_kind() == vfs::api::VfsResourceKind::Socket {
            continue;
        }
        let events = epoll_to_poll_events(interest.events);
        // 等待回调不可向用户写入或消耗事件，唤醒后统一回到 scan_epoll_ready。
        let mut pending = || !deadline.expired();
        match target.with_io_detached(|handle| {
                        handle.poll_wait_for_ticks(events, ticks, &mut pending)
                    }) {
            Ok(()) => return Ok(true),
            Err(vfs::api::VfsError::Interrupted) => return Err(ErrNo::EINTR),
            Err(_) => {}
        }
    }
    Ok(false)
}
