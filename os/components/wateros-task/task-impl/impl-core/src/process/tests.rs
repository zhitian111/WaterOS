use alloc::sync::Arc;
use api_v0::{CloneFlags, ProcessId, ProcessState};

use super::ProcessRegistry;

#[test]
fn process_io_is_shared_by_threads_and_cleared_on_fork() {
    let mut registry = ProcessRegistry::new();
    let parent = registry.create_process_for_task(10, None, None)
                         .unwrap();
    registry.add_task_to_process(parent,
                                 10,
                                 12,
                                 CloneFlags::CLONE_THREAD,
                                 0,
                                 None)
            .unwrap();
    let leader_io = registry.process_io_for_task(10)
                            .unwrap();
    let thread_io = registry.process_io_for_task(12)
                            .unwrap();
    assert!(Arc::ptr_eq(&leader_io, &thread_io));
    leader_io.account(true, 7);
    thread_io.account(false, 11);
    assert_eq!(registry.process_io_snapshot(10),
               Some([7, 11, 1, 1]));

    registry.create_process_like_fork(parent, 10, 13, None)
            .unwrap();
    assert_eq!(registry.process_io_snapshot(13),
               Some([0, 0, 0, 0]));
}

#[test]
fn wait_rolls_up_threads_and_descendants_only_once() {
    let mut registry = ProcessRegistry::new();
    let root = registry.create_process_for_task(10, None, None)
                       .unwrap();
    let child = registry.create_process_like_fork(root, 10, 11, None)
                        .unwrap();
    let grandchild = registry.create_process_like_fork(child, 11, 12, None)
                             .unwrap();
    registry.mark_task_exited(12, 0, 7)
            .unwrap();
    assert!(registry.detach_waited_child(root, grandchild)
                    .is_none());
    assert_eq!(registry.exited_child_ticks(child, grandchild),
               Some(7));
    assert_eq!(registry.waited_child_ticks(child),
               Some(0));
    let (_, ticks) = registry.detach_waited_child(child, grandchild)
                             .unwrap();
    assert_eq!(ticks, 7);
    assert_eq!(registry.waited_child_ticks(child),
               Some(7));
    let sibling = registry.create_process_like_fork(child, 11, 13, None)
                          .unwrap();
    assert_eq!(registry.waited_child_ticks(sibling),
               Some(0));
    registry.add_task_to_process(child,
                                 11,
                                 14,
                                 CloneFlags::CLONE_THREAD,
                                 0,
                                 None)
            .unwrap();
    registry.mark_task_exited(14, 0, 3)
            .unwrap();
    registry.mark_task_exited(14, 0, 3)
            .unwrap();
    assert!(registry.take_exited_member_tasks(child, |_| false)
                    .unwrap()
                    .is_empty());
    assert!(registry.process_task_snapshot(14)
                    .is_some());
    assert_eq!(registry.take_exited_member_tasks(child, |_| true)
                       .unwrap(),
               [14]);
    registry.mark_task_exited(11, 0, 2)
            .unwrap();
    assert_eq!(registry.exited_child_ticks(root, child),
               Some(12));
    assert_eq!(registry.waited_child_ticks(root),
               Some(0));
    assert_eq!(registry.detach_waited_child(root, child)
                       .unwrap()
                       .1,
               12);
    assert!(registry.detach_waited_child(root, child)
                    .is_none());
    assert_eq!(registry.waited_child_ticks(root),
               Some(12));
    assert_eq!(registry.waited_child_ticks(child), None);
}

#[test]
fn fork_clears_parent_death_signal() {
    let mut registry = ProcessRegistry::new();
    let parent_pid = registry.create_process_for_task(10, None, None)
                             .expect("create parent process");
    registry.set_parent_death_signal(parent_pid, 9)
            .expect("set parent death signal");

    let child_pid = registry.create_process_like_fork(parent_pid, 10, 11, None)
                            .expect("fork child process");

    assert_eq!(registry.get_parent_death_signal(parent_pid),
               Some(9));
    assert_eq!(registry.get_parent_death_signal(child_pid),
               Some(0));
}

#[test]
fn fork_clears_child_subreaper() {
    let mut registry = ProcessRegistry::new();
    let parent_pid = registry.create_process_for_task(10, None, None)
                             .expect("create parent process");
    registry.set_process_child_subreaper(parent_pid, true)
            .expect("set child subreaper");

    let child_pid = registry.create_process_like_fork(parent_pid, 10, 11, None)
                            .expect("fork child process");

    assert_eq!(registry.process_child_subreaper(parent_pid),
               Some(true));
    assert_eq!(registry.process_child_subreaper(child_pid),
               Some(false));
}

