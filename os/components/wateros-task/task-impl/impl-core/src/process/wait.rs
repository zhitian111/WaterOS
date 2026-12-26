//! 子进程的退出、停止和继续事件。
//!
//! 观察返回快照，不能保留消费权。最终消费退出事件时必须重新核对父子关系，
//! 将摘除 PCB 和向父进程合并 CPU 用量放在同一个进程表临界区。

use api_v0::{ProcessError, ProcessId, ProcessResult, ProcessSnapshot, ProcessState};
use core::ops::Bound::{Excluded, Included, Unbounded};

use super::{ProcessControlBlock, ProcessRegistry, RetiredProcess};

/// 已按系统调用参数解析出的子进程选择条件。
#[derive(Clone, Copy)]
pub enum ChildWaitTarget {
    AnyChild,
    ProcessGroup(ProcessId),
    Specific(ProcessId),
}

/// 只保存最近一次作业控制变化。事件种类来自当前进程状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobChange {
    Stopped(u8),
    Continued,
}

/// wait4 与 waitid 共用的停止、继续事件筛选条件。
#[derive(Clone, Copy)]
pub struct JobWaitOptions {
    pub stopped : bool,
    pub continued : bool,
    /// 只读观察，既不占用事件，也无权在失败后恢复它。
    pub nowait : bool,
}

/// 一次锁内选择，不能复制。持有代次的普通等待者仅在用户写回失败时归还事件。
#[must_use]
pub struct JobEvent {
    pid : ProcessId,
    change : JobChange,
    claimed_generation : Option<u64>,
}

impl JobEvent {
    /// 选择当时的子进程 PID。
    pub fn pid(&self) -> ProcessId { self.pid }

    /// 即使用户写回期间子进程再次改变状态，也报告原来的事件。
    pub fn change(&self) -> JobChange { self.change }
}

impl ProcessControlBlock {
    fn publish_job_change(&mut self, state : ProcessState) {
        self.state = state;
        self.job_wait_generation = self.job_wait_generation
                                       .wrapping_add(1);
        self.job_wait_pending = true;
    }

    fn job_change(&self) -> Option<JobChange> {
        match self.state {
            ProcessState::Stopped { signo } => Some(JobChange::Stopped(signo)),
            ProcessState::Running => Some(JobChange::Continued),
            ProcessState::Exiting(_) | ProcessState::Exited(_) => None,
        }
    }
}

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
        process.publish_job_change(ProcessState::Stopped { signo });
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
        process.publish_job_change(ProcessState::Running);
        Ok(())
    }

    /// 在同一进程表临界区内选择并取走一次事件。停止优先，同类按 PID 递增。
    /// 锁外用户写回成功时无需再次访问 PCB，避免误清随后到达的新事件。
    pub fn select_job_event(&mut self,
                            parent : ProcessId,
                            target : ChildWaitTarget,
                            options : JobWaitOptions)
                            -> Option<JobEvent> {
        if !options.stopped && !options.continued {
            return None;
        }
        let range = match target {
            ChildWaitTarget::Specific(pid) => (Included(pid), Included(pid)),
            _ => (Unbounded, Unbounded),
        };
        let mut selected = None;
        for (_, child) in self.processes
                              .range_mut(range)
        {
            if child.parent_pid != Some(parent) || !child.job_wait_pending {
                continue;
            }
            if matches!(target, ChildWaitTarget::ProcessGroup(pgid) if child.pgid != pgid) {
                continue;
            }
            match child.job_change() {
                Some(change @ JobChange::Stopped(_)) if options.stopped => {
                    selected = Some((child, change));
                    break;
                }
                Some(JobChange::Continued) if options.continued => {
                    selected.get_or_insert((child, JobChange::Continued));
                    if !options.stopped {
                        break;
                    }
                }
                _ => {}
            }
        }
        let (child, change) = selected?;
        let claimed_generation = if options.nowait {
            None
        } else {
            child.job_wait_pending = false;
            Some(child.job_wait_generation)
        };
        Some(JobEvent { pid : child.pid,
                        change,
                        claimed_generation })
    }

    /// 用户复制失败时恢复本次取走的事件。跨过新 stop/continue 或退出后，
    /// 旧等待者无权修改新的通知。返回 true 时调用方须在锁外唤醒父进程。
    pub fn restore_job_event(&mut self, event : JobEvent) -> bool {
        let Some(generation) = event.claimed_generation else {
            return false;
        };
        let Some(child) = self.process_mut(event.pid) else {
            return false;
        };
        if child.job_wait_generation != generation || child.job_change() != Some(event.change) {
            return false;
        }
        child.job_wait_pending = true;
        true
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
