//! 等待子进程状态变化并写回 waitpid 或 waitid 结果。

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use task::ProcessId;

use crate::sys::task::rlimit::RLIMIT_CORE;
use crate::sys::time::timer::{
    account_child_cpu, child_cpu_from_exited, write_child_rusage, write_zero_rusage, ChildCpuTicks,
};
use crate::user_copy::{copy_to_user_struct, UserSigInfo};

/// 等待目标类型：任意子进程、指定进程组、或特定进程。
#[derive(Clone, Copy)]
enum WaitTarget {
    AnyChild,
    ProcessGroup(ProcessId),
    Specific(ProcessId),
}

const ORPHAN_PARENT_PID : usize = 1;
const WNOHANG : usize = 1;
const WUNTRACED : usize = 2;
const WCONTINUED : usize = 8;
const WEXITED : usize = 4;
const WNOWAIT : usize = 0x0100_0000;
const WAITPID_EVENT_OPTIONS : usize = WUNTRACED | WCONTINUED;
const WAITID_EVENT_OPTIONS : usize = WEXITED | WUNTRACED | WCONTINUED;
const WAITID_ALLOWED_OPTIONS : usize = WNOHANG
    | WAITID_EVENT_OPTIONS
    | WNOWAIT
    | 0x8000_0000 // WCLONED
    | 0x4000_0000 // WALL
    | 0x2000_0000; // WTHREAD
const CLD_STOPPED : i32 = 5;
const CLD_CONTINUED : i32 = 6;
const CLD_KILLED : i32 = 2;
const CLD_DUMPED : i32 = 3;
const WAITID_P_ALL : i32 = 0;
const WAITID_P_PID : i32 = 1;
const WAITID_P_PGID : i32 = 2;
const WAITID_P_PIDFD : i32 = 3;
const SIGCHLD : i32 = 17;
const CLD_EXITED : i32 = 1;

/// 信号终止进程的 wait(2) 编码：负值表示被信号杀死，低 7 位为信号号，bit7 为 core dump。
pub(crate) fn signal_terminate_exit_code(signal : usize, task_id : usize) -> isize {
    let mut status = (signal & 0x7F) as isize;
    let core_allowed = task::process_task_snapshot(task_id).and_then(|snapshot| {
                           task::process_resource_limit(snapshot.pid, RLIMIT_CORE)
                       })
                       .map(|limit| limit.cur > 0)
                       .unwrap_or(false);
    if core_allowed && signal_dumps_core(signal) {
        status |= 0x80;
    }
    -status
}

fn signal_dumps_core(signal : usize) -> bool {
    // Linux 只对这些默认终止信号设置 WCOREDUMP。SIGIOT 与 SIGABRT 同号。
    matches!(signal,
             3 | 4 | 5 | 6 | 7 | 8 | 11 | 24 | 25 | 31)
}

fn write_exit_code(exit_code_ptr : usize, exit_code : isize) -> Result<(), ErrNo> {
    if exit_code_ptr == 0 {
        return Ok(());
    }
    let wait_status = if exit_code < 0 {
        (-exit_code) as i32
    } else {
        ((exit_code as i32) & 0xFF) << 8
    };
    copy_to_user_struct(exit_code_ptr, &wait_status)
}

fn write_wait_status(status_ptr : usize, status : i32) -> Result<(), ErrNo> {
    if status_ptr == 0 {
        return Ok(());
    }
    copy_to_user_struct(status_ptr, &status)
}

// ── 子进程等待辅助 ─────────────────────────────────────────────

fn user_siginfo_exited(pid : task::ProcessId, exit_code : isize) -> UserSigInfo {
    let (status, code) = if exit_code < 0 {
        // 内部负退出码保存 wait status 的低字节（signal + core bit）；waitid
        // 的 si_status 只暴露信号号，并以 si_code 区分 killed/dumped。
        let wait_status = (-exit_code) as i32;
        (wait_status & 0x7F,
         if wait_status & 0x80 != 0 {
             CLD_DUMPED
         } else {
             CLD_KILLED
         })
    } else {
        // waitid 的 siginfo_t.si_status 是原始退出码；只有 wait4/waitpid
        // 写入的 int status 才使用高 8 位编码。
        ((exit_code as i32) & 0xFF, CLD_EXITED)
    };
    user_siginfo_child(pid, code, status)
}

fn user_siginfo_stopped(pid : task::ProcessId, signo : u8) -> UserSigInfo {
    user_siginfo_child(pid, CLD_STOPPED, signo as i32)
}

