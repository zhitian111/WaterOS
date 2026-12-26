//! 进程表保存 PID、TID 与调度器 TaskId 之间的映射和进程共享资源。
//!
//! 内核通过 with_process_registry 串行访问。锁内只处理进程状态，禁止回调
//! 调度器或释放最后一个地址空间引用。任务调度与进程生命周期由上层协调。

mod creation;
mod exit;
mod relations;
mod wait;
pub use wait::{ChildWaitTarget, JobChange, JobEvent, JobWaitOptions};

#[cfg(test)]
mod tests;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use api_v0::{
    ProcessError, ProcessId, ProcessResult, ProcessSnapshot, ProcessState, ProcessTaskRole,
    ProcessTaskSnapshot, ProcessTaskState, ResourceLimit, TaskClearTid, TaskId, ThreadId,
};

use crate::address_space::AddressSpaceOwner;

#[derive(Clone, Debug)]
struct ProcessTask {
    tid : ThreadId,
    state : ProcessTaskState,
    /// 用户 TLS 基址。
    tls : usize,
    /// 线程退出时清零并唤醒 futex 的用户地址。
    clear_child_tid : Option<TaskClearTid>,
    /// 线程名（`prctl PR_SET_NAME`），上限 16 字节（含 NUL）。
    comm : [u8; 16],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ParentDeathSource {
    Task(TaskId),
    Process(ProcessId),
}

/// 在进程 registry 锁内捕获的父进程死亡信号；必须释放该锁后才能投递。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParentDeathNotification {
    /// 接收信号的进程 ID。
    pub pid : ProcessId,
    /// 要投递的信号编号。
    pub signal : i32,
}

#[derive(Debug, Default)]
pub struct TaskExitResult {
    pub process_completed : bool,
    pub parent_death_notifications : Vec<ParentDeathNotification>,
}

/// Linux `/proc/<pid>/io` 中按进程共享的字符 I/O 计数。
#[derive(Debug, Default)]
pub struct ProcessIoCounters {
    rchar : AtomicU64,
    wchar : AtomicU64,
    syscr : AtomicU64,
    syscw : AtomicU64,
}

impl ProcessIoCounters {
    fn saturating_add(counter : &AtomicU64, value : u64) {
        let _ = counter.fetch_update(Ordering::Relaxed,
                                     Ordering::Relaxed,
                                     |current| Some(current.saturating_add(value)));
    }

    pub fn account(&self, read : bool, bytes : u64) {
        if read {
            Self::saturating_add(&self.syscr, 1);
            Self::saturating_add(&self.rchar, bytes);
        } else {
            Self::saturating_add(&self.syscw, 1);
            Self::saturating_add(&self.wchar, bytes);
        }
    }

    pub fn account_transfer(&self, bytes : u64) {
        self.account(true, bytes);
        self.account(false, bytes);
    }

    pub fn snapshot(&self) -> [u64; 4] {
        [self.rchar
             .load(Ordering::Relaxed),
         self.wchar
             .load(Ordering::Relaxed),
         self.syscr
             .load(Ordering::Relaxed),
         self.syscw
             .load(Ordering::Relaxed)]
    }
}

impl ProcessTask {
    fn snapshot(&self,
                task_id : TaskId,
                pid : ProcessId,
                leader_task_id : TaskId)
                -> ProcessTaskSnapshot {
        ProcessTaskSnapshot { task_id,
                              tid : self.tid,
                              pid,
                              role : if task_id == leader_task_id {
                                  ProcessTaskRole::Leader
                              } else {
                                  ProcessTaskRole::Member
                              },
                              state : self.state,
                              tls : self.tls,
                              clear_child_tid : self.clear_child_tid }
    }
}

