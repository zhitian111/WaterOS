use super::*;

fn registry_with_process() -> SignalRegistry {
    let mut registry = SignalRegistry::new();
    registry.register_process(10, 100, 10);
    registry
}

#[test]
fn realtime_timer_replaces_disables_and_advances_without_drift() {
    let mut registry = registry_with_process();
    registry.set_action(100,
                        SIGALRM,
                        SignalAction { handler : 0x1000,
                                       ..SignalAction::default_action() })
            .unwrap();
    let first = IntervalTimerSpec { interval_ns : 10,
                                    value_ns : 20 };
    assert_eq!(registry.set_timer(10, ITIMER_REAL, first, 100)
                       .unwrap(),
               IntervalTimerSpec::default());
    assert_eq!(registry.get_timer(10, ITIMER_REAL, 105)
                       .unwrap()
                       .value_ns,
               15);

    let dispatches = registry.expire_realtime(145);
    assert_eq!(dispatches.len(), 1);
    assert_eq!(registry.get_timer(10, ITIMER_REAL, 145)
                       .unwrap()
                       .value_ns,
               5);
    assert_eq!(registry.pending(100)
                       .unwrap()
                       .bits(),
               SignalSet::from_bits(1 << (SIGALRM - 1)).bits());

    let old = registry.set_timer(10,
                                 ITIMER_REAL,
                                 IntervalTimerSpec::default(),
                                 146)
                      .unwrap();
    assert_eq!(old.value_ns, 4);
    assert_eq!(registry.get_timer(10, ITIMER_REAL, 1_000)
                       .unwrap()
                       .value_ns,
               0);
}

#[test]
fn standard_pending_coalesces_and_targets_lowest_unmasked_tid() {
    let mut registry = registry_with_process();
    registry.register_thread(100, 101, 11)
            .unwrap();
    registry.replace_mask(100,
                          SignalSet::from_bits(1 << (SIGALRM - 1)))
            .unwrap();
    let action = SignalAction { handler : 0x1000,
                                ..SignalAction::default_action() };
    registry.set_action(100, SIGALRM, action)
            .unwrap();

    let first = registry.send_process(10, SIGALRM)
                        .unwrap();
    let second = registry.send_process(10, SIGALRM)
                         .unwrap();
    assert_eq!(first.target_task_id, Some(101));
    assert_eq!(second.target_task_id, Some(101));
    assert_eq!(registry.pending(101)
                       .unwrap()
                       .bits()
                       .count_ones(),
               1);
}

#[test]
fn default_ignored_sigchld_stays_pending_without_interrupting_waits() {
    let mut registry = registry_with_process();

    let dispatch = registry.send_process(10, SIGCHLD)
                           .unwrap();
    assert_eq!(dispatch, SignalDispatch::pending(None));
    assert!(registry.pending(100)
                    .unwrap()
                    .contains(SIGCHLD));
    assert!(registry.has_deliverable(100)
                    .unwrap());
    assert!(!registry.has_interrupting_signal(100)
                     .unwrap());
    // 普通安全点会消费默认忽略信号，但发送动作本身不能产生 scheduler interrupt。
    assert_eq!(registry.take_deliverable(100), None);
}

#[test]
fn rechecking_interrupts_tracks_mask_changes_and_preserves_pending() {
    let mut registry = registry_with_process();
    registry.send_process(10, SIGCHLD)
            .unwrap();
    let mask = SignalSet::from_bits(1 << (SIGUSR1 - 1));
    registry.replace_mask(100, mask)
            .unwrap();
    registry.send_thread(100, SIGUSR1)
            .unwrap();
    assert!(!registry.has_interrupting_signal(100)
                     .unwrap());
    registry.replace_mask(100, SignalSet::from_bits(0))
            .unwrap();
    assert!(registry.has_interrupting_signal(100)
                    .unwrap());
    assert!(registry.pending(100)
                    .unwrap()
                    .contains(SIGUSR1));
    assert!(registry.pending(100)
                    .unwrap()
                    .contains(SIGCHLD));
}

