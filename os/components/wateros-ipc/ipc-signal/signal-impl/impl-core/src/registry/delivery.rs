//! 发送时发布来源与待处理位，消费时按当下的掩码和处置决定效果。
//! 唤醒、用户拷贝和调度都留给持锁范围外的调用者。

use super::SignalRegistry;
use api_v0::*;

impl SignalRegistry {
    fn generation_delivery(&self, pid : usize, sig : usize) -> SignalResult<SignalDelivery> {
        if !valid_signal(sig) {
            return Err(SignalError::InvalidSignal);
        }
        if sig == SIGSTOP {
            return Ok(SignalDelivery::Stop);
        }
        let action = self.processes
                         .get(&pid)
                         .ok_or(SignalError::NoSuchProcess)?
                         .action(sig);
        // 默认忽略的信号（SIGCHLD/SIGURG/SIGWINCH）在被屏蔽并由 signalfd(2)/sigwait(2)
        // 消费时仍必须进入 pending。只有显式 SIG_IGN disposition 才能在生成时丢弃；
        // 普通默认忽略路径留到线程随后选择该 pending 信号交付时再处理。
        if action.is_ignore() {
            Ok(SignalDelivery::Ignored)
        } else if sig == SIGCONT {
            Ok(SignalDelivery::Continue)
        } else {
            Ok(SignalDelivery::Pending)
        }
    }

    /// 判断一个已经进入 pending 集的普通信号是否应打断 `task_id` 的阻塞等待。
    ///
    /// Linux ABI 要求默认忽略的 SIGCHLD/SIGURG/SIGWINCH 仍可在被屏蔽时由
    /// signalfd/sigwait 消费，但默认处置且未被同步等待时不能令 waitpid、futex 等
    /// 阻塞系统调用返回 EINTR。pending 与“中断睡眠”因此是两个不同的判断。
    fn pending_should_wake(&self, task_id : usize, sig : usize) -> bool {
        let Ok(thread) = self.thread(task_id) else {
            return false;
        };
        if thread.waiting_for
                 .is_some_and(|set| set.contains(sig))
        {
            return true;
        }
        if thread.mask
                 .contains(sig)
        {
            return false;
        }
        self.processes
            .get(&thread.pid)
            .is_some_and(|process| {
                let action = process.action(sig);
                !(action.is_default() && default_ignored(sig))
            })
    }

    /// `FLOW:` 向指定线程投递信号（`tkill` / `pthread_kill` 路径）。
    ///
    /// 线程定向信号只进入 `ThreadSignalState::pending`。结果中的 target 仅供锁外唤醒，
    /// 不是已经切换到该线程。
    pub fn send_thread(&mut self, task_id : usize, sig : usize) -> SignalResult<SignalDispatch> {
        self.send_thread_with_source(task_id,
                                     sig,
                                     PendingSignalSource::default())
    }

    pub fn send_thread_with_source(&mut self,
                                   task_id : usize,
                                   sig : usize,
                                   source : PendingSignalSource)
                                   -> SignalResult<SignalDispatch> {
        let pid = self.thread(task_id)?
                      .pid;
        match self.generation_delivery(pid, sig)? {
            SignalDelivery::Ignored => Ok(SignalDispatch::ignored()),
            SignalDelivery::Continue => {
                let action = self.processes
                                 .get(&pid)
                                 .ok_or(SignalError::NoSuchProcess)?
                                 .action(sig);
                if action.has_user_handler() {
                    self.thread_mut(task_id)?
                        .pending
                        .enqueue(sig, source);
                }
                Ok(SignalDispatch::continued(Some(task_id)))
            }
            SignalDelivery::Stop => Ok(SignalDispatch::stop(Some(task_id))),
            SignalDelivery::Pending => {
                let thread = self.thread_mut(task_id)?;
                thread.pending
                      .enqueue(sig, source);
                let should_wake = self.pending_should_wake(task_id, sig);
                Ok(SignalDispatch::pending(should_wake.then_some(task_id)))
            }
        }
    }

    /// 强制投递由当前线程同步异常产生的信号。
    ///
    /// Linux 对同步 fault 不允许通过阻塞或 `SIG_IGN` 跳过：这两种情况都恢复默认
    /// disposition、从线程 mask 中移除该信号，再把它放入线程 pending 集。
    pub fn force_thread_signal(&mut self,
                               task_id : usize,
                               sig : usize)
                               -> SignalResult<SignalDispatch> {
        self.force_thread_signal_with_source(task_id,
                                             sig,
                                             PendingSignalSource::default())
    }

