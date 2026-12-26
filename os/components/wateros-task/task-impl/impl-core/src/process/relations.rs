//! 进程组、会话和亲缘关系。
//!
//! wait 依赖 parent_pid。PDEATHSIG 首先跟随创建线程，托孤后跟随收养进程。
//! 退出时先从原关系收集通知，再为每个孤儿重新指定来源。

use alloc::vec::Vec;
use api_v0::{ProcessError, ProcessId, ProcessResult, ProcessState};

use super::{ParentDeathNotification, ParentDeathSource, ProcessRegistry};

impl ProcessRegistry {
    pub fn get_process_pgid(&self, pid : ProcessId) -> Option<ProcessId> {
        self.processes
            .get(&pid)
            .map(|process| process.pgid)
    }

    pub fn set_process_pgid(&mut self, pid : ProcessId, pgid : ProcessId) -> ProcessResult<()> {
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        process.pgid = pgid;
        Ok(())
    }

    pub fn pgid_has_members(&self, pgid : ProcessId) -> bool {
        self.processes
            .values()
            .any(|process| process.pgid == pgid)
    }

    pub fn process_pids_in_pgid(&self, pgid : ProcessId) -> Vec<ProcessId> {
        self.processes
            .values()
            .filter(|process| process.pgid == pgid)
            .map(|process| process.pid)
            .collect()
    }

    pub fn create_session_for_process(&mut self, pid : ProcessId) -> ProcessResult<()> {
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        if process.pgid == pid {
            return Err(ProcessError::AlreadySessionLeader);
        }
        process.sid = pid;
        process.pgid = pid;
        Ok(())
    }

    pub fn get_parent_death_signal(&self, pid : ProcessId) -> Option<i32> {
        self.processes
            .get(&pid)
            .map(|process| process.parent_death_signal)
    }

    pub fn set_parent_death_signal(&mut self, pid : ProcessId, sig : i32) -> ProcessResult<()> {
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        process.parent_death_signal = sig;
        Ok(())
    }

    pub fn process_child_subreaper(&self, pid : ProcessId) -> Option<bool> {
        self.processes
            .get(&pid)
            .map(|process| process.child_subreaper)
    }

    pub fn set_process_child_subreaper(&mut self,
                                       pid : ProcessId,
                                       enabled : bool)
                                       -> ProcessResult<()> {
        // 先确认 PID 有效。失败的设置不能改变托孤时使用的计数。
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        let was_enabled = core::mem::replace(&mut process.child_subreaper, enabled);
        if was_enabled != enabled {
            if enabled {
                self.subreaper_count = self.subreaper_count
                                           .saturating_add(1);
            } else {
                self.subreaper_count = self.subreaper_count
                                           .saturating_sub(1);
            }
        }
        Ok(())
    }

    /// 收集指定父进程的所有子进程 PID。
    pub fn collect_child_pids(&self, parent_pid : ProcessId) -> Vec<ProcessId> {
        self.processes
            .values()
            .filter(|process| process.parent_pid == Some(parent_pid))
            .map(|process| process.pid)
            .collect()
    }

    pub(super) fn take_parent_death_notifications(&mut self,
                                                  source : ParentDeathSource)
                                                  -> Vec<ParentDeathNotification> {
        let mut notifications = Vec::new();
        for process in self.processes
                           .values_mut()
        {
            if process.parent_death_source == Some(source) {
                process.parent_death_source = None;
                if process.parent_death_signal > 0 {
                    notifications.push(ParentDeathNotification { pid : process.pid,
                                                                 signal:
                                                                     process.parent_death_signal });
                }
            }
        }
        notifications
    }

    /// 将指定进程的所有子进程托孤给最近的活 subreaper 祖先；没有则给 init。
    ///
    /// 父进程退出时调用，确保子进程的 `parent_pid` 始终指向有效进程，
    /// 避免子进程 exit 后成为无人回收的僵尸。
    pub(super) fn reparent_orphans(&mut self, parent_pid : ProcessId) {
        const INIT_PID : usize = 1;
        if parent_pid.raw() == INIT_PID {
            return;
        }
        let children = self.collect_child_pids(parent_pid);
        if children.is_empty() {
            return;
        }
        if self.subreaper_count == 0 {
            let init_pid = ProcessId::from_raw(INIT_PID);
            for child_pid in &children {
                if let Some(process) = self.process_mut(*child_pid) {
                    process.parent_pid = Some(init_pid);
                    process.parent_death_source = Some(ParentDeathSource::Process(init_pid));
                }
            }
            return;
        }
        let mut ancestor = self.processes
                               .get(&parent_pid)
                               .and_then(|process| process.parent_pid);
        let subreaper = loop {
            let Some(pid) = ancestor else {
                break None;
            };
            let Some(process) = self.processes
                                    .get(&pid)
            else {
                break None;
            };
            if process.child_subreaper &&
               !matches!(process.state,
                         ProcessState::Exiting(_) | ProcessState::Exited(_))
            {
                break Some(pid);
            }
            ancestor = process.parent_pid;
        };
        let target_pid = subreaper.unwrap_or_else(|| ProcessId::from_raw(INIT_PID));
        for child_pid in &children {
            if let Some(process) = self.process_mut(*child_pid) {
                process.parent_pid = Some(target_pid);
                process.parent_death_source = Some(ParentDeathSource::Process(target_pid));
            }
        }
    }
}