#[test]
fn sigwait_still_wakes_for_default_ignored_sigchld() {
    let mut registry = registry_with_process();
    let mut wait_set = SignalSet::empty();
    wait_set.insert(SIGCHLD);
    registry.begin_signal_wait(100, wait_set)
            .unwrap();

    let dispatch = registry.send_process(10, SIGCHLD)
                           .unwrap();
    assert_eq!(dispatch,
               SignalDispatch::pending(Some(100)));
    assert_eq!(registry.take_pending(100, wait_set),
               Some(SIGCHLD));
}

#[test]
fn handler_effect_preserves_thread_or_process_pending_scope() {
    let mut registry = registry_with_process();
    let action = SignalAction { handler : 0x1000,
                                ..SignalAction::default_action() };
    registry.set_action(100, SIGILL, action)
            .unwrap();
    registry.set_action(100, SIGSEGV, action)
            .unwrap();

    registry.send_thread(100, SIGILL)
            .unwrap();
    let thread_effect = registry.take_deliverable(100);
    assert!(matches!(thread_effect,
                     Some(SignalEffect::Handler(PendingSignal { signal : SIGILL,
                                                                scope:
                                                                    PendingSignalScope::Thread,
                                                                .. }))));

    registry.send_process(10, SIGSEGV)
            .unwrap();
    let process_effect = registry.take_deliverable(100);
    assert!(matches!(process_effect,
                     Some(SignalEffect::Handler(PendingSignal { signal : SIGSEGV,
                                                                scope:
                                                                    PendingSignalScope::Process,
                                                                .. }))));
}

#[test]
fn shared_handlers_become_private_on_exec() {
    let mut registry = SignalRegistry::new();
    registry.register_process(10, 100, 10);
    let policy = super::ForkSignalPolicy { share_handlers : true,
                                           ..Default::default() };
    registry.fork_process(100, 20, 200, 20, policy)
            .unwrap();
    let mut caught = SignalAction::default_action();
    caught.handler = 0x4000;
    registry.set_action(100, SIGUSR1, caught)
            .unwrap();
    assert_eq!(registry.get_action(200, SIGUSR1)
                       .unwrap(),
               caught);
    registry.exec_process(200)
            .unwrap();
    assert_eq!(registry.get_action(200, SIGUSR1)
                       .unwrap(),
               SignalAction::default_action());
    assert_eq!(registry.get_action(100, SIGUSR1)
                       .unwrap(),
               caught);
}

#[test]
fn fork_copies_dispositions_and_mask_but_not_timer_or_pending() {
    let mut registry = registry_with_process();
    let action = SignalAction { handler : 0x2000,
                                flags : SA_RESTART,
                                ..SignalAction::default_action() };
    registry.set_action(100, SIGUSR1, action)
            .unwrap();
    registry.replace_mask(100,
                          SignalSet::from_bits(1 << (SIGUSR2 - 1)))
            .unwrap();
    registry.set_timer(10,
                       ITIMER_REAL,
                       IntervalTimerSpec { interval_ns : 0,
                                           value_ns : 50 },
                       100)
            .unwrap();
    registry.send_process(10, SIGUSR1)
            .unwrap();

    registry.fork_process(100, 20, 200, 20, Default::default())
            .unwrap();
    assert_eq!(registry.get_action(200, SIGUSR1)
                       .unwrap(),
               action);
    assert!(registry.current_mask(200)
                    .unwrap()
                    .contains(SIGUSR2));
    assert_eq!(registry.get_timer(20, ITIMER_REAL, 100)
                       .unwrap(),
               IntervalTimerSpec::default());
    assert!(registry.pending(200)
                    .unwrap()
                    .is_empty());
}

