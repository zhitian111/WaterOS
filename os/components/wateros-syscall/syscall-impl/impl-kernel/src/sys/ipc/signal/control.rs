//! rt_sig* 的用户参数、掩码与同步等待。等待和用户拷贝在 registry 锁外完成。

use super::{ensure_current_signal_state, user_siginfo};
use crate::user_copy::{copy_from_user_struct, copy_to_user_struct, UserTimespec};
use api_v0::{ErrNo, SyscallArgs, UserRet};
use ipc::signal::{SignalError, SignalSet};

const RT_SIGSET_SIZE_64 : usize = 8;
const RT_SIGACTION_SIZE : usize = 24;

#[repr(C)]
#[derive(Clone, Copy, Default, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct UserSigAction {
    handler : usize,
    flags : usize,
    mask : u64,
}

const _ : () = assert!(core::mem::size_of::<UserSigAction>() == RT_SIGACTION_SIZE);

pub(crate) fn sys_rt_sigpending(args : SyscallArgs) -> UserRet {
    let set_ptr = args.arg(0);
    let sigset_size = args.arg(1);
    if set_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    if sigset_size != RT_SIGSET_SIZE_64 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let snapshot = match ensure_current_signal_state() {
        Ok(snapshot) => snapshot,
        Err(error) => return UserRet::from_error(error),
    };
    let pending = match ipc::signal::pending(snapshot.task_id) {
        Ok(pending) => pending,
        Err(_) => return UserRet::from_error(ErrNo::ESRCH),
    };
    match copy_to_user_struct(set_ptr, &pending.bits()) {
        Ok(()) => UserRet::from_success(0),
        Err(error) => UserRet::from_error(error),
    }
}

pub(crate) fn sys_rt_sigprocmask(args : SyscallArgs) -> UserRet {
    let how = args.arg(0);
    let set = args.arg(1);
    let oldset = args.arg(2);
    let sigset_size = args.arg(3);

    if sigset_size != RT_SIGSET_SIZE_64 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let snapshot = match ensure_current_signal_state() {
        Ok(snapshot) => snapshot,
        Err(error) => return UserRet::from_error(error),
    };
    let task_id = snapshot.task_id;
    let new_set = if set == 0 {
        None
    } else {
        match copy_from_user_struct::<u64>(set) {
            Ok(bits) => Some(SignalSet::from_bits(bits)),
            Err(e) => return UserRet::from_error(e),
        }
    };
    let old = match ipc::signal::update_mask(task_id, how, new_set) {
        Ok(old) => old,
        Err(SignalError::InvalidHow) => return UserRet::from_error(ErrNo::EINVAL),
        Err(_) => return UserRet::from_error(ErrNo::EINVAL),
    };
    if oldset != 0 {
        if let Err(e) = copy_to_user_struct(oldset, &old.bits()) {
            return UserRet::from_error(e);
        }
    }
    UserRet::from_success(0)
}

pub(crate) fn sys_rt_sigsuspend(args : SyscallArgs) -> UserRet {
    let mask_ptr = args.arg(0);
    let sigset_size = args.arg(1);
    if mask_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    if sigset_size != RT_SIGSET_SIZE_64 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let snapshot = match ensure_current_signal_state() {
        Ok(snapshot) => snapshot,
        Err(error) => return UserRet::from_error(error),
    };
    let bits = match copy_from_user_struct::<u64>(mask_ptr) {
        Ok(bits) => bits,
        Err(error) => return UserRet::from_error(error),
    };
    match ipc::signal::begin_sigsuspend(snapshot.task_id,
                                        SignalSet::from_bits(bits))
    {
        Ok(()) => {}
        Err(_) => return UserRet::from_error(ErrNo::ESRCH),
    }
    let wait = task::wait_queue::WaitQueue::new_named("sigsuspend");
    let _ =
        wait.wait_current_while(|| !ipc::signal::has_deliverable(snapshot.task_id).unwrap_or(true));
    let _ = wait.try_release_empty();
    if !ipc::signal::has_deliverable(snapshot.task_id).unwrap_or(false) {
        let _ = ipc::signal::end_sigsuspend(snapshot.task_id);
    }
    // Keep the temporary mask installed until the trap return path consumes the
    // pending signal. `take_deliverable` clears the suspend state and records
    // the original mask in the user signal frame for `rt_sigreturn`.
    UserRet::from_error(ErrNo::EINTR)
}

