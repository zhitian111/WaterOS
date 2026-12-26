//! 创建、发布、替换和回收 TCB。
//!
//! 用户态 fork/clone 在未发布的 TCB 上建立进程关系和资源，完成后才入队。
//! 调度器只按上层提供的 TaskId 回收 TCB，父子关系和 wait 记账归进程表管理。

use alloc::vec::Vec;
use arch::cpu;
use debug::DebugEventKind;
use task_api::{ExitedTask, KernelTaskEntry, TaskExitCode, TaskId, TaskState, UserTask};

use crate::scheduler::ReadyPlacement;
use crate::{record_task_event, with_ready_queues, with_scheduler, InterruptGuard};

/// 创建内核任务并入就绪队列尾部。
#[inline(never)]
pub fn spawn_kernel_task(entry : KernelTaskEntry, arg : usize) -> TaskId {
    let (task_id, cpu_id) = with_ready_queues(|scheduler, cpu_id| {
        (scheduler.spawn_kernel_task(entry, arg, cpu_id), cpu_id)
    });
    record_task_event(DebugEventKind::TaskEnqueue,
                      task_id,
                      [cpu_id.raw() as u64,
                       0,
                       0]);
    task_id
}

/// 按规格创建用户任务（仅登记 TCB，不入就绪队列）。
pub fn create_user_task_spec(spec : UserTask) -> TaskId {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.create_user_task_spec(spec, cpu::current_cpu_id()))
}

/// 按规格创建用户任务并入就绪队列尾部。
pub fn spawn_user_task_spec(spec : UserTask) -> TaskId {
    let (task_id, cpu_id) = with_ready_queues(|scheduler, cpu_id| {
        (scheduler.spawn_user_task_spec(spec, cpu_id), cpu_id)
    });
    record_task_event(DebugEventKind::TaskEnqueue,
                      task_id,
                      [cpu_id.raw() as u64,
                       0,
                       0]);
    task_id
}

/// 将已创建任务加入就绪队列尾部。
pub fn enqueue_ready_task(task_id : TaskId) {
    let cpu_id = with_ready_queues(|scheduler, cpu_id| {
        scheduler.activate_ready_task(task_id, ReadyPlacement::LeastLoaded);
        cpu_id
    });
    record_task_event(DebugEventKind::TaskEnqueue,
                      task_id,
                      [cpu_id.raw() as u64,
                       0,
                       0]);
}

/// 从当前用户任务 fork 子任务（仅登记 TCB，不入就绪队列）。
pub fn create_fork_child(child_stack : usize,
                         new_aspace_ptr : usize,
                         new_satp : usize,
                         child_parent_id : TaskId)
                         -> Option<TaskId> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| {
        scheduler.create_fork_child(child_stack,
                                    new_aspace_ptr,
                                    new_satp,
                                    child_parent_id,
                                    cpu::current_cpu_id())
    })
}

/// 从当前用户任务 clone 线程（仅登记 TCB，不入就绪队列）。
pub fn create_clone_thread(child_stack : usize, tls : usize, set_tls : bool) -> Option<TaskId> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| {
        scheduler.create_clone_thread(child_stack,
                                      tls,
                                      set_tls,
                                      cpu::current_cpu_id())
    })
}

/// 丢弃 fork/clone 失败时已登记但未应继续运行的子任务。
pub fn discard_unstarted_task(task_id : TaskId) {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.discard_unstarted_task(task_id));
}

/// 从当前用户任务 fork 一个子任务，并返回子任务 id。
pub fn fork_current(child_stack : usize,
                    new_aspace_ptr : usize,
                    new_satp : usize)
                    -> Option<TaskId> {
    with_ready_queues(|scheduler, cpu_id| {
        scheduler.fork_current(child_stack,
                               new_aspace_ptr,
                               new_satp,
                               cpu_id)
    })
}

/// 从当前用户任务 clone 一个同进程线程；线程共享用户地址空间但有独立执行现场。
pub fn clone_current_thread(child_stack : usize, tls : usize, set_tls : bool) -> Option<TaskId> {
    with_ready_queues(|scheduler, cpu_id| {
        scheduler.clone_current_thread(child_stack, tls, set_tls, cpu_id)
    })
}

/// execve：替换当前任务的进程映像（地址空间、入口、栈）。
pub fn execve_current(entry_pc : usize,
                      sp : usize,
                      argc : usize,
                      argv : usize,
                      envp : usize,
                      satp : usize,
                      user_aspace_ptr : usize,
                      image_info : task_api::UserImageInfo,
                      stack_info : task_api::UserStack) {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| {
        scheduler.execve_current(entry_pc,
                                 sp,
                                 argc,
                                 argv,
                                 envp,
                                 satp,
                                 user_aspace_ptr,
                                 image_info,
                                 stack_info,
                                 cpu::current_cpu_id())
    });
    crate::dispatch::finish_aspace_leave(cpu::current_cpu_id());
}

/// 只摘除调度器已确认离开内核栈的非 leader 成员。
/// 锁顺序与 wait_on_while 一致：调度器 → 进程表。回调只检查传入的只读谓词，
/// 不能再次进入调度器或执行外部资源清理。
pub fn reap_exited_tasks_atomic(take_task_ids : impl FnOnce(&dyn Fn(TaskId) -> bool) -> Vec<TaskId>) -> Vec<ExitedTask> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| {
        let task_ids = take_task_ids(&|id| matches!(scheduler.task_state(id), Some(TaskState::Exited(_))));
        let mut reaped = Vec::new();
        for task_id in task_ids {
            if let Some(exited) = scheduler.reap_exited_task(task_id) {
                reaped.push(exited);
            }
        }
        reaped
    })
}

/// 从已退出队列中按任务号回收退出信息。
pub fn reap_exited_task(task_id : TaskId) -> Option<ExitedTask> {
    let _guard = InterruptGuard::new();
    with_scheduler(|scheduler| scheduler.reap_exited_task(task_id))
}

/// 终止离线任务。当前、正在切出、idle 或不存在的任务返回 `false`。
pub fn kill_task(task_id : TaskId, exit_code : TaskExitCode) -> bool {
    with_ready_queues(|scheduler, _| scheduler.kill_task(task_id, exit_code))
}
