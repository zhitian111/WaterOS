//! 根据用户参数选择信号目标并检查权限。内核生成的信号共用发布与唤醒逻辑。

use super::super::kill_target::{
    can_signal, classify_kill_target, validate_thread_target, KillTargetSelector, SignalIdentity,
};
use super::{apply_signal_dispatch, ensure_process_signal_state, send_thread};
use alloc::vec::Vec;
use api_v0::{ErrNo, SyscallArgs, UserRet};
use ipc::signal::{PendingSignalSource, SignalDelivery, NSIG};
use task::{ProcessId, ThreadId};

fn validate_signal(signal : isize) -> Result<usize, ErrNo> {
    if signal < 0 || signal as usize > NSIG {
        Err(ErrNo::EINVAL)
    } else {
        Ok(signal as usize)
    }
}

fn caller_source() -> PendingSignalSource {
    let Some(caller) = task::current_process_snapshot() else {
        return PendingSignalSource::default();
    };
    PendingSignalSource { pid : caller.pid.raw(),
                          uid : cred::current_credentials().effective_uid
                                                           .0,
                          ..Default::default() }
}

pub(crate) fn sys_tkill(args : SyscallArgs) -> UserRet {
    let tid = match validate_thread_target(args.arg(0)) {
        Some(tid) => tid,
        None => return UserRet::from_error(ErrNo::EINVAL),
    };
    let signal = match validate_signal(args.arg(1) as isize) {
        Ok(signal) => signal,
        Err(error) => return UserRet::from_error(error),
    };
    send_to_thread(None, tid, signal)
}

pub(crate) fn sys_tgkill(args : SyscallArgs) -> UserRet {
    let tgid = match validate_thread_target(args.arg(0)) {
        Some(tgid) => tgid,
        None => return UserRet::from_error(ErrNo::EINVAL),
    };
    let tid = match validate_thread_target(args.arg(1)) {
        Some(tid) => tid,
        None => return UserRet::from_error(ErrNo::EINVAL),
    };
    let signal = match validate_signal(args.arg(2) as isize) {
        Ok(signal) => signal,
        Err(error) => return UserRet::from_error(error),
    };
    send_to_thread(Some(tgid), tid, signal)
}

fn send_to_thread(tgid : Option<usize>, tid : usize, signal : usize) -> UserRet {
    let task_id = match task::task_id_for_thread(ThreadId::from_raw(tid)) {
        Some(task_id) => task_id,
        None => return UserRet::from_error(ErrNo::ESRCH),
    };
    let snapshot = match task::process_task_snapshot(task_id) {
        Some(snapshot) if tgid.is_none_or(|pid| snapshot.pid.raw() == pid) => snapshot,
        _ => return UserRet::from_error(ErrNo::ESRCH),
    };
    if let Err(error) = check_signal_permission(snapshot.pid, signal) {
        return UserRet::from_error(error);
    }
    if ensure_process_signal_state(snapshot.pid).is_err() {
        return UserRet::from_error(ErrNo::ESRCH);
    }
    match send_thread(task_id, signal, caller_source()) {
        Ok(()) => UserRet::from_success(0),
        Err(error) => UserRet::from_error(error),
    }
}

fn resolve_process_group_targets(pgid : ProcessId) -> Result<Vec<ProcessId>, ErrNo> {
    let targets = task::process_pids_in_pgid(pgid);
    if targets.is_empty() {
        Err(ErrNo::ESRCH)
    } else {
        Ok(targets)
    }
}

fn resolve_kill_targets(pid : isize) -> Result<Vec<ProcessId>, ErrNo> {
    match classify_kill_target(pid) {
        KillTargetSelector::Process(pid) => Ok(alloc::vec![ProcessId::from_raw(pid)]),
        KillTargetSelector::CurrentProcessGroup => {
            let current = task::current_process_snapshot().ok_or(ErrNo::ESRCH)?;
            resolve_process_group_targets(current.pgid)
        }
        KillTargetSelector::Broadcast => {
            let current = task::current_process_snapshot().ok_or(ErrNo::ESRCH)?;
            Ok(task::all_process_pids().into_iter()
                                       .filter(|p| *p != current.pid && p.raw() != 1)
                                       .collect())
        }
        KillTargetSelector::ProcessGroup(pgid) => {
            resolve_process_group_targets(ProcessId::from_raw(pgid))
        }
    }
}

fn signal_identity(credentials : cred::ProcessCredentials,
                   session_id : ProcessId)
                   -> SignalIdentity {
    SignalIdentity { real_uid : credentials.real_uid
                                           .0,
                     effective_uid : credentials.effective_uid
                                                .0,
                     saved_uid : credentials.saved_uid
                                            .0,
                     session_id : session_id.raw() }
}

pub(crate) fn check_signal_permission(process : ProcessId, sig : usize) -> Result<(), ErrNo> {
    let caller_process = task::current_process_snapshot().ok_or(ErrNo::ESRCH)?;
    let target_process = task::process_snapshot(process).ok_or(ErrNo::ESRCH)?;
    let target_credentials =
        cred::try_credentials_for(target_process.leader_task_id).ok_or(ErrNo::ESRCH)?;
    let caller_credentials = cred::current_credentials();
    let privileged = cred::has_cap(&caller_credentials,
                                   cred::Capability::Kill);

    if can_signal(signal_identity(caller_credentials, caller_process.sid),
                  signal_identity(target_credentials, target_process.sid),
                  sig,
                  privileged)
    {
        Ok(())
    } else {
        Err(ErrNo::EPERM)
    }
}

