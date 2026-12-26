//! 进程与线程的创建、失败回滚和 exec 替换。
//!
//! 注册时调度器已分配 TaskId，但尚未把任务放入就绪队列。只有这个阶段允许
//! abort 直接撤销记录。已发布的任务必须经退出路径报告状态和 CPU 用量。

use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use api_v0::{
    AddressSpaceRef, CloneFlags, ProcessError, ProcessId, ProcessResult, ProcessState,
    ProcessTaskState, TaskClearTid, TaskId, ThreadId,
};

use super::{
    AddressSpaceOwner, ParentDeathSource, ProcessControlBlock, ProcessIoCounters, ProcessRegistry,
    ProcessTask, RetiredProcess,
};

impl ProcessRegistry {
    fn alloc_pid(&mut self) -> ProcessId {
        loop {
            let pid = ProcessId::from_raw(self.next_pid);
            self.next_pid = self.next_pid
                                .saturating_add(1);
            if !self.processes
                    .contains_key(&pid) &&
               !self.task_for_thread
                    .contains_key(&ThreadId::from_raw(pid.raw()))
            {
                return pid;
            }
        }
    }

    fn alloc_tid(&mut self) -> ThreadId {
        loop {
            let tid = ThreadId::from_raw(self.next_tid);
            self.next_tid = self.next_tid
                                .saturating_add(1);
            if !self.task_for_thread
                    .contains_key(&tid)
            {
                return tid;
            }
        }
    }

    /// 为尚未发布的任务创建进程。leader 的用户态 TID 与 PID 相同。
    pub fn create_process_for_task(&mut self,
                                   task_id : TaskId,
                                   parent_pid : Option<ProcessId>,
                                   address_space : Option<AddressSpaceRef>)
                                   -> ProcessResult<ProcessId> {
        // 确保 task_id 尚未注册到任何进程。
        if self.pid_for_task
               .contains_key(&task_id)
        {
            return Err(ProcessError::InvalidArgument);
        }
        let pid = self.alloc_pid();
        // 为 leader 保留同号 TID，后续成员从下一个可用编号开始分配。
        if self.next_tid <= pid.raw() {
            self.next_tid = pid.raw()
                               .saturating_add(1);
        }
        let tid = ThreadId::from_raw(pid.raw());
        let process_task = ProcessTask { tid,
                                         state : ProcessTaskState::Runnable,
                                         tls : 0,
                                         clear_child_tid : None,
                                         comm : [0u8; 16] };
        let mut map = BTreeMap::new();
        map.insert(task_id, process_task);
        // 内核直接启动的用户进程是初始登录会话的 leader；fork 子进程随后从父进程覆盖两个字段。
        // 若让此类进程的 sid=0，控制终端和 shell 作业控制检查将无法满足。
        let initial_sid = if parent_pid.is_none() {
            pid
        } else {
            ProcessId::from_raw(0)
        };
        let strict_syscalls = parent_pid.and_then(|id| {
                                            self.processes
                                                .get(&id)
                                        })
                                        .is_some_and(|parent| parent.strict_syscalls);
        let process = ProcessControlBlock { pid,
                                            leader_task_id : task_id,
                                            parent_pid,
                                            address_space:
                                                address_space.map(AddressSpaceOwner::new),
                                            rlimits : BTreeMap::new(),
                                            pgid : pid,
                                            tasks : map,
                                            io_counters : Arc::new(ProcessIoCounters::default()),
                                            exited_thread_ticks : 0,
                                            waited_child_ticks : 0,
                                            exited_member_task_ids : VecDeque::new(),
                                            exec_in_progress : false,
                                            state : ProcessState::Running,
                                            parent_death_signal : 0,
                                            parent_death_source:
                                                parent_pid.map(ParentDeathSource::Process),
                                            sid : initial_sid,
                                            dumpable : true,
                                            child_subreaper : false,
                                            stop_wait_pending : false,
                                            continued_wait_pending : false,
                                            strict_syscalls };
        self.insert_process(process);
        self.insert_task_indexes(pid, task_id, tid);
        Ok(pid)
    }

    /// 普通 fork 的属性来源和 wait 父进程相同。
    pub fn create_process_like_fork(&mut self,
                                    parent_pid : ProcessId,
                                    parent_task_id : TaskId,
                                    child_task_id : TaskId,
                                    address_space : Option<AddressSpaceRef>)
                                    -> ProcessResult<ProcessId> {
        self.create_process_like_fork_with_parent(parent_pid,
                                                  parent_pid,
                                                  parent_task_id,
                                                  child_task_id,
                                                  address_space)
    }

    /// 按 `source_pid` 复制进程属性，但将新进程挂到 `child_parent_pid`
    /// 名下。两者在普通 fork 中相同，在 `CLONE_PARENT` 中不同。
    pub fn create_process_like_fork_with_parent(&mut self,
                                                source_pid : ProcessId,
                                                child_parent_pid : ProcessId,
                                                source_task_id : TaskId,
                                                child_task_id : TaskId,
                                                address_space : Option<AddressSpaceRef>)
                                                -> ProcessResult<ProcessId> {
        let parent = self.processes
                         .get(&source_pid)
                         .ok_or(ProcessError::ProcessNotFound)?;
        if !self.processes
                .contains_key(&child_parent_pid)
        {
            return Err(ProcessError::ProcessNotFound);
        }
        // 共享页表只增加强引用。只有 token 与句柄都相同才是同一地址空间。
        let shared = match (&parent.address_space, address_space) {
            (Some(owner), Some(view)) if owner.snapshot() == view => Some(owner.clone()),
            _ => None,
        };
        let parent_rlimits = parent.rlimits
                                   .clone();
        let parent_pgid = parent.pgid;
        let parent_sid = parent.sid;
        let parent_dumpable = parent.dumpable;
        let parent_comm = parent.tasks
                                .get(&source_task_id)
                                .ok_or(ProcessError::TaskNotFound)?
                                .comm;
        let child_pid = self.create_process_for_task(child_task_id,
                                                     Some(child_parent_pid),
                                                     address_space.filter(|_| shared.is_none()))?;
        if let Some(process) = self.process_mut(child_pid) {
            if shared.is_some() {
                process.address_space = shared;
            }
            process.rlimits = parent_rlimits;
            process.pgid = parent_pgid;
            process.sid = parent_sid;
            process.dumpable = parent_dumpable;
            process.parent_death_source = Some(ParentDeathSource::Task(source_task_id));
            if let Some(task) = process.tasks
                                       .get_mut(&child_task_id)
            {
                task.comm = parent_comm;
            }
        }
        Ok(child_pid)
    }

