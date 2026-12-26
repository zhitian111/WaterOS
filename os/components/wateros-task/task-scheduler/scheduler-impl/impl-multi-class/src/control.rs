//! 任务和 CPU 查询、trap 现场、调度策略与亲和性设置。
//!
//! 当前任务标识、地址空间指针和 tick 的原子镜像可在等待条件回调内读取。
//! 完整快照和策略变更会获取调度器锁，不能从同一临界区内调用。

use alloc::vec::Vec;
use arch::cpu;
use base::cpu::CpuMask;
use core::sync::atomic::Ordering;
use task_api::{
    CpuId, Priority, SchedError, SchedPolicy, TaskId, TaskSnapshot, TaskState, TaskTick,
};

use crate::{
    suspend_current_and_run_next, with_ready_queues, with_scheduler, CpuSnapshot, InterruptGuard,
    TaskTrapFrame, CURRENT_ASPACE_PTRS, CURRENT_TASK_IDS, CURRENT_TICK, NO_CURRENT_TASK,
};

/// 当前运行任务号；引导阶段尚未切换时为 `None`。
pub fn current_task_id() -> Option<TaskId> {
    // 防止在选择 per-CPU 槽位与读取 scheduler 发布的任务 ID 之间发生本地上下文切换。
    let _guard = InterruptGuard::new();
    let task_id = CURRENT_TASK_IDS[cpu::current_cpu_id().raw()].load(Ordering::Acquire);
    (task_id != NO_CURRENT_TASK).then_some(task_id)
}

/// 当前运行任务的用户地址空间指针；内核任务或尚未发布时返回 0。
///
/// 只读取 scheduler 统一发布的 per-CPU 镜像，不构造完整 `TaskSnapshot`。
pub fn current_task_user_aspace_ptr() -> usize {
    let _guard = InterruptGuard::new();
    CURRENT_ASPACE_PTRS[cpu::current_cpu_id().raw()].load(Ordering::Acquire)
}

/// 当前运行任务的稳定快照（语义层，不含内核栈指针等实现细节）。
pub fn current_task_snapshot() -> Option<TaskSnapshot> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.current_task_snapshot(cpu::current_cpu_id()))
}

/// 指定任务的稳定快照；任务不存在或已被回收时返回 `None`。
pub fn task_snapshot(task_id : TaskId) -> Option<TaskSnapshot> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| {
        // 观察者取得 ID 后目标可能已被回收。存在性检查与快照必须在同一把调度锁内。
        scheduler.task_state(task_id)?;
        Some(scheduler.task_snapshot(task_id))
    })
}

/// 返回指定任务的调度生命周期状态；任务不存在时返回 `None`。
pub fn task_state(task_id : TaskId) -> Option<TaskState> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.task_state(task_id))
}

/// 返回除物理 idle 任务外的全部稳定任务快照，仅供低频停滞诊断。
pub fn diagnostic_task_snapshots() -> Vec<TaskSnapshot> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.diagnostic_task_snapshots())
}

/// 当前调度器逻辑 tick。
pub fn current_tick() -> TaskTick { CURRENT_TICK.load(Ordering::Acquire) }

/// 判断指定任务是否仍有子任务。
pub fn has_child(parent_id : TaskId) -> bool {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.has_child(parent_id))
}

/// 开始由 Rust 修改当前任务的权威 trap 上下文，返回可写指针（若尚无当前任务则为
/// `None`）。
pub fn begin_current_trap_frame_access(trap_frame : TaskTrapFrame) -> Option<*mut TaskTrapFrame> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| {
        scheduler.begin_current_trap_frame_access(trap_frame, cpu::current_cpu_id())
    })
}

/// 将 TCB 中保存的 trap 现场恢复到调用方缓冲区。
pub fn restore_current_trap_frame(trap_frame : &mut TaskTrapFrame) -> bool {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| {
        scheduler.restore_current_trap_frame(trap_frame, cpu::current_cpu_id())
    })
}

/// 返回指定 CPU 的调度状态快照。
pub fn cpu_snapshot(cpu_id : CpuId) -> Option<CpuSnapshot> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.cpu_snapshot(cpu_id))
}

/// 查询全部已配置 CPU 的状态快照，包含尚未 online 的 CPU。
pub fn cpu_states() -> Vec<(CpuId, CpuSnapshot)> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.cpu_states())
}

/// 将各 CPU 的 online 与当前任务状态写入内核日志。
pub fn print_cpu_states() {
    for (cpu_id, state) in cpu_states() {
        log::info!("[cpu] id={} online={} current={:?} idle={:?} user_aspace={} tick={}",
                   cpu_id.raw(),
                   state.online,
                   state.current_task_id,
                   state.idle_task_id,
                   state.current_address_space
                        .is_some(),
                   state.current_ticks);
    }
}