#[test]
fn reparents_to_nearest_living_subreaper() {
    let mut registry = ProcessRegistry::new();
    let init_pid = registry.create_process_for_task(1, None, None)
                           .expect("create init process");
    let subreaper = registry.create_process_for_task(10, Some(init_pid), None)
                            .expect("create subreaper process");
    registry.set_process_child_subreaper(subreaper, true)
            .expect("set child subreaper");
    let parent = registry.create_process_for_task(20, Some(subreaper), None)
                         .expect("create parent process");
    let orphan = registry.create_process_for_task(30, Some(parent), None)
                         .expect("create orphan process");

    registry.mark_process_exited(parent, 0)
            .expect("parent exits");
    assert_eq!(registry.process_snapshot(orphan)
                       .unwrap()
                       .parent_pid,
               Some(subreaper));

    registry.mark_process_exited(subreaper, 0)
            .expect("subreaper exits");
    assert_eq!(registry.process_snapshot(orphan)
                       .unwrap()
                       .parent_pid,
               Some(init_pid));
}

#[test]
fn resolves_process_identity_directly_from_task() {
    let mut registry = ProcessRegistry::new();
    let parent_pid = registry.create_process_for_task(10, None, None)
                             .expect("create parent process");
    let child_pid = registry.create_process_like_fork(parent_pid, 10, 11, None)
                            .expect("fork child process");

    assert_eq!(registry.process_identity_for_task(11),
               Some((child_pid, Some(parent_pid))));
    assert_eq!(registry.process_identity_for_task(99),
               None);
}

#[test]
fn selects_only_members_of_requested_process_group() {
    let mut registry = ProcessRegistry::new();
    let first = registry.create_process_for_task(10, None, None)
                        .expect("create first process");
    let second = registry.create_process_for_task(11, None, None)
                         .expect("create second process");
    let third = registry.create_process_for_task(12, None, None)
                        .expect("create third process");
    let pgid = ProcessId::from_raw(77);
    registry.set_process_pgid(first, pgid)
            .expect("move first process");
    registry.set_process_pgid(third, pgid)
            .expect("move third process");

    assert_eq!(registry.process_pids_in_pgid(pgid),
               alloc::vec![first, third]);
    assert!(!registry.process_pids_in_pgid(second)
                     .contains(&first));

    // wait 在进程表锁外检查 TCB。游标指向的 PCB 可能已由另一个等待者摘除。
    let earlier = registry.create_process_like_fork(first, 10, 13, None)
                          .unwrap();
    let other_group = registry.create_process_like_fork(first, 10, 14, None)
                              .unwrap();
    let later = registry.create_process_like_fork(first, 10, 15, None)
                        .unwrap();
    registry.set_process_pgid(other_group, second)
            .unwrap();
    for id in 13..=15 {
        registry.mark_task_exited(id, 0, 0)
                .unwrap();
    }
    assert_eq!(registry.next_exited_child(first, None, None)
                       .unwrap()
                       .pid,
               earlier);
    let (retired, _) = registry.detach_waited_child(first, earlier)
                               .unwrap();
    assert_eq!(retired.into_task_ids(), [13]);
    assert_eq!(registry.next_exited_child(first, None, Some(earlier))
                       .unwrap()
                       .pid,
               other_group);
    assert_eq!(registry.next_exited_child(first, Some(pgid), Some(earlier))
                       .unwrap()
                       .pid,
               later);
    assert!(registry.next_exited_child(first, None, Some(later))
                    .is_none());
}

