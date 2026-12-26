//! 多调度类实现的公共入口和唯一的全局调度器。
//!
//! 本层统一保护内核栈切换和锁外 IPI。scheduler 子模块在锁内维护 TCB、
//! CPUState 和各队列。创建和唤醒通过 with_ready_queues 发布就绪状态。

#![no_std]

extern crate alloc;

mod control;
mod dispatch;
mod lifecycle;
mod scheduler;
mod wait;

pub use api_v0::{CpuSnapshot, ScheduleReason};
pub use control::*;
pub use dispatch::*;
pub use lifecycle::*;
pub use wait::*;

use arch::cpu::{self, current_cpu_id};
use arch::interrupt::ArchInterruptState;
use base::cpu::CpuMask;
use base::sync::MultiprocessorSafeCell;
use config::task::MAX_CPUS;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use debug::{DebugEventKind, DebugLockKind};
use scheduler::MultiClassScheduler;
use task_api::{CpuId, TaskId, TaskKind, TaskState, TaskWaitTarget};

/// 当前平台的任务 trap 帧。门面与调度器共用这一类型。
pub type TaskTrapFrame = arch::trap::ActiveTrapFrame;
/// 旧任务保存区与新任务上下文。仅在本地中断关闭的切换窗口内有效。
pub type SwitchPair = api_v0::SwitchPair;

// CPUState 内的 task_cx 仅借用稳定的 TCB。它不能作为可跨线程转移的所有者存入
// BootOnceCell。BSP 独占初始化此静态槽位，发布后只经 scheduler_cell 获取锁。
type SchedulerCell = MultiprocessorSafeCell<MultiClassScheduler>;
#[unsafe(link_section = ".bss.scheduler")]
static mut SCHEDULER : MaybeUninit<SchedulerCell> = MaybeUninit::uninit();
#[unsafe(link_section = ".bss.scheduler")]
static SCHEDULER_READY : AtomicBool = AtomicBool::new(false);

// 等待条件在调度器锁内执行，只能读取这组原子镜像，不能递归加锁。
const NO_CURRENT_TASK : usize = usize::MAX;
static CURRENT_TASK_IDS : [AtomicUsize; MAX_CPUS] =
    [const { AtomicUsize::new(NO_CURRENT_TASK) }; MAX_CPUS];
static CURRENT_ASPACE_PTRS : [AtomicUsize; MAX_CPUS] = [const { AtomicUsize::new(0) }; MAX_CPUS];
static CURRENT_TICK : AtomicU64 = AtomicU64::new(0);

#[track_caller]
fn scheduler_cell() -> &'static SchedulerCell {
    assert!(SCHEDULER_READY.load(Ordering::Acquire),
            "scheduler not initialized: call init() first");
    // SAFETY: Acquire 配对 BSP 的 Release。发布后不再覆盖静态槽位，所有可变访问
    // 经过 cell 的锁。MaybeUninit 与 SchedulerCell 的布局和对齐相同。
    unsafe { &*(&raw const SCHEDULER).cast::<SchedulerCell>() }
}

#[inline]
fn publish_schedule_reason(cpu_id : CpuId, reason : u32) {
    debug::update_cpu_state(cpu_id.raw(), |state| {
        state.last_schedule_reason = reason;
    });
}

/// 调用者持有 InterruptGuard。闭包仅在锁内变更状态和队列，禁止重入、发送 IPI 或切栈。
#[inline(never)]
fn with_scheduler<R>(f : impl FnOnce(&mut MultiClassScheduler) -> R) -> R {
    let cpu_id = cpu::current_cpu_id();
    let cell = scheduler_cell();
    let lock_address = cell as *const _ as usize;
    let mut scheduler = if debug::ENABLED {
        if let Some(guard) = cell.try_lock() {
            guard
        } else {
            debug::lock_wait(cpu_id.raw(),
                             CURRENT_TICK.load(Ordering::Relaxed),
                             CURRENT_TASK_IDS[cpu_id.raw()].load(Ordering::Relaxed) as u64,
                             DebugLockKind::Scheduler,
                             lock_address);
            cell.exclusive_access()
        }
    } else {
        // 关闭 GDB 诊断时保留原始加锁路径，避免为了探测 contention 增加一次
        // `try_lock`，也确保普通 release 构建与诊断功能引入前语义一致。
        cell.exclusive_access()
    };
    debug::lock_acquired(cpu_id.raw(),
                         DebugLockKind::Scheduler,
                         lock_address);
    let result = f(&mut scheduler);
    let current_task_id = scheduler.current_task_id(cpu_id)
                                   .unwrap_or(NO_CURRENT_TASK);
    CURRENT_TASK_IDS[cpu_id.raw()].store(current_task_id, Ordering::Release);
    CURRENT_ASPACE_PTRS[cpu_id.raw()].store(scheduler.current_aspace(cpu_id),
                                            Ordering::Release);
    CURRENT_TICK.store(scheduler.current_tick(),
                       Ordering::Release);
    let diagnostic_snapshot = if debug::ENABLED {
        scheduler.cpu_snapshot(cpu_id)
                 .map(|cpu| (cpu, scheduler.current_task_snapshot(cpu_id)))
    } else {
        None
    };
    drop(scheduler);
    debug::lock_released(cpu_id.raw(),
                         DebugLockKind::Scheduler,
                         lock_address);
    if let Some((snapshot, task_snapshot)) = diagnostic_snapshot {
        debug::update_cpu_state(cpu_id.raw(), |state| {
            state.flags = (if snapshot.online {
                debug::DebugCpuState::FLAG_ONLINE
            } else {
                0
            }) | (if snapshot.current_is_idle {
                debug::DebugCpuState::FLAG_IDLE
            } else {
                0
            }) | (if snapshot.current_is_user {
                debug::DebugCpuState::FLAG_USER
            } else {
                0
            }) | (if snapshot.need_resched {
                debug::DebugCpuState::FLAG_NEED_RESCHED
            } else {
                0
            });
            state.current_task = snapshot.current_task_id
                                         .unwrap_or(NO_CURRENT_TASK)
                                 as u64;
            state.current_address_space = snapshot.current_address_space
                                                  .map(|handle| handle.raw() as u64)
                                                  .unwrap_or(0);
            state.timer_ticks = snapshot.timer_ticks;
            state.context_switches = snapshot.context_switches;
            state.runnable = [snapshot.runnable_other as u32,
                              snapshot.runnable_batch as u32,
                              snapshot.runnable_fifo as u32,
                              snapshot.runnable_rr as u32,
                              snapshot.runnable_idle as u32];
            if let Some(task) = task_snapshot {
                state.task_kind = match task.kind {
                    TaskKind::Kernel => 1,
                    TaskKind::User => 2,
                };
                state.task_state = match task.state {
                    TaskState::Ready => 1,
                    TaskState::Running => 2,
                    TaskState::Blocking(_) => 3,
                    TaskState::Sleeping { .. } => 4,
                    TaskState::Exited(_) => 5,
                };
                state.sched_policy = task.policy as u16;
                state.nice = task.nice;
                let (wait_kind, wait_value) = match task.state {
                    TaskState::Blocking(TaskWaitTarget::WaitQueue(id)) => (1, id as u64),
                    TaskState::Blocking(TaskWaitTarget::TaskExit(id)) => (2, id as u64),
                    TaskState::Blocking(TaskWaitTarget::ChildExit(id)) => (3, id as u64),
                    TaskState::Blocking(TaskWaitTarget::Manual) => (4, 0),
                    TaskState::Sleeping { wake_tick } => (5, wake_tick),
                    TaskState::Exited(code) => (6, code as i64 as u64),
                    _ => (0, 0),
                };
                state.wait_kind = wait_kind;
                state.wait_value = wait_value;
            } else {
                state.task_kind = 0;
                state.task_state = 0;
                state.sched_policy = 0;
                state.wait_kind = 0;
                state.wait_value = 0;
                state.nice = 0;
            }
        });
    }
    result
}