#[derive(Clone, Debug)]
pub struct ProcessControlBlock {
    pid : ProcessId,
    leader_task_id : TaskId,
    parent_pid : Option<ProcessId>,
    address_space : Option<Arc<AddressSpaceOwner>>,
    rlimits : BTreeMap<usize, ResourceLimit>,
    /// 进程组 id；fork 继承，由 `setpgid` 更新。
    pgid : ProcessId,
    tasks : BTreeMap<TaskId, ProcessTask>,
    /// 线程共享、fork 清零、exec 保留；原子更新不需要 process registry 锁。
    io_counters : Arc<ProcessIoCounters>,
    /// 本进程各线程第一次发布退出时的调度 tick。提前回收非 leader 线程不会抹掉用量。
    exited_thread_ticks : usize,
    /// 已经被本进程消费的子进程及其后代用量。fork 清零，exec 保留。
    waited_child_ticks : usize,

    /// 已退出的非 leader 线程。退出路径只向这里登记；维护路径按此队列精确
    /// 回收，避免每次 `exit` 都扫描整个 `tasks` 映射。
    exited_member_task_ids : VecDeque<TaskId>,
    /// exec 清理旧线程组期间禁止注册新的 member。
    exec_in_progress : bool,
    state : ProcessState,
    /// 会话 ID。fork 继承，setsid 将 SID 与 PGID 同时设为调用进程的 PID。
    sid : ProcessId,
    /// 进程的 PR_GET_DUMPABLE 状态。
    dumpable : bool,
    /// 成为托孤候选者时必须同步更新 subreaper_count。
    child_subreaper : bool,
    /// 最近一次停止或继续事件是否仍可领取。具体类型以 state 为准。
    job_wait_pending : bool,
    /// 每次真实状态变化递增，防止一次旧写回失败恢复后续已消费的同类事件。
    job_wait_generation : u64,
    /// 父进程死亡时发送给本进程的信号（`prctl PR_SET_PDEATHSIG`）；0 表示未设置。
    parent_death_signal : i32,
    /// Linux 将 PDEATHSIG 绑定到创建线程；线程成为孤儿后，收养它的 subreaper/init
    /// 进程成为下一死亡来源。
    parent_death_source : Option<ParentDeathSource>,
    strict_syscalls : bool,
}

/// 持有已摘除的 PCB。最后一个地址空间引用可能进入 MM 和 IPC，必须在进程表锁外释放。
#[must_use = "release the retired process outside the registry lock"]
pub(crate) struct RetiredProcess {
    process : ProcessControlBlock,
}

impl RetiredProcess {
    /// wait 在锁外取得待回收的 TCB 编号，同时释放进程拥有的资源。
    pub(crate) fn into_task_ids(self) -> Vec<TaskId> {
        self.process
            .tasks
            .keys()
            .copied()
            .collect()
    }
}

impl ProcessControlBlock {
    fn snapshot(&self) -> ProcessSnapshot {
        ProcessSnapshot { pid : self.pid,
                          leader_task_id : self.leader_task_id,
                          parent_pid : self.parent_pid,
                          address_space : self.address_space
                                              .as_ref()
                                              .map(|slot| slot.snapshot()),
                          task_count : self.tasks.len(),
                          state : self.state,
                          pgid : self.pgid,
                          sid : self.sid }
    }

    fn ptask_snapshot(&self, task_id : TaskId) -> Option<ProcessTaskSnapshot> {
        self.tasks
            .get(&task_id)
            .map(|task| task.snapshot(task_id, self.pid, self.leader_task_id))
    }
}

/// 进程表与两个反向索引在同一把锁保护下提交。
/// 每个 PCB 成员恰好对应一条 TaskId → PID 和一条 TID → TaskId 记录。
pub struct ProcessRegistry {
    processes : BTreeMap<ProcessId, ProcessControlBlock>,
    pid_for_task : BTreeMap<TaskId, ProcessId>,
    task_for_thread : BTreeMap<ThreadId, TaskId>,
    next_pid : usize,
    next_tid : usize,
    subreaper_count : usize,
}

impl ProcessRegistry {
    pub fn new() -> Self {
        Self { processes : BTreeMap::new(),
               pid_for_task : BTreeMap::new(),
               task_for_thread : BTreeMap::new(),
               next_pid : 1,
               next_tid : 1,
               subreaper_count : 0 }
    }

