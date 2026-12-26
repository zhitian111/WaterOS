//! per-task fd 会话：全局注册表与当前任务便捷访问。

#![cfg(feature = "impl-fd-session")]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use api_v0::{
    VfsError, VfsIoHandle, VfsPreparedRead, VfsResourceKind, VfsResult, VfsSpecialDeviceInfo,
    VfsTerminalEndpoint,
};
use base::sync::MultiprocessorSafeCell;
use impl_fd_session::{FdSlotSnapshot, PerTaskFdRegistry, SharedIoHandle, WeakIoHandle};

static FD_REGISTRY : MultiprocessorSafeCell<PerTaskFdRegistry> =
    MultiprocessorSafeCell::new(PerTaskFdRegistry::new());

/// 全局文件描述符注册表的只读调试摘要。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FdRegistryStats {
    /// 关联 fd 表的任务数；共享 fd 表的线程会分别计数。
    pub task_bindings : usize,
    /// 实际独立 fd 表数。
    pub table_count : usize,
    /// 所有独立 fd 表中当前已打开的描述符槽位数（含 stdio）。
    pub open_fd_count : usize,
}

/// 稳定的打开文件描述租约及不可变 fd 槽属性。
///
/// 获取租约时完成一次全局 fd 表查找；后续操作只使用描述本身的锁，避免在阻塞 I/O
/// 期间长期持有任务 fd 表锁。
#[derive(Clone)]
pub struct FdIoLease {
    handle : SharedIoHandle,
    flags : u8,
}

/// 等待集合持有的弱租约。它不保持文件打开，fd 复用也不会把它重定向到新文件。
#[derive(Clone)]
pub struct WeakFdIoLease {
    handle : WeakIoHandle,
    flags : u8,
}

impl WeakFdIoLease {
    /// 尝试获得原 OFD 的强租约。描述符标志仍为注册时的快照。
    pub fn upgrade(&self) -> Option<FdIoLease> {
        Some(FdIoLease { handle : self.handle
                                      .upgrade()?,
                         flags : self.flags })
    }

    /// 用于内核内部比较的 OFD 身份，弱租约在时保持唯一，不能暴露给用户。
    pub fn identity(&self) -> usize {
        self.handle
            .identity()
    }

    /// 仅检查强引用计数，不会触发最后一次 close。返回 false 时仍需检查 upgrade。
    pub fn is_expired(&self) -> bool {
        self.handle
            .is_expired()
    }
}

impl From<FdSlotSnapshot> for FdIoLease {
    fn from(slot : FdSlotSnapshot) -> Self {
        Self { flags : slot.flags(),
               handle : slot.handle }
    }
}

impl FdIoLease {
    pub fn flags(&self) -> u8 { self.flags }

    pub fn resource_kind(&self) -> VfsResourceKind {
        self.handle
            .resource_kind()
    }

    pub fn terminal_id(&self) -> Option<tty::TerminalId> {
        self.handle
            .terminal_id()
    }

    pub fn is_path_only(&self) -> bool {
        self.handle
            .is_path_only()
    }

    /// 放弃所有权前，可将原 OFD 的弱引用交给 epoll 等观察者。
    pub fn downgrade(&self) -> WeakFdIoLease {
        WeakFdIoLease { handle : self.handle
                                     .downgrade(),
                        flags : self.flags }
    }

