//! 条件等待、超时、唤醒及队列迁移。
//!
//! 条件复查与登记 waiter 必须处于同一调度器临界区。一般唤醒可触发本核调度，
//! 硬中断或持锁的通知回调须走 deferred 入口，仅发送 IPI。

use alloc::vec::Vec;
use arch::cpu;
use debug::DebugEventKind;
use task_api::{TaskId, TaskTick, TaskWaitResult, TaskWaitTarget, WaitQueueId};

use crate::dispatch::finish_wait_after_switch;
use crate::{
    dispatch_reschedules, record_task_event, with_ready_queues, with_scheduler, InterruptGuard,
    NO_CURRENT_TASK,
};

/// 显式等待队列 requeue 的实际结果。
///
/// `changed` 只能回答 syscall 返回值，不能让 futex 等上层同步自己的 waiter
/// 侧表；因此同时保留经 scheduler 状态校验后真正被唤醒和迁移的任务 ID。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitQueueRequeueResult {
    /// 被直接唤醒并重新放入就绪队列的任务。
    pub woken : Vec<TaskId>,
    /// 从一个等待队列迁移到另一个队列、尚未唤醒的任务。
    pub moved : Vec<TaskId>,
}

impl WaitQueueRequeueResult {
    #[inline]
    pub fn changed(&self) -> usize {
        self.woken
            .len()
            .saturating_add(self.moved.len())
    }
}

/// None 表示无限等待。零超时优先返回，不调用条件闭包。
/// condition 在调度器锁内执行，不能调度、阻塞或再次获取调度器锁。
fn wait_if(target : TaskWaitTarget,
           timeout : Option<TaskTick>,
           condition : impl FnOnce() -> bool)
           -> TaskWaitResult {
    if timeout == Some(0) {
        return TaskWaitResult::TimedOut;
    }
    let guard = InterruptGuard::new();
    let cpu_id = cpu::current_cpu_id();
    let scheduled = with_scheduler(|scheduler| {
        // 若把复查移到锁外，远端唤醒可能发生在复查和登记之间。
        if !condition() {
            return None;
        }
        let pair = scheduler.schedule_wait(target, timeout, cpu_id);
        Some((pair, scheduler.take_remote_reschedules(cpu_id)))
    });
    let Some((pair, targets)) = scheduled else {
        return TaskWaitResult::Woken;
    };
    dispatch_reschedules(targets, cpu_id);
    finish_wait_after_switch(guard, pair)
}

/// 等待目标事件，允许中断且不设超时。
pub fn wait_current(target : TaskWaitTarget) -> TaskWaitResult { wait_if(target, None, || true) }

/// 在锁内复查条件。条件不成立时直接返回 Woken，不登记等待。
pub fn wait_current_while(target : TaskWaitTarget,
                          condition : impl FnOnce() -> bool)
                          -> TaskWaitResult {
    wait_if(target, None, condition)
}

/// 最多等待 timeout_ticks 个调度 tick。零超时直接返回 TimedOut。
pub fn wait_current_timeout(target : TaskWaitTarget, timeout_ticks : TaskTick) -> TaskWaitResult {
    wait_if(target, Some(timeout_ticks), || true)
}

/// 在锁内复查条件后等待。零超时直接返回 TimedOut，不调用条件闭包。
pub fn wait_current_timeout_while(target : TaskWaitTarget,
                                  timeout_ticks : TaskTick,
                                  condition : impl FnOnce() -> bool)
                                  -> TaskWaitResult {
    wait_if(target, Some(timeout_ticks), condition)
}

/// 在指定等待队列上无限期阻塞（语法糖）。
pub fn wait_current_on(wait_queue_id : WaitQueueId) -> TaskWaitResult {
    wait_current(TaskWaitTarget::WaitQueue(wait_queue_id))
}

/// 在指定等待队列上带超时等待（语法糖）。
pub fn wait_current_on_timeout(wait_queue_id : WaitQueueId,
                               timeout_ticks : TaskTick)
                               -> TaskWaitResult {
    wait_current_timeout(TaskWaitTarget::WaitQueue(wait_queue_id),
                         timeout_ticks)
}

/// 等待目标任务退出（语法糖）。
pub fn wait_for_task_exit(task_id : TaskId) -> TaskWaitResult {
    wait_current(TaskWaitTarget::TaskExit(task_id))
}

/// 等待目标任务退出，带超时（语法糖）。
pub fn wait_for_task_exit_timeout(task_id : TaskId, timeout_ticks : TaskTick) -> TaskWaitResult {
    wait_current_timeout(TaskWaitTarget::TaskExit(task_id),
                         timeout_ticks)
}

/// 若任务处于可唤醒队列则移回就绪队列并返回 `true`。
pub fn wake_task(task_id : TaskId) -> bool {
    let woken = with_ready_queues(|scheduler, _| scheduler.wake_task(task_id));
    if woken {
        record_task_event(DebugEventKind::TaskWake, task_id, [0,
                                                              0,
                                                              0]);
    }
    woken
}

/// 将仍在等待的任务移出等待和超时队列，以 Interrupted 结果唤醒。
pub fn interrupt_task(task_id : TaskId) -> bool {
    let interrupted = with_ready_queues(|scheduler, _| scheduler.interrupt_task(task_id));
    if interrupted {
        record_task_event(DebugEventKind::TaskWake, task_id, [1,
                                                              0,
                                                              0]);
    }
    interrupted
}

