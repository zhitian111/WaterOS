//! 当前 CPU 的调度决策与上下文切换。
//!
//! 调度器锁在调用 __switch 前释放。旧任务保存完上下文前，本地中断保持关闭，
//! 且不能在其它 CPU 上激活或回收旧任务。首次进入的任务由 runtime 完成切换。

use arch::cpu::{self, current_cpu_id};
use arch::task::ActiveArchTaskContext as TaskContext;
use base::cpu::{CpuId, CpuMask};
use core::sync::atomic::{AtomicUsize, Ordering};
use debug::DebugEventKind;
use task_api::{TaskExitCode, TaskTick, TaskWaitResult, TaskWaitTarget};

use crate::{
    dispatch_reschedules, publish_schedule_reason, record_task_event, with_scheduler,
    InterruptGuard, ScheduleReason, SwitchPair, CURRENT_TASK_IDS, CURRENT_TICK,
};

// 调度器已选定新任务但尚未切栈时，旧 CPU 仍可能使用老页表。每个 CPU 在
// 本地关中断的切换区间只挂起一次 leave。恢复后按实际 CPU 提交，不能用旧栈上的 CPU 号。
static LEAVING_ASPACE : [AtomicUsize; crate::MAX_CPUS] =
    [const { AtomicUsize::new(0) }; crate::MAX_CPUS];

pub(super) fn defer_aspace_leave(handle : usize, cpu_id : CpuId) {
    LEAVING_ASPACE[cpu_id.raw()].store(handle, Ordering::Release);
}

pub(super) fn finish_aspace_leave(cpu_id : CpuId) {
    let handle = LEAVING_ASPACE[cpu_id.raw()].swap(0, Ordering::AcqRel);
    mm_api::user_aspace_lifecycle::notify_aspace_cpu_leave(handle, cpu_id);
}

unsafe extern "C" {
    fn __switch(current_task_cx_ptr : *mut TaskContext, next_task_cx_ptr : *const TaskContext);
}

/// 唯一的 Rust 上下文切换出口。
#[inline(never)]
fn switch_and_unlock(guard : InterruptGuard, switch_pair : SwitchPair) {
    // `schedule` 已在锁内把 CPU 的 current-task cache 更新为 next。
    // 若此时先开中断，SSIP/Timer 可在真正 `__switch` 前打断旧任务：trap
    // 帧仍属于旧用户任务，scheduler 却会把它当成 next（常为 idle），造成
    // “返回用户态但 current 是非用户任务”的状态错配。
    //
    // 保持中断关闭直至寄存器/栈都切换完成。首次进入的任务运行时会自行开
    // 中断；已运行过的任务恢复到此函数时，再恢复它保存的原中断状态。
    let cpu_id = cpu::current_cpu_id();
    debug::record_event(cpu_id.raw(),
                        CURRENT_TICK.load(Ordering::Relaxed),
                        CURRENT_TASK_IDS[cpu_id.raw()].load(Ordering::Relaxed) as u64,
                        DebugEventKind::TaskSwitch,
                        0,
                        [switch_pair.0 as usize as u64,
                         switch_pair.1 as usize as u64,
                         0]);
    // SAFETY: 调度器已选定并校验两个上下文。守卫保证切栈完成前本地不会重入。
    unsafe {
        __switch(switch_pair.0, switch_pair.1);
    }
    publish_deferred(guard);
}

/// 首次进入任务时没有可返回的 switch_and_unlock 帧，runtime 从此入口提交退出和延迟激活。
pub fn enqueue_deferred_task() { publish_deferred(InterruptGuard::new()); }

fn publish_deferred(guard : InterruptGuard) {
    // __switch 恢复的是另一个任务上次切出的栈。该任务可能来自别核，栈上保存的
    // cpu_id 不能用来取本核刚切出任务的 deferred_ready。RV 的 tp 和 LA 的
    // CSR.CPUID 都属于正在执行的 CPU，必须在恢复后重新读取。
    let cpu_id = cpu::current_cpu_id();
    let targets = with_scheduler(|scheduler| {
        scheduler.finish_switch(cpu_id);
        scheduler.take_pending_reschedule_cpus()
    });
    finish_aspace_leave(cpu_id);
    guard.release();
    dispatch_reschedules(targets, cpu_id);
}

/// 从引导上下文切换到第一个被选中的任务。
pub fn run_first_task() -> ! {
    let guard = InterruptGuard::new();
    publish_schedule_reason(current_cpu_id(), 1);
    let switch_pair = with_scheduler(|scheduler| scheduler.prepare_first_switch(current_cpu_id()));
    switch_and_unlock(guard, switch_pair);
    panic!("run_first_task must not return");
}

/// 当前任务重新入就绪队列尾部并切换到下一个任务（若无其他就绪任务则可能不切）。
pub fn suspend_current_and_run_next() {
    let _guard = InterruptGuard::new();
    let cpu_id = cpu::current_cpu_id();
    publish_schedule_reason(cpu_id, 2);
    let (switch_pair, targets) = with_scheduler(|scheduler| {
        let switch_pair = scheduler.schedule(ScheduleReason::Yield, cpu_id);
        (switch_pair, scheduler.take_remote_reschedules(cpu_id))
    });
    dispatch_reschedules(targets, cpu_id);
    if let Some(switch_pair) = switch_pair {
        switch_and_unlock(_guard, switch_pair);
    }
}