#[test]
fn process_stays_exiting_until_every_thread_exits() {
    let mut registry = ProcessRegistry::new();
    let parent = registry.create_process_for_task(1, None, None)
                         .unwrap();
    let pid = registry.create_process_like_fork(parent, 1, 10, None)
                      .unwrap();
    registry.add_task_to_process(pid,
                                 10,
                                 11,
                                 CloneFlags::CLONE_THREAD,
                                 0,
                                 None)
            .expect("add member thread");

    registry.mark_process_exited(pid, 9)
            .expect("start process exit");
    assert_eq!(registry.process_snapshot(pid)
                       .unwrap()
                       .state,
               ProcessState::Exiting(9));
    assert!(registry.detach_waited_child(parent, pid)
                    .is_none());

    assert!(!registry.mark_task_exited(10, 9, 0)
                     .expect("exit leader")
                     .process_completed);
    assert_eq!(registry.process_snapshot(pid)
                       .unwrap()
                       .state,
               ProcessState::Exiting(9));
    assert!(registry.detach_waited_child(parent, pid)
                    .is_none());

    assert!(registry.mark_task_exited(11, 9, 0)
                    .expect("exit final member")
                    .process_completed);
    assert_eq!(registry.process_snapshot(pid)
                       .unwrap()
                       .state,
               ProcessState::Exited(9));
    assert!(registry.detach_waited_child(parent, pid)
                    .is_some());
    assert!(registry.detach_waited_child(parent, pid)
                    .is_none());
}

#[test]
fn exec_barrier_rejects_clone_until_thread_group_is_retained() {
    let mut registry = ProcessRegistry::new();
    let pid = registry.create_process_for_task(10, None, None)
                      .expect("create process");
    registry.add_task_to_process(pid,
                                 10,
                                 11,
                                 CloneFlags::CLONE_THREAD,
                                 0,
                                 None)
            .expect("add existing member");

    assert_eq!(registry.begin_process_exec(pid, 10)
                       .expect("begin exec"),
               alloc::vec![10, 11]);
    assert!(registry.add_task_to_process(pid,
                                         10,
                                         12,
                                         CloneFlags::CLONE_THREAD,
                                         0,
                                         None)
                    .is_err());

    registry.retain_only_task_in_process(pid, 10)
            .expect("finish exec");
    registry.add_task_to_process(pid,
                                 10,
                                 13,
                                 CloneFlags::CLONE_THREAD,
                                 0,
                                 None)
            .expect("clone after exec");
}

#[test]
fn parent_death_signal_tracks_creating_thread_once() {
    let mut registry = ProcessRegistry::new();
    let parent = registry.create_process_for_task(10, None, None)
                         .unwrap();
    registry.add_task_to_process(parent,
                                 10,
                                 11,
                                 CloneFlags::CLONE_THREAD,
                                 0,
                                 None)
            .unwrap();
    let child = registry.create_process_like_fork(parent, 11, 12, None)
                        .unwrap();
    registry.set_parent_death_signal(child, 9)
            .unwrap();

    let first = registry.mark_task_exited(10, 0, 0)
                        .unwrap();
    assert!(first.parent_death_notifications
                 .is_empty());
    let second = registry.mark_task_exited(11, 0, 0)
                         .unwrap();
    assert_eq!(second.parent_death_notifications,
               alloc::vec![super::ParentDeathNotification { pid : child,
                                                            signal : 9 }]);
    assert!(registry.mark_task_exited(11, 0, 0)
                    .unwrap()
                    .parent_death_notifications
                    .is_empty());
}

#[test]
fn exit_group_notifies_once_then_subreaper_death_notifies_again() {
    let mut registry = ProcessRegistry::new();
    let init = registry.create_process_for_task(1, None, None)
                       .unwrap();
    let subreaper = registry.create_process_for_task(10, Some(init), None)
                            .unwrap();
    registry.set_process_child_subreaper(subreaper, true)
            .unwrap();
    let parent = registry.create_process_for_task(20, Some(subreaper), None)
                         .unwrap();
    registry.add_task_to_process(parent,
                                 20,
                                 21,
                                 CloneFlags::CLONE_THREAD,
                                 0,
                                 None)
            .unwrap();
    let child = registry.create_process_like_fork(parent, 21, 30, None)
                        .unwrap();
    registry.set_parent_death_signal(child, 12)
            .unwrap();

    let notifications = registry.mark_process_exited(parent, 0)
                                .unwrap();
    assert_eq!(notifications,
               alloc::vec![super::ParentDeathNotification { pid : child,
                                                            signal : 12 }]);
    assert!(registry.mark_process_exited(parent, 0)
                    .unwrap()
                    .is_empty());
    assert_eq!(registry.process_snapshot(child)
                       .unwrap()
                       .parent_pid,
               Some(subreaper));

    let notifications = registry.mark_process_exited(subreaper, 0)
                                .unwrap();
    assert_eq!(notifications,
               alloc::vec![super::ParentDeathNotification { pid : child,
                                                            signal : 12 }]);
    assert_eq!(registry.process_snapshot(child)
                       .unwrap()
                       .parent_pid,
               Some(init));
}

