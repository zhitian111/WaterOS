//! 维护当前任务的信号注册、计时与调度副作用。IPC 交付的记录已含来源。
//! 只有退出 registry 临界区后才可以唤醒线程、交付用户帧或进入调度器。

use crate::user_copy::UserSigInfo;
use api_v0::ErrNo;
use core::sync::atomic::{AtomicU64, Ordering};
use ipc::signal::{PendingSignalSource, SignalDelivery, SignalDispatch, SignalError};
use task::ProcessId;

mod control;
mod frame;
mod send;

pub(crate) use control::{
    sys_rt_sigaction, sys_rt_sigpending, sys_rt_sigprocmask, sys_rt_sigsuspend, sys_rt_sigtimedwait,
};
pub(crate) use frame::{deliver_pending_signal, restore_signal_frame, sys_sigaltstack};
pub(crate) use send::{
    check_signal_permission, deliver_parent_death_notifications,
    send_kernel_signal_to_process_group, send_signal_to_process, sys_kill, sys_tgkill, sys_tkill,
};

static LAST_ACCOUNTING_NS : [AtomicU64; wateros_base_config::task::MAX_CPUS] =
    [const { AtomicU64::new(0) }; wateros_base_config::task::MAX_CPUS];

fn user_siginfo(signo : usize, source : PendingSignalSource) -> UserSigInfo {
    let mut payload = [0u8; 112];
    if source.code > 0 {
        // Linux siginfo_t places si_addr at the beginning of _sifields._sigfault.
        payload[..core::mem::size_of::<usize>()].copy_from_slice(&source.fault_addr
                                                                        .to_ne_bytes());
    } else {
        // SI_USER/SI_TKILL use the _kill layout: pid followed by uid.
        payload[0..4].copy_from_slice(&(source.pid as u32).to_ne_bytes());
        payload[4..8].copy_from_slice(&source.uid
                                             .to_ne_bytes());
    }
    UserSigInfo { signo : signo as i32,
                  errno : 0,
                  code : source.code,
                  pad : 0,
                  payload }
}

fn send_thread(task_id : usize, signal : usize, source : PendingSignalSource) -> Result<(), ErrNo> {
    if signal == 0 {
        return Ok(());
    }
    let dispatch =
        ipc::signal::send_thread_with_source(task_id, signal, source).map_err(|error| {
                                                                         match error {
                                                     SignalError::NoSuchTask |
                                                     SignalError::NoSuchProcess => ErrNo::ESRCH,
                                                     _ => ErrNo::EINVAL,
                                                 }
                                                                     })?;
    apply_signal_dispatch(dispatch, signal);
    Ok(())
}

pub(crate) fn ensure_current_signal_state() -> Result<task::ProcessTaskSnapshot, ErrNo> {
    let snapshot = task::current_process_task_snapshot().ok_or(ErrNo::ESRCH)?;
    ipc::signal::ensure_process(snapshot.pid.raw(),
                                snapshot.task_id,
                                snapshot.tid.raw(),
                                []).map_err(|_| ErrNo::ESRCH)?;
    Ok(snapshot)
}

pub(crate) fn ensure_process_signal_state(pid : ProcessId) -> Result<(), ErrNo> {
    let task_ids = task::task_ids_for_process(pid).ok_or(ErrNo::ESRCH)?;
    let mut descriptors = task_ids.into_iter()
                                  .filter_map(task::process_task_snapshot)
                                  .collect::<alloc::vec::Vec<_>>();
    descriptors.sort_by_key(|snapshot| snapshot.tid.raw());
    let leader = descriptors.first()
                            .copied()
                            .ok_or(ErrNo::ESRCH)?;
    ipc::signal::ensure_process(pid.raw(),
                        leader.task_id,
                        leader.tid.raw(),
                        descriptors.iter()
                                   .skip(1)
                                   .map(|snapshot| {
                                       (snapshot.task_id, snapshot.tid.raw())
                                   }))
        .map_err(|_| ErrNo::ESRCH)
}

pub(crate) fn apply_signal_dispatch(dispatch : SignalDispatch, signal : usize) {
    let Some(task_id) = dispatch.target_task_id else {
        return;
    };
    match dispatch.delivery {
        SignalDelivery::Ignored => {}
        SignalDelivery::Pending => {
            let _ = task::interrupt_task(task_id);
            task::request_task_reschedule(task_id);
        }
        SignalDelivery::Stop => {
            if let Some(snapshot) = task::process_task_snapshot(task_id) {
                if task::mark_process_stopped(snapshot.pid, signal as u8).is_ok() {
                    notify_parent_sigchld(snapshot.pid);
                    task::wake_parent_child_waiters(snapshot.pid);
                }
                if let Some(task_ids) = task::task_ids_for_process(snapshot.pid) {
                    for member in task_ids {
                        task::request_task_reschedule(member);
                    }
                }
            }
        }
        SignalDelivery::Continue => {
            if let Some(snapshot) = task::process_task_snapshot(task_id) {
                if task::mark_process_continued(snapshot.pid).is_ok() {
                    task::continue_process_tasks(snapshot.pid);
                    notify_parent_sigchld(snapshot.pid);
                    task::wake_parent_child_waiters(snapshot.pid);
                }
                // SIGCONT 的恢复副作用不受 mask/disposition 影响；若安装了 handler，
                // registry 同时保留 pending，这里再唤醒一个可投递线程。
                if ipc::signal::has_deliverable(task_id).unwrap_or(false) {
                    let _ = task::interrupt_task(task_id);
                    task::request_task_reschedule(task_id);
                }
            }
        }
    }
}