    /// 注册未发布的同组线程。exec 已开始清理旧成员时拒绝新线程加入。
    pub fn add_task_to_process(&mut self,
                               pid : ProcessId,
                               parent_task_id : TaskId,
                               task_id : TaskId,
                               clone_flags : CloneFlags,
                               tls : usize,
                               clear_child_tid : Option<TaskClearTid>)
                               -> ProcessResult<TaskId> {
        if self.pid_for_task
               .contains_key(&task_id)
        {
            return Err(ProcessError::InvalidArgument);
        }
        let tid = self.alloc_tid();
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        if process.exec_in_progress {
            return Err(ProcessError::InvalidArgument);
        }
        let parent_comm = process.tasks
                                 .get(&parent_task_id)
                                 .ok_or(ProcessError::TaskNotFound)?
                                 .comm;
        process.tasks
               .insert(task_id, ProcessTask { tid,
                                              state:
                                                  ProcessTaskState::Runnable,
                                              tls:
                                                  if clone_flags.contains(CloneFlags::CLONE_SETTLS)
                                                  {
                                                      tls
                                                  } else {
                                                      0
                                                  },
                                              clear_child_tid,
                                              comm:
                                                  parent_comm });
        self.insert_task_indexes(pid, task_id, tid);
        Ok(task_id)
    }

    /// fork 失败回滚：锁内移除仅含单任务、仍在 Running 的子进程。
    pub(crate) fn detach_aborted_fork(&mut self,
                                      child_task_id : TaskId)
                                      -> ProcessResult<(ProcessId, RetiredProcess)> {
        let pid = self.pid_for_task
                      .get(&child_task_id)
                      .copied()
                      .ok_or(ProcessError::TaskNotFound)?;
        let process = self.processes
                          .get(&pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        if process.tasks.len() != 1 ||
           !process.tasks
                   .contains_key(&child_task_id)
        {
            return Err(ProcessError::InvalidArgument);
        }
        if !matches!(process.state, ProcessState::Running) {
            return Err(ProcessError::InvalidArgument);
        }
        let process = self.remove_process(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        Ok((pid, RetiredProcess { process }))
    }

    /// clone 线程创建失败回滚：从进程线程列表移除该任务（不释放共享地址空间）。
    pub fn abort_cloned_thread(&mut self, child_task_id : TaskId) -> ProcessResult<()> {
        let pid = self.pid_for_task
                      .get(&child_task_id)
                      .copied()
                      .ok_or(ProcessError::TaskNotFound)?;
        let process = self.processes
                          .get(&pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        if process.leader_task_id == child_task_id {
            return Err(ProcessError::InvalidArgument);
        }
        self.remove_member(pid, child_task_id)
    }

    /// 原子地阻止并发 clone，并返回 exec 需要清理的稳定线程列表。
    pub fn begin_process_exec(&mut self,
                              pid : ProcessId,
                              exec_task_id : TaskId)
                              -> ProcessResult<Vec<TaskId>> {
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        if process.exec_in_progress || process.leader_task_id != exec_task_id {
            return Err(ProcessError::InvalidArgument);
        }
        process.exec_in_progress = true;
        Ok(process.tasks
                  .keys()
                  .copied()
                  .collect())
    }

    /// 移除进程中除了指定 task_id 外的所有任务，并将该 task_id 设为 leader。
    pub fn retain_only_task_in_process(&mut self,
                                       pid : ProcessId,
                                       keep_task_id : TaskId)
                                       -> Option<Vec<TaskId>> {
        let removed = {
            let process = self.process_mut(pid)?;
            if !process.tasks
                       .contains_key(&keep_task_id)
            {
                return None;
            }
            let removed = process.tasks
                                 .keys()
                                 .copied()
                                 .filter(|task_id| *task_id != keep_task_id)
                                 .collect::<Vec<_>>();
            process.leader_task_id = keep_task_id;
            process.exec_in_progress = false;
            process.state = ProcessState::Running;
            process.exited_member_task_ids
                   .clear();
            removed
        };
        for &task_id in &removed {
            self.remove_member(pid, task_id)
                .expect("exec member selected from the locked process");
        }
        Some(removed)
    }

    /// 采用新映像的页表。调用者必须在退出注册表临界区后释放旧引用。
    pub fn replace_address_space(&mut self,
                                 pid : ProcessId,
                                 view : AddressSpaceRef)
                                 -> ProcessResult<Option<Arc<AddressSpaceOwner>>> {
        let process = self.processes
                          .get_mut(&pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        Ok(process.address_space
                  .replace(AddressSpaceOwner::new(view)))
    }
}