#[test]
fn cpu_timers_use_distinct_user_and_total_clocks() {
    let mut registry = registry_with_process();
    for (signal, handler) in [(SIGVTALRM, 0x3000),
                              (SIGPROF, 0x4000)]
    {
        registry.set_action(100,
                            signal,
                            SignalAction { handler,
                                           ..SignalAction::default_action() })
                .unwrap();
    }
    registry.set_timer(10,
                       ITIMER_VIRTUAL,
                       IntervalTimerSpec { interval_ns : 0,
                                           value_ns : 10 },
                       0)
            .unwrap();
    registry.set_timer(10,
                       ITIMER_PROF,
                       IntervalTimerSpec { interval_ns : 0,
                                           value_ns : 15 },
                       0)
            .unwrap();

    assert!(registry.account_cpu(10, 9, 9)
                    .unwrap()
                    .is_empty());
    let expired = registry.account_cpu(10, 1, 6)
                          .unwrap();
    assert_eq!(expired.len(), 2);
    assert!(registry.pending(100)
                    .unwrap()
                    .contains(SIGVTALRM));
    assert!(registry.pending(100)
                    .unwrap()
                    .contains(SIGPROF));
}

#[test]
fn realtime_generation_discards_stale_deadline_entries() {
    let mut registry = registry_with_process();
    registry.set_action(100,
                        SIGALRM,
                        SignalAction { handler : 0x5000,
                                       ..SignalAction::default_action() })
            .unwrap();
    registry.set_timer(10,
                       ITIMER_REAL,
                       IntervalTimerSpec { interval_ns : 0,
                                           value_ns : 20 },
                       100)
            .unwrap();
    registry.set_timer(10,
                       ITIMER_REAL,
                       IntervalTimerSpec { interval_ns : 0,
                                           value_ns : 40 },
                       100)
            .unwrap();

    assert!(registry.expire_realtime(120)
                    .is_empty());
    assert_eq!(registry.expire_realtime(140)
                       .len(),
               1);
}

#[test]
fn exec_preserves_ignore_pending_and_timer_but_resets_caught_handler() {
    let mut registry = registry_with_process();
    registry.set_action(100, SIGUSR1, SignalAction::ignore())
            .unwrap();
    registry.set_action(100,
                        SIGUSR2,
                        SignalAction { handler : 0x6000,
                                       ..SignalAction::default_action() })
            .unwrap();
    registry.set_timer(10,
                       ITIMER_REAL,
                       IntervalTimerSpec { interval_ns : 5,
                                           value_ns : 20 },
                       100)
            .unwrap();
    registry.send_thread(100, SIGUSR2)
            .unwrap();

    registry.exec_process(100)
            .unwrap();

    assert!(registry.get_action(100, SIGUSR1)
                    .unwrap()
                    .is_ignore());
    assert!(registry.get_action(100, SIGUSR2)
                    .unwrap()
                    .is_default());
    assert!(registry.pending(100)
                    .unwrap()
                    .contains(SIGUSR2));
    assert_eq!(registry.get_timer(10, ITIMER_REAL, 105)
                       .unwrap()
                       .value_ns,
               15);
}

#[test]
fn sigsuspend_restores_original_mask_through_signal_frame() {
    let mut registry = registry_with_process();
    registry.set_action(100,
                        SIGUSR1,
                        SignalAction { handler : 0x7000,
                                       ..SignalAction::default_action() })
            .unwrap();
    let original = SignalSet::from_bits(1 << (SIGUSR2 - 1));
    registry.replace_mask(100, original)
            .unwrap();
    registry.begin_sigsuspend(100, SignalSet::empty())
            .unwrap();
    registry.send_thread(100, SIGUSR1)
            .unwrap();

    let SignalEffect::Handler(pending) = registry.take_deliverable(100)
                                                 .unwrap()
    else {
        panic!("expected handler delivery");
    };
    assert_eq!(pending.previous_mask, original);
    let handler_mask = registry.current_mask(100)
                               .unwrap();
    assert!(handler_mask.contains(SIGUSR1));
    assert!(!handler_mask.contains(SIGUSR2));
    registry.replace_mask(100, pending.previous_mask)
            .unwrap();
    assert_eq!(registry.current_mask(100)
                       .unwrap(),
               original);
    registry.begin_sigsuspend(100, SignalSet::empty())
            .expect("delivery must clear the previous sigsuspend state");
    registry.end_sigsuspend(100)
            .unwrap();
}

