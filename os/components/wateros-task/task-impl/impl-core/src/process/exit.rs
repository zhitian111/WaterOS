//! 发布线程和进程的退出事件，允许提前回收非 leader 成员。
//!
//! 此处只收集父死亡通知。信号投递、唤醒和 TCB 回收均由调用方在进程表锁外进行。

use alloc::vec::Vec;
use api_v0::{
    ProcessError, ProcessId, ProcessResult, ProcessState, ProcessTaskState, TaskExitCode, TaskId,
};

use super::{ParentDeathNotification, ParentDeathSource, ProcessRegistry, TaskExitResult};

impl ProcessRegistry {
    /// 记录第一次退出通知时的 CPU 用量。调用方先读取调度快照，再进入进程表锁。
    pub fn mark_task_exited(&mut self,
                            task_id : TaskId,
                            exit_code : TaskExitCode,
                            ticks : usize)
                            -> ProcessResult<TaskExitResult> {
        let pid = self.pid_for_task
                      .get(&task_id)
                      .copied()
                      .ok_or(ProcessError::TaskNotFound)?;
        let notifications = self.take_parent_death_notifications(ParentDeathSource::Task(task_id));
        let process = self.processes
                          .get_mut(&pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        let process_was_exited = matches!(process.state, ProcessState::Exited(_));
        let task = process.tasks
                          .get_mut(&task_id)
                          .ok_or(ProcessError::TaskNotFound)?;
        let was_exited = matches!(task.state, ProcessTaskState::Exited(_));
        task.state = ProcessTaskState::Exited(exit_code);
        if !was_exited {
            process.exited_thread_ticks = process.exited_thread_ticks
                                                 .saturating_add(ticks);
            if task_id != process.leader_task_id {
                process.exited_member_task_ids
                       .push_back(task_id);
            }
        }
        if process.tasks
                  .values()
                  .all(|task| matches!(task.state, ProcessTaskState::Exited(_)))
        {
            process.state = ProcessState::Exited(exit_code);
        }
        let process_completed =
            !process_was_exited && matches!(process.state, ProcessState::Exited(_));
        if process_completed {
            let mut process_notifications =
                self.take_parent_death_notifications(ParentDeathSource::Process(pid));
            let mut notifications = notifications;
            notifications.append(&mut process_notifications);
            self.reparent_orphans(pid);
            return Ok(TaskExitResult { process_completed,
                                       parent_death_notifications : notifications });
        }
        Ok(TaskExitResult { process_completed,
                            parent_death_notifications : notifications })
    }

    /// 发布线程组退出请求。远端线程仍可能运行，最后一个线程报告退出后才能 wait。
    pub fn mark_process_exited(&mut self,
                               pid : ProcessId,
                               exit_code : TaskExitCode)
                               -> ProcessResult<Vec<ParentDeathNotification>> {
        // 父进程死亡（exit_group）时立即将子进程托孤给最近的 subreaper，
        // 没有则托孤给 init，匹配 Linux 的 getppid() 语义。
        // 必须在借用 self.process_mut(pid) 之前完成托孤。
        let sources = {
            let process = self.processes
                              .get(&pid)
                              .ok_or(ProcessError::ProcessNotFound)?;
            if matches!(process.state,
                        ProcessState::Exiting(_) | ProcessState::Exited(_))
            {
                return Ok(Vec::new());
            }
            process.tasks
                   .keys()
                   .copied()
                   .map(ParentDeathSource::Task)
                   .collect::<Vec<_>>()
        };
        let mut notifications = Vec::new();
        for source in sources {
            notifications.append(&mut self.take_parent_death_notifications(source));
        }
        notifications.append(&mut self.take_parent_death_notifications(ParentDeathSource::Process(pid)));
        self.reparent_orphans(pid);
        let process = self.process_mut(pid)
                          .ok_or(ProcessError::ProcessNotFound)?;
        process.state = ProcessState::Exiting(exit_code);
        // 运行中的同组线程不能在此处直接标记退出：父进程可能回收进程并销毁地址空间，
        // 而它们仍在远端 CPU 执行。每个线程在下一次 trap 边界观察到 Exiting，
        // 再通过 mark_task_exited 标记自身退出。
        if process.tasks
                  .values()
                  .all(|task| matches!(task.state, ProcessTaskState::Exited(_)))
        {
            process.state = ProcessState::Exited(exit_code);
        }
        Ok(notifications)
    }

    /// 仅回收已退出的非 leader 成员。leader 保留给父进程 wait。
    /// 在调度器锁内通过只读谓词确认 TCB 已切栈，尚未切完的成员留给下次回收。
    pub fn take_exited_member_tasks(&mut self, pid : ProcessId, can_reap : impl Fn(TaskId) -> bool) -> Option<Vec<TaskId>> {
        let process = self.process_mut(pid)?;
        let exited = core::mem::take(&mut process.exited_member_task_ids);
        let mut removed = Vec::new();
        for task_id in exited {
            if task_id != process.leader_task_id &&
               process.tasks
                      .get(&task_id)
                      .is_some_and(|task| matches!(task.state, ProcessTaskState::Exited(_)))
            {
                if can_reap(task_id) {
                    removed.push(task_id);
                } else {
                    process.exited_member_task_ids.push_back(task_id);
                }
            }
        }
        for &task_id in &removed {
            self.remove_member(pid, task_id)
                .expect("exited member selected from the locked process");
        }
        Some(removed)
    }
}