/// 时钟 tick：推进调度器逻辑时间，并在需要时切换到下一任务。可能会唤醒其他 CPU 上睡眠的任务
#[inline(never)]
pub fn schedule_tick() {
    let guard = InterruptGuard::new();
    let cpu_id = cpu::current_cpu_id();
    publish_schedule_reason(cpu_id, 4);
    let (switch_pair, targets) = with_scheduler(|scheduler| {
        let mut switch_pair = scheduler.schedule(ScheduleReason::Tick, cpu_id);
        let mut targets = scheduler.take_pending_reschedule_cpus();
        targets.remove(cpu_id);
        // 远端发送者在触发 IPI 前会消费全局 pending 掩码，而 per-CPU 请求会一直保留到本 CPU 处理。
        // timer 路径仍需处理该请求，作为硬件 IPI 合并或延迟时的正确性回退。
        let local_requested = scheduler.take_need_resched(cpu_id);
        if switch_pair.is_none() && local_requested {
            switch_pair = scheduler.schedule(ScheduleReason::Reschedule, cpu_id);
        }
        (switch_pair, targets)
    });
    dispatch_reschedules(targets, cpu_id);
    if let Some(switch_pair) = switch_pair {
        switch_and_unlock(guard, switch_pair);
    }
}

/// 中断当前任务并切换到下一任务；若当前任务已被阻塞或退出则不切换。
pub fn schedule_reschedule() {
    let guard = InterruptGuard::new();
    let cpu_id = cpu::current_cpu_id();
    publish_schedule_reason(cpu_id, 3);
    let (switch_pair, targets) = with_scheduler(|scheduler| {
        // boot 代码仍运行在固件/早期内核栈上，此时 CPUState 只是逻辑上填入 idle 任务。
        // spawn 产生的本地 IPI 请求必须保持 pending，直到 run_first_task 完成真正的引导上下文切换。
        if scheduler.boot_context_active(cpu_id) {
            return (None, CpuMask::EMPTY);
        }
        let switch_pair = if scheduler.take_need_resched(cpu_id) {
            scheduler.schedule(ScheduleReason::Reschedule, cpu_id)
        } else {
            None
        };
        (switch_pair, scheduler.take_remote_reschedules(cpu_id))
    });
    dispatch_reschedules(targets, cpu_id);
    if let Some(switch_pair) = switch_pair {
        switch_and_unlock(guard, switch_pair);
    }
}

/// 以给定原因阻塞当前任务并切换出去。
pub fn block_current(reason : TaskWaitTarget) {
    let guard = InterruptGuard::new();
    let cpu_id = cpu::current_cpu_id();
    publish_schedule_reason(cpu_id, 5);
    let blocked_task = CURRENT_TASK_IDS[cpu_id.raw()].load(Ordering::Acquire);
    let (switch_pair, targets) = with_scheduler(|scheduler| {
        let switch_pair = scheduler.schedule(ScheduleReason::Block(reason), cpu_id);
        (switch_pair, scheduler.take_remote_reschedules(cpu_id))
    });
    dispatch_reschedules(targets, cpu_id);
    record_task_event(DebugEventKind::TaskBlock,
                      blocked_task,
                      [0, 0, 0]);
    if let Some(switch_pair) = switch_pair {
        switch_and_unlock(guard, switch_pair);
    }
}

/// 睡眠给定的调度 tick 数。零 tick 让出 CPU，提前唤醒时返回实际等待结果。
pub fn sleep_current_for_ticks(ticks : TaskTick) -> TaskWaitResult {
    let guard = InterruptGuard::new();
    let cpu_id = cpu::current_cpu_id();
    publish_schedule_reason(cpu_id, 6);
    let sleeping_task = CURRENT_TASK_IDS[cpu_id.raw()].load(Ordering::Acquire);
    let (switch_pair, targets) = with_scheduler(|scheduler| {
        let switch_pair = scheduler.schedule(ScheduleReason::Sleep(ticks), cpu_id);
        (switch_pair, scheduler.take_remote_reschedules(cpu_id))
    });
    dispatch_reschedules(targets, cpu_id);
    record_task_event(DebugEventKind::TaskBlock,
                      sleeping_task,
                      [ticks, 0, 0]);
    finish_wait_after_switch(guard, switch_pair)
}

/// 标记当前任务退出并切换到其他任务；不应返回到已退出任务。
pub fn exit_current(exit_code : TaskExitCode) -> ! {
    let guard = InterruptGuard::new();
    let cpu_id = cpu::current_cpu_id();
    publish_schedule_reason(cpu_id, 7);
    let exited_task = CURRENT_TASK_IDS[cpu_id.raw()].load(Ordering::Acquire);
    let (switch_pair, targets) = with_scheduler(|scheduler| {
        let switch_pair = scheduler.schedule(ScheduleReason::Exit(exit_code), cpu_id);
        (switch_pair, scheduler.take_remote_reschedules(cpu_id))
    });
    dispatch_reschedules(targets, cpu_id);
    record_task_event(DebugEventKind::TaskExit,
                      exited_task,
                      [exit_code as u64,
                       0,
                       0]);
    match switch_pair {
        Some(switch_pair) => {
            switch_and_unlock(guard, switch_pair);
            panic!("scheduler resumed an exited task");
        }
        None => {
            drop(guard);
            panic!("exit_current must not resume the exited task");
        }
    }
}

/// `__switch` 返回后重新关中断，再取等待结果（避免 wait 路径长期关中断）。
pub(super) fn finish_wait_after_switch(guard : InterruptGuard,
                                       switch_pair : Option<SwitchPair>)
                                       -> TaskWaitResult {
    if let Some(switch_pair) = switch_pair {
        switch_and_unlock(guard, switch_pair);
    } else {
        guard.release();
    }
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.take_current_wait_result(cpu::current_cpu_id()))
}