#[test]
fn blocked_default_terminate_remains_pending_until_unblocked() {
    let mut registry = registry_with_process();
    let mut blocked = SignalSet::empty();
    blocked.insert(SIGTERM);
    registry.replace_mask(100, blocked)
            .unwrap();

    let dispatch = registry.send_thread(100, SIGTERM)
                           .unwrap();
    assert_eq!(dispatch.delivery,
               SignalDelivery::Pending);
    assert_eq!(dispatch.target_task_id, None);
    assert!(registry.pending(100)
                    .unwrap()
                    .contains(SIGTERM));
    assert_eq!(registry.take_deliverable(100), None);

    registry.replace_mask(100, SignalSet::empty())
            .unwrap();
    assert_eq!(registry.take_deliverable(100),
               Some(SignalEffect::Terminate { signal : SIGTERM }));
}

#[test]
fn forced_fault_overrides_ignore_and_blocked_handler() {
    let mut registry = registry_with_process();
    registry.set_action(100, SIGSEGV, SignalAction::ignore())
            .unwrap();

    let dispatch = registry.force_thread_signal(100, SIGSEGV)
                           .unwrap();
    assert_eq!(dispatch,
               SignalDispatch::pending(Some(100)));
    assert_eq!(registry.get_action(100, SIGSEGV)
                       .unwrap(),
               SignalAction::default_action());
    assert_eq!(registry.take_deliverable(100),
               Some(SignalEffect::Terminate { signal : SIGSEGV }));

    let handler = SignalAction { handler : 0x8000,
                                 ..SignalAction::default_action() };
    registry.set_action(100, SIGSEGV, handler)
            .unwrap();
    let mut blocked = SignalSet::empty();
    blocked.insert(SIGSEGV);
    registry.replace_mask(100, blocked)
            .unwrap();

    registry.force_thread_signal(100, SIGSEGV)
            .unwrap();
    assert!(!registry.current_mask(100)
                     .unwrap()
                     .contains(SIGSEGV));
    assert_eq!(registry.get_action(100, SIGSEGV)
                       .unwrap(),
               SignalAction::default_action());
    assert_eq!(registry.take_deliverable(100),
               Some(SignalEffect::Terminate { signal : SIGSEGV }));
}

#[test]
fn forced_fault_preserves_unblocked_user_handler() {
    let mut registry = registry_with_process();
    let handler = SignalAction { handler : 0x8000,
                                 ..SignalAction::default_action() };
    registry.set_action(100, SIGSEGV, handler)
            .unwrap();

    registry.force_thread_signal(100, SIGSEGV)
            .unwrap();
    assert!(matches!(registry.take_deliverable(100),
                     Some(SignalEffect::Handler(PendingSignal {
                         signal: SIGSEGV,
                         action,
                         ..
                     })) if action == handler));
}

#[test]
fn sigkill_can_be_consumed_while_other_signals_remain_pending() {
    let mut registry = registry_with_process();
    registry.send_process(10, SIGKILL)
            .unwrap();
    registry.send_process(10, SIGTERM)
            .unwrap();

    assert!(registry.take_sigkill(100));
    assert!(!registry.take_sigkill(100));
    assert!(registry.pending(100)
                    .unwrap()
                    .contains(SIGTERM));
}

#[test]
fn stop_signals_are_decided_at_delivery_and_sigstop_is_immutable() {
    let mut registry = registry_with_process();
    assert_eq!(registry.set_action(100, SIGSTOP, SignalAction::ignore()),
               Err(SignalError::InvalidSignal));
    assert_eq!(registry.send_thread(100, SIGSTOP)
                       .unwrap()
                       .delivery,
               SignalDelivery::Stop);
    assert!(!registry.pending(100)
                     .unwrap()
                     .contains(SIGSTOP));

    registry.send_thread(100, SIGTSTP)
            .unwrap();
    assert_eq!(registry.take_deliverable(100),
               Some(SignalEffect::Stop { signal : SIGTSTP }));
}

