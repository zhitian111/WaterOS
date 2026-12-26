//! 进程语义、资源限制、wait 事件与进程清理接口。

use alloc::vec::Vec;

use crate::{
    active_impl, scheduler, ExitedTask, ProcessId, ProcessResult, ProcessSnapshot,
    ProcessTaskSnapshot, ResourceLimit, TaskClearTid, TaskId, TaskState,
    TaskWaitTarget, ThreadId,
};

/// 一次性为整个进程启用 WaterOS 的受限系统调用模式。
/// 进程不存在返回 `ProcessNotFound`，重复启用返回 `InvalidArgument`。
pub fn enable_strict_syscalls(pid : ProcessId) -> ProcessResult<()> {
    active_impl::enable_strict_syscalls(pid)
}

/// 在一次 registry 查询中读取当前进程的限制，无用户任务时返回 `None`。
pub fn current_strict_syscalls() -> Option<bool> {
    active_impl::strict_syscalls_for_task(crate::schedule::current_task_id()?)
}

/// 查询进程快照。快照不持有地址空间引用，也不保留 wait 消费权。
pub fn process_snapshot(pid : ProcessId) -> Option<ProcessSnapshot> {
    active_impl::process_snapshot(pid)
}

/// 在 syscall 成功路径累加当前进程字符 I/O，不进入全局 cwd registry。
pub fn account_process_io(task_id : TaskId, read : bool, bytes : u64) {
    active_impl::account_task_io(task_id, read, bytes);
}

/// 累加同时产生读写流量的内核内数据搬运 syscall。
pub fn account_process_io_transfer(task_id : TaskId, bytes : u64) {
    active_impl::account_task_io_transfer(task_id, bytes);
}

/// 返回指定任务所属进程的 `[rchar, wchar, syscr, syscw]` 原子快照。
pub fn process_io_snapshot(task_id : TaskId) -> Option<[u64; 4]> {
    active_impl::process_io_snapshot(task_id)
}

/// 返回 registry 中全部进程 PID（含未 reap 的 zombie）。
pub fn all_process_pids() -> Vec<ProcessId> { active_impl::all_process_pids() }

/// 返回进程内全部调度实体 `TaskId`（供 syscall robust 清理等路径使用）。
pub fn task_ids_for_process(pid : ProcessId) -> Option<Vec<TaskId>> {
    active_impl::task_ids_for_process(pid)
}

/// 回收指定进程中已经退出的非 leader 线程。
pub fn reap_exited_member_threads(pid : ProcessId) -> Vec<ExitedTask> {
    scheduler::reap_exited_tasks_atomic(|can_reap| {
        active_impl::take_exited_member_tasks(pid, can_reap).unwrap_or_default()
    })
}


/// 查询进程内任务语义快照。
pub fn process_task_snapshot(task_id : TaskId) -> Option<ProcessTaskSnapshot> {
    active_impl::process_task_snapshot(task_id)
}

/// 按用户态 tid 反查调度器内部 task id。
pub fn task_id_for_thread(tid : ThreadId) -> Option<TaskId> { active_impl::task_id_for_thread(tid) }

/// 当前运行任务对应的进程归属快照；未接入真实 spawn 前可能为 `None`。
pub fn current_process_task_snapshot() -> Option<ProcessTaskSnapshot> {
    let task_id = crate::schedule::current_task_id()?;
    process_task_snapshot(task_id)
}

/// 当前运行任务所属进程及其父进程标识。
pub fn current_process_identity() -> Option<(ProcessId, Option<ProcessId>)> {
    let task_id = crate::schedule::current_task_id()?;
    active_impl::process_identity_for_task(task_id)
}


/// 当前运行任务的用户态线程 ID。
pub fn current_thread_id() -> Option<ThreadId> {
    current_process_task_snapshot().map(|snapshot| snapshot.tid)
}

/// 当前运行任务所属进程快照。
pub fn current_process_snapshot() -> Option<ProcessSnapshot> {
    let pid = current_process_task_snapshot()?.pid;
    process_snapshot(pid)
}

/// 查询进程已设置的资源限制；未设置时返回 `None`（由 syscall 层回退默认值）。
pub fn process_resource_limit(pid : ProcessId, resource : usize) -> Option<ResourceLimit> {
    active_impl::get_process_rlimit(pid, resource)
}

/// 为进程写入资源限制。
pub fn set_process_resource_limit(pid : ProcessId,
                                  resource : usize,
                                  limit : ResourceLimit)
                                  -> ProcessResult<()> {
    active_impl::set_process_rlimit(pid, resource, limit)
}

/// 查询进程 parent-death-signal。
pub fn process_parent_death_signal(pid : ProcessId) -> Option<i32> {
    active_impl::get_parent_death_signal(pid)
}

/// 设置进程 parent-death-signal。
pub fn set_process_parent_death_signal(pid : ProcessId, sig : i32) -> ProcessResult<()> {
    active_impl::set_parent_death_signal(pid, sig)
}