/// 查询指定任务当前在哪个 CPU 上运行。
pub fn running_cpu(task_id : TaskId) -> Option<CpuId> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.running_cpu(task_id))
}

/// 若指定任务正在远端 CPU 运行，发送重调度 IPI；非运行态任务无需处理。
pub fn request_task_reschedule(task_id : TaskId) {
    let cpu_id = cpu::current_cpu_id();
    let targets = {
        let _guard = InterruptGuard::new();
        with_scheduler(|scheduler| {
            scheduler.request_task_reschedule(task_id);
            let mut targets = scheduler.take_pending_reschedule_cpus();
            if targets.contains(cpu_id) {
                targets.remove(cpu_id);
                let _ = scheduler.take_need_resched(cpu_id);
            }
            targets
        })
    };
    // 本地任务会在当前 trap 的统一返回路径处理状态变化，不在 syscall 中途
    // 自我切换。远端 CPU 需要区分普通抢占与“先处理目标任务状态再切换”。
    if !targets.is_empty() {
        if let Err(error) = platform::smp::send_ipi(targets,
                                                    platform::smp::IpiKind::TaskNotify)
        {
            log::warn!("[ipi] task notification failed: {:?}",
                       error);
        }
    }
}

/// 将指定 CPU 标记为 online。AP 完成初始化后调用。
pub fn set_cpu_online(cpu_id : CpuId) {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.set_cpu_online(cpu_id));
    debug::update_cpu_state(cpu_id.raw(), |state| {
        state.flags |= debug::DebugCpuState::FLAG_ONLINE;
    });
}

/// 指定唯一推进 sleep/wait 全局逻辑时间的 BSP。
///
/// 不能假设 BSP 恒为 hart 0：OpenSBI 会把实际 boot hart 作为入口参数传入。
pub fn set_timekeeper_cpu(cpu_id : CpuId) {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.set_timekeeper_cpu(cpu_id));
}

/// 已完成 scheduler 引导的 CPU 快照。
pub fn online_cpu_mask() -> CpuMask {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.online_cpu_mask())
}

/// 所有 online CPU 累计的 idle scheduler tick。
pub fn total_idle_ticks() -> u64 {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.total_idle_ticks())
}

/// 应用调度策略，必要时在释放调度器锁后让出 CPU。
pub fn apply_sched_policy_change(task_id : TaskId,
                                 policy : SchedPolicy,
                                 priority : Priority)
                                 -> Result<(), SchedError> {
    let _guard = InterruptGuard::new();
    let action = with_scheduler(|scheduler| {
        scheduler.apply_sched_policy_change(task_id,
                                            policy,
                                            priority,
                                            cpu::current_cpu_id())
    })?;
    if action {
        suspend_current_and_run_next();
    }
    Ok(())
}

/// 变更允许的 CPU 集合。当前任务若必须迁移，释放锁后触发调度。
pub fn set_affinity(task_id : TaskId, mask : CpuMask) -> Result<(), SchedError> {
    with_ready_queues(|scheduler, _| scheduler.set_affinity(task_id, mask))
}

/// 返回任务配置的 CPU 掩码，可能包含尚未 online 的 CPU。
pub fn get_affinity(task_id : TaskId) -> Result<CpuMask, SchedError> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.get_affinity(task_id))
}

/// 设置线程级 nice 属性。
///
/// 更新线程级 nice；正在运行的 fair 任务（OTHER/BATCH/IDLE）会在下一 tick 使用新权重。
pub fn set_nice(task_id : TaskId, nice : i8) -> Result<(), SchedError> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.set_nice(task_id, nice))
}

pub fn get_nice(task_id : TaskId) -> Result<i8, SchedError> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.get_nice(task_id))
}

pub fn set_io_priority(task_id : TaskId, io_priority : u16) -> Result<(), SchedError> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.set_io_priority(task_id, io_priority))
}

pub fn get_io_priority(task_id : TaskId) -> Result<u16, SchedError> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.get_io_priority(task_id))
}
pub fn policy(task_id : TaskId) -> Result<SchedPolicy, SchedError> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.policy(task_id))
}
pub fn priority(task_id : TaskId) -> Result<Priority, SchedError> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.priority(task_id))
}
pub fn validate_policy_param(policy : SchedPolicy, priority : Priority) -> Result<(), SchedError> {
    api_v0::CPUState::validate_policy_param(policy, priority)
}