pub(crate) fn send_signal_to_process(process : ProcessId, sig : usize) -> Result<(), ErrNo> {
    if task::leader_task_for_process(process).is_none() {
        return Err(ErrNo::ESRCH);
    }
    if task::process_snapshot(process).is_some_and(|snapshot| {
                                          matches!(snapshot.state,
                                                   task::ProcessState::Exited(_))
                                      })
    {
        return Ok(());
    }
    check_signal_permission(process, sig)?;
    if ensure_process_signal_state(process).is_err() {
        return Err(ErrNo::ESRCH);
    }
    dispatch_process(process, sig, caller_source(), false)
}

fn dispatch_process(process : ProcessId,
                    sig : usize,
                    source : PendingSignalSource,
                    reschedule : bool)
                    -> Result<(), ErrNo> {
    let dispatch =
        ipc::signal::send_process_with_source(process.raw(), sig, source).map_err(|_| {
                                                                             ErrNo::EINVAL
                                                                         })?;
    apply_signal_dispatch(dispatch, sig);
    if dispatch.delivery == SignalDelivery::Pending {
        if let Some(task_ids) = task::task_ids_for_process(process) {
            for member in task_ids {
                if ipc::signal::has_deliverable(member).unwrap_or(false) {
                    let _ = task::interrupt_task(member);
                    if reschedule {
                        task::request_task_reschedule(member);
                    }
                }
            }
        }
    }
    Ok(())
}

/// 向前台进程组中的每个进程投递终端产生的信号。
///
/// 这是内核发起的路径：与 `kill(2)` 不同，它有意绕过调用者凭证检查，
/// 但复用正常的 pending 信号、停止/继续和调度器唤醒机制。
pub(crate) fn send_kernel_signal_to_process_group(pgid : ProcessId, sig : usize) -> usize {
    if sig == 0 || sig > NSIG {
        return 0;
    }
    let mut delivered = 0;
    for process in task::process_pids_in_pgid(pgid) {
        if ensure_process_signal_state(process).is_err() {
            continue;
        }
        if dispatch_process(process,
                            sig,
                            PendingSignalSource::default(),
                            true).is_ok()
        {
            delivered += 1;
        }
    }
    delivered
}

/// 父进程退出时向直接子进程投递 `PR_SET_PDEATHSIG` 设置的信号。
///
/// 该路径由内核自动触发，不检查调用者权限；只投递给仍存活的子进程，避免向
/// 已 `Exiting/Exited` 的进程重复中断。
fn send_kernel_signal_to_process(process : ProcessId, sig : usize) -> Result<(), ErrNo> {
    if sig == 0 || sig > NSIG {
        return Err(ErrNo::EINVAL);
    }
    if task::leader_task_for_process(process).is_none() {
        return Err(ErrNo::ESRCH);
    }
    if task::process_snapshot(process).is_none_or(|snapshot| {
                                          matches!(snapshot.state,
                                                   task::ProcessState::Exited(_) |
                                                   task::ProcessState::Exiting(_))
                                      })
    {
        return Ok(());
    }
    if ensure_process_signal_state(process).is_err() {
        return Ok(());
    }
    dispatch_process(process,
                     sig,
                     PendingSignalSource::default(),
                     false)
}

pub(crate) fn deliver_parent_death_notifications(notifications : impl IntoIterator<Item = task::ParentDeathNotification>)
{
    for notification in notifications {
        if notification.signal > 0 {
            let _ = send_kernel_signal_to_process(notification.pid,
                                                  notification.signal as usize);
        }
    }
}

/// `kill(pid, sig)` — riscv64 系统调用号 129。
pub(crate) fn sys_kill(args : SyscallArgs) -> UserRet {
    let pid = args.arg(0) as isize;
    let sig = args.arg(1) as i32;

    if sig < 0 || sig > NSIG as i32 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    let targets = match resolve_kill_targets(pid) {
        Ok(targets) => targets,
        Err(e) => return UserRet::from_error(e),
    };
    if targets.is_empty() {
        return UserRet::from_error(ErrNo::ESRCH);
    }

    if sig == 0 {
        let mut found = false;
        for process in targets {
            match check_signal_permission(process, 0) {
                Ok(()) => return UserRet::from_success(0),
                Err(ErrNo::EPERM) => found = true,
                Err(_) => {}
            }
        }
        if found {
            return UserRet::from_error(ErrNo::EPERM);
        }
        return UserRet::from_error(ErrNo::ESRCH);
    }

    let mut sent = false;
    let mut last_err = ErrNo::ESRCH;
    for process in targets {
        match send_signal_to_process(process, sig as usize) {
            Ok(()) => sent = true,
            Err(e) => last_err = e,
        }
    }
    if sent {
        UserRet::from_success(0)
    } else {
        UserRet::from_error(last_err)
    }
}