fn user_siginfo_continued(pid : task::ProcessId) -> UserSigInfo {
    user_siginfo_child(pid,
                       CLD_CONTINUED,
                       ipc::signal::SIGCONT as i32)
}

/// waitid 需要原始信号或退出状态。uid、对齐间隙与两个 CPU 时间字段沿用零值。
fn user_siginfo_child(pid : task::ProcessId, code : i32, status : i32) -> UserSigInfo {
    let mut info = UserSigInfo::for_signal(SIGCHLD as usize);
    info.code = code;
    info.payload[..4].copy_from_slice(&(pid.raw() as i32).to_ne_bytes());
    info.payload[8..12].copy_from_slice(&status.to_ne_bytes());
    info
}

/// 普通等待一旦消费 zombie，就必须在任何可能失败的用户复制前记账并释放其余绑定。
/// WNOWAIT 只读取调度统计。两种等待均以进程的最终退出码为准，不能取首个线程的退出码。
fn collect_exited_child(parent_pid : ProcessId,
                        child : &task::ProcessSnapshot,
                        nowait : bool)
                        -> Option<(isize, ChildCpuTicks)> {
    let task::ProcessState::Exited(exit_code) = child.state else {
        return None;
    };
    if nowait {
        let ticks = task::task_ids_for_process(child.pid)?.into_iter()
                                                          .filter_map(task::task_snapshot)
                                                          .map(|snapshot| {
                                                              snapshot.stats
                                                                      .tick_count
                                                              as isize
                                                          })
                                                          .sum();
        return Some((exit_code,
                     ChildCpuTicks { utime : ticks,
                                     stime : ticks }));
    }
    let exited = task::reap_exited_process(child.pid)?;
    let child_cpu = child_cpu_from_exited(&exited);
    account_child_cpu(parent_pid, child_cpu);
    for member in exited {
        super::resources::reap(member.id);
    }
    Some((exit_code, child_cpu))
}

fn finish_waitid_stopped_result(pid : task::ProcessId,
                                signo : u8,
                                siginfo_ptr : usize,
                                rusage_ptr : usize,
                                nowait : bool)
                                -> UserRet {
    if siginfo_ptr != 0 {
        let info = user_siginfo_stopped(pid, signo);
        if let Err(e) = copy_to_user_struct(siginfo_ptr, &info) {
            return UserRet::from_error(e);
        }
    }
    if let Err(e) = write_zero_rusage(rusage_ptr) {
        return UserRet::from_error(e);
    }
    task::consume_stop_wait(pid, nowait);
    UserRet::from_success(0)
}

fn finish_waitid_continued_result(pid : task::ProcessId,
                                  siginfo_ptr : usize,
                                  rusage_ptr : usize,
                                  nowait : bool)
                                  -> UserRet {
    if siginfo_ptr != 0 {
        let info = user_siginfo_continued(pid);
        if let Err(e) = copy_to_user_struct(siginfo_ptr, &info) {
            return UserRet::from_error(e);
        }
    }
    if let Err(e) = write_zero_rusage(rusage_ptr) {
        return UserRet::from_error(e);
    }
    task::consume_continued_wait(pid, nowait);
    UserRet::from_success(0)
}

fn finish_waitpid_stopped_result(pid : task::ProcessId,
                                 signo : u8,
                                 status_ptr : usize,
                                 rusage_ptr : usize)
                                 -> UserRet {
    // Linux wait status: low byte 0x7f marks WIFSTOPPED，下一字节保存 WSTOPSIG。
    if let Err(error) = write_wait_status(status_ptr, (signo as i32) << 8 | 0x7F) {
        return UserRet::from_error(error);
    }
    if let Err(error) = write_zero_rusage(rusage_ptr) {
        return UserRet::from_error(error);
    }
    // 仅在所有用户输出成功后消费事件；EFAULT 时调用方可以修正指针后重试。
    task::consume_stop_wait(pid, false);
    UserRet::from_success(pid.raw())
}

fn finish_waitpid_continued_result(pid : task::ProcessId,
                                   status_ptr : usize,
                                   rusage_ptr : usize)
                                   -> UserRet {
    if let Err(error) = write_wait_status(status_ptr, 0xFFFF) {
        return UserRet::from_error(error);
    }
    if let Err(error) = write_zero_rusage(rusage_ptr) {
        return UserRet::from_error(error);
    }
    task::consume_continued_wait(pid, false);
    UserRet::from_success(pid.raw())
}