#[test]
fn ordinary_last_thread_exit_reparents_children() {
    let mut registry = ProcessRegistry::new();
    let init = registry.create_process_for_task(1, None, None)
                       .unwrap();
    let parent = registry.create_process_for_task(10, Some(init), None)
                         .unwrap();
    let child = registry.create_process_like_fork(parent, 10, 11, None)
                        .unwrap();

    let result = registry.mark_task_exited(10, 0, 0)
                         .unwrap();
    assert!(result.process_completed);
    assert_eq!(registry.process_snapshot(child)
                       .unwrap()
                       .parent_pid,
               Some(init));
}

#[test]
fn fork_and_clone_inherit_calling_thread_comm() {
    let mut registry = ProcessRegistry::new();
    let parent = registry.create_process_for_task(10, None, None)
                         .unwrap();
    let mut comm = [0; 16];
    comm[..6].copy_from_slice(b"worker");
    registry.set_thread_comm(10, comm)
            .unwrap();
    let child = registry.create_process_like_fork(parent, 10, 11, None)
                        .unwrap();
    registry.add_task_to_process(parent,
                                 10,
                                 12,
                                 CloneFlags::CLONE_THREAD,
                                 0,
                                 None)
            .unwrap();
    assert_eq!(registry.get_thread_comm(11), Some(comm));
    assert_eq!(registry.get_thread_comm(12), Some(comm));
    assert_eq!(registry.process_snapshot(child)
                       .unwrap()
                       .leader_task_id,
               11);
}

#[test]
fn rollback_exec_and_wait_remove_both_thread_indexes() {
    let mut registry = ProcessRegistry::new();
    let parent = registry.create_process_for_task(10, None, None)
                         .unwrap();
    let child = registry.create_process_like_fork(parent, 10, 11, None)
                        .unwrap();
    let leader_tid = registry.process_task_snapshot(11)
                             .unwrap()
                             .tid;
    let (_, retired) = registry.detach_aborted_fork(11)
                               .unwrap();
    drop(retired);
    assert!(registry.task_id_for_thread(leader_tid)
                    .is_none());
    assert!(registry.process_identity_for_task(11)
                    .is_none());
    assert!(registry.process_snapshot(child)
                    .is_none());
    assert_eq!(registry.waited_child_ticks(parent),
               Some(0));

    let child = registry.create_process_like_fork(parent, 10, 11, None)
                        .unwrap();
    let leader_tid = registry.process_task_snapshot(11)
                             .unwrap()
                             .tid;
    for step in 0..3 {
        registry.add_task_to_process(child,
                                     11,
                                     12,
                                     CloneFlags::CLONE_THREAD,
                                     0,
                                     None)
                .unwrap();
        let tid = registry.process_task_snapshot(12)
                          .unwrap()
                          .tid;
        match step {
            0 => registry.abort_cloned_thread(12)
                         .unwrap(),
            1 => {
                registry.begin_process_exec(child, 11)
                        .unwrap();
                assert_eq!(registry.retain_only_task_in_process(child, 11)
                                   .unwrap(),
                           [12]);
            }
            _ => {
                registry.mark_task_exited(12, 0, 2)
                        .unwrap();
                assert_eq!(registry.take_exited_member_tasks(child, |_| true)
                                   .unwrap(),
                           [12]);
            }
        }
        assert!(registry.task_id_for_thread(tid)
                        .is_none());
        assert!(registry.process_identity_for_task(12)
                        .is_none());
        assert_eq!(registry.task_id_for_thread(leader_tid),
                   Some(11));
    }
    registry.mark_task_exited(11, 0, 3)
            .unwrap();
    let (retired, ticks) = registry.detach_waited_child(parent, child)
                                   .unwrap();
    assert_eq!(retired.into_task_ids(), [11]);
    assert_eq!(ticks, 5);
    assert!(registry.task_id_for_thread(leader_tid)
                    .is_none());
    assert!(registry.process_identity_for_task(11)
                    .is_none());
}

