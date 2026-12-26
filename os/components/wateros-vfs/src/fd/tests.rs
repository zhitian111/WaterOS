//! 本地注册表自检，不占用运行任务的 TID 和描述符。

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

use api_v0::{
    VfsError, VfsIoHandle, VfsResourceKind, VfsResult, VFS_FIRST_DYNAMIC_FD, VFS_STDIN_FD,
};
use impl_fd_session::{ConsoleOutHandle, PerTaskFdRegistry, SharedIoHandle};

use super::FdIoLease;

struct Probe(Arc<AtomicUsize>);

// 故意不支持 duplicate：描述符别名、fork 和 unshare 都不能依赖这个操作。
impl VfsIoHandle for Probe {
    fn open_accmode(&self) -> u32 { 0 }

    fn close(&mut self) -> VfsResult<()> {
        self.0
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn alias_lifetime() {
    let mut reg = PerTaskFdRegistry::new();
    let (a, b, c) = (10, 11, 12);
    let closed = Arc::new(AtomicUsize::new(0));
    let source = SharedIoHandle::new(Box::new(Probe(closed.clone())), true);
    let fd = reg.install_fd(a, &source, 0, true)
                .expect("install");
    drop(source);
    assert_eq!(fd, VFS_FIRST_DYNAMIC_FD);
    let lease = FdIoLease::from(reg.fd_slot_for_task(a, fd)
                                   .expect("lease"));
    let weak = lease.downgrade();
    let state = lease.handle_state::<Probe, _>(|probe| probe.0.clone())
                     .expect("probe")
                     .expect("state");
    assert!(Arc::ptr_eq(&state, &closed));
    assert!(lease.handle_state::<ConsoleOutHandle, _>(|_| ())
                 .expect("type mismatch")
                 .is_none());

    let limit = task::nofile_rlimit_for_task(a) as usize;
    assert_eq!(reg.dup_fd_for_task(a, fd, limit, false),
               Err(VfsError::TooManyOpenFiles));
    let dup = reg.dup_fd_for_task(a, fd, 0, false)
                 .expect("dup");
    assert_eq!(reg.get_fd_flags(a, fd), Ok(1));
    assert_eq!(reg.get_fd_flags(a, dup), Ok(0));
    assert_eq!(reg.is_fd_path_only(a, dup), Ok(true));
    assert_eq!(reg.io_handle_for_task(a, dup)
                  .expect("dup OFD")
                  .downgrade()
                  .identity(),
               weak.identity());

    reg.copy_fd_table_from_parent(b, a);
    reg.set_fd_flags(b, fd, 0)
       .expect("clear child cloexec");
    assert_eq!(reg.get_fd_flags(a, fd), Ok(1));
    reg.share_fd_table_from_parent(c, a);
    reg.set_fd_range_cloexec(c, fd, usize::MAX, true)
       .expect("shared cloexec");
    assert_eq!(reg.get_fd_flags(a, dup), Ok(1));
    assert_eq!(reg.take_cloexec_fds_for_task(c)
                  .len(),
               2);
    assert_eq!(reg.get_fd_flags(c, fd),
               Err(VfsError::BadFd));
    assert_eq!(reg.get_fd_flags(a, fd), Ok(1));
    assert_eq!(reg.get_fd_flags(b, fd), Ok(0));

    let replacement = SharedIoHandle::new(Box::new(ConsoleOutHandle), false);
    let high = reg.install_fd(a, &replacement, 31, false)
                  .expect("sparse fd");
    assert_eq!(high, 31);
    let old = reg.dup3_fd_for_task(a, high, fd, false)
                 .expect("dup3")
                 .expect("replaced");
    assert_eq!(old.downgrade()
                  .identity(),
               weak.identity());
    old.close()
       .expect("close displaced");
    let reused = FdIoLease::from(reg.fd_slot_for_task(a, fd)
                                    .expect("reused fd"));
    assert_eq!(reused.resource_kind(),
               VfsResourceKind::Terminal);
    assert_ne!(reused.downgrade()
                     .identity(),
               weak.identity());
    assert_eq!(reg.take_fd_range_for_close(a, dup, usize::MAX)
                  .len(),
               2);
    assert_eq!(reg.install_fd(a, &replacement, 0, false),
               Ok(dup));
    reg.drain_task_fd_table(a);
    reg.drain_task_fd_table(b);
    reg.drain_task_fd_table(c);
    assert_eq!(reg.debug_counts(), (0, 0, 0));
    assert!(weak.upgrade()
                .is_some());
    assert_eq!(closed.load(Ordering::Relaxed), 0);
    drop(lease);
    assert!(weak.is_expired());
    assert!(weak.upgrade()
                .is_none());
    assert_eq!(closed.load(Ordering::Relaxed), 1);
}

fn table_binding() {
    let mut reg = PerTaskFdRegistry::new();
    let (parent, child, sibling) = (20, 21, 22);
    let terminal = SharedIoHandle::new(Box::new(ConsoleOutHandle), false);
    let old = reg.take_fd_for_close(parent, VFS_STDIN_FD)
                 .expect("take stdin");
    assert!(matches!(reg.take_fd_for_close(parent, VFS_STDIN_FD),
                     Err(VfsError::BadFd)));
    assert_eq!(reg.install_fd(parent, &terminal, 0, true),
               Ok(VFS_STDIN_FD));
    reg.share_fd_table_from_parent(child, parent);
    reg.share_fd_table_from_parent(sibling, parent);
    reg.unshare_fd_table(parent);
    assert!(!reg.is_fd_table_shared(parent));
    assert!(reg.is_fd_table_shared(child));
    reg.take_fd_for_close(parent, VFS_STDIN_FD)
       .expect("private close");
    assert_eq!(reg.get_fd_flags(child, VFS_STDIN_FD),
               Ok(1));
    reg.drain_task_fd_table(child);
    reg.init_child_fd_table(child);
    assert_eq!(reg.get_fd_flags(child, VFS_STDIN_FD),
               Ok(0));
    assert_eq!(reg.get_fd_flags(sibling, VFS_STDIN_FD),
               Ok(1));
    reg.drain_task_fd_table(parent);
    reg.drain_task_fd_table(child);
    reg.drain_task_fd_table(sibling);
    old.close()
       .expect("old stdin");
    assert_eq!(reg.debug_counts(), (0, 0, 0));
}

fn single_reservation() {
    let mut reg = PerTaskFdRegistry::new();
    let (parent, shared, copied) = (40, 41, 42);
    let terminal = SharedIoHandle::new(Box::new(ConsoleOutHandle), false);
    let reservation = reg.reserve_fds::<1>(parent)
                         .expect("reserve pidfd");
    let [fd] = reservation.fds();
    reg.share_fd_table_from_parent(shared, parent);
    assert!(matches!(reg.take_fd_for_close(shared, fd),
                     Err(VfsError::BadFd)));
    assert!(matches!(reg.dup3_fd_for_task(shared, 0, fd, false),
                     Err(VfsError::Busy)));
    assert_eq!(reg.install_fd(shared, &terminal, 0, false),
               Ok(fd + 1));
    reg.copy_fd_table_from_parent(copied, parent);
    assert_eq!(reg.install_fd(copied, &terminal, 0, false),
               Ok(fd));
    reg.finish_reservation(reservation, None)
       .expect("abort pidfd");
    let retry = reg.reserve_fds::<1>(shared)
                   .expect("reuse pidfd slot");
    assert_eq!(retry.fds(), [fd]);
    reg.finish_reservation(retry, Some(([&terminal], true)))
       .expect("publish pidfd");
    assert_eq!(reg.get_fd_flags(parent, fd), Ok(1));
    assert_eq!(reg.get_fd_flags(copied, fd), Ok(0));
    assert_eq!(reg.get_fd_flags(shared, fd + 1), Ok(0));
}

fn pair_reservation() {
    let mut reg = PerTaskFdRegistry::new();
    let (a, b, c) = (30, 31, 32);
    let terminal = SharedIoHandle::new(Box::new(ConsoleOutHandle), false);
    let pending = reg.reserve_fds::<2>(a)
                     .expect("reserve");
    let [first, second] = pending.fds();
    reg.share_fd_table_from_parent(b, a);
    assert_eq!(reg.get_fd_flags(b, first),
               Err(VfsError::BadFd));
    assert!(matches!(reg.dup3_fd_for_task(b, 0, second, false),
                     Err(VfsError::Busy)));
    assert_eq!(reg.install_fd(b, &terminal, 0, false),
               Ok(second + 1));
    reg.copy_fd_table_from_parent(c, a);
    assert_eq!(reg.install_fd(c, &terminal, 0, false),
               Ok(first));
    reg.finish_reservation(pending, None)
       .expect("abort writeback");
    let pair = reg.reserve_fds::<2>(b)
                  .expect("reserve after abort");
    assert_eq!(pair.fds(), [first, second]);
    reg.finish_reservation(pair,
                           Some(([&terminal, &terminal], true)))
       .expect("publish");
    assert_eq!(reg.get_fd_flags(a, first), Ok(1));
    assert_eq!(reg.get_fd_flags(a, second), Ok(1));
    assert_eq!(reg.get_fd_flags(c, second),
               Err(VfsError::BadFd));
    reg.drain_task_fd_table(a);
    reg.init_child_fd_table(a);
    assert_eq!(reg.get_fd_flags(a, first),
               Err(VfsError::BadFd));
    assert_eq!(reg.get_fd_flags(b, first), Ok(1));
}

pub(super) fn run() {
    alias_lifetime();
    table_binding();
    single_reservation();
    pair_reservation();
    assert!(impl_fd_session::poll_pipe_smoke(),
            "ppoll pipe");
    assert!(impl_fd_session::stream_pair_smoke(),
            "socketpair stream");
    log::info!("[vfs-fd] OFD, descriptor tables and descriptor reservations passed");
}