/// 按调度器的父 TaskId 唤醒等待者。可消费的子进程由进程表判定。
pub fn wake_child_exit_waiters(parent_id : TaskId) {
    with_ready_queues(|scheduler, _| scheduler.wake_child_exit_waiters(parent_id));
}

/// 分配新的显式等待队列编号，并记录静态诊断标签。
pub fn allocate_wait_queue(name : &'static str) -> WaitQueueId {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.allocate_wait_queue(name))
}

/// 返回等待队列的诊断标签。
pub fn wait_queue_name(wait_queue_id : WaitQueueId) -> Option<&'static str> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.wait_queue_name(wait_queue_id))
}

/// 当显式等待队列为空时释放其编号。
pub fn try_release_wait_queue(wait_queue_id : WaitQueueId) -> bool {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.try_release_wait_queue(wait_queue_id))
}

/// 从显式等待队列头部唤醒一个任务。
pub fn wake_one_in_wait_queue(wait_queue_id : WaitQueueId) -> Option<TaskId> {
    let woken = with_ready_queues(|scheduler, _| scheduler.wake_one_in_wait_queue(wait_queue_id));
    if let Some(task_id) = woken {
        record_task_event(DebugEventKind::TaskWake,
                          task_id,
                          [wait_queue_id as u64,
                           0,
                           0]);
    }
    woken
}

/// 清空指定显式等待队列并将其中任务全部置为就绪。
pub fn wake_all_in_wait_queue(wait_queue_id : WaitQueueId) -> usize {
    let count = with_ready_queues(|scheduler, _| scheduler.wake_all_in_wait_queue(wait_queue_id));
    if count != 0 {
        record_task_event(DebugEventKind::TaskWake,
                          NO_CURRENT_TASK,
                          [wait_queue_id as u64,
                           count as u64,
                           0]);
    }
    count
}

/// 唤醒一个等待者，但只发送重调度 IPI，不在调用者的栈上同步切换任务。
///
/// 硬 IRQ 和持有上层锁的通知回调使用此入口。调用者若仍持有自旋锁，必须
/// 保持本地中断关闭直到释放锁；本核重调度与远端一样由后续 IPI/timer 处理。
pub fn wake_one_in_wait_queue_deferred(wait_queue_id : WaitQueueId) -> Option<TaskId> {
    let (woken, targets) = {
        let _guard = InterruptGuard::new();
        with_scheduler(|scheduler| {
            let woken = scheduler.wake_one_in_wait_queue(wait_queue_id);
            let targets = scheduler.take_pending_reschedule_cpus();
            (woken, targets)
        })
    };
    if !targets.is_empty() {
        // 此入口可从硬 IRQ 调用，失败路径不能进入可能持锁的日志后端。
        // need_resched 会保留，timer 路径会再次检查，不丢失已就绪任务。
        let _ = platform::smp::send_ipi(targets,
                                        platform::smp::IpiKind::Reschedule);
    }
    woken
}

/// 从一个显式等待队列唤醒部分任务，并把其余等待者迁移到另一个等待队列。
pub fn requeue_wait_queue(from_wait_queue_id : WaitQueueId,
                          to_wait_queue_id : WaitQueueId,
                          wake_count : usize,
                          requeue_count : usize)
                          -> usize {
    with_ready_queues(|scheduler, _| {
        scheduler.requeue_wait_queue(from_wait_queue_id,
                                     to_wait_queue_id,
                                     wake_count,
                                     requeue_count)
    })
}

/// 与 [`requeue_wait_queue`] 相同，但返回实际被唤醒和迁移的任务 ID。
///
/// 该接口供 futex 等维护额外 waiter 元数据的子系统使用；结果在 scheduler
/// 锁内确定，调用方不能靠锁外扫描重建它。
pub fn requeue_wait_queue_detailed(from_wait_queue_id : WaitQueueId,
                                   to_wait_queue_id : WaitQueueId,
                                   wake_count : usize,
                                   requeue_count : usize)
                                   -> WaitQueueRequeueResult {
    with_ready_queues(|scheduler, _| {
        scheduler.requeue_wait_queue_detailed(from_wait_queue_id,
                                              to_wait_queue_id,
                                              wake_count,
                                              requeue_count)
    })
}

/// 在同一个 scheduler 临界区内复查条件并执行等待队列迁移。
pub fn requeue_wait_queue_while(from_wait_queue_id : WaitQueueId,
                                to_wait_queue_id : WaitQueueId,
                                wake_count : usize,
                                requeue_count : usize,
                                condition : impl FnOnce() -> bool)
                                -> Option<usize> {
    with_ready_queues(|scheduler, _| {
        scheduler.requeue_wait_queue_while(from_wait_queue_id,
                                           to_wait_queue_id,
                                           wake_count,
                                           requeue_count,
                                           condition)
    })
}

/// 在 scheduler 临界区复查条件，并返回详细 requeue 结果。
pub fn requeue_wait_queue_detailed_while(from_wait_queue_id : WaitQueueId,
                                         to_wait_queue_id : WaitQueueId,
                                         wake_count : usize,
                                         requeue_count : usize,
                                         condition : impl FnOnce() -> bool)
                                         -> Option<WaitQueueRequeueResult> {
    with_ready_queues(|scheduler, _| {
        scheduler.requeue_wait_queue_detailed_while(from_wait_queue_id,
                                                    to_wait_queue_id,
                                                    wake_count,
                                                    requeue_count,
                                                    condition)
    })
}