#[test]
fn signal_64_is_valid_and_caught_sigcont_is_both_continue_and_pending() {
    let mut registry = registry_with_process();
    let handler = SignalAction { handler : 0x8000,
                                 ..SignalAction::default_action() };
    registry.set_action(100, NSIG, handler)
            .unwrap();
    registry.send_thread(100, NSIG)
            .unwrap();
    assert!(matches!(registry.take_deliverable(100),
                     Some(SignalEffect::Handler(PendingSignal { signal : NSIG, .. }))));

    registry.set_action(100, SIGCONT, handler)
            .unwrap();
    let dispatch = registry.send_process(10, SIGCONT)
                           .unwrap();
    assert_eq!(dispatch.delivery,
               SignalDelivery::Continue);
    assert!(matches!(registry.take_deliverable(100),
                     Some(SignalEffect::Handler(PendingSignal { signal : SIGCONT,
                                                                .. }))));
}

#[test]
fn alternate_stack_follows_fork_clone_and_exec_rules() {
    let mut registry = registry_with_process();
    let stack = AlternateSignalStack { sp : 0x8000,
                                       size : 0x4000,
                                       active_frames : 0 };
    registry.replace_alternate_stack(100, stack)
            .unwrap();

    registry.fork_process(100, 20, 200, 20, Default::default())
            .unwrap();
    assert_eq!(registry.alternate_stack(200)
                       .unwrap(),
               stack);

    registry.register_thread(100, 101, 11)
            .unwrap();
    assert_eq!(registry.alternate_stack(101)
                       .unwrap(),
               AlternateSignalStack::default());

    registry.exec_process(100)
            .unwrap();
    assert_eq!(registry.alternate_stack(100)
                       .unwrap(),
               AlternateSignalStack::default());
}

#[test]
fn active_alternate_stack_cannot_be_replaced() {
    let mut registry = registry_with_process();
    let stack = AlternateSignalStack { sp : 0x8000,
                                       size : 0x4000,
                                       active_frames : 0 };
    registry.replace_alternate_stack(100, stack)
            .unwrap();
    registry.enter_signal_frame(100, true)
            .unwrap();
    assert_eq!(registry.replace_alternate_stack(100, AlternateSignalStack::default()),
               Err(SignalError::AlternateStackActive));
    registry.leave_signal_frame(100, true)
            .unwrap();
    assert_eq!(registry.replace_alternate_stack(100, AlternateSignalStack::default()),
               Ok(stack));
}

#[test]
fn posix_timer_reloads_reports_overrun_and_deletes() {
    let mut registry = registry_with_process();
    registry.set_action(100,
                        SIGALRM,
                        SignalAction { handler : 0x9000,
                                       ..SignalAction::default_action() })
            .unwrap();
    let timer_id = registry.create_posix_timer(10, PosixTimerClock::Monotonic, SIGALRM)
                           .unwrap();
    registry.set_posix_timer(10,
                             timer_id,
                             IntervalTimerSpec { interval_ns : 10,
                                                 value_ns : 20 },
                             100,
                             1_000,
                             false)
            .unwrap();
    assert_eq!(registry.get_posix_timer(10, timer_id, 105, 1_005)
                       .unwrap()
                       .value_ns,
               15);
    assert_eq!(registry.expire_posix_timers(145, 1_045)
                       .len(),
               1);
    assert_eq!(registry.get_posix_timer_overrun(10, timer_id)
                       .unwrap(),
               2);
    assert_eq!(registry.get_posix_timer(10, timer_id, 145, 1_045)
                       .unwrap()
                       .value_ns,
               5);
    registry.delete_posix_timer(10, timer_id)
            .unwrap();
    assert_eq!(registry.get_posix_timer(10, timer_id, 145, 1_045),
               Err(SignalError::NoSuchTimer));
}

#[test]
fn posix_timers_are_not_inherited_and_are_removed_on_exec() {
    let mut registry = registry_with_process();
    let timer_id = registry.create_posix_timer(10, PosixTimerClock::Realtime, SIGALRM)
                           .unwrap();
    registry.fork_process(100, 20, 200, 20, Default::default())
            .unwrap();
    assert_eq!(registry.get_posix_timer(20, timer_id, 0, 0),
               Err(SignalError::NoSuchTimer));
    registry.exec_process(100)
            .unwrap();
    assert_eq!(registry.get_posix_timer(10, timer_id, 0, 0),
               Err(SignalError::NoSuchTimer));
}