pub(crate) fn raise_current_thread(signal : usize) -> Result<(), ErrNo> {
    let snapshot = ensure_current_signal_state()?;
    send_thread(snapshot.task_id,
                signal,
                PendingSignalSource::default())
}

/// 将同步内核故障按 Linux 兼容的 `siginfo_t` 字段排入队列。
///
/// HotSpot 等运行时要求正值 `si_code` 与 `si_addr`；若将 CPU 异常报告为 `SI_USER`，
/// 它们的链式故障处理器会误判为异步发送的信号。
pub(crate) fn raise_current_fault_signal(signal : usize,
                                         code : i32,
                                         fault_addr : usize)
                                         -> Result<(), ErrNo> {
    if code <= 0 {
        return Err(ErrNo::EINVAL);
    }
    let snapshot = ensure_current_signal_state()?;
    let source = PendingSignalSource { code,
                                       fault_addr,
                                       ..Default::default() };
    let dispatch = ipc::signal::force_thread_signal_with_source(snapshot.task_id, signal, source)
        .map_err(|error| match error {
            SignalError::NoSuchTask | SignalError::NoSuchProcess => ErrNo::ESRCH,
            _ => ErrNo::EINVAL,
        })?;
    apply_signal_dispatch(dispatch, signal);
    Ok(())
}

pub(crate) fn notify_parent_sigchld(pid : ProcessId) {
    let Some(process) = task::process_snapshot(pid) else {
        return;
    };
    let Some(parent_pid) = process.parent_pid else {
        return;
    };
    if ensure_process_signal_state(parent_pid).is_err() {
        return;
    }
    if let Ok(dispatch) = ipc::signal::send_process(parent_pid.raw(), ipc::signal::SIGCHLD) {
        apply_signal_dispatch(dispatch, ipc::signal::SIGCHLD);
    }
}

pub(crate) fn timer_tick(interrupted_user : bool) {
    let now = match platform::wall_clock::monotonic_ns() {
        Ok(now) => now,
        Err(_) => return,
    };
    let now_u64 = u64::try_from(now).unwrap_or(u64::MAX);
    let cpu_id = platform::arch::cpu::current_cpu_id().raw();
    let previous = LAST_ACCOUNTING_NS[cpu_id].swap(now_u64, Ordering::Relaxed);
    let elapsed = if previous == 0 {
        (wateros_base_config::task::SCHED_TIMER_PERIOD_MS as u128) * 1_000_000
    } else {
        now_u64.saturating_sub(previous) as u128
    };

    let mut generated = alloc::vec::Vec::new();
    if let Ok(snapshot) = ensure_current_signal_state() {
        let user_delta = if interrupted_user { elapsed } else { 0 };
        if let Ok(cpu_signals) = ipc::signal::account_cpu(snapshot.pid.raw(), user_delta, elapsed) {
            generated.extend(cpu_signals);
        }
    }
    let realtime = ipc::signal::expire_realtime(now);
    generated.extend(realtime.into_iter()
                             .map(|dispatch| (dispatch, ipc::signal::SIGALRM)));
    if let Ok(realtime_now) = platform::wall_clock::realtime_ns() {
        generated.extend(ipc::signal::expire_posix_timers(now, realtime_now));
    }
    for (dispatch, signal) in generated {
        apply_signal_dispatch(dispatch, signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synchronous_fault_siginfo_uses_positive_code_and_address() {
        let address = 0x1234_5678usize;
        let info = user_siginfo(4,
                                PendingSignalSource { code : 1,
                                                      fault_addr : address,
                                                      ..PendingSignalSource::default() });
        assert_eq!(info.signo, 4);
        assert_eq!(info.code, 1);
        assert_eq!(&info.payload[..core::mem::size_of::<usize>()],
                   &address.to_ne_bytes());
    }

    #[test]
    fn user_signal_siginfo_keeps_pid_and_uid_layout() {
        let info = user_siginfo(15,
                                PendingSignalSource { pid : 42,
                                                      uid : 7,
                                                      ..PendingSignalSource::default() });
        assert_eq!(info.code, 0);
        assert_eq!(&info.payload[0..4],
                   &42u32.to_ne_bytes());
        assert_eq!(&info.payload[4..8], &7u32.to_ne_bytes());
    }
}
