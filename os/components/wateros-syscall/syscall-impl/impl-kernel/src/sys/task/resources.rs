//! 系统调用层的跨子系统生命周期。任务注册表拥有线程与地址空间，VFS、IPC、cred 各自拥有内容。
//! 未发布的任务由 PendingChild 持有，任何失败都先解除绑定，再撤销任务登记。

use crate::sys::ipc::{robust, signal};
use crate::user_copy::copy_to_user_struct_in_aspace;
use api_v0::ErrNo;
use task::{CloneFlags, TaskId};

#[must_use]
pub(super) struct PendingChild {
    id : TaskId,
    thread : bool,
    published : bool,
    pidfd : Option<usize>,
}

impl PendingChild {
    pub(super) fn new(id : TaskId, thread : bool) -> Self {
        Self { id,
               thread,
               published : false,
               pidfd : None }
    }

    /// 在子任务仍不可运行时一次性应用继承策略。任何失败由 Drop 回滚。
    pub(super) fn inherit(&self,
                          parent : TaskId,
                          flags : CloneFlags,
                          pid : usize,
                          tid : usize,
                          aspace : usize,
                          policy : ipc::signal::ForkSignalPolicy)
                          -> Result<(), ErrNo> {
        let id = self.id;
        if self.thread {
            signal::on_clone_thread(parent, id, tid).map_err(|_| ErrNo::EAGAIN)?;
            cred::share_cred(parent, id);
        } else {
            ipc::signal::fork_process(parent, pid, id, tid, policy).map_err(|_| ErrNo::EAGAIN)?;
            cred::fork_cred(parent, id);
            if !flags.contains(CloneFlags::CLONE_VM) {
                super::super::shm::fork_attachments(task::current_task_user_aspace_ptr(),
                                                    aspace)?;
            }
        }
        if flags.contains(CloneFlags::CLONE_SYSVSEM) {
            crate::sys::ipc::sysv_sem::share_undo(parent, id);
        }
        super::task::copy_timer_slack(parent, id);
        if flags.contains(CloneFlags::CLONE_FS) {
            vfs::cwd::share_cwd_from_parent(id, parent);
        } else {
            vfs::cwd::copy_cwd_from_parent(id, parent);
        }
        if flags.contains(CloneFlags::CLONE_FILES) {
            vfs::fd::share_fd_table_from_parent(id, parent);
        } else {
            vfs::fd::copy_fd_table_from_parent(id, parent);
        }
        if flags.contains(CloneFlags::CLONE_NEWNS) {
            vfs::mount_ns::copy_mount_ns_from_parent(id, parent);
        } else {
            vfs::mount_ns::share_mount_ns_from_parent(id, parent);
        }
        Ok(())
    }

    /// 只在子表复制后为父进程安装 pidfd，失败时通过本事务撤销。
    pub(super) fn install_pidfd(&mut self,
                                pid : task::ProcessId,
                                ptr : usize)
                                -> Result<(), ErrNo> {
        let fd = super::pidfd::allocate_pidfd(pid, false)?;
        self.pidfd = Some(fd);
        crate::user_copy::copy_to_user_struct(ptr, &(fd as i32))
    }

    pub(super) fn publish(mut self) {
        self.published = true;
        if self.thread {
            crate::sys::misc::bringup_stats::record_clone_thread();
            task::start_clone_thread(self.id);
        } else {
            task::start_fork_child(self.id);
        }
    }
}

impl Drop for PendingChild {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        if let Some(fd) = self.pidfd.take() {
            let _ = vfs::fd::close_fd(fd);
        }
        release_bindings(self.id);
        cred::drop_task_cred(self.id);
        if self.thread {
            signal::abort_clone_thread_signal(self.id);
            task::abort_clone_thread(self.id);
        } else if let Some(pid) = task::abort_fork_child(self.id) {
            signal::abort_fork_signal(pid.raw(), self.id);
        }
    }
}

fn release_bindings(id : TaskId) {
    super::task::drop_timer_slack(id);
    crate::sys::ipc::sysv_sem::release_undo(id);
    ipc::futex::cancel_task_wait(id);
    vfs::cwd::drop_task_cwd(id);
    vfs::mount_ns::drop_task_mount_ns(id);
    let terminals = vfs::fd::drop_task_fd_table(id);
    crate::sys::fs::close::dispatch_terminal_events(&terminals);
}

/// 当前任务仍能访问用户映像。凭证和退出信息须保留到 wait 或线程回收。
pub(super) fn exit(id : TaskId) {
    wake_clear_child_tid_for_task(id);
    robust::robust_exit_cleanup(id);
    release_bindings(id);
}

/// exec 已经收敛其他线程且移除了其信号状态，未走本地 exit 的绑定也在这里摘除。
pub(super) fn exec(current : TaskId, killed : &[task::ExitedTask]) {
    signal::on_exec(current, killed);
    for sibling in killed {
        release_bindings(sibling.id);
        robust::drop_robust_state(sibling.id);
        cred::drop_task_cred(sibling.id);
    }
    // 当前任务仍已登记，CLOEXEC 先分离共享表。没有当前任务表示内核不变量被破坏。
    let terminals = vfs::fd::close_cloexec_fds_for_current_task().expect("exec requires the \
                                                                          current task's \
                                                                          descriptor table");
    crate::sys::fs::close::dispatch_terminal_events(&terminals);
}

pub(super) fn reap(id : TaskId) {
    robust::drop_robust_state(id);
    signal::drop_thread_state(id);
    cred::drop_task_cred(id);
}

pub(super) fn reap_members(pid : task::ProcessId) {
    let reaped = task::reap_exited_member_threads(pid);
    crate::sys::misc::bringup_stats::record_reap_member_threads(reaped.len());
    for exited in reaped {
        reap(exited.id);
    }
}

/// 写 0 到 `clear_child_tid` 并 futex 唤醒 join 等待者；写失败仍唤醒。
fn wake_clear_child_tid_for_task(task_id : task::TaskId) -> usize {
    use core::sync::atomic::fence;

    let Some(clear_child_tid) = task::task_clear_child_tid(task_id) else {
        return 0;
    };
    let addr = clear_child_tid.user_addr();
    if addr == 0 {
        return 0;
    }
    let Some(task_snapshot) = task::process_task_snapshot(task_id) else {
        return 0;
    };
    let tid_raw = task_snapshot.tid
                               .raw();
    let Some(user_aspace) =
        task::process_snapshot(task_snapshot.pid).and_then(|process| process.address_space)
                                                 .map(|aspace| aspace.user_aspace_ptr())
    else {
        return 0;
    };
    // Linux 的 clear_child_tid 语义是退出时执行一次 put_user(0)，随后 futex
    // wake；这里不需要比较交换。普通用户写还能正确处理延迟映射和 COW 页，
    // 避免原子 CAS 访问失败后 tid 值残留，导致 pthread_join 永久等待。
    let clear_result = copy_to_user_struct_in_aspace(user_aspace, addr, &0u32);
    fence(core::sync::atomic::Ordering::SeqCst);
    let woken = super::super::futex::wake_user_addr(user_aspace, addr);
    log::trace!("[pthread-debug] clear_child_tid task_id={} tid={} addr={:#x} write_ok={} \
                 woken={}",
                task_id,
                tid_raw,
                addr,
                clear_result.is_ok(),
                woken,);
    if let Err(err) = clear_result {
        log::warn!("[exit] clear_child_tid write failed task_id={} tid={} addr={:#x}: {:?}",
                   task_id,
                   tid_raw,
                   addr,
                   err,);
    }
    woken
}