fn wait_target_from_pid(pid : isize, caller_pgid : task::ProcessId) -> Result<WaitTarget, ErrNo> {
    if pid == -1 {
        return Ok(WaitTarget::AnyChild);
    }
    if pid == 0 {
        return Ok(WaitTarget::ProcessGroup(caller_pgid));
    }
    if pid < -1 {
        let pgid_raw = (-(pid as i64)) as u64;
        if pgid_raw > i32::MAX as u64 {
            return Err(ErrNo::ESRCH);
        }
        let pgid = task::ProcessId::from_raw((-pid) as usize);
        return Ok(WaitTarget::ProcessGroup(pgid));
    }
    Ok(WaitTarget::Specific(task::ProcessId::from_raw(pid as usize)))
}

fn find_exited_child_for_wait(parent_pid : task::ProcessId,
                              target : WaitTarget)
                              -> Option<task::ProcessSnapshot> {
    match target {
        WaitTarget::AnyChild => task::find_exited_child_process(parent_pid),
        WaitTarget::ProcessGroup(pgid) => task::find_exited_child_process_in_pgid(parent_pid, pgid),
        WaitTarget::Specific(child_pid) => {
            let child = task::process_snapshot(child_pid)?;
            if child.parent_pid != Some(parent_pid) {
                return None;
            }
            if !matches!(child.state,
                         task::ProcessState::Exited(_))
            {
                return None;
            }
            Some(child)
        }
    }
}

fn find_stopped_child_for_wait(parent_pid : task::ProcessId,
                               target : WaitTarget)
                               -> Option<task::ProcessSnapshot> {
    match target {
        WaitTarget::AnyChild => task::find_stopped_child_process(parent_pid),
        WaitTarget::ProcessGroup(pgid) => {
            task::find_stopped_child_process_in_pgid(parent_pid, pgid)
        }
        WaitTarget::Specific(child_pid) => {
            task::stopped_child_ready_for_wait(parent_pid, child_pid)
        }
    }
}

fn find_continued_child_for_wait(parent_pid : task::ProcessId,
                                 target : WaitTarget)
                                 -> Option<task::ProcessSnapshot> {
    match target {
        WaitTarget::AnyChild => task::find_continued_child_process(parent_pid),
        WaitTarget::ProcessGroup(pgid) => {
            task::find_continued_child_process_in_pgid(parent_pid, pgid)
        }
        WaitTarget::Specific(child_pid) => {
            task::continued_child_ready_for_wait(parent_pid, child_pid)
        }
    }
}

fn has_pending_wait_event(parent_pid : task::ProcessId,
                          target : WaitTarget,
                          want_exited : bool,
                          want_stopped : bool,
                          want_continued : bool)
                          -> bool {
    if want_exited && find_exited_child_for_wait(parent_pid, target).is_some() {
        return true;
    }
    if want_stopped && find_stopped_child_for_wait(parent_pid, target).is_some() {
        return true;
    }
    if want_continued && find_continued_child_for_wait(parent_pid, target).is_some() {
        return true;
    }
    false
}

fn has_waitable_child(parent_pid : task::ProcessId, target : WaitTarget) -> bool {
    match target {
        WaitTarget::AnyChild => task::has_child_process(parent_pid),
        WaitTarget::ProcessGroup(pgid) => task::has_child_process_in_pgid(parent_pid, pgid),
        WaitTarget::Specific(child_pid) => task::process_snapshot(child_pid).is_some_and(|child| {
                                                                                child.parent_pid ==
                                                                                Some(parent_pid)
                                                                            }),
    }
}

