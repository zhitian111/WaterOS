//! `epoll_create1` / `epoll_ctl` / `epoll_wait` / `epoll_pwait` / `epoll_pwait2`。

extern crate alloc;

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;

use crate::epoll_fd::{
    self, epoll_to_poll_events, EpollEvent, EpollHandle, EPOLLET, EPOLL_CLOEXEC, EPOLL_CTL_ADD,
    EPOLL_CTL_DEL, EPOLL_CTL_MOD, EPOLL_VALID_EVENTS,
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
    let maxevents = args.arg(2) as i32 as isize;
    let timeout_ms = args.arg(3) as i32 as isize;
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
    let maxevents = args.arg(2) as i32 as isize;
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
    if maxevents <= 0 || maxevents as usize > i32::MAX as usize / EpollEvent::ABI_SIZE {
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
        let interests = instance.lock()
                                .snapshot();
        let targets = interests.into_iter()
                               .filter_map(|(_, interest)| {
                                   // 已消费的边沿仍然处于就绪电平，按电平等待会立即返回并忙等。
                                   if interest.events & EPOLLET != 0 &&
                                      interest.edge_state
                                              .revents !=
                                      0
                                   {
                                       return None;
                                   }
                                   Some((interest.target
                                                 .upgrade()?,
                                         epoll_to_poll_events(interest.events)))
                               });
        if let Err(error) = deadline.wait_next(targets) {
            return UserRet::from_error(error);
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

fn scan_epoll_ready(instance : &epoll_fd::Instance,
                    events_ptr : usize,
                    maxevents : usize)
                    -> Result<usize, ErrNo> {
    crate::poll_engine::drive_network_stack();
    let interests = instance.lock()
                            .snapshot();
    let mut ready = 0usize;
    for (key, interest) in interests {
        if ready == maxevents {
            break;
        }
        let Some(target) = interest.target
                                   .upgrade()
        else {
            continue;
        };
        let Some((snapshot, events)) = interest.observe(&target) else {
            continue;
        };
        if events == 0 {
            if interest.events & EPOLLET != 0 && snapshot != interest.edge_state {
                instance.lock()
                        .commit(key, &interest, snapshot, false);
            }
            continue;
        }
        if !instance.lock()
                    .claim(key, &interest)
        {
            continue;
        }
        let out = EpollEvent { events,
                               data : interest.data }.to_abi_bytes();
        let copied =
            ready.checked_mul(EpollEvent::ABI_SIZE)
                 .and_then(|offset| events_ptr.checked_add(offset))
                 .is_some_and(|ptr| matches!(copy_to_user(ptr, &out), Ok(n) if n == out.len()));
        if !copied {
            instance.lock()
                    .cancel(key, &interest);
            return if ready == 0 {
                Err(ErrNo::EFAULT)
            } else {
                Ok(ready)
            };
        }
        ready += 1;
        instance.lock()
                .commit(key, &interest, snapshot, true);
    }
    Ok(ready)
}