/// 更新就绪队列，并在同一临界区取走本次需要通知的 CPU。
/// 锁和中断守卫都释放后才能同步调度本核。当前任务正在切栈时不能使用此入口。
fn with_ready_queues<R>(update : impl FnOnce(&mut MultiClassScheduler, CpuId) -> R) -> R {
    let guard = InterruptGuard::new();
    let cpu_id = cpu::current_cpu_id();
    let (result, targets) = with_scheduler(|scheduler| {
        let result = update(scheduler, cpu_id);
        (result, scheduler.take_pending_reschedule_cpus())
    });
    guard.release();
    dispatch_reschedules(targets, cpu_id);
    result
}

/// 锁外通知远端，只有本核也在目标集合内才同步检查抢占。
fn dispatch_reschedules(targets : CpuMask, current_cpu_id : CpuId) {
    let mut remote = targets;
    let local_requested = remote.contains(current_cpu_id);
    remote.remove(current_cpu_id);
    if !remote.is_empty() {
        if let Err(error) = platform::smp::send_ipi(remote,
                                                    platform::smp::IpiKind::Reschedule)
        {
            log::warn!("[ipi] directed reschedule notification failed: {:?}",
                       error);
        }
    }
    if local_requested {
        schedule_reschedule();
    }
}

#[inline]
fn record_task_event(kind : DebugEventKind, task_id : TaskId, args : [u64; 3]) {
    if !debug::ENABLED {
        return;
    }
    let cpu_id = cpu::current_cpu_id();
    debug::record_event(cpu_id.raw(),
                        CURRENT_TICK.load(Ordering::Relaxed),
                        task_id as u64,
                        kind,
                        0,
                        args);
}

/// 必须先关闭本地中断再取调度器锁，防止 timer 打断持锁任务并递归等待。
struct InterruptGuard {
    state : ArchInterruptState,
}
impl InterruptGuard {
    fn new() -> Self {
        let state = arch::interrupt::read_global_interrupt_state().expect("read global interrupt \
                                                                           state for scheduler \
                                                                           guard");
        arch::interrupt::disable_global_interrupt().expect("disable global interrupt for \
                                                            scheduler guard");
        Self { state }
    }
    fn release(self) { drop(self); }
}
impl Drop for InterruptGuard {
    fn drop(&mut self) {
        arch::interrupt::restore_global_interrupt_state(self.state).expect("restore global \
                                                                            interrupt state for \
                                                                            scheduler guard");
    }
}

/// 首次初始化由 BSP 独占执行，必须在发布 AP 和任务前完成。
#[inline(never)]
pub fn init() {
    if SCHEDULER_READY.load(Ordering::Acquire) {
        let _guard = InterruptGuard::new();
        with_scheduler(|scheduler| scheduler.init(current_cpu_id()));
    } else {
        // 先建立所有 idle 上下文，再发布调度器，避免读者拿到半初始化的 CPUState。
        let mut scheduler = MultiClassScheduler::new();
        scheduler.init(current_cpu_id());
        // SAFETY: BSP 独占首次初始化，AP 和任务在 Release 之后才能访问。
        unsafe { SCHEDULER = MaybeUninit::new(SchedulerCell::new(scheduler)) };
        SCHEDULER_READY.store(true, Ordering::Release);
    }
    log::info!("[task-scheduler] initialized");
}
