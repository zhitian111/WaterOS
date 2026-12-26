//! 每线程的信号栈与临时掩码，进程共享的处置表。两者都由 registry 锁保护。

use super::SignalRegistry;
use api_v0::*;

impl SignalRegistry {
    pub fn alternate_stack(&self, task_id : usize) -> SignalResult<AlternateSignalStack> {
        Ok(self.thread(task_id)?
               .alternate_stack)
    }

    pub fn replace_alternate_stack(&mut self,
                                   task_id : usize,
                                   replacement : AlternateSignalStack)
                                   -> SignalResult<AlternateSignalStack> {
        let thread = self.thread_mut(task_id)?;
        if thread.alternate_stack
                 .active_frames !=
           0
        {
            return Err(SignalError::AlternateStackActive);
        }
        let old = thread.alternate_stack;
        thread.alternate_stack = replacement;
        Ok(old)
    }

    pub fn enter_signal_frame(&mut self,
                              task_id : usize,
                              on_alternate_stack : bool)
                              -> SignalResult<()> {
        if on_alternate_stack {
            let stack = &mut self.thread_mut(task_id)?
                                 .alternate_stack;
            stack.active_frames = stack.active_frames
                                       .saturating_add(1);
        }
        Ok(())
    }

    pub fn leave_signal_frame(&mut self,
                              task_id : usize,
                              on_alternate_stack : bool)
                              -> SignalResult<()> {
        if on_alternate_stack {
            let stack = &mut self.thread_mut(task_id)?
                                 .alternate_stack;
            stack.active_frames = stack.active_frames
                                       .saturating_sub(1);
        }
        Ok(())
    }

    /// 查询进程级 disposition（`rt_sigaction` GET）。
    pub fn get_action(&self, task_id : usize, sig : usize) -> SignalResult<SignalAction> {
        if !valid_signal(sig) {
            return Err(SignalError::InvalidSignal);
        }
        let pid = self.thread(task_id)?
                      .pid;
        Ok(self.processes
               .get(&pid)
               .ok_or(SignalError::NoSuchProcess)?
               .action(sig))
    }

    /// 设置进程级 disposition（`rt_sigaction` SET）；ignore 时清除相关 pending。
    pub fn set_action(&mut self,
                      task_id : usize,
                      sig : usize,
                      mut action : SignalAction)
                      -> SignalResult<SignalAction> {
        if !valid_signal(sig) || immutable_signal(sig) {
            return Err(SignalError::InvalidSignal);
        }
        let pid = self.thread(task_id)?
                      .pid;
        action.mask
              .remove(SIGKILL);
        action.mask
              .remove(SIGSTOP);
        let process = self.processes
                          .get_mut(&pid)
                          .ok_or(SignalError::NoSuchProcess)?;
        let old = core::mem::replace(&mut process.actions
                                                 .lock()[sig - 1],
                                     action);
        if action.is_ignore() {
            process.pending
                   .take(sig);
            for thread in self.threads
                              .values_mut()
                              .filter(|thread| thread.pid == pid)
            {
                thread.pending
                      .take(sig);
            }
        }
        Ok(old)
    }

    #[cfg(test)]
    pub(super) fn current_mask(&self, task_id : usize) -> SignalResult<SignalSet> {
        Ok(self.thread(task_id)?
               .mask)
    }

    /// 直接替换线程阻塞掩码（`SIG_SETMASK` 语义）。
    pub fn replace_mask(&mut self, task_id : usize, mut mask : SignalSet) -> SignalResult<()> {
        mask.remove(SIGKILL);
        mask.remove(SIGSTOP);
        self.thread_mut(task_id)?
            .mask = mask;
        Ok(())
    }

    /// `sigsuspend` 进入：保存原掩码并安装临时掩码。
    pub fn begin_sigsuspend(&mut self,
                            task_id : usize,
                            mut temporary_mask : SignalSet)
                            -> SignalResult<()> {
        temporary_mask.remove(SIGKILL);
        temporary_mask.remove(SIGSTOP);
        let thread = self.thread_mut(task_id)?;
        if thread.temporary_restore_mask
                 .is_some()
        {
            return Err(SignalError::InvalidHow);
        }
        thread.temporary_restore_mask = Some(thread.mask);
        thread.mask = temporary_mask;
        Ok(())
    }

    /// `sigsuspend` 退出：恢复原掩码。
    pub fn end_sigsuspend(&mut self, task_id : usize) -> SignalResult<()> {
        let thread = self.thread_mut(task_id)?;
        if let Some(restore) = thread.temporary_restore_mask
                                     .take()
        {
            thread.mask = restore;
        }
        Ok(())
    }

    /// `ppoll` / `pselect6`：在阻塞等待期间临时替换线程信号掩码。
    pub fn begin_poll_sigmask(&mut self,
                              task_id : usize,
                              mut temporary_mask : SignalSet)
                              -> SignalResult<()> {
        temporary_mask.remove(SIGKILL);
        temporary_mask.remove(SIGSTOP);
        let thread = self.thread_mut(task_id)?;
        if thread.temporary_restore_mask
                 .is_some()
        {
            return Err(SignalError::InvalidHow);
        }
        thread.temporary_restore_mask = Some(thread.mask);
        thread.mask = temporary_mask;
        Ok(())
    }

    pub fn end_poll_sigmask(&mut self, task_id : usize) -> SignalResult<()> {
        let thread = self.thread_mut(task_id)?;
        if let Some(restore) = thread.temporary_restore_mask
                                     .take()
        {
            thread.mask = restore;
        }
        Ok(())
    }

    /// `sigwait` 进入：登记等待信号集。
    pub fn begin_signal_wait(&mut self, task_id : usize, wait_set : SignalSet) -> SignalResult<()> {
        self.thread_mut(task_id)?
            .waiting_for = Some(wait_set);
        Ok(())
    }

    /// `sigwait` 退出：清除等待集。
    pub fn end_signal_wait(&mut self, task_id : usize) -> SignalResult<()> {
        self.thread_mut(task_id)?
            .waiting_for = None;
        Ok(())
    }

    /// 按 `how` 更新线程阻塞掩码（`rt_sigprocmask`）。
    pub fn update_mask(&mut self,
                       task_id : usize,
                       how : usize,
                       set : Option<SignalSet>)
                       -> SignalResult<SignalSet> {
        let thread = self.thread_mut(task_id)?;
        let old = thread.mask;
        let Some(mut set) = set else {
            return Ok(old);
        };
        set.remove(SIGKILL);
        set.remove(SIGSTOP);
        thread.mask = match how {
            SIG_BLOCK => thread.mask
                               .union(set),
            SIG_UNBLOCK => thread.mask
                                 .difference(set),
            SIG_SETMASK => set,
            _ => return Err(SignalError::InvalidHow),
        };
        Ok(old)
    }
}
