//! 任务与进程的聚合入口。跨进程表、调度器和外部资源的操作由生命周期接口协调。

#![no_std]

extern crate alloc;
mod cpu;
mod lifecycle;
mod process;
mod runtime;
pub use runtime::register_idle_maintenance_hook;
pub mod sched;
mod schedule;
mod spawn;
mod trap;
pub mod wait_queue;
pub use self::wait_queue::WaitQueue;
pub use api_v0::CpuMask;
pub use lifecycle::*;

pub use process::*;
pub use sched::*;
pub use schedule::*;
pub use spawn::*;
pub use trap::*;
mod scheduler {
    pub use scheduler::*;
}
pub use api_v0::*;
pub use cpu::*;
pub(crate) use impl_core as active_impl;
pub use scheduler::CpuSnapshot;

/// 初始化任务系统和底层调度器状态。
pub fn init() {
    scheduler::init();
    active_impl::init_process_registry();
}

#[cfg(feature = "self_test")]
/// 验证调度器就绪、失效任务查询和无需切换任务的等待分支。
pub fn self_test() {
    log::info!("[task] self_test begin");
    active_impl::self_test();
    let mask = online_cpu_mask();
    assert!(mask.bits() != 0,
            "at least the boot CPU must be online");
    // 启动时尚未分配这个 ID，等价于观察者持有的 ID 已被回收。
    let missing = TaskId::MAX;
    assert!(scheduler::task_snapshot(missing).is_none());
    assert_eq!(scheduler::get_nice(missing), Err(SchedError::NoSuchTask));
    assert_eq!(scheduler::get_io_priority(missing), Err(SchedError::NoSuchTask));
    assert_eq!(scheduler::priority(missing), Err(SchedError::NoSuchTask));
    assert_eq!(scheduler::policy(missing), Err(SchedError::NoSuchTask));
    assert_eq!(scheduler::apply_sched_policy_change(missing, SchedPolicy::Other, 0),
               Err(SchedError::NoSuchTask));
    // 此时还没有可阻塞的用户任务。零超时不应执行条件闭包，条件已满足时不应入队。
    let before = current_task_id();
    let result = wait_on_while_for_ticks(TaskWaitTarget::Manual, 0, || {
        panic!("zero timeout must not evaluate the wait condition")
    });
    assert_eq!(result, TaskWaitResult::TimedOut);
    assert_eq!(wait_on_while(TaskWaitTarget::Manual, || false), TaskWaitResult::Woken);
    assert_eq!(current_task_id(), before);
    let idle_ticks = total_idle_ticks();
    log::info!("[task] self_test observed idle_ticks={}",
               idle_ticks);
    log::info!("[task] self_test complete; no task state was mutated");
}
/// 启动调度器并切入第一批可运行任务。
pub fn run_first_task() -> ! { scheduler::run_first_task() }