pub(crate) fn sys_rt_sigtimedwait(args : SyscallArgs) -> UserRet {
    let set = args.arg(0);
    let info = args.arg(1);
    let timeout = args.arg(2);
    let sigset_size = args.arg(3);

    if set == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    if set % core::mem::align_of::<u64>() != 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    if sigset_size != RT_SIGSET_SIZE_64 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let signal_snapshot = match ensure_current_signal_state() {
        Ok(snapshot) => snapshot,
        Err(error) => return UserRet::from_error(error),
    };
    let task_id = signal_snapshot.task_id;
    let wait_set = match copy_from_user_struct::<u64>(set) {
        Ok(bits) => SignalSet::from_bits(bits),
        Err(e) => return UserRet::from_error(e),
    };
    let deadline = if timeout == 0 {
        None
    } else {
        if timeout % core::mem::align_of::<UserTimespec>() != 0 {
            return UserRet::from_error(ErrNo::EFAULT);
        }
        let duration =
            match copy_from_user_struct::<UserTimespec>(timeout).and_then(UserTimespec::duration_ns)
            {
                Ok(ns) => ns,
                Err(error) => return UserRet::from_error(error),
            };
        let now = platform::wall_clock::monotonic_ns().unwrap_or(0);
        Some(now.saturating_add(duration))
    };
    let wait_queue = task::wait_queue::WaitQueue::new_named("sigtimedwait");
    let pending = loop {
        if let Some(pending) = ipc::signal::take_pending_record(task_id, wait_set) {
            break pending;
        }
        let ticks = match deadline {
            Some(deadline) => {
                let now = platform::wall_clock::monotonic_ns().unwrap_or(deadline);
                if now >= deadline {
                    let _ = wait_queue.try_release_empty();
                    return UserRet::from_error(ErrNo::EAGAIN);
                }
                let tick_ns =
                    (wateros_base_config::task::SCHED_TIMER_PERIOD_MS as u128) * 1_000_000;
                u64::try_from((deadline - now).saturating_add(tick_ns - 1) / tick_ns)
                    .unwrap_or(u64::MAX)
                    .max(1)
            }
            None => u64::MAX,
        };
        let _ = ipc::signal::begin_signal_wait(task_id, wait_set);
        let still_waiting = || {
            ipc::signal::pending_in(task_id, wait_set).map(|has_pending| !has_pending)
                                                      .unwrap_or(false)
        };
        let wait_result = if deadline.is_some() {
            wait_queue.wait_current_while_for_ticks(ticks, still_waiting)
        } else {
            wait_queue.wait_current_while(still_waiting)
        };
        let _ = ipc::signal::end_signal_wait(task_id);
        if wait_result == task::TaskWaitResult::Interrupted {
            if let Some(pending) = ipc::signal::take_pending_record(task_id, wait_set) {
                break pending;
            }
            let _ = wait_queue.try_release_empty();
            return UserRet::from_error(ErrNo::EINTR);
        }
    };
    let _ = wait_queue.try_release_empty();
    let sig = pending.signal;
    if info != 0 {
        let siginfo = user_siginfo(sig, pending.source);
        if let Err(e) = copy_to_user_struct(info, &siginfo) {
            return UserRet::from_error(e);
        }
    }
    UserRet::from_success(sig)
}

pub(crate) fn sys_rt_sigaction(args : SyscallArgs) -> UserRet {
    let sig = args.arg(0);
    let act = args.arg(1);
    let oldact = args.arg(2);
    let sigset_size = args.arg(3);

    if sigset_size != RT_SIGSET_SIZE_64 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let task_id = match ensure_current_signal_state() {
        Ok(snapshot) => snapshot.task_id,
        Err(error) => return UserRet::from_error(error),
    };
    let old = match ipc::signal::get_action(task_id, sig) {
        Ok(old) => old,
        Err(_) => return UserRet::from_error(ErrNo::EINVAL),
    };
    if oldact != 0 {
        let user_old = UserSigAction { handler : old.handler,
                                       flags : old.flags,
                                       mask : old.mask.bits() };
        if let Err(e) = copy_to_user_struct(oldact, &user_old) {
            return UserRet::from_error(e);
        }
    }
    if act != 0 {
        let user_action = match copy_from_user_struct::<UserSigAction>(act) {
            Ok(action) => action,
            Err(e) => return UserRet::from_error(e),
        };
        let action = ipc::signal::SignalAction { handler : user_action.handler,
                                                 flags : user_action.flags,
                                                 restorer : 0,
                                                 mask : SignalSet::from_bits(user_action.mask) };
        match ipc::signal::set_action(task_id, sig, action) {
            Ok(_) => {}
            Err(_) => return UserRet::from_error(ErrNo::EINVAL),
        }
    }
    UserRet::from_success(0)
}