#[test]
fn subreaper_count_tracks_only_registered_processes() {
    let mut registry = ProcessRegistry::new();
    let pid = registry.create_process_for_task(10, None, None)
                      .unwrap();
    assert!(registry.set_process_child_subreaper(ProcessId::from_raw(42), true)
                    .is_err());
    assert_eq!(registry.subreaper_count, 0);
    registry.set_process_child_subreaper(pid, true)
            .unwrap();
    registry.set_process_child_subreaper(pid, true)
            .unwrap();
    assert_eq!(registry.subreaper_count, 1);
    registry.set_process_child_subreaper(pid, false)
            .unwrap();
    assert_eq!(registry.subreaper_count, 0);
}

#[test]
fn job_control_selects_one_waiter_and_retries_failed_writes() {
    use super::{ChildWaitTarget, JobChange, JobWaitOptions};
    let mut registry = ProcessRegistry::new();
    let parent = registry.create_process_for_task(1, None, None)
                         .unwrap();
    let child = registry.create_process_like_fork(parent, 1, 2, None)
                        .unwrap();
    let target = ChildWaitTarget::Specific(child);
    let wait = JobWaitOptions { stopped : true,
                                continued : true,
                                nowait : false };
    let peek = JobWaitOptions { nowait : true,
                                ..wait };
    let other_group = ChildWaitTarget::ProcessGroup(child);
    for change in [JobChange::Stopped(19),
                   JobChange::Continued]
    {
        match change {
            JobChange::Stopped(signo) => registry.mark_process_stopped(child, signo)
                                                 .unwrap(),
            JobChange::Continued => registry.mark_process_continued(child)
                                            .unwrap(),
        }
        assert!(registry.select_job_event(parent, other_group, wait)
                        .is_none());
        assert!(registry.select_job_event(child, target, wait)
                        .is_none());
        let observer = registry.select_job_event(parent, target, peek)
                               .unwrap();
        assert_eq!(observer.change(), change);
        let first = registry.select_job_event(parent, ChildWaitTarget::AnyChild, wait)
                            .unwrap();
        assert_eq!(first.pid(), child);
        // 此时第一个等待者正在锁外拷贝。其它线程不能重复取走事件。
        assert!(registry.select_job_event(parent, target, wait)
                        .is_none());
        assert!(!registry.restore_job_event(observer));
        assert!(registry.select_job_event(parent, target, wait)
                        .is_none());
        assert!(registry.restore_job_event(first));
        let retry = registry.select_job_event(parent,
                                              ChildWaitTarget::ProcessGroup(parent),
                                              wait)
                            .unwrap();
        assert_eq!(retry.change(), change);
        assert!(registry.select_job_event(parent, target, peek)
                        .is_none());
    }
}

#[test]
fn old_job_control_writes_cannot_change_a_later_event() {
    use super::{ChildWaitTarget, JobChange, JobWaitOptions};
    let mut registry = ProcessRegistry::new();
    let parent = registry.create_process_for_task(1, None, None)
                         .unwrap();
    let child = registry.create_process_like_fork(parent, 1, 2, None)
                        .unwrap();
    let target = ChildWaitTarget::Specific(child);
    let stopped = JobWaitOptions { stopped : true,
                                   continued : false,
                                   nowait : false };
    let continued = JobWaitOptions { stopped : false,
                                     continued : true,
                                     nowait : false };
    registry.mark_process_stopped(child, 19)
            .unwrap();
    assert!(registry.select_job_event(parent, target, continued)
                    .is_none());
    let old_stop = registry.select_job_event(parent, target, stopped)
                           .unwrap();
    registry.mark_process_continued(child)
            .unwrap();
    let old_continue = registry.select_job_event(parent, target, continued)
                               .unwrap();
    registry.mark_process_stopped(child, 19)
            .unwrap();
    // 后一次同号 stop 由另一等待者消费。旧 EFAULT 不能凭事件类型恢复它。
    let stop = registry.select_job_event(parent, target, stopped)
                       .unwrap();
    assert_eq!(stop.change(), JobChange::Stopped(19));
    assert!(!registry.restore_job_event(old_stop));
    assert!(registry.select_job_event(parent, target, stopped)
                    .is_none());
    registry.mark_process_continued(child)
            .unwrap();
    assert!(!registry.restore_job_event(old_continue));
    assert!(registry.select_job_event(parent, target, stopped)
                    .is_none());
    let next = registry.select_job_event(parent, target, continued)
                       .unwrap();
    assert_eq!(next.change(), JobChange::Continued);
    registry.mark_task_exited(2, 0, 0)
            .unwrap();
    assert!(!registry.restore_job_event(next));
    assert!(registry.select_job_event(parent, target, continued)
                    .is_none());
}