/// 查询线程名。
pub fn thread_comm(task_id : TaskId) -> Option<[u8; 16]> { active_impl::get_thread_comm(task_id) }

/// 设置线程名。
pub fn set_thread_comm(task_id : TaskId, comm : [u8; 16]) -> ProcessResult<()> {
    active_impl::set_thread_comm(task_id, comm)
}

/// 查询进程组 id。
pub fn process_pgid(pid : ProcessId) -> Option<ProcessId> { active_impl::get_process_pgid(pid) }

/// 设置进程组 id。
pub fn set_process_pgid(pid : ProcessId, pgid : ProcessId) -> ProcessResult<()> {
    active_impl::set_process_pgid(pid, pgid)
}

/// 进程是否仍占 registry 槽位。
pub fn process_exists(pid : ProcessId) -> bool { active_impl::process_exists(pid) }

/// 进程组是否仍有成员。
pub fn pgid_has_members(pgid : ProcessId) -> bool { active_impl::pgid_has_members(pgid) }

/// 返回指定进程组中的全部进程 PID。
pub fn process_pids_in_pgid(pgid : ProcessId) -> Vec<ProcessId> {
    active_impl::process_pids_in_pgid(pgid)
}

/// 按调度实体查询 `RLIMIT_NOFILE` 软限制；无进程上下文时回退 1024。
pub fn nofile_rlimit_for_task(task_id : TaskId) -> u64 {
    const RLIMIT_NOFILE : usize = 7;
    const DEFAULT_NOFILE : u64 = 1024;
    let pid = match process_task_snapshot(task_id) {
        Some(snapshot) => snapshot.pid,
        None => return DEFAULT_NOFILE,
    };
    process_resource_limit(pid, RLIMIT_NOFILE).map(|limit| limit.cur)
                                              .unwrap_or(DEFAULT_NOFILE)
}

/// 按进程号查找 leader task。
pub fn leader_task_for_process(pid : ProcessId) -> Option<TaskId> {
    active_impl::leader_task_for_process(pid)
}

/// 返回指定进程的全部直接子进程 pid。
pub fn collect_child_pids(pid : ProcessId) -> Vec<ProcessId> {
    active_impl::collect_child_pids(pid)
}

/// 查询 PID 严格大于 after 的下一个退出事件。pgid 为空时匹配所有进程组。
/// 只返回 PCB 快照，TCB 是否已经完成切换由 reap_waited_child 在锁外复查。
pub fn next_exited_child(parent : ProcessId,
                         pgid : Option<ProcessId>,
                         after : Option<ProcessId>)
                         -> Option<ProcessSnapshot> {
    active_impl::with_process_registry(|registry| registry.next_exited_child(parent, pgid, after))
}

/// 查找父进程下一个 stopped 子进程。
pub fn find_stopped_child_process(parent_pid : ProcessId) -> Option<ProcessSnapshot> {
    active_impl::find_stopped_child_process(parent_pid)
}

/// 指定 stopped 子进程是否可被 wait。
pub fn stopped_child_ready_for_wait(parent_pid : ProcessId,
                                    child_pid : ProcessId)
                                    -> Option<ProcessSnapshot> {
    active_impl::stopped_child_ready_for_wait(parent_pid, child_pid)
}

/// 在 pgid 内查找 stopped 子进程。
pub fn find_stopped_child_process_in_pgid(parent_pid : ProcessId,
                                          pgid : ProcessId)
                                          -> Option<ProcessSnapshot> {
    active_impl::find_stopped_child_process_in_pgid(parent_pid, pgid)
}

/// 查找父进程下一个 continued 子进程。
pub fn find_continued_child_process(parent_pid : ProcessId) -> Option<ProcessSnapshot> {
    active_impl::find_continued_child_process(parent_pid)
}

/// 指定 continued 子进程是否可被 wait。
pub fn continued_child_ready_for_wait(parent_pid : ProcessId,
                                      child_pid : ProcessId)
                                      -> Option<ProcessSnapshot> {
    active_impl::continued_child_ready_for_wait(parent_pid, child_pid)
}

/// 在 pgid 内查找 continued 子进程。
pub fn find_continued_child_process_in_pgid(parent_pid : ProcessId,
                                            pgid : ProcessId)
                                            -> Option<ProcessSnapshot> {
    active_impl::find_continued_child_process_in_pgid(parent_pid, pgid)
}

/// 将进程标为 SIGSTOP 停止态。
pub fn mark_process_stopped(pid : ProcessId, signo : u8) -> ProcessResult<()> {
    active_impl::mark_process_stopped(pid, signo)
}

/// 将进程从 stopped 恢复为 running。
pub fn mark_process_continued(pid : ProcessId) -> ProcessResult<()> {
    active_impl::mark_process_continued(pid)
}

/// 消费 stop 事件的 wait 可见性。
pub fn consume_stop_wait(pid : ProcessId, nowait : bool) {
    active_impl::consume_stop_wait(pid, nowait)
}

/// 消费 continued 事件的 wait 可见性。
pub fn consume_continued_wait(pid : ProcessId, nowait : bool) {
    active_impl::consume_continued_wait(pid, nowait)
}

