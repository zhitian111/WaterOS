//! 进程、线程信号状态的生命周期与投递逻辑。
//!
//! `ARCH:` 本文件只变更信号状态并产生 `SignalDispatch` / `SignalEffect`，不执行 scheduler
//! 或用户态 signal frame 副作用；调用方必须在 registry 锁外落实这些结果。

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use alloc::sync::Arc;
use api_v0::*;

use crate::state::{ProcessSignalState, RealDeadlineEntry, ThreadSignalState};

/// 跨进程 clone 的信号继承。pending、计时器与线程 mask 永不通过此策略共享。
#[derive(Clone, Copy, Default)]
pub struct ForkSignalPolicy {
    pub share_handlers : bool,
    pub clear_handlers : bool,
    pub clear_alt_stack : bool,
}

/// `DATA:` 全局信号注册表：按 PID 存进程共享状态，按 WaterOS task ID 存线程私有状态。
///
/// `INVARIANT:` `threads` 中每个条目的 `pid` 都应存在于 `processes`。`real_deadlines`
/// 可包含已失效的旧项，消费时依靠 generation 与实际 deadline 过滤。
#[derive(Default)]
pub struct SignalRegistry {
    /// disposition、进程 pending 及所有进程级 timer。
    pub(super) processes : BTreeMap<usize, ProcessSignalState>,
    /// mask、线程 pending、临时等待状态和备用信号栈；key 不是 Linux tid。
    pub(super) threads : BTreeMap<usize, ThreadSignalState>,
    /// `ITIMER_REAL` 的 deadline 索引，避免每个 tick 扫描所有进程。
    pub(super) real_deadlines : BTreeMap<u128, Vec<RealDeadlineEntry>>,
}

/// exec 必须先分离共享表，再恢复用户安装的处理器，保留 SIG_IGN。
fn reset_handlers(process : &mut ProcessSignalState) {
    let mut actions = *process.actions.lock();
    for action in &mut actions {
        if action.has_user_handler() {
            *action = SignalAction::default_action();
        }
    }
    process.actions = Arc::new(spin::Mutex::new(actions));
}

impl SignalRegistry {
    /// 创建空注册表。
    pub const fn new() -> Self {
        Self { processes : BTreeMap::new(),
               threads : BTreeMap::new(),
               real_deadlines : BTreeMap::new() }
    }

    pub fn register_process(&mut self, pid : usize, task_id : usize, tid : usize) {
        self.processes
            .entry(pid)
            .or_insert_with(ProcessSignalState::new);
        self.threads
            .entry(task_id)
            .or_insert_with(|| ThreadSignalState::new(pid, tid, SignalSet::empty()));
    }

    pub fn has_thread(&self, task_id : usize) -> bool {
        self.threads
            .contains_key(&task_id)
    }

    /// `FLOW:` `fork` 只继承 disposition、调用线程 mask 和备用栈，不继承 pending/timer。
    pub fn fork_process(&mut self,
                        parent_task_id : usize,
                        child_pid : usize,
                        child_task_id : usize,
                        child_tid : usize,
                        policy : ForkSignalPolicy)
                        -> SignalResult<()> {
        let parent_thread = self.threads
                                 .get(&parent_task_id)
                                 .ok_or(SignalError::NoSuchTask)?;
        let parent = self.processes
                         .get(&parent_thread.pid)
                         .ok_or(SignalError::NoSuchProcess)?;
        let mut child = ProcessSignalState::new();
        if policy.share_handlers {
            child.actions = parent.actions.clone();
        } else {
            *child.actions.lock() = *parent.actions.lock();
            if policy.clear_handlers {
                reset_handlers(&mut child);
            }
        }
        self.processes
            .insert(child_pid, child);
        self.threads
            .insert(child_task_id, {
                let mut child_thread =
                    ThreadSignalState::new(child_pid, child_tid, parent_thread.mask);
                if !policy.clear_alt_stack {
                    child_thread.alternate_stack = parent_thread.alternate_stack;
                }
                child_thread
            });
        Ok(())
    }

    /// 在同进程内注册新线程（`clone` CLONE_THREAD 路径）。
    pub fn register_thread(&mut self,
                           parent_task_id : usize,
                           task_id : usize,
                           tid : usize)
                           -> SignalResult<()> {
        let parent = self.threads
                          .get(&parent_task_id)
                          .ok_or(SignalError::NoSuchTask)?;
        self.threads
            .insert(task_id,
                    ThreadSignalState::new(parent.pid, tid, parent.mask));
        Ok(())
    }

    /// `FLOW:` `execve` 重置用户 handler 与调用线程备用栈，清除 POSIX timer。
    ///
    /// 忽略 disposition、pending 以及 interval timer 保持不变；其余线程应由 facade 先删除。
    pub fn exec_process(&mut self, task_id : usize) -> SignalResult<()> {
        let pid = self.thread(task_id)?
                      .pid;
        self.thread_mut(task_id)?
            .alternate_stack = AlternateSignalStack::default();
        let process = self.processes
                          .get_mut(&pid)
                          .ok_or(SignalError::NoSuchProcess)?;
        reset_handlers(process);
        process.posix_timers
               .clear();
        process.next_posix_timer_id = 0;
        Ok(())
    }

    /// 移除线程表项（不级联删除空进程）。
    pub fn drop_thread(&mut self, task_id : usize) {
        self.threads
            .remove(&task_id);
    }

    /// 移除线程；若进程已无其它线程则删除进程状态。
    pub fn drop_thread_and_empty_process(&mut self, task_id : usize) {
        let Some(thread) = self.threads
                               .remove(&task_id)
        else {
            return;
        };
        if !self.threads
                .values()
                .any(|other| other.pid == thread.pid)
        {
            self.processes
                .remove(&thread.pid);
        }
    }

    /// 强制删除进程及其全部线程状态。
    pub fn drop_process(&mut self, pid : usize) {
        self.processes
            .remove(&pid);
        self.threads
            .retain(|_, thread| thread.pid != pid);
    }

    fn thread(&self, task_id : usize) -> SignalResult<&ThreadSignalState> {
        self.threads
            .get(&task_id)
            .ok_or(SignalError::NoSuchTask)
    }

    fn thread_mut(&mut self, task_id : usize) -> SignalResult<&mut ThreadSignalState> {
        self.threads
            .get_mut(&task_id)
            .ok_or(SignalError::NoSuchTask)
    }
}

mod actions;
mod delivery;
#[cfg(test)]
mod tests;