    fn process_mut(&mut self, pid : ProcessId) -> Option<&mut ProcessControlBlock> {
        self.processes
            .get_mut(&pid)
    }

    /// 在同一临界区检查并启用进程级限制，禁止再次安装或解除。
    pub fn enable_strict_syscalls(&mut self, pid : ProcessId) -> ProcessResult<()> {
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        if process.strict_syscalls {
            return Err(ProcessError::InvalidArgument);
        }
        process.strict_syscalls = true;
        Ok(())
    }

    pub fn strict_syscalls_for_task(&self, task_id : TaskId) -> Option<bool> {
        let pid = self.pid_for_task
                      .get(&task_id)?;
        self.processes
            .get(pid)
            .map(|process| process.strict_syscalls)
    }

    fn insert_process(&mut self, process : ProcessControlBlock) {
        let pid = process.pid;
        assert!(!self.processes
                     .contains_key(&pid),
                "process slot {} already occupied",
                pid.raw());
        self.processes
            .insert(pid, process);
    }

    fn insert_task_indexes(&mut self, pid : ProcessId, task_id : TaskId, tid : ThreadId) {
        assert_eq!(self.pid_for_task
                       .insert(task_id, pid),
                   None);
        assert_eq!(self.task_for_thread
                       .insert(tid, task_id),
                   None);
    }

    /// 从两个反查索引中移除一个已从进程任务表删除的任务。
    fn remove_task_indexes(&mut self, pid : ProcessId, task_id : TaskId, tid : ThreadId) {
        assert_eq!(self.pid_for_task
                       .remove(&task_id),
                   Some(pid));
        assert_eq!(self.task_for_thread
                       .remove(&tid),
                   Some(task_id));
    }

    /// 成员回滚、exec 和正常退出共用一个摘除点。用 PCB 持有的 TID 同步删除两个索引。
    fn remove_member(&mut self, pid : ProcessId, task_id : TaskId) -> ProcessResult<()> {
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        debug_assert_ne!(process.leader_task_id, task_id);
        let task = process.tasks
                          .remove(&task_id)
                          .ok_or(ProcessError::TaskNotFound)?;
        self.remove_task_indexes(pid, task_id, task.tid);
        Ok(())
    }

    /// 移除完整进程并同步清理 task/tid 反查索引。
    fn remove_process(&mut self, pid : ProcessId) -> Option<ProcessControlBlock> {
        let process = self.processes
                          .remove(&pid)?;
        if process.child_subreaper {
            self.subreaper_count = self.subreaper_count
                                       .saturating_sub(1);
        }
        for (&task_id, task) in &process.tasks {
            self.remove_task_indexes(pid, task_id, task.tid);
        }
        Some(process)
    }

    pub fn get_thread_comm(&self, task_id : TaskId) -> Option<[u8; 16]> {
        let pid = self.pid_for_task
                      .get(&task_id)?;
        let process = self.processes
                          .get(pid)?;
        let task = process.tasks
                          .get(&task_id)?;
        Some(task.comm)
    }

    pub fn set_thread_comm(&mut self, task_id : TaskId, comm : [u8; 16]) -> ProcessResult<()> {
        let pid = self.pid_for_task
                      .get(&task_id)
                      .copied()
                      .ok_or(ProcessError::TaskNotFound)?;
        let task = self.processes
                       .get_mut(&pid)
                       .and_then(|process| {
                           process.tasks
                                  .get_mut(&task_id)
                       })
                       .ok_or(ProcessError::TaskNotFound)?;
        task.comm = comm;
        Ok(())
    }

    pub fn process_exists(&self, pid : ProcessId) -> bool {
        self.processes
            .contains_key(&pid)
    }

    pub fn get_process_rlimit(&self, pid : ProcessId, resource : usize) -> Option<ResourceLimit> {
        self.processes
            .get(&pid)
            .and_then(|process| {
                process.rlimits
                       .get(&resource)
                       .copied()
            })
    }

