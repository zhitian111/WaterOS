//! 子进程的退出、停止和继续事件。
//!
//! 观察返回快照，不能保留消费权。最终消费退出事件时必须重新核对父子关系，
//! 将摘除 PCB 和向父进程合并 CPU 用量放在同一个进程表临界区。

use core::ops::Bound::{Excluded, Unbounded};
use api_v0::{ProcessError, ProcessId, ProcessResult, ProcessSnapshot, ProcessState};

use super::{ProcessControlBlock, ProcessRegistry, RetiredProcess};

impl ProcessRegistry {
    /// 按 PID 递增查下一个已发布退出的子进程。游标只记录上个 PID，前一项被
    /// 并发摘除后仍可继续查找。调度器是否已完成切栈必须由调用者在锁外核对。
    pub fn next_exited_child(&self,
                             parent_pid : ProcessId,
                             pgid : Option<ProcessId>,
                             after : Option<ProcessId>)
                             -> Option<ProcessSnapshot> {
        self.processes.range((after.map_or(Unbounded, Excluded), Unbounded))
            .map(|(_, process)| process)
            .find(|process| {
                process.parent_pid == Some(parent_pid) &&
                pgid.is_none_or(|group| group == process.pgid) &&
                matches!(process.state, ProcessState::Exited(_))
            })
            .map(ProcessControlBlock::snapshot)
    }

    pub fn has_child_process(&self, parent_pid : ProcessId) -> bool {
        self.processes
            .values()
            .any(|process| process.parent_pid == Some(parent_pid))
    }

    pub fn has_child_process_in_pgid(&self, parent_pid : ProcessId, pgid : ProcessId) -> bool {
        self.processes
            .values()
            .any(|process| process.parent_pid == Some(parent_pid) && process.pgid == pgid)
    }

    pub fn mark_process_stopped(&mut self, pid : ProcessId, signo : u8) -> ProcessResult<()> {
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        if matches!(process.state,
                    ProcessState::Exited(_) | ProcessState::Exiting(_))
        {
            return Err(ProcessError::InvalidArgument);
        }
        if matches!(process.state,
                    ProcessState::Stopped { .. })
        {
            return Ok(());
        }
        process.state = ProcessState::Stopped { signo };
        process.stop_wait_pending = true;
        process.continued_wait_pending = false;
        Ok(())
    }

    pub fn mark_process_continued(&mut self, pid : ProcessId) -> ProcessResult<()> {
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        if !matches!(process.state,
                     ProcessState::Stopped { .. })
        {
            return Err(ProcessError::InvalidArgument);
        }
        process.state = ProcessState::Running;
        process.continued_wait_pending = true;
        process.stop_wait_pending = false;
        Ok(())
    }

    pub fn consume_stop_wait(&mut self, pid : ProcessId, nowait : bool) {
        let Some(process) = self.process_mut(pid) else {
            return;
        };
        if !nowait {
            process.stop_wait_pending = false;
        }
    }

    pub fn consume_continued_wait(&mut self, pid : ProcessId, nowait : bool) {
        let Some(process) = self.process_mut(pid) else {
            return;
        };
        if !nowait {
            process.continued_wait_pending = false;
        }
    }

    pub fn find_stopped_child_process(&self, parent_pid : ProcessId) -> Option<ProcessSnapshot> {
        self.processes
            .values()
            .find(|process| {
                process.parent_pid == Some(parent_pid) &&
                process.stop_wait_pending &&
                matches!(process.state,
                         ProcessState::Stopped { .. })
            })
            .map(ProcessControlBlock::snapshot)
    }

    pub fn stopped_child_ready_for_wait(&self,
                                        parent_pid : ProcessId,
                                        child_pid : ProcessId)
                                        -> Option<ProcessSnapshot> {
        let process = self.processes
                          .get(&child_pid)?;
        if process.parent_pid != Some(parent_pid) || !process.stop_wait_pending {
            return None;
        }
        if !matches!(process.state,
                     ProcessState::Stopped { .. })
        {
            return None;
        }
        Some(process.snapshot())
    }

    pub fn find_stopped_child_process_in_pgid(&self,
                                              parent_pid : ProcessId,
                                              pgid : ProcessId)
                                              -> Option<ProcessSnapshot> {
        self.processes
            .values()
            .find(|process| {
                process.parent_pid == Some(parent_pid) &&
                process.pgid == pgid &&
                process.stop_wait_pending &&
                matches!(process.state,
                         ProcessState::Stopped { .. })
            })
            .map(ProcessControlBlock::snapshot)
    }

    pub fn find_continued_child_process(&self, parent_pid : ProcessId) -> Option<ProcessSnapshot> {
        self.processes
            .values()
            .find(|process| {
                process.parent_pid == Some(parent_pid) &&
                process.continued_wait_pending &&
                matches!(process.state, ProcessState::Running)
            })
            .map(ProcessControlBlock::snapshot)
    }

    pub fn continued_child_ready_for_wait(&self,
                                          parent_pid : ProcessId,
                                          child_pid : ProcessId)
                                          -> Option<ProcessSnapshot> {
        let process = self.processes
                          .get(&child_pid)?;
        if process.parent_pid != Some(parent_pid) || !process.continued_wait_pending {
            return None;
        }
        if !matches!(process.state, ProcessState::Running) {
            return None;
        }
        Some(process.snapshot())
    }

    pub fn find_continued_child_process_in_pgid(&self,
                                                parent_pid : ProcessId,
                                                pgid : ProcessId)
                                                -> Option<ProcessSnapshot> {
        self.processes
            .values()
            .find(|process| {
                process.parent_pid == Some(parent_pid) &&
                process.pgid == pgid &&
                process.continued_wait_pending &&
                matches!(process.state, ProcessState::Running)
            })
            .map(ProcessControlBlock::snapshot)
    }

    /// 查询已经实际回收的子树用量，未消费的 zombie 不计入。
    pub fn waited_child_ticks(&self, pid : ProcessId) -> Option<usize> {
        self.processes
            .get(&pid)
            .map(|p| p.waited_child_ticks)
    }

    /// 只观察指定父进程当前可以消费的退出事件，供 WNOWAIT 与普通 wait 共用。
    pub fn exited_child_ticks(&self, parent : ProcessId, pid : ProcessId) -> Option<usize> {
        let child = self.processes
                        .get(&pid)?;
        if child.parent_pid != Some(parent) || !matches!(child.state, ProcessState::Exited(_)) {
            return None;
        }
        Some(child.exited_thread_ticks
                  .saturating_add(child.waited_child_ticks))
    }

    /// 在同一个进程表临界区内校验亲缘关系、摘除 zombie 并合并子树统计。
    /// 同时 wait 的其他线程找不到已移除的记录，无法重复记账。
    pub(crate) fn detach_waited_child(&mut self,
                                      parent : ProcessId,
                                      pid : ProcessId)
                                      -> Option<(RetiredProcess, usize)> {
        let ticks = self.exited_child_ticks(parent, pid)?;
        self.processes
            .get(&parent)?;
        // 父子关系与 Exited 已在本次持锁期间校验。摘除前保留托孤所需的祖先链。
        self.reparent_orphans(pid);
        let retired = RetiredProcess { process : self.remove_process(pid)? };
        let waiter = self.processes
                         .get_mut(&parent)
                         .expect("detaching a child preserves its parent");
        waiter.waited_child_ticks = waiter.waited_child_ticks
                                          .saturating_add(ticks);
        Some((retired, ticks))
    }
}
