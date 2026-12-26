//! IPC 等待入口。signal 先发布 pending，再在释放信号锁后进入 scheduler。
//! scheduler 临界区内复查 pending 可覆盖信号早于阻塞登记的情况。

use super::{TaskId, TaskTick, TaskWaitResult, TaskWaitTarget};

/// 没有对象队列的阻塞重试使用有界睡眠，超时只代表本次睡眠结束。
pub fn sleep_interruptible_for_ticks(task : TaskId, ticks : TaskTick) -> TaskWaitResult {
    wait(TaskWaitTarget::Manual,
         Some(task),
         Some(ticks),
         || true)
}

fn pending(task : Option<TaskId>) -> bool {
    #[cfg(feature = "signal")]
    {
        task.is_some_and(|id| signal::has_interrupting_signal(id).unwrap_or(false))
    }
    #[cfg(not(feature = "signal"))]
    {
        let _ = task;
        false
    }
}

pub(super) fn wait(target : TaskWaitTarget,
                   task : Option<TaskId>,
                   timeout : Option<TaskTick>,
                   condition : impl FnOnce() -> bool)
                   -> TaskWaitResult {
    if timeout == Some(0) {
        return TaskWaitResult::TimedOut;
    }
    let mut interrupted = false;
    let should_block = || {
        if !condition() {
            return false;
        }
        // 对象锁在 condition 返回时已经释放。这里只查询信号表，不回调 scheduler。
        interrupted = pending(task);
        !interrupted
    };
    let result = match timeout {
        Some(ticks) => wateros_task::wait_on_while_for_ticks(target, ticks, should_block),
        None => wateros_task::wait_on_while(target, should_block),
    };
    if interrupted {
        TaskWaitResult::Interrupted
    } else {
        result
    }
}