fn wait_for_child(parent_pid : task::ProcessId,
                  target : WaitTarget,
                  status_ptr : usize,
                  rusage_ptr : usize,
                  nohang : bool,
                  want_stopped : bool,
                  want_continued : bool)
                  -> UserRet {
    loop {
        if let Some(child) = find_exited_child_for_wait(parent_pid, target) {
            let Some((exit_code, cpu)) = collect_exited_child(parent_pid, &child, false) else {
                if task::process_snapshot(child.pid).is_some() {
                    task::yield_now();
                    continue;
                }
                return UserRet::from_error(ErrNo::ECHILD);
            };
            return match write_exit_code(status_ptr, exit_code).and_then(|()| {
                                                                   write_child_rusage(rusage_ptr,
                                                                                      cpu)
                                                               }) {
                Ok(()) => UserRet::from_success(child.pid.raw()),
                Err(error) => UserRet::from_error(error),
            };
        }
        if want_stopped {
            if let Some(child) = find_stopped_child_for_wait(parent_pid, target) {
                let signo = match child.state {
                    task::ProcessState::Stopped { signo } => signo,
                    _ => ipc::signal::SIGSTOP as u8,
                };
                return finish_waitpid_stopped_result(child.pid, signo, status_ptr, rusage_ptr);
            }
        }
        if want_continued {
            if let Some(child) = find_continued_child_for_wait(parent_pid, target) {
                return finish_waitpid_continued_result(child.pid, status_ptr, rusage_ptr);
            }
        }
        if !has_waitable_child(parent_pid, target) {
            return UserRet::from_error(ErrNo::ECHILD);
        }
        if nohang {
            return UserRet::from_success(0);
        }
        if wait_for_child_event(parent_pid,
                                target,
                                true,
                                want_stopped,
                                want_continued) ==
           task::TaskWaitResult::Interrupted
        {
            // SIGCHLD 可能在子进程退出等待队列唤醒前刚刚 pending。优先返回此时已可观察的子进程结果，
            // 否则不重试 EINTR 的调用方会让每次 fork 留下一个 zombie 和一份内核栈。
            if has_pending_wait_event(parent_pid,
                                      target,
                                      true,
                                      want_stopped,
                                      want_continued)
            {
                continue;
            }
            return UserRet::from_error(ErrNo::EINTR);
        }
    }
}

fn waitid_for_child(parent_pid : task::ProcessId,
                    target : WaitTarget,
                    siginfo_ptr : usize,
                    rusage_ptr : usize,
                    nohang : bool,
                    nowait : bool,
                    want_exited : bool,
                    want_stopped : bool,
                    want_continued : bool)
                    -> UserRet {
    loop {
        if want_exited {
            if let Some(child) = find_exited_child_for_wait(parent_pid, target) {
                let Some((exit_code, cpu)) = collect_exited_child(parent_pid, &child, nowait)
                else {
                    if task::process_snapshot(child.pid).is_some() {
                        task::yield_now();
                        continue;
                    }
                    return UserRet::from_error(ErrNo::ECHILD);
                };
                let info = user_siginfo_exited(child.pid, exit_code);
                return match copy_to_user_struct(siginfo_ptr, &info)
                    .and_then(|()| write_child_rusage(rusage_ptr, cpu)) {
                    Ok(()) => UserRet::from_success(0),
                    Err(error) => UserRet::from_error(error),
                };
            }
        }
        if want_stopped {
            if let Some(child) = find_stopped_child_for_wait(parent_pid, target) {
                let signo = match child.state {
                    task::ProcessState::Stopped { signo } => signo,
                    _ => ipc::signal::SIGSTOP as u8,
                };
                return finish_waitid_stopped_result(child.pid,
                                                    signo,
                                                    siginfo_ptr,
                                                    rusage_ptr,
                                                    nowait);
            }
        }
        if want_continued {
            if let Some(child) = find_continued_child_for_wait(parent_pid, target) {
                return finish_waitid_continued_result(child.pid,
                                                      siginfo_ptr,
                                                      rusage_ptr,
                                                      nowait);
            }
        }
        if !has_waitable_child(parent_pid, target) {
            return UserRet::from_error(ErrNo::ECHILD);
        }
        if nohang {
            return UserRet::from_success(0);
        }
        if wait_for_child_event(parent_pid,
                                target,
                                want_exited,
                                want_stopped,
                                want_continued) ==
           task::TaskWaitResult::Interrupted
        {
            if has_pending_wait_event(parent_pid,
                                      target,
                                      want_exited,
                                      want_stopped,
                                      want_continued)
            {
                continue;
            }
            return UserRet::from_error(ErrNo::EINTR);
        }
    }
}

fn validate_wait_options(options : usize, allow_exited : bool) -> Result<(), ErrNo> {
    let allowed = if allow_exited {
        WAITID_ALLOWED_OPTIONS
    } else {
        WNOHANG | WAITPID_EVENT_OPTIONS
    };
    if options & !allowed != 0 {
        return Err(ErrNo::EINVAL);
    }
    if allow_exited && (options & WAITID_EVENT_OPTIONS) == 0 {
        return Err(ErrNo::EINVAL);
    }
    Ok(())
}