    pub fn force_thread_signal_with_source(&mut self,
                                           task_id : usize,
                                           sig : usize,
                                           source : PendingSignalSource)
                                           -> SignalResult<SignalDispatch> {
        if !valid_signal(sig) {
            return Err(SignalError::InvalidSignal);
        }
        let thread = self.threads
                         .get(&task_id)
                         .ok_or(SignalError::NoSuchTask)?;
        let action = self.processes
                         .get(&thread.pid)
                         .ok_or(SignalError::NoSuchProcess)?
                         .action(sig);
        if thread.mask
                 .contains(sig) ||
           action.is_ignore()
        {
            self.processes
                .get_mut(&thread.pid)
                .ok_or(SignalError::NoSuchProcess)?
                .actions
                .lock()[sig - 1] = SignalAction::default_action();
            self.thread_mut(task_id)?
                .mask
                .remove(sig);
        }
        let target = self.thread_mut(task_id)?;
        target.pending
              .replace(sig, source);
        target.waiting_for = None;
        Ok(SignalDispatch::pending(Some(task_id)))
    }

    /// `FLOW:` 向进程投递信号（`kill` 路径）；选择最低未屏蔽 tid 或 `sigwait` 线程。
    ///
    /// 普通信号记录在进程共享 pending 中；选择的 task ID 只决定优先唤醒谁，真正消费者在
    /// 自己的安全点通过 [`Self::take_deliverable`] 决定。
    pub fn send_process(&mut self, pid : usize, sig : usize) -> SignalResult<SignalDispatch> {
        self.send_process_with_source(pid, sig, PendingSignalSource::default())
    }

    pub fn send_process_with_source(&mut self,
                                    pid : usize,
                                    sig : usize,
                                    source : PendingSignalSource)
                                    -> SignalResult<SignalDispatch> {
        let delivery = self.generation_delivery(pid, sig)?;
        if delivery == SignalDelivery::Ignored {
            return Ok(SignalDispatch::ignored());
        }
        let target = self.threads
                         .iter()
                         .filter(|(_, thread)| {
                             thread.pid == pid &&
                             (matches!(delivery,
                                       SignalDelivery::Stop | SignalDelivery::Continue) ||
                              !thread.mask
                                     .contains(sig) ||
                              thread.waiting_for
                                    .is_some_and(|set| set.contains(sig)))
                         })
                         .min_by_key(|(_, thread)| thread.tid)
                         .map(|(task_id, _)| *task_id);
        if delivery == SignalDelivery::Continue {
            let action = self.processes
                             .get(&pid)
                             .ok_or(SignalError::NoSuchProcess)?
                             .action(sig);
            if action.has_user_handler() {
                self.processes
                    .get_mut(&pid)
                    .ok_or(SignalError::NoSuchProcess)?
                    .pending
                    .enqueue(sig, source);
            }
            return Ok(SignalDispatch::continued(target));
        }
        if delivery == SignalDelivery::Stop {
            return Ok(SignalDispatch::stop(target));
        }
        self.processes
            .get_mut(&pid)
            .ok_or(SignalError::NoSuchProcess)?
            .pending
            .enqueue(sig, source);
        let wake_target = self.threads
                              .iter()
                              .filter(|(_, thread)| thread.pid == pid)
                              .find_map(|(task_id, _)| {
                                  self.pending_should_wake(*task_id, sig)
                                      .then_some(*task_id)
                              });
        Ok(SignalDispatch::pending(wake_target))
    }

    /// 返回线程 pending 与进程 pending 的并集。
    pub fn pending(&self, task_id : usize) -> SignalResult<SignalSet> {
        let thread = self.thread(task_id)?;
        let process = self.processes
                          .get(&thread.pid)
                          .ok_or(SignalError::NoSuchProcess)?;
        Ok(thread.pending
                 .bits()
                 .union(process.pending
                               .bits()))
    }

    /// 按信号投递时相同的处置、掩码与同步等待规则复查，保留原 pending。
    /// 可从 scheduler 的入队临界区调用，不执行调度或访问用户内存。
    pub fn has_interrupting_signal(&self, task_id : usize) -> SignalResult<bool> {
        let mut pending = self.pending(task_id)?;
        while let Some(sig) = pending.first_signal() {
            if self.pending_should_wake(task_id, sig) {
                return Ok(true);
            }
            pending.remove(sig);
        }
        Ok(false)
    }

    /// 是否存在未被掩码阻塞的可交付信号。
    pub fn has_deliverable(&self, task_id : usize) -> SignalResult<bool> {
        let thread = self.thread(task_id)?;
        let process = self.processes
                          .get(&thread.pid)
                          .ok_or(SignalError::NoSuchProcess)?;
        Ok(!thread.pending
                  .bits()
                  .union(process.pending
                                .bits())
                  .difference(thread.mask)
                  .is_empty())
    }

    /// 停止态线程仍必须能消费 SIGKILL；其它 pending 保持到 SIGCONT 之后。
    pub fn take_sigkill(&mut self, task_id : usize) -> bool {
        let Some(thread) = self.threads
                               .get_mut(&task_id)
        else {
            return false;
        };
        if thread.pending
                 .bits()
                 .contains(SIGKILL)
        {
            thread.pending
                  .take(SIGKILL);
        } else {
            let Some(process) = self.processes
                                    .get_mut(&thread.pid)
            else {
                return false;
            };
            if !process.pending
                       .bits()
                       .contains(SIGKILL)
            {
                return false;
            }
            process.pending
                   .take(SIGKILL);
        }
        thread.temporary_restore_mask = None;
        thread.waiting_for = None;
        true
    }