    pub fn set_process_rlimit(&mut self,
                              pid : ProcessId,
                              resource : usize,
                              limit : ResourceLimit)
                              -> ProcessResult<()> {
        if limit.cur > limit.max {
            return Err(ProcessError::InvalidArgument);
        }
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        process.rlimits
               .insert(resource, limit);
        Ok(())
    }

    pub fn task_ids_for_process(&self, pid : ProcessId) -> Option<Vec<TaskId>> {
        let process = self.processes
                          .get(&pid)?;
        Some(process.tasks
                    .keys()
                    .copied()
                    .collect())
    }

    /// 更新线程退出时待清零的用户地址。
    pub fn set_task_clear_child_tid(&mut self,
                                    task_id : TaskId,
                                    clear_child_tid : Option<TaskClearTid>)
                                    -> ProcessResult<()> {
        let pid = self.pid_for_task
                      .get(&task_id)
                      .copied()
                      .ok_or(ProcessError::TaskNotFound)?;
        let task = self.processes
                       .get_mut(&pid)
                       .and_then(|process| {
                           process.tasks
                                  .get_mut(&task_id)
                       })
                       .ok_or(ProcessError::TaskNotFound)?;
        task.clear_child_tid = clear_child_tid;
        Ok(())
    }

    /// 返回线程退出时待清零的用户地址。
    pub fn task_clear_child_tid(&self, task_id : TaskId) -> Option<TaskClearTid> {
        let pid = self.pid_for_task
                      .get(&task_id)?;
        let process = self.processes
                          .get(pid)?;
        let task = process.tasks
                          .get(&task_id)?;
        task.clear_child_tid
    }

    pub fn process_snapshot(&self, pid : ProcessId) -> Option<ProcessSnapshot> {
        self.processes
            .get(&pid)
            .map(ProcessControlBlock::snapshot)
    }

    pub fn process_task_snapshot(&self, task_id : TaskId) -> Option<ProcessTaskSnapshot> {
        let pid = self.pid_for_task
                      .get(&task_id)?;
        self.processes
            .get(pid)?
            .ptask_snapshot(task_id)
    }

    pub fn process_identity_for_task(&self,
                                     task_id : TaskId)
                                     -> Option<(ProcessId, Option<ProcessId>)> {
        let pid = *self.pid_for_task
                       .get(&task_id)?;
        let parent_pid = self.processes
                             .get(&pid)?
                             .parent_pid;
        Some((pid, parent_pid))
    }

    pub fn process_io_for_task(&self, task_id : TaskId) -> Option<Arc<ProcessIoCounters>> {
        let pid = self.pid_for_task
                      .get(&task_id)?;
        self.processes
            .get(pid)
            .map(|process| {
                process.io_counters
                       .clone()
            })
    }

    pub fn process_io_snapshot(&self, task_id : TaskId) -> Option<[u64; 4]> {
        self.process_io_for_task(task_id)
            .map(|counters| counters.snapshot())
    }

    pub fn task_id_for_thread(&self, tid : ThreadId) -> Option<TaskId> {
        self.task_for_thread
            .get(&tid)
            .copied()
    }

    pub fn leader_task_for_process(&self, pid : ProcessId) -> Option<TaskId> {
        self.processes
            .get(&pid)
            .map(|process| process.leader_task_id)
    }

    pub fn process_dumpable(&self, pid : ProcessId) -> Option<bool> {
        self.processes
            .get(&pid)
            .map(|process| process.dumpable)
    }

    pub fn set_process_dumpable(&mut self, pid : ProcessId, dumpable : bool) -> ProcessResult<()> {
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        process.dumpable = dumpable;
        Ok(())
    }

    /// 列出 registry 中仍占槽的全部进程 id（含 Running / Exited）。
    pub fn all_process_pids(&self) -> Vec<ProcessId> {
        self.processes
            .values()
            .map(|process| process.pid)
            .collect()
    }
}