/// `waitpid`/`wait4`：维护父子关系并阻塞等待子任务退出。
pub(crate) fn sys_waitpid(args : SyscallArgs) -> UserRet {
    let pid = args.arg(0) as isize;
    let exit_code_ptr = args.arg(1);
    let options = args.arg(2);
    let rusage_ptr = args.arg(3);
    let nohang = (options & WNOHANG) != 0;
    if validate_wait_options(options, false).is_err() {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let current_process = match task::current_process_snapshot() {
        Some(process) => process,
        None => return UserRet::from_error(ErrNo::ESRCH),
    };
    let target = match wait_target_from_pid(pid, current_process.pgid) {
        Ok(target) => target,
        Err(error) => return UserRet::from_error(error),
    };
    if let WaitTarget::Specific(child_pid) = target {
        match task::process_snapshot(child_pid) {
            Some(snapshot) if snapshot.parent_pid == Some(current_process.pid) => {}
            Some(_) => return UserRet::from_error(ErrNo::ECHILD),
            None => return UserRet::from_error(ErrNo::ECHILD),
        }
    }
    wait_for_child(current_process.pid,
                   target,
                   exit_code_ptr,
                   rusage_ptr,
                   nohang,
                   (options & WUNTRACED) != 0,
                   (options & WCONTINUED) != 0)
}

/// `waitid(idtype, id, infop, options, rusage)`。
pub(crate) fn sys_waitid(args : SyscallArgs) -> UserRet {
    let idtype = args.arg(0) as i32;
    let id = args.arg(1) as i32;
    let siginfo_ptr = args.arg(2);
    let options = args.arg(3);
    let rusage_ptr = args.arg(4);
    let nohang = (options & WNOHANG) != 0;
    if validate_wait_options(options, true).is_err() {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    if siginfo_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    let current_process = match task::current_process_snapshot() {
        Some(process) => process,
        None => return UserRet::from_error(ErrNo::ESRCH),
    };
    let target = match idtype {
        WAITID_P_ALL => WaitTarget::AnyChild,
        WAITID_P_PID => {
            if id <= 0 {
                return UserRet::from_error(ErrNo::EINVAL);
            }
            WaitTarget::Specific(task::ProcessId::from_raw(id as usize))
        }
        WAITID_P_PGID => {
            if id < 0 {
                return UserRet::from_error(ErrNo::EINVAL);
            }
            let pgid = if id == 0 {
                current_process.pgid
            } else {
                task::ProcessId::from_raw(id as usize)
            };
            WaitTarget::ProcessGroup(pgid)
        }
        WAITID_P_PIDFD => {
            if id < 0 {
                return UserRet::from_error(ErrNo::EINVAL);
            }
            let pid = match super::pidfd::pidfd_process_id(id as usize) {
                Ok(pid) => pid,
                Err(error) => return UserRet::from_error(error),
            };
            WaitTarget::Specific(pid)
        }
        _ => return UserRet::from_error(ErrNo::EINVAL),
    };
    if let WaitTarget::Specific(child_pid) = target {
        match task::process_snapshot(child_pid) {
            Some(snapshot) if snapshot.parent_pid == Some(current_process.pid) => {}
            Some(_) => return UserRet::from_error(ErrNo::ECHILD),
            None => return UserRet::from_error(ErrNo::ECHILD),
        }
    }
    waitid_for_child(current_process.pid,
                     target,
                     siginfo_ptr,
                     rusage_ptr,
                     nohang,
                     (options & WNOWAIT) != 0,
                     (options & WEXITED) != 0,
                     (options & WUNTRACED) != 0,
                     (options & WCONTINUED) != 0)
}

/// 利用 ChildExit wait queue 事件驱动等待，替代原有的轮询 sleep。
fn wait_for_child_event(parent_pid : task::ProcessId,
                        target : WaitTarget,
                        want_exited : bool,
                        want_stopped : bool,
                        want_continued : bool)
                        -> task::TaskWaitResult {
    let Some(leader) = task::leader_task_for_process(parent_pid) else {
        return task::TaskWaitResult::Woken;
    };
    let wait_target = task::TaskWaitTarget::ChildExit(leader);
    task::wait_on_while(wait_target, || {
        has_waitable_child(parent_pid, target) &&
        !has_pending_wait_event(parent_pid,
                                target,
                                want_exited,
                                want_stopped,
                                want_continued)
    })
}

#[cfg(test)]
mod tests {
    use super::signal_dumps_core;

    #[test]
    fn core_dump_signal_list_matches_linux() {
        for signal in [3, 4, 5, 6, 7, 8, 11, 24, 25, 31] {
            assert!(signal_dumps_core(signal),
                    "signal {signal} should dump core");
        }
        for signal in [1, 2, 9, 10, 12, 13, 14, 15, 16, 26, 27, 29, 30] {
            assert!(!signal_dumps_core(signal),
                    "signal {signal} should not dump core");
        }
    }
}