    /// 从 pending 中取出 `wait_set` 内第一个信号（`sigwait`）。
    pub fn take_pending(&mut self, task_id : usize, wait_set : SignalSet) -> Option<usize> {
        self.take_pending_record(task_id, wait_set)
            .map(|record| record.signal)
    }

    /// 取出一个 pending 信号并保留其线程/进程归属，供可回滚读取使用。
    pub fn take_pending_record(&mut self,
                               task_id : usize,
                               wait_set : SignalSet)
                               -> Option<TakenPendingSignal> {
        let thread = self.threads
                         .get_mut(&task_id)?;
        if let Some(signal) = thread.pending
                                    .bits()
                                    .intersection(wait_set)
                                    .first_signal()
        {
            return Some(TakenPendingSignal { signal,
                                             scope : PendingSignalScope::Thread,
                                             source : thread.pending
                                                            .take(signal) });
        }
        let process = self.processes
                          .get_mut(&thread.pid)?;
        let signal = process.pending
                            .bits()
                            .intersection(wait_set)
                            .first_signal()?;
        Some(TakenPendingSignal { signal,
                                  scope : PendingSignalScope::Process,
                                  source : process.pending
                                                  .take(signal) })
    }

    /// 恢复尚未提交的记录。读取期间改成 SIG_IGN 的信号不能重新进入 pending。
    pub fn restore_pending_record(&mut self,
                                  task_id : usize,
                                  record : TakenPendingSignal)
                                  -> SignalResult<()> {
        if !valid_signal(record.signal) {
            return Err(SignalError::InvalidSignal);
        }
        let thread = self.threads
                         .get_mut(&task_id)
                         .ok_or(SignalError::NoSuchTask)?;
        let process = self.processes
                          .get_mut(&thread.pid)
                          .ok_or(SignalError::NoSuchProcess)?;
        if process.action(record.signal)
                  .is_ignore()
        {
            return Ok(());
        }
        let pending = match record.scope {
            PendingSignalScope::Thread => &mut thread.pending,
            PendingSignalScope::Process => &mut process.pending,
        };
        pending.replace(record.signal, record.source);
        Ok(())
    }

    /// `FLOW:` 在目标线程安全点取出最低编号可交付信号，并按**当前** disposition 决定效果。
    ///
    /// `INVARIANT:` 初次投递到最终交付之间，mask 与 `sigaction` 可能改变，所以不能在
    /// `send_*` 时提前固定 handler/终止语义。忽略信号会递归跳过，直到得到有效效果或无信号。
    pub fn take_deliverable(&mut self, task_id : usize) -> Option<SignalEffect> {
        let thread = self.threads
                         .get_mut(&task_id)?;
        let process = self.processes
                          .get_mut(&thread.pid)?;
        let deliverable = thread.pending
                                .bits()
                                .union(process.pending
                                              .bits())
                                .difference(thread.mask);
        let sig = deliverable.first_signal()?;
        let action = process.action(sig);
        let (scope, source) = if thread.pending
                                       .bits()
                                       .contains(sig)
        {
            (PendingSignalScope::Thread,
             thread.pending
                   .take(sig))
        } else {
            (PendingSignalScope::Process,
             process.pending
                    .take(sig))
        };
        let delivery_mask = thread.mask;
        let previous_mask = thread.temporary_restore_mask
                                  .unwrap_or(delivery_mask);
        if sig == SIGKILL || action.is_default() && default_terminates(sig) {
            thread.temporary_restore_mask = None;
            thread.waiting_for = None;
            return Some(SignalEffect::Terminate { signal : sig });
        }
        if action.is_default() && default_stops(sig) {
            thread.mask = previous_mask;
            thread.temporary_restore_mask = None;
            thread.waiting_for = None;
            return Some(SignalEffect::Stop { signal : sig });
        }
        if sig == SIGCONT && !action.has_user_handler() {
            thread.mask = previous_mask;
            thread.temporary_restore_mask = None;
            thread.waiting_for = None;
            return Some(SignalEffect::Continue { signal : sig });
        }
        if action.is_ignore() || action.is_default() {
            let next = self.take_deliverable(task_id);
            if next.is_none() {
                let _ = self.end_sigsuspend(task_id);
            }
            return next;
        }
        let mut handler_mask = delivery_mask.union(action.mask);
        if action.flags & SA_NODEFER == 0 {
            handler_mask.insert(sig);
        }
        thread.mask = handler_mask;
        thread.temporary_restore_mask = None;
        thread.waiting_for = None;
        if action.flags & SA_RESETHAND != 0 {
            process.actions
                   .lock()[sig - 1] = SignalAction::default_action();
        }
        Some(SignalEffect::Handler(PendingSignal { signal : sig,
                                                   scope,
                                                   source,
                                                   action,
                                                   previous_mask }))
    }
}