#[test]
fn signalfd_commit_cannot_consume_a_later_senders_source() {
    let mut registry = registry_with_process();
    let first = PendingSignalSource { pid : 41,
                                      uid : 11,
                                      ..Default::default() };
    let later = PendingSignalSource { pid : 42,
                                      uid : 12,
                                      ..Default::default() };
    let set = SignalSet::from_bits(signal_bit(SIGUSR1).unwrap());
    registry.send_process_with_source(10, SIGUSR1, first)
            .unwrap();
    registry.send_process_with_source(10, SIGUSR1, later)
            .unwrap();
    let reserved = registry.take_pending_record(100, set)
                           .unwrap();
    // 用户拷贝期间再次产生同号信号。提交 reserved 无需再次查询或清除进程状态。
    registry.send_process_with_source(10, SIGUSR1, later)
            .unwrap();
    assert_eq!(reserved.source, first);
    assert_eq!(registry.take_pending_record(100, set)
                       .unwrap()
                       .source,
               later);
    assert_eq!(registry.take_pending_record(100, set),
               None);
}

#[test]
fn rollback_restores_first_sender_unless_action_became_ignore() {
    let mut registry = registry_with_process();
    let set = SignalSet::from_bits(signal_bit(SIGUSR1).unwrap());
    let first = PendingSignalSource { pid : 41,
                                      ..Default::default() };
    registry.send_thread_with_source(100, SIGUSR1, first)
            .unwrap();
    let reserved = registry.take_pending_record(100, set)
                           .unwrap();
    registry.send_thread(100, SIGUSR1)
            .unwrap();
    registry.restore_pending_record(100, reserved)
            .unwrap();
    assert_eq!(registry.take_pending_record(100, set),
               Some(reserved));
    registry.set_action(100, SIGUSR1, SignalAction::ignore())
            .unwrap();
    registry.restore_pending_record(100, reserved)
            .unwrap();
    assert_eq!(registry.take_pending_record(100, set),
               None);
}

#[test]
fn synchronous_fault_sources_follow_each_thread_and_keep_process_pending_separate() {
    let mut registry = registry_with_process();
    registry.register_thread(100, 101, 11)
            .unwrap();
    let set = SignalSet::from_bits(signal_bit(SIGSEGV).unwrap());
    let process = PendingSignalSource { pid : 99,
                                        ..Default::default() };
    registry.send_process_with_source(10, SIGSEGV, process)
            .unwrap();
    for task in [100, 101] {
        registry.send_thread(task, SIGSEGV)
                .unwrap();
        let source = PendingSignalSource { code : 1,
                                           fault_addr : task * 4096,
                                           ..Default::default() };
        registry.force_thread_signal_with_source(task, SIGSEGV, source)
                .unwrap();
    }
    for task in [101, 100] {
        let record = registry.take_pending_record(task, set)
                             .unwrap();
        assert_eq!(record.scope, PendingSignalScope::Thread);
        assert_eq!(record.source
                         .fault_addr,
                   task * 4096);
    }
    assert_eq!(registry.take_pending_record(100, set)
                       .unwrap()
                       .source,
               process);
}

#[test]
fn reused_identifier_cannot_inherit_pending_metadata() {
    let mut registry = registry_with_process();
    let source = PendingSignalSource { pid : 77,
                                       ..Default::default() };
    let set = SignalSet::from_bits(signal_bit(SIGUSR1).unwrap());
    registry.send_thread_with_source(100, SIGUSR1, source)
            .unwrap();
    registry.send_process_with_source(10, SIGUSR1, source)
            .unwrap();
    registry.drop_process(10);
    registry.register_process(10, 100, 10);
    registry.send_process(10, SIGUSR1)
            .unwrap();
    let record = registry.take_pending_record(100, set)
                         .unwrap();
    assert_eq!(record.scope,
               PendingSignalScope::Process);
    assert_eq!(record.source,
               PendingSignalSource::default());
}