/// 恢复进程内被 SIGSTOP 挂起的任务（SIGCONT）。
pub fn continue_process_tasks(pid : ProcessId) {
    let Some(task_ids) = task_ids_for_process(pid) else {
        return;
    };
    for task_id in task_ids {
        if scheduler::task_snapshot(task_id).is_some_and(|snapshot| {
                                                snapshot.state ==
                                                TaskState::Blocking(TaskWaitTarget::Manual)
                                            })
        {
            let _ = scheduler::wake_task(task_id);
        }
    }
}

/// 子进程状态变化时唤醒正在 wait 的父进程。
pub fn wake_parent_child_waiters(child_pid : ProcessId) {
    let Some(child) = process_snapshot(child_pid) else {
        return;
    };
    let Some(parent_pid) = child.parent_pid else {
        return;
    };
    if let Some(leader) = leader_task_for_process(parent_pid) {
        scheduler::wake_child_exit_waiters(leader);
    }
}

/// 判断当前进程在指定进程组内是否仍有子进程。
pub fn has_child_process_in_pgid(parent_pid : ProcessId, pgid : ProcessId) -> bool {
    active_impl::has_child_process_in_pgid(parent_pid, pgid)
}

/// 为进程创建新会话。
pub fn create_session_for_process(pid : ProcessId) -> ProcessResult<()> {
    active_impl::create_session_for_process(pid)
}

/// 查询进程 dumpable 标志。
pub fn process_dumpable(pid : ProcessId) -> Option<bool> { active_impl::process_dumpable(pid) }

/// 设置进程 dumpable 标志。
pub fn set_process_dumpable(pid : ProcessId, dumpable : bool) -> ProcessResult<()> {
    active_impl::set_process_dumpable(pid, dumpable)
}

/// 查询 child subreaper 标志。
pub fn process_child_subreaper(pid : ProcessId) -> Option<bool> {
    active_impl::process_child_subreaper(pid)
}

/// 设置 child subreaper 标志。
pub fn set_process_child_subreaper(pid : ProcessId, enabled : bool) -> ProcessResult<()> {
    active_impl::set_process_child_subreaper(pid, enabled)
}

/// 判断当前进程是否仍有子进程。
pub fn has_child_process(parent_pid : ProcessId) -> bool {
    active_impl::has_child_process(parent_pid)
}

/// 当前进程通过 wait 已消费的子树 CPU 用量，单位为调度 tick。
pub fn current_waited_child_ticks() -> Option<usize> {
    let (pid, _) = current_process_identity()?;
    active_impl::with_process_registry(|registry| registry.waited_child_ticks(pid))
}

/// WNOWAIT 只读退出时的子树 CPU 快照，不摘除进程或产生记账。
pub fn exited_child_ticks(parent : ProcessId, pid : ProcessId) -> Option<usize> {
    active_impl::with_process_registry(|registry| registry.exited_child_ticks(parent, pid))
}

/// 父进程观察到 PCB 退出后，本次回收尚未成功的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChildReapError {
    /// 进程表快照已失效。另一等待者可能抢先消费了该子进程，需重新选择目标。
    Gone,
    /// 线程已发布进程退出事件，但调度器还在使用其 TCB。阻塞等待应睡在该任务上。
    Pending(TaskId),
}

/// 父进程 wait 的消费入口。仅成功摘除时向父进程合并用量，返回子树 tick 和退出任务。
///
/// 先在进程表锁外确认各 TCB 已退出，避免远端 CPU 仍在使用进程资源。再由进程表
/// 在同一临界区复查父子关系和退出状态。调用方按实际回收的任务清理外部资源。
pub fn reap_waited_child(parent : ProcessId, pid : ProcessId)
                         -> Result<(usize, Vec<ExitedTask>), ChildReapError> {
    let task_ids = active_impl::task_ids_for_process(pid).ok_or(ChildReapError::Gone)?;
    for task_id in task_ids {
        match scheduler::task_state(task_id) {
            Some(TaskState::Exited(_)) => {}
            Some(_) => return Err(ChildReapError::Pending(task_id)),
            None => return Err(ChildReapError::Gone),
        }
    }
    let (ticks, task_ids) = active_impl::reap_waited_child_with_tasks(parent, pid)
        .ok_or(ChildReapError::Gone)?;
    let mut exited = Vec::new();
    for task_id in task_ids {
        if let Some(task) = scheduler::reap_exited_task(task_id) {
            exited.push(task);
        }
    }
    Ok((ticks, exited))
}

/// 更新当前/指定任务的 clear-child-tid 地址。
pub fn set_task_clear_child_tid(task_id : TaskId,
                                clear_child_tid : Option<TaskClearTid>)
                                -> ProcessResult<()> {
    active_impl::set_task_clear_child_tid(task_id, clear_child_tid)
}

/// 读取任务的 clear-child-tid 地址。
pub fn task_clear_child_tid(task_id : TaskId) -> Option<TaskClearTid> {
    active_impl::task_clear_child_tid(task_id)
}
