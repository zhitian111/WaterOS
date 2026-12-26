//! 进程级 POSIX 定时器系统调用；到期后通过信号通知所属进程。

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use ipc::signal::{PosixTimerClock, SignalError};
use super::interval::UserItimerSpec;

use crate::user_copy::{copy_from_user_struct, copy_to_user_struct};

const CLOCK_REALTIME : usize = 0;
const CLOCK_MONOTONIC : usize = 1;
const TIMER_ABSTIME : usize = 1;
const SIGEV_SIGNAL : i32 = 0;

#[repr(C)]
#[derive(Clone, Copy, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct UserSigevent {
    value : usize,
    signo : i32,
    notify : i32,
    reserved : [u8; 48],
}

const _ : () = assert!(core::mem::size_of::<UserSigevent>() == 64);

pub(crate) fn sys_timer_create(args : SyscallArgs) -> UserRet {
    let clock = match args.arg(0) {
        CLOCK_REALTIME => PosixTimerClock::Realtime,
        CLOCK_MONOTONIC => PosixTimerClock::Monotonic,
        _ => return UserRet::from_error(ErrNo::EINVAL),
    };
    let event_ptr = args.arg(1);
    let timer_id_ptr = args.arg(2);
    if timer_id_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    let signal = if event_ptr == 0 {
        ipc::signal::SIGALRM
    } else {
        let event = match copy_from_user_struct::<UserSigevent>(event_ptr) {
            Ok(event) => event,
            Err(error) => return UserRet::from_error(error),
        };
        if event.notify != SIGEV_SIGNAL ||
           event.signo <= 0 ||
           event.signo as usize > ipc::signal::NSIG
        {
            return UserRet::from_error(ErrNo::EINVAL);
        }
        event.signo as usize
    };
    let pid = match task::current_process_snapshot() {
        Some(process) => process.pid.raw(),
        None => return UserRet::from_error(ErrNo::ESRCH),
    };
    if crate::sys::ipc::signal::ensure_current_signal_state().is_err() {
        return UserRet::from_error(ErrNo::ESRCH);
    }
    let timer_id = match ipc::signal::create_posix_timer(pid, clock, signal) {
        Ok(timer_id) => timer_id,
        Err(error) => return UserRet::from_error(timer_error_to_errno(error)),
    };
    if let Err(error) = copy_to_user_struct(timer_id_ptr, &(timer_id as i32)) {
        let _ = ipc::signal::delete_posix_timer(pid, timer_id);
        return UserRet::from_error(error);
    }
    UserRet::from_success(0)
}

pub(crate) fn sys_timer_settime(args : SyscallArgs) -> UserRet {
    let timer_id = match timer_id(args.arg(0)) {
        Ok(timer_id) => timer_id,
        Err(error) => return UserRet::from_error(error),
    };
    let flags = args.arg(1);
    let new_value_ptr = args.arg(2);
    let old_value_ptr = args.arg(3);
    if flags & !TIMER_ABSTIME != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    if new_value_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    let requested =
        match copy_from_user_struct::<UserItimerSpec>(new_value_ptr).and_then(UserItimerSpec::decode)
        {
            Ok(spec) => spec,
            Err(error) => return UserRet::from_error(error),
        };
    let (pid, monotonic_ns, realtime_ns) = match timer_context() {
        Ok(context) => context,
        Err(error) => return UserRet::from_error(error),
    };
    let old = match ipc::signal::set_posix_timer(pid,
                                                 timer_id,
                                                 requested,
                                                 monotonic_ns,
                                                 realtime_ns,
                                                 flags & TIMER_ABSTIME != 0)
    {
        Ok(old) => old,
        Err(error) => return UserRet::from_error(timer_error_to_errno(error)),
    };
    if old_value_ptr != 0 {
        if let Err(error) = copy_to_user_struct(old_value_ptr,
                                                &UserItimerSpec::from(old))
        {
            return UserRet::from_error(error);
        }
    }
    UserRet::from_success(0)
}

pub(crate) fn sys_timer_gettime(args : SyscallArgs) -> UserRet {
    let timer_id = match timer_id(args.arg(0)) {
        Ok(timer_id) => timer_id,
        Err(error) => return UserRet::from_error(error),
    };
    let value_ptr = args.arg(1);
    if value_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    let (pid, monotonic_ns, realtime_ns) = match timer_context() {
        Ok(context) => context,
        Err(error) => return UserRet::from_error(error),
    };
    let spec = match ipc::signal::get_posix_timer(pid, timer_id, monotonic_ns, realtime_ns) {
        Ok(spec) => spec,
        Err(error) => return UserRet::from_error(timer_error_to_errno(error)),
    };
    match copy_to_user_struct(value_ptr, &UserItimerSpec::from(spec)) {
        Ok(()) => UserRet::from_success(0),
        Err(error) => UserRet::from_error(error),
    }
}

pub(crate) fn sys_timer_getoverrun(args : SyscallArgs) -> UserRet {
    let timer_id = match timer_id(args.arg(0)) {
        Ok(timer_id) => timer_id,
        Err(error) => return UserRet::from_error(error),
    };
    let pid = match task::current_process_snapshot() {
        Some(process) => process.pid.raw(),
        None => return UserRet::from_error(ErrNo::ESRCH),
    };
    match ipc::signal::get_posix_timer_overrun(pid, timer_id) {
        Ok(overrun) => UserRet::from_success(overrun as usize),
        Err(error) => UserRet::from_error(timer_error_to_errno(error)),
    }
}

pub(crate) fn sys_timer_delete(args : SyscallArgs) -> UserRet {
    let timer_id = match timer_id(args.arg(0)) {
        Ok(timer_id) => timer_id,
        Err(error) => return UserRet::from_error(error),
    };
    let pid = match task::current_process_snapshot() {
        Some(process) => process.pid.raw(),
        None => return UserRet::from_error(ErrNo::ESRCH),
    };
    match ipc::signal::delete_posix_timer(pid, timer_id) {
        Ok(()) => UserRet::from_success(0),
        Err(error) => UserRet::from_error(timer_error_to_errno(error)),
    }
}

fn timer_context() -> Result<(usize, u128, u128), ErrNo> {
    let pid = task::current_process_snapshot().map(|process| process.pid.raw())
                                              .ok_or(ErrNo::ESRCH)?;
    let monotonic_ns = platform::wall_clock::monotonic_ns().map_err(|_| ErrNo::EIO)?;
    let realtime_ns = platform::wall_clock::realtime_ns().map_err(|_| ErrNo::EIO)?;
    Ok((pid, monotonic_ns, realtime_ns))
}

fn timer_id(raw : usize) -> Result<usize, ErrNo> {
    if raw > i32::MAX as usize {
        Err(ErrNo::EINVAL)
    } else {
        Ok(raw)
    }
}

fn timer_error_to_errno(error : SignalError) -> ErrNo {
    match error {
        SignalError::NoSuchProcess | SignalError::NoSuchTask => ErrNo::ESRCH,
        _ => ErrNo::EINVAL,
    }
}