    /// 在 OFD 锁内从具体句柄提取自有状态，例如克隆内部 Arc。类型不符返回 None。
    /// 闭包不得等待、发起 I/O、访问用户指针或递归获取同一 OFD。
    pub fn handle_state<T : VfsIoHandle + 'static, R>(&self,
                                                      project : impl FnOnce(&T) -> R)
                                                      -> VfsResult<Option<R>> {
        self.with_io(|handle| {
                Ok(handle.as_any()
                         .downcast_ref::<T>()
                         .map(project))
            })
    }

    /// 在锁外操作该 OFD 的临时句柄。适用于 poll 等待和可阻塞的写入。
    pub fn with_io_detached<R>(&self,
                               f : impl FnOnce(&mut (dyn VfsIoHandle + '_)) -> VfsResult<R>)
                               -> VfsResult<R> {
        self.handle
            .with_io_detached(f)
    }

    pub fn with_io<R>(&self,
                      f : impl FnOnce(&mut (dyn VfsIoHandle + '_)) -> VfsResult<R>)
                      -> VfsResult<R> {
        self.handle
            .with_io(f)
    }

    pub fn prepare_read(&self, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        self.handle
            .prepare_read(max_len)
    }

    pub fn pty_endpoint(&self) -> VfsResult<Option<tty::PtyEndpointHandle>> {
        self.with_io(|handle| Ok(impl_fd_session::pty_endpoint_for_handle(handle)))
    }
}

/// 在一次 registry 查找中取得 I/O syscall 所需的全部 fd 槽状态。
pub fn current_io_lease(fd : usize) -> VfsResult<FdIoLease> {
    let task_id = current_task_id()?;
    with_registry(|registry| registry.fd_slot_for_task(task_id, fd)).map(FdIoLease::from)
}

/// 仅查找一次当前 fd 的稳定租约，类型不匹配返回 Ok(None)，坏 fd 返回 BadFd。
/// 闭包约束见 [FdIoLease::handle_state]。
pub fn current_handle_state<T : VfsIoHandle + 'static, R>(fd : usize,
                                                          project : impl FnOnce(&T) -> R)
                                                          -> VfsResult<Option<R>> {
    current_io_lease(fd)?.handle_state(project)
}

/// 当前任务 id；无运行任务时 [`VfsError::NoTask`]。
pub fn current_task_id() -> VfsResult<task::TaskId> {
    task::current_task_id().ok_or(VfsError::NoTask)
}

/// 从已注册的控制台字符设备轮询一个原始字节，并交给独立 TTY 行规程。
///
/// 设备发现属于 VFS；行编辑、输入缓冲和终端策略属于 `wateros-tty`。
/// 返回 `(consumed, control_event)`，普通字符也会令 `consumed` 为真。
/// 调用者须禁止本核抢占，返回后已释放设备和行规程锁。
pub fn poll_console_input_once() -> (bool, Option<tty::TtyControlEvent>) {
    impl_fd_session::poll_console_input_once()
}

/// 在“本核不可抢占 + 跨核互斥”的临界区内访问 fd 注册表。
///
/// 闭包内只应执行短小的注册表操作；不要阻塞，也不要调用可能再次访问 fd 表的代码。
fn with_registry<R>(f : impl FnOnce(&mut PerTaskFdRegistry) -> R) -> R {
    impl_fd_session::with_interrupt_disabled(|| {
        let cell = &FD_REGISTRY;
        let cpu = arch::cpu::current_cpu_id().raw();
        let object = cell as *const _ as usize;
        let mut registry = if debug::ENABLED {
            if let Some(guard) = cell.try_lock() {
                guard
            } else {
                debug::lock_wait(cpu,
                                 0,
                                 task::current_task_id().unwrap_or(debug::NO_TASK as usize) as u64,
                                 debug::DebugLockKind::Vfs,
                                 object);
                cell.exclusive_access()
            }
        } else {
            cell.exclusive_access()
        };
        debug::lock_acquired(cpu, debug::DebugLockKind::Vfs, object);
        let result = f(&mut registry);
        drop(registry);
        debug::lock_released(cpu, debug::DebugLockKind::Vfs, object);
        result
    })
}

/// 返回全局 fd 表摘要；仅用于 dashboard 等低频诊断路径。
pub fn registry_stats() -> FdRegistryStats {
    with_registry(|registry| {
        let (task_bindings, table_count, open_fd_count) = registry.debug_counts();
        FdRegistryStats { task_bindings,
                          table_count,
                          open_fd_count }
    })
}

/// 返回指定任务当前打开的 fd 号快照。
pub fn open_fds_for_task(task_id : task::TaskId) -> Vec<usize> {
    with_registry(|registry| registry.open_fds_for_task(task_id))
}

/// 返回 `/proc/<pid>/fd/N` 对应的可读链接目标。
///
/// 普通文件/目录返回 `backing_path`；O_TMPFILE 经 `linkat(AT_EMPTY_PATH)` 发布后
/// 返回 `linked_tmpfile_path`。PTY 返回真实 slave 路径，因为 musl/BusyBox 的
/// `ttyname_r()` 依赖该链接识别控制终端。其余（管道/socket 等）保持 procfs 的
/// `anon_inode` 占位符。
pub fn fd_target_for_task(task_id : task::TaskId, fd : usize) -> Option<alloc::string::String> {
    let io = with_registry(|registry| registry.existing_handle(task_id, fd)).ok()?;
    io.with_io(|handle| {
          Ok(match handle.special_device_info() {
              Some(VfsSpecialDeviceInfo::Terminal(info)) => match info.endpoint {
                  VfsTerminalEndpoint::PtySlave => {
                      info.pty_number
                          .map(|number| alloc::format!("/dev/pts/{number}"))
                  }
                  VfsTerminalEndpoint::PtyMaster => Some(alloc::string::String::from("/dev/ptmx")),
                  VfsTerminalEndpoint::Console => Some(alloc::string::String::from("/dev/console")),
              },
              _ => handle.backing_path()
                         .map(alloc::string::String::from)
                         .or_else(|| handle.linked_tmpfile_path()),
          })
      })
      .ok()
      .flatten()
}

fn with_current_task<R>(f : impl FnOnce(&mut PerTaskFdRegistry, task::TaskId) -> VfsResult<R>)
                        -> VfsResult<R> {
    let task_id = current_task_id()?;
    with_registry(|reg| f(reg, task_id))
}

/// 取当前任务下 fd 对应句柄的可变引用（内部已加锁）。
pub fn with_current_io<R>(fd : usize,
                          f : impl FnOnce(&mut (dyn VfsIoHandle + '_)) -> VfsResult<R>)
                          -> VfsResult<R> {
    current_io_lease(fd)?.with_io(f)
}

/// 在临时句柄上执行可能阻塞的 I/O，等待期间不持有全局注册表或 OFD 锁。
pub fn with_current_io_detached<R>(fd : usize,
                                   f : impl FnOnce(&mut (dyn VfsIoHandle + '_)) -> VfsResult<R>)
                                   -> VfsResult<R> {
    current_io_lease(fd)?.with_io_detached(f)
}

/// 捕获预备顺序读，等待和用户拷贝时不持有 OFD 锁。
pub fn prepare_current_read(fd : usize, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
    current_io_lease(fd)?.prepare_read(max_len)
}

/// 为当前任务安装普通描述符。
pub fn alloc_fd(handle : Box<dyn VfsIoHandle>) -> VfsResult<usize> {
    alloc_fd_with_flags(handle, false, false)
}

/// 创建打开文件描述并一次性发布编号和标志。错误时在锁外释放传入句柄。
pub fn alloc_fd_with_flags(handle : Box<dyn VfsIoHandle>,
                           cloexec : bool,
                           path_only : bool)
                           -> VfsResult<usize> {
    let handle = SharedIoHandle::new(handle, path_only);
    with_current_task(|reg, task| reg.install_fd(task, &handle, 0, cloexec))
}

/// 在同一张表中预留编号，锁外执行回写，成功后一次发布所有描述符和 CLOEXEC。
/// 外层错误表示预留或提交失败，内层保留回调的原始错误。回调不得更换当前任务的 fd 表。
pub fn alloc_fds_with<const N: usize, E>(handles : [Box<dyn VfsIoHandle>; N],
                                         cloexec : bool,
                                         writeback : impl FnOnce([usize; N]) -> Result<(), E>)
                                         -> VfsResult<Result<(), E>> {
    let handles = handles.map(|handle| SharedIoHandle::new(handle, false));
    let reservation = with_current_task(|reg, task| reg.reserve_fds::<N>(task))?;
    let result = writeback(reservation.fds());
    let commit = result.is_ok()
                       .then_some((handles.each_ref(), cloexec));
    with_registry(|reg| reg.finish_reservation(reservation, commit))?;
    Ok(result)
}

/// 管道和 socketpair 共用双端创建，用户回写看不到部分发布的描述符。
pub fn alloc_fd_pair_with<E>(first : Box<dyn VfsIoHandle>,
                             second : Box<dyn VfsIoHandle>,
                             cloexec : bool,
                             writeback : impl FnOnce(usize, usize) -> Result<(), E>)
                             -> VfsResult<Result<(), E>> {
    alloc_fds_with([first, second], cloexec, |[a, b]| {
        writeback(a, b)
    })
}

/// pidfd_getfd 在一次查表中复制目标任务的 OFD，直接安装为带 CLOEXEC 的本地 fd。
/// 调用方负责检查跨进程权限。源表已消失或源 fd 已关闭时返回 BadFd。
pub fn dup_fd_from_task(task_id : task::TaskId, fd : usize) -> VfsResult<usize> {
    with_current_task(|reg, current| {
        let source = reg.existing_handle(task_id, fd)?;
        reg.install_fd(current, &source, 0, true)
    })
}

/// POSIX 记录锁按进程和 inode 归属，关闭任意别名都应解锁；flock 在最后一次 OFD 释放时处理。
fn release_process_locks(handle : &SharedIoHandle) {
    let Some(pid) = task::current_process_task_snapshot().map(|snap| snap.pid) else {
        return;
    };
    if let Ok(meta) = handle.with_io(|io| io.metadata()) {
        if let Some(key) = inode_key_from_metadata(&meta) {
            release_process_inode_locks(pid, &key);
        }
    }
}

/// 在注册表锁外完成批量清理。已摘除的 fd 不可回滚，单个 close 失败也要清理其余槽位。
fn close_handles(handles : Vec<SharedIoHandle>, release_locks : bool) -> Vec<tty::TerminalId> {
    let mut terminal_ids = Vec::new();
    for handle in handles {
        if let Some(id) = handle.terminal_id() {
            if !terminal_ids.contains(&id) {
                terminal_ids.push(id);
            }
        }
        if release_locks {
            release_process_locks(&handle);
        }
        if let Err(error) = handle.close() {
            log::warn!("[vfs-fd] close failed: {error:?}");
        }
    }
    terminal_ids
}

/// 原子摘除当前任务的 fd。在锁外释放进程记录锁并报告同步关闭错误，成功时返回被摘除的 PTY 编号。
pub fn close_fd(fd : usize) -> VfsResult<Option<tty::TerminalId>> {
    let handle = with_current_task(|reg, task| reg.take_fd_for_close(task, fd))?;
    release_process_locks(&handle);
    let terminal = handle.terminal_id();
    handle.close()?;
    Ok(terminal)
}

/// 关闭闭区间内所有已打开 fd，忽略空洞和单个 close 错误，返回需处理挂断事件的 PTY。
pub fn close_fd_range(first : usize, last : usize) -> VfsResult<Vec<tty::TerminalId>> {
    let task = current_task_id()?;
    let handles = with_registry(|reg| reg.take_fd_range_for_close(task, first, last));
    Ok(close_handles(handles, true))
}

/// 请求全部打开句柄写回脏数据。
pub fn flush_all_open_files() -> VfsResult<()> {
    let handles = with_registry(|registry| registry.all_open_handles());
    let mut first_error = None;
    for handle in handles {
        if let Err(err) = handle.with_io(|io| io.flush()) {
            first_error.get_or_insert(err);
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// 当前任务下 `fd` 是否为 TTY 类字符设备。
pub fn current_fd_is_tty_char(fd : usize) -> VfsResult<bool> {
    with_current_io(fd, |handle| {
        Ok(handle.is_tty_char_device())
    })
}

/// 若 fd 是 UNIX98 PTY，返回一个共享同一打开文件描述状态的端点快照。
///
/// syscall 层用它路由 termios/窗口/作业控制 ioctl；普通 console 返回 `None`，
/// 继续使用兼容的全局控制台 API。
pub fn current_pty_endpoint(fd : usize) -> VfsResult<Option<tty::PtyEndpointHandle>> {
    with_current_io(fd, |handle| {
        Ok(impl_fd_session::pty_endpoint_for_handle(handle))
    })
}

/// 当前任务下 `fd` 是否为软件 RTC 字符设备。
pub fn current_fd_is_rtc(fd : usize) -> VfsResult<bool> {
    with_current_io(fd, |handle| {
        if handle.is_rtc_device() {
            return Ok(true);
        }
        Ok(handle.metadata()
                 .map(|m| m.mode == 0o20644)
                 .unwrap_or(false))
    })
}

/// `dup(oldfd)`：复制到 ≥ `minfd` 的最低可用 fd。
pub fn dup_fd(oldfd : usize, minfd : usize) -> VfsResult<usize> {
    dup_fd_with_cloexec(oldfd, minfd, false)
}

/// F_DUPFD / F_DUPFD_CLOEXEC 在同一个临界区内取源、分配编号并安装独立的描述符标志。
pub fn dup_fd_with_cloexec(oldfd : usize, minfd : usize, cloexec : bool) -> VfsResult<usize> {
    with_current_task(|reg, task| reg.dup_fd_for_task(task, oldfd, minfd, cloexec))
}

/// 指定编号的原子替换，返回被替换的 PTY 编号。
pub fn dup3_fd(oldfd : usize, newfd : usize, cloexec : bool) -> VfsResult<Option<tty::TerminalId>> {
    if oldfd == newfd {
        current_io_lease(oldfd)?;
        return Ok(None);
    }
    let displaced =
        with_current_task(|reg, task| reg.dup3_fd_for_task(task, oldfd, newfd, cloexec))?;
    let terminal = displaced.as_ref().and_then(SharedIoHandle::terminal_id);
    if let Some(handle) = displaced {
        release_process_locks(&handle);
        // 新槽位已经发布，不能用被覆盖对象的关闭错误否定这次替换。
        if let Err(error) = handle.close() {
            log::warn!("[vfs-fd] dup3 displaced close failed: {error:?}");
        }
    }
    Ok(terminal)
}

/// `fcntl(F_GETFD)`。
pub fn get_fd_flags(fd : usize) -> VfsResult<usize> {
    with_current_task(|reg, task_id| reg.get_fd_flags(task_id, fd))
}

/// `fcntl(F_SETFD)`。
pub fn set_fd_flags(fd : usize, val : usize) -> VfsResult<()> {
    with_current_task(|reg, task_id| reg.set_fd_flags(task_id, fd, val))
}

/// 给当前任务 fd 区间内所有已打开 fd 设置/清除 `FD_CLOEXEC`；未打开 fd 忽略。
pub fn set_fd_range_cloexec(first : usize, last : usize, cloexec : bool) -> VfsResult<()> {
    with_current_task(|reg, task_id| reg.set_fd_range_cloexec(task_id, first, last, cloexec))
}

/// 当前任务下 `fd` 是否为 `O_PATH` 句柄。
pub fn is_path_only_fd(fd : usize) -> VfsResult<bool> {
    with_current_task(|reg, task_id| reg.is_fd_path_only(task_id, fd))
}

pub use impl_fd_session::file_lock::{
    flock_op, inode_key_from_metadata, posix_getlk, posix_setlk,
    release_process_all_locks, release_process_inode_locks, Flock, InodeKey, F_RDLCK, F_UNLCK,
    F_WRLCK, LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN,
};

/// fork 时初始化子任务 fd 表（仅默认 stdio，spawn 路径）。
pub fn init_child_fd_table(child_id : task::TaskId) {
    with_registry(|registry| registry.init_child_fd_table(child_id));
}

/// fork 创建独立表，槽位快照写时复制，打开文件描述保持共享。
pub fn copy_fd_table_from_parent(child_id : task::TaskId, parent_id : task::TaskId) {
    let retired = with_registry(|reg| reg.copy_fd_table_from_parent(child_id, parent_id));
    close_handles(retired, false);
}

/// CLONE_FILES 共享整个描述符表，与是否共享 cwd 无关。
pub fn share_fd_table_from_parent(child_id : task::TaskId, parent_id : task::TaskId) {
    let retired = with_registry(|reg| reg.share_fd_table_from_parent(child_id, parent_id));
    close_handles(retired, false);
}

/// CLOSE_RANGE_UNSHARE 在修改之前让当前任务脱离共享表，保持所有 OFD 身份。
pub fn unshare_fd_table() -> VfsResult<()> {
    let task = current_task_id()?;
    with_registry(|reg| reg.unshare_fd_table(task));
    Ok(())
}

/// exec 提交后分离共享表并摘除带 CLOEXEC 的槽位，返回需处理挂断事件的 PTY。
pub fn close_cloexec_fds_for_current_task() -> VfsResult<Vec<tty::TerminalId>> {
    let task = current_task_id()?;
    let handles = with_registry(|reg| reg.take_cloexec_fds_for_task(task));
    Ok(close_handles(handles, true))
}

/// 任务退出后释放表的成员引用。进程记录锁由退出路径按进程清理。
pub fn drop_task_fd_table(task_id : task::TaskId) -> Vec<tty::TerminalId> {
    let retired = with_registry(|registry| registry.drain_task_fd_table(task_id));
    close_handles(retired, false)
}

#[cfg(feature = "self_test")]
mod tests;

/// 使用独立注册表检查描述符、打开文件描述和等待对象的寿命。
#[cfg(feature = "self_test")]
pub(super) fn self_test() {
    impl_fd_session::self_test();
    tests::run();
}
