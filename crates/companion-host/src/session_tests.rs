//! The GUI may receive a whole disconnect/reconnect cycle in a single poll.
use super::modern_admission_tests::{accepted, unthreaded_native_host};
use super::*;

fn observe(host: &mut SharedHost, revision: u64) -> ContextRef {
    let context = ContextRef {
        host_id: host.gate.host_id().into(),
        pane_id: "pane".into(),
        task_id: Some("build".into()),
        project_id: Some("project".into()),
        revision,
    };
    host.send(Request::ContextObserved {
        context: context.clone(),
    });
    context
}

fn proposal(context: &ContextRef) -> Reply {
    Reply::CognitionProposal {
        proposal: CognitionProposal {
            proposal_id: "suggestion".into(),
            digest: "a".repeat(64),
            context: context.clone(),
            change: ProposalChange::AgentTask {
                title: "Inspect".into(),
                goal: "Read the failure".into(),
            },
            explanation: "A failed build".into(),
        },
    }
}

fn notice(ctx: &ContextRef) -> Reply {
    Reply::CognitionNotice {
        notice: Notice {
            notice_id: "notice-1".into(),
            context: ctx.clone(),
            task_ref: "task:build".into(),
            mode: "report_status".into(),
            text: "Build failed".into(),
            explanation: "Task status".into(),
            evidence_refs: vec![],
            offer: None,
        },
    }
}

fn handoff(context: &ContextRef, id: &str) -> Reply {
    Reply::AgentHandoff {
        handoff: AgentHandoff {
            context: context.clone(),
            operation_id: id.into(),
            title: "Inspect".into(),
            goal: "Read the failure".into(),
        },
    }
}

fn reconnect() -> WorkerEvent {
    let mut reply = accepted("replacement", "new-boot");
    let Reply::HostAccepted { features, .. } = &mut reply else {
        unreachable!()
    };
    *features = worker_features(usize::MAX, true, false);
    WorkerEvent::Reply(reply)
}

#[test]
fn reconnect_in_one_poll_drops_unopened_cards_but_keeps_created_tasks() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.delegation_supported = true;
    host.gate.proposals_supported = true;
    host.gate.notices_supported = true;
    let ctx = observe(&mut host, 1);
    for reply in [
        proposal(&ctx),
        handoff(&ctx, "opened"),
        handoff(&ctx, "pending"),
        notice(&ctx),
    ] {
        events.send(WorkerEvent::Reply(reply)).unwrap();
    }
    assert!(host.poll());
    assert!(host.proposals.latest().is_some());
    assert!(!host.notices.is_empty());
    assert_eq!(host.take_handoff().unwrap().operation_id, "opened");
    host.handoff_created("opened", "linked-task");
    let held = host.gate.possible_body_token().cloned().unwrap();
    events.send(WorkerEvent::Disconnected).unwrap();
    events.send(reconnect()).unwrap();
    assert!(host.poll());
    assert!(host.gate.delegation_supported && host.gate.has_connection());
    assert!(host.take_handoff().is_none());
    assert!(host.proposals.latest().is_none());
    assert!(host.notices.is_empty());
    assert_eq!(
        host.handoffs.linked_tasks().collect::<Vec<_>>(),
        ["linked-task"]
    );
    assert_eq!(host.gate.possible_body_token(), Some(&held));
}

#[test]
fn withdrawing_clears_notices_and_proposals_before_any_worker_ack() {
    let (mut host, requests, events) = unthreaded_native_host();
    host.gate.notices_supported = true;
    host.gate.proposals_supported = true;
    let ctx = observe(&mut host, 1);
    events.send(WorkerEvent::Reply(notice(&ctx))).unwrap();
    events.send(WorkerEvent::Reply(proposal(&ctx))).unwrap();
    assert!(host.poll());
    assert!(!host.notices.is_empty() && host.proposals.latest().is_some());
    requests.try_iter().for_each(drop);

    host.send(Request::Withdraw);
    assert!(host.notices.is_empty());
    assert!(host.proposals.latest().is_none());
    host.approve_proposal("suggestion");
    host.notice_displayed("notice-1");
    host.dismiss_notice("notice-1");
    assert!(host.watch_task(&ctx).is_err());
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::WithdrawIntent { .. })
    ));
    assert!(requests.try_recv().is_err());
}

#[test]
fn unregistered_panes_cannot_bind_late_notices_or_proposals() {
    for withdrawing in [false, true] {
        let (mut host, _requests, events) = unthreaded_native_host();
        host.gate.notices_supported = true;
        host.gate.proposals_supported = true;
        let mut ctx = observe(&mut host, 1);
        if withdrawing {
            host.send(Request::Withdraw);
        } else {
            ctx.host_id = "another-host".into();
        }
        host.send(Request::ContextObserved {
            context: ctx.clone(),
        });
        events.send(WorkerEvent::Reply(notice(&ctx))).unwrap();
        events.send(WorkerEvent::Reply(proposal(&ctx))).unwrap();
        assert!(host.poll());
        assert!(host.notices.is_empty());
        assert!(host.proposals.latest().is_none());
        if !withdrawing {
            let current = observe(&mut host, 2);
            events.send(WorkerEvent::Reply(notice(&current))).unwrap();
            events.send(WorkerEvent::Reply(proposal(&current))).unwrap();
            assert!(host.poll());
            assert!(!host.notices.is_empty());
            assert!(host.proposals.latest().is_some());
        }
    }
}

#[test]
fn watch_task_requires_the_current_pane_and_a_live_worker() {
    let (mut host, requests, _events) = unthreaded_native_host();
    host.gate.proposals_supported = true;
    let old = observe(&mut host, 1);
    let ctx = observe(&mut host, 2);
    requests.try_iter().for_each(drop);
    assert!(host.watch_task(&old).is_err());
    assert!(requests.try_recv().is_err());
    host.watch_task(&ctx).unwrap();
    assert_eq!(
        requests.try_recv().unwrap(),
        Request::WatchTask {
            context: ctx.clone()
        }
    );
    drop(requests);
    assert!(host.watch_task(&ctx).is_err());
    assert!(host.failed);
}

#[test]
fn direct_goal_receipts_negotiate_independently_and_reset_on_reconnect() {
    let (mut host, _requests, events) = unthreaded_native_host();
    for supported in [true, false] {
        let mut reply = accepted("new", "boot");
        let Reply::HostAccepted { features, .. } = &mut reply else {
            unreachable!()
        };
        *features = worker_features(usize::MAX, false, false);
        if !supported {
            assert_eq!(features.pop(), Some(HostFeature::GoalReceiptsV1));
        }
        events.send(WorkerEvent::Disconnected).unwrap();
        events.send(WorkerEvent::Reply(reply)).unwrap();
        host.poll();
        assert!(host.gate.proposals_supported());
        assert_eq!(host.gate.goal_receipts_supported(), supported);
    }
    events.send(WorkerEvent::Disconnected).unwrap();
    host.poll();
    assert!(!host.gate.goal_receipts_supported());
}

#[test]
fn only_the_latest_matching_direct_action_updates_the_active_pane() {
    let (mut host, requests, events) = unthreaded_native_host();
    host.gate.proposals_supported = true;
    host.gate.goal_receipts_supported = true;
    let first = observe(&mut host, 1);
    requests.try_iter().for_each(drop);
    host.watch_task(&first).unwrap();
    let Request::WatchTaskReviewed {
        request_id: old,
        context,
    } = requests.try_recv().unwrap()
    else {
        panic!()
    };
    assert_eq!(context, first);

    let other = observe(&mut host, 2);
    assert_eq!(observe(&mut host, 1), first);
    requests.try_iter().for_each(drop);
    host.watch_task(&first).unwrap();
    let Request::WatchTaskReviewed { request_id, .. } = requests.try_recv().unwrap() else {
        panic!()
    };
    assert_ne!(old, request_id);
    let reply = |id: &str, ctx: &ContextRef, status: &str| {
        events
            .send(WorkerEvent::Reply(Reply::GoalActionResult {
                request_id: id.into(),
                context: ctx.clone(),
                status: status.into(),
            }))
            .unwrap();
    };
    reply(&old, &first, "goal_active");
    reply(&request_id, &other, "goal_active");
    events
        .send(WorkerEvent::Reply(Reply::CognitionProposalResult {
            proposal_id: None,
            status: "goal_active".into(),
        }))
        .unwrap();
    host.poll();
    assert!(host.proposals.status().is_empty());
    reply(&request_id, &first, "stale_context");
    reply(&request_id, &first, "goal_active");
    host.poll();
    assert!(host.proposals.status().contains("pane or task changed"));

    events
        .send(WorkerEvent::Reply(Reply::Goals {
            context: first.clone(),
            goals: vec![GoalView {
                goal_id: "g".into(),
                task_ref: "task:build".into(),
                notify_on: vec![TaskStatus::Succeeded],
                expires_at_ms: 10,
                origin: "explicit".into(),
            }],
        }))
        .unwrap();
    host.poll();
    host.watch_task(&first).unwrap();
    let Request::WatchTaskReviewed {
        request_id: watch, ..
    } = requests.try_recv().unwrap()
    else {
        panic!()
    };
    host.cancel_goal("g");
    let Request::GoalCancelReviewed {
        request_id: cancel,
        context,
        goal_id,
    } = requests.try_recv().unwrap()
    else {
        panic!()
    };
    assert_eq!(context, first);
    assert_eq!(goal_id, "g");
    reply(&cancel, &first, "goal_cancelled");
    reply(&watch, &first, "goal_active");
    host.poll();
    assert!(host.proposals.status().starts_with("Stopped watching"));
    assert_eq!(
        host.proposals.goals().len(),
        1,
        "only a Goals update changes the list"
    );
}

#[test]
fn lock_retires_goal_actions_and_older_coordinators_never_receive_reviewed_requests() {
    let (mut host, requests, events) = unthreaded_native_host();
    host.gate.proposals_supported = true;
    let ctx = observe(&mut host, 1);
    requests.try_iter().for_each(drop);
    let watch = Request::WatchTaskReviewed {
        request_id: "id".into(),
        context: ctx.clone(),
    };
    host.send(watch.clone());
    assert!(requests.try_recv().is_err());
    host.gate.goal_receipts_supported = true;
    host.send(watch.clone());
    assert_eq!(requests.try_recv(), Ok(watch));
    events
        .send(WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
            reason: "desktop_locked_or_unknown".into(),
        }))
        .unwrap();
    events
        .send(WorkerEvent::Reply(Reply::GoalActionResult {
            request_id: "id".into(),
            context: ctx,
            status: "goal_active".into(),
        }))
        .unwrap();
    host.poll();
    assert!(host.proposals.status().is_empty());
}

#[test]
fn legacy_watch_acknowledgements_never_follow_a_prior_pane_into_a_new_action() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.proposals_supported = true;
    let send = |status: &str| {
        events
            .send(WorkerEvent::Reply(Reply::CognitionProposalResult {
                proposal_id: None,
                status: status.into(),
            }))
            .unwrap();
    };
    let first = observe(&mut host, 1);
    host.watch_task(&first).unwrap();
    send("goal_active");
    host.poll();
    assert!(host.proposals.status().starts_with("Eva is watching"));

    host.watch_task(&first).unwrap();
    let second = observe(&mut host, 2);
    host.watch_task(&second).unwrap();
    for outcome in ["goal_already_active", "goal_active"] {
        send(outcome);
        host.poll();
        assert!(host.proposals.status().is_empty());
    }
    host.watch_task(&second).unwrap();
    send("goal_already_active");
    host.poll();
    assert!(host.proposals.status().contains("already watching"));
}

#[test]
fn legacy_actions_drain_even_when_the_window_has_no_current_context() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.proposals_supported = true;
    let first = observe(&mut host, 1);
    host.watch_task(&first).unwrap();
    host.unbind_card_context();
    let deliver = |host: &mut SharedHost| {
        events
            .send(WorkerEvent::Reply(Reply::CognitionProposalResult {
                proposal_id: None,
                status: "goal_active".into(),
            }))
            .unwrap();
        host.poll();
    };
    deliver(&mut host);
    assert!(host.proposals.status().is_empty());
    let next = observe(&mut host, 2);
    host.watch_task(&next).unwrap();
    deliver(&mut host);
    assert!(host.proposals.status().starts_with("Eva is watching"));
    host.watch_task(&next).unwrap();
    events
        .send(WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
            reason: "desktop_locked_or_unknown".into(),
        }))
        .unwrap();
    deliver(&mut host);
    assert!(host.proposals.status().is_empty());
}

#[test]
fn reconnect_in_one_poll_releases_voice_request_and_provider_check() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.voice_text_supported = true;
    host.gate.provider_controls_supported = true;
    let context = observe(&mut host, 1);
    host.request_voice_text_review(&context, MemoryScope::Global)
        .unwrap();
    events
        .send(WorkerEvent::Reply(Reply::ProviderCheckResult {
            view: provider::ConnectionTestView {
                role: provider::ModelRole::Work,
                phase: provider::ConnectionPhase::Checking,
                status: "checking".into(),
                estimated_micro_usd: None,
                usage_reported: false,
            },
        }))
        .unwrap();
    assert!(host.poll());
    assert!(host.provider_card.test().is_some() && host.voice_text.pending());
    events.send(WorkerEvent::Disconnected).unwrap();
    events.send(reconnect()).unwrap();
    assert!(host.poll());
    assert!(!host.voice_text.pending());
    assert!(host.provider_card.test().is_none());
}

#[test]
fn lock_discards_revoked_approvals_and_unlock_restores_controls_without_refocusing() {
    let (mut host, requests, events) = unthreaded_native_host();
    host.gate.history_supported = true;
    host.gate.proposals_supported = true;
    host.gate.notices_supported = true;
    host.gate.proactivity_supported = true;
    let ctx = observe(&mut host, 1);
    let state = |remaining| {
        WorkerEvent::Reply(Reply::ProactivityState {
            context: ctx.clone(),
            view: ProactivityView {
                focus_remaining_ms: Some(remaining),
                task_remaining_ms: None,
                task_available: true,
                status: ProactivityStatus::Ready,
            },
        })
    };
    events.send(WorkerEvent::Reply(proposal(&ctx))).unwrap();
    events.send(WorkerEvent::Reply(notice(&ctx))).unwrap();
    events.send(state(1000)).unwrap();
    assert!(host.poll());
    assert!(!host.notices.is_empty());
    assert!(host.proposals.latest().is_some() && host.proactivity(&ctx).is_some());
    events
        .send(WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
            reason: "desktop_locked_or_unknown".into(),
        }))
        .unwrap();
    assert!(host.poll());
    assert!(host.proactivity(&ctx).is_none());
    assert!(host.notices.is_empty());
    host.approve_proposal("suggestion");
    assert!(!requests
        .try_iter()
        .any(|r| matches!(r, Request::CognitionProposalApprove { .. })));
    events.send(state(800)).unwrap();
    events.send(WorkerEvent::Reply(notice(&ctx))).unwrap();
    assert!(host.poll());
    assert!(!host.notices.is_empty());
    assert_eq!(
        host.proactivity(&ctx).unwrap().focus_remaining_ms,
        Some(800)
    );
    host.control_proactivity(&ctx, ProactivityAction::EndFocus)
        .unwrap();
}

#[test]
fn delayed_conversation_and_transfer_do_not_replace_the_current_revision() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.conversation_supported = true;
    host.gate.conversation_transfer_supported = true;
    let old = observe(&mut host, 1);
    let deliver = |ctx: &ContextRef| {
        events
            .send(WorkerEvent::Reply(Reply::ConversationContext {
                context: ctx.clone(),
                conversation_id: "thread".into(),
                paused: false,
                selection_expires_in_ms: None,
                turn_id: None,
                used_turn_ids: vec![],
                used_turns: vec![],
                used_compacted_turn_ids: vec![],
            }))
            .unwrap();
        events
            .send(WorkerEvent::Reply(Reply::ConversationTransfer {
                context: ctx.clone(),
                status: "exported".into(),
                code: Some("b".repeat(32)),
            }))
            .unwrap();
    };
    host.send(Request::ConversationTransferExport {
        context: old.clone(),
    });
    deliver(&old);
    assert!(host.poll());
    let current = observe(&mut host, 2);
    assert!(host.take_conversation().is_none());
    assert!(host.take_conversation_transfer().is_none());
    host.send(Request::ConversationTransferExport {
        context: current.clone(),
    });
    deliver(&current);
    deliver(&old);
    assert!(host.poll());
    assert!(
        matches!(host.take_conversation(), Some(Reply::ConversationContext { context, .. }) if context == current)
    );
    assert!(
        matches!(host.take_conversation_transfer(), Some(Reply::ConversationTransfer { context, .. }) if context == current)
    );
}

#[test]
fn saturated_queue_closes_cards_and_discards_private_replies() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.proposals_supported = true;
    let ctx = observe(&mut host, 1);
    events.send(WorkerEvent::Reply(proposal(&ctx))).unwrap();
    events
        .send(WorkerEvent::Reply(Reply::Dialogue {
            turn_id: "turn".into(),
            context: ctx,
            status: "generated".into(),
            reply: Some("private".into()),
        }))
        .unwrap();
    assert!(host.poll());
    assert!(host.proposals.latest().is_some());
    let generation = host.work_card_withdrawal_generation();
    for _ in 0..WORKER_QUEUE_CAPACITY {
        host.send(Request::Resync);
    }
    assert!(host.failed);
    assert_ne!(host.work_card_withdrawal_generation(), generation);
    assert!(host.take_dialogue().is_none());
    assert!(host.proposals.latest().is_none());
}

#[test]
fn locking_invalidates_earlier_plan_requests_and_allows_a_fresh_read_after_unlock() {
    for controls in [false, true] {
        let (mut host, _requests, events) = unthreaded_native_host();
        host.gate.history_supported = true;
        host.gate.proposals_supported = true;
        host.gate.delegation_supported = true;
        host.gate.proactivity_supported = controls;
        let ctx = observe(&mut host, 1);
        let state = |status| {
            WorkerEvent::Reply(Reply::ProactivityState {
                context: ctx.clone(),
                view: ProactivityView {
                    focus_remaining_ms: None,
                    task_remaining_ms: None,
                    task_available: false,
                    status,
                },
            })
        };
        let request = Request::PlanCatalog {
            context: ctx.clone(),
        };
        let result = |status: &str| {
            WorkerEvent::Reply(Reply::PlanCatalogResult {
                context: ctx.clone(),
                status: status.into(),
            })
        };
        host.send(request.clone());
        events
            .send(WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
                reason: "desktop_locked_or_unknown".into(),
            }))
            .unwrap();
        if controls {
            events
                .send(state(ProactivityStatus::DesktopUnusable))
                .unwrap();
        }
        assert!(host.poll());
        if controls {
            observe(&mut host, 1);
        }
        host.send(request.clone());
        events.send(result("before")).unwrap();
        events.send(result("locked")).unwrap();
        assert!(host.poll());
        assert!(host.take_plan().is_none());
        // A reply to this request arrives after the desktop is usable again.
        host.send(request.clone());

        if controls {
            events.send(state(ProactivityStatus::Ready)).unwrap();
            assert!(host.poll());
        } else {
            observe(&mut host, 1);
        }
        host.send(request);
        events.send(result("delayed")).unwrap();
        events.send(result("after")).unwrap();
        assert!(host.poll());
        assert!(
            matches!(host.take_plan(), Some(Reply::PlanCatalogResult { status, .. }) if status == "after")
        );
        assert!(host.take_plan().is_none());
    }
}

#[test]
fn changing_panes_does_not_dismiss_the_desktop_lock_or_accept_an_old_ready() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.history_supported = true;
    host.gate.proposals_supported = true;
    host.gate.delegation_supported = true;
    host.gate.proactivity_supported = true;
    let old = observe(&mut host, 1);
    let next = ContextRef {
        pane_id: "other".into(),
        revision: 2,
        ..old.clone()
    };
    let state = |context: &ContextRef, status| {
        WorkerEvent::Reply(Reply::ProactivityState {
            context: context.clone(),
            view: ProactivityView {
                focus_remaining_ms: None,
                task_remaining_ms: None,
                task_available: false,
                status,
            },
        })
    };
    events
        .send(state(&old, ProactivityStatus::DesktopUnusable))
        .unwrap();
    assert!(host.poll());
    host.send(Request::ContextObserved {
        context: next.clone(),
    });
    for (context, visible) in [(&old, false), (&next, true)] {
        events
            .send(state(context, ProactivityStatus::Ready))
            .unwrap();
        assert!(host.poll());
        host.send(Request::PlanCatalog {
            context: next.clone(),
        });
        events
            .send(WorkerEvent::Reply(Reply::PlanCatalog {
                context: next.clone(),
                plans: vec![],
            }))
            .unwrap();
        assert!(host.poll());
        assert_eq!(host.take_plan().is_some(), visible);
    }
}

#[test]
fn created_handoffs_replay_only_after_a_valid_same_profile_reconnect() {
    for same_profile in [true, false] {
        let (mut host, requests, events) = open_composer();
        host.handoff_created("operation", "native-task");
        host.agent_task_status(
            "native-task",
            AgentTaskState::Working,
            AgentValidation::NotRun,
        );
        requests.try_iter().for_each(drop);
        events.send(WorkerEvent::Disconnected).unwrap();
        rejoin(&mut host, &requests, &events, replacement(same_profile));
        let replay: Vec<_> = requests.try_iter().collect();
        if same_profile {
            assert_eq!(replay, host.handoffs.reconnected());
            assert_eq!(replay.len(), 2);
        } else {
            assert!(replay.is_empty());
            host.agent_task_status(
                "native-task",
                AgentTaskState::Completed,
                AgentValidation::Passed,
            );
            assert!(requests.try_recv().is_err());
        }
    }
}

#[test]
fn queued_task_callbacks_cannot_cross_the_next_admission_handshake() {
    let (mut host, requests, events) = unthreaded_native_host();
    host.gate.agent_task_progress_supported = true;
    let worker = HostWorker {
        control: Arc::new(ControlWake::new().unwrap()),
        requests,
        events,
        stop: host.stop.clone(),
        metadata: host.metadata.clone(),
        host: host.gate.host.clone(),
        wake: || {},
        delegates: true,
        native_x11_window: None,
    };
    let reports = [
        Request::AgentHandoffReceipt {
            operation_id: "op".into(),
            outcome: HandoffOutcome::TaskCreated {
                agent_task_id: "native".into(),
            },
        },
        Request::AgentTaskStatus {
            operation_id: "op".into(),
            agent_task_id: "native".into(),
            state: AgentTaskState::Working,
            validation: AgentValidation::Running,
        },
        Request::AgentTaskProgress {
            operation_id: "op".into(),
            agent_task_id: "native".into(),
            runtime_id: "runtime".into(),
            epoch: 1,
            sequence: 2,
        },
    ];
    let controls = [
        Request::Retired {
            token: host.gate.token().cloned().unwrap(),
            presentation_serial: 10,
        },
        Request::ActivateHost {
            connection_nonce: "replacement".into(),
        },
    ];
    for request in reports.iter().chain(&controls) {
        host.send(request.clone());
    }
    let mut sent = vec![];
    worker
        .flush_pending(false, |request| {
            sent.push(request);
            Ok(())
        })
        .unwrap();
    assert_eq!(sent, controls);
    sent.clear();
    for request in &reports {
        host.send(request.clone());
    }
    worker
        .flush_pending(true, |request| {
            sent.push(request);
            Ok(())
        })
        .unwrap();
    assert_eq!(sent, reports);
}

fn open_composer() -> (
    SharedHost,
    mpsc::Receiver<Request>,
    mpsc::SyncSender<WorkerEvent>,
) {
    let (mut host, requests, events) = unthreaded_native_host();
    host.gate.token = None;
    host.gate.delegation_supported = true;
    let context = observe(&mut host, 1);
    events
        .send(WorkerEvent::Reply(handoff(&context, "operation")))
        .unwrap();
    assert!(host.poll());
    assert!(host.take_handoff().is_some());
    host.handoff_opened("operation");
    requests.try_iter().for_each(drop);
    (host, requests, events)
}

fn replacement(same_profile: bool) -> WorkerEvent {
    let mut handshake = reconnect();
    if !same_profile {
        let WorkerEvent::Reply(Reply::HostAccepted { companion_id, .. }) = &mut handshake else {
            unreachable!()
        };
        *companion_id = "different-profile".into();
    }
    handshake
}

fn rejoin(
    host: &mut SharedHost,
    requests: &mpsc::Receiver<Request>,
    events: &mpsc::SyncSender<WorkerEvent>,
    handshake: WorkerEvent,
) {
    events.send(handshake).unwrap();
    assert!(host.poll());
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::ActivateHost { .. })
    ));
    assert!(requests.try_recv().is_err());
    events
        .send(WorkerEvent::Reply(Reply::HostActivated {
            connection_nonce: "replacement".into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "surface".into(),
            admission_epoch: 1,
        }))
        .unwrap();
    assert!(host.poll());
    assert!(host.gate.admits_work_card());
}

#[test]
fn composer_outcome_survives_disconnect_before_or_after_the_gui_observes_it() {
    for (late, same_profile) in [(false, true), (true, true), (false, false), (true, false)] {
        let (mut host, requests, events) = open_composer();
        events.send(WorkerEvent::Disconnected).unwrap();
        if !late {
            assert!(host.poll());
        }
        host.handoff_unavailable("operation", "runtime_busy");
        host.handoff_closed("operation"); // A duplicate callback cannot change the reason.
        let expected = Request::AgentHandoffReceipt {
            operation_id: "operation".into(),
            outcome: HandoffOutcome::Unavailable {
                reason: "runtime_busy".into(),
            },
        };
        if late {
            // The worker discards this stale queued message on the next socket.
            assert_eq!(requests.try_recv().unwrap(), expected);
        }
        assert!(requests.try_recv().is_err());
        rejoin(&mut host, &requests, &events, replacement(same_profile));
        if same_profile {
            assert_eq!(requests.try_recv().unwrap(), expected);
        }
        assert!(host.take_handoff().is_none());
        assert!(requests.try_recv().is_err());
        events.send(WorkerEvent::Disconnected).unwrap();
        rejoin(&mut host, &requests, &events, reconnect());
        assert!(
            requests.try_recv().is_err(),
            "do not replay an old close on every later admission"
        );
    }
}

#[test]
fn composer_close_waits_for_matching_withdrawal_resume() {
    let (mut host, requests, events) = open_composer();
    host.send(Request::Withdraw);
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::WithdrawIntent { intent: 1, .. })
    ));
    events
        .send(WorkerEvent::Reply(Reply::WithdrawalReady {
            connection_nonce: "connection".into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "surface".into(),
            intent: 1,
            retired_token: None,
        }))
        .unwrap();
    assert!(host.poll());
    host.handoff_closed("operation");
    assert!(requests.try_recv().is_err());
    host.cancel_withdrawal();
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::ResumeWithdrawal { intent: 1, .. })
    ));
    for nonce in ["stale", "connection"] {
        events
            .send(WorkerEvent::Reply(Reply::WithdrawalResumed {
                connection_nonce: nonce.into(),
                host_id: "h".into(),
                incarnation: 1,
                surface_id: "surface".into(),
                intent: 1,
                retired_token: None,
                admission_epoch: 2,
            }))
            .unwrap();
        assert!(host.poll());
        if nonce == "connection" {
            assert_eq!(
                requests.try_recv().unwrap(),
                Request::AgentHandoffReceipt {
                    operation_id: "operation".into(),
                    outcome: HandoffOutcome::ComposerClosed,
                }
            );
        }
        assert!(requests.try_recv().is_err());
        assert!(host.take_handoff().is_none());
    }
}

#[test]
fn composer_close_waits_for_a_connection_that_negotiates_delegation() {
    let (mut host, requests, events) = open_composer();
    events.send(WorkerEvent::Disconnected).unwrap();
    assert!(host.poll());
    host.handoff_closed("operation");
    rejoin(
        &mut host,
        &requests,
        &events,
        WorkerEvent::Reply(accepted("replacement", "legacy-boot")),
    );
    assert!(!host.gate.delegation_supported);
    assert!(requests.try_recv().is_err());
    events.send(WorkerEvent::Disconnected).unwrap();
    rejoin(&mut host, &requests, &events, reconnect());
    assert_eq!(
        requests.try_recv().unwrap(),
        Request::AgentHandoffReceipt {
            operation_id: "operation".into(),
            outcome: HandoffOutcome::ComposerClosed,
        }
    );
    assert!(requests.try_recv().is_err());
}

fn spoken_review(context: &ContextRef) -> Reply {
    Reply::MemoryReview {
        context: context.clone(),
        review: MemoryReview {
            id: 42,
            digest: "a".repeat(64),
            generation: 1,
            change: MemoryChange::Put {
                scope: MemoryScope::Global,
                key: "voice-reply-1234567890abcdef".into(),
                value: "private spoken reply".into(),
                source_event_id: "voice:session:turn".into(),
                expected_revision: None,
                expires_at: None,
            },
            target: None,
        },
    }
}

fn voice_status(request_id: u64, status: &str) -> WorkerEvent {
    WorkerEvent::Reply(Reply::VoiceText {
        request_id,
        status: status.into(),
    })
}

#[test]
fn voice_and_history_controls_refuse_unregistered_or_withdrawing_panes() {
    let (mut host, requests, _events) = unthreaded_native_host();
    host.gate.voice_text_supported = true;
    host.gate.history_supported = true;
    let old = observe(&mut host, 1);
    let current = observe(&mut host, 2);
    requests.try_iter().for_each(drop);
    for context in [&old, &current] {
        if context == &current {
            host.send(Request::Withdraw);
            assert!(matches!(
                requests.try_recv(),
                Ok(Request::WithdrawIntent { .. })
            ));
        }
        assert!(host
            .request_voice_text_review(context, MemoryScope::Global)
            .is_err());
        assert!(host.forget_voice_text(context).is_err());
        assert!(host.request_history(context, false).is_err());
        assert!(!host.voice_text.pending() && !host.history.pending());
        assert!(requests.try_recv().is_err());
    }
}

#[test]
fn voice_and_history_queue_failures_are_reported_immediately() {
    for action in ["review", "forget", "history"] {
        let (mut host, requests, _events) = unthreaded_native_host();
        host.gate.voice_text_supported = true;
        host.gate.history_supported = true;
        let ctx = observe(&mut host, 1);
        drop(requests);
        let result = match action {
            "review" => host.request_voice_text_review(&ctx, MemoryScope::Global),
            "forget" => host.forget_voice_text(&ctx),
            _ => host.request_history(&ctx, false),
        };
        assert!(result.is_err(), "{action}");
        assert!(host.failed && !host.voice_text.pending() && !host.history.pending());
    }
}

#[test]
fn voice_invalid_scope_does_not_leave_a_request_without_a_matching_reply() {
    let (mut host, requests, _events) = unthreaded_native_host();
    host.gate.voice_text_supported = true;
    let ctx = observe(&mut host, 1);
    requests.try_recv().unwrap();
    assert!(host
        .request_voice_text_review(&ctx, MemoryScope::Task(String::new()))
        .is_err());
    assert!(requests.try_recv().is_err());
    assert!(!host.voice_text.pending());
    host.forget_voice_text(&ctx).unwrap();
}

#[test]
fn voice_review_switch_discards_the_old_offer_and_ignores_late_status() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.voice_text_supported = true;
    let old = observe(&mut host, 1);
    host.request_voice_text_review(&old, MemoryScope::Global)
        .unwrap();
    events
        .send(voice_status(1, "voice_text_requested"))
        .unwrap();
    host.poll();
    observe(&mut host, 1);
    assert!(host.voice_text.pending());
    let current = observe(&mut host, 2);
    assert!(!host.voice_text.pending());
    host.request_voice_text_review(&current, MemoryScope::Global)
        .unwrap();
    let revision = host.voice_text.revision();
    events
        .send(WorkerEvent::Reply(spoken_review(&old)))
        .unwrap();
    events
        .send(voice_status(1, "voice_text_review_ready"))
        .unwrap();
    assert!(host.poll());
    assert!(host.take_memory().is_none());
    assert_eq!(host.voice_text.revision(), revision);
    assert!(host.voice_text.pending());
    events
        .send(WorkerEvent::Reply(spoken_review(&current)))
        .unwrap();
    events
        .send(voice_status(2, "voice_text_review_ready"))
        .unwrap();
    assert!(host.poll());
    assert_eq!(host.take_memory(), Some(spoken_review(&current)));
    assert!(host.voice_text.status().contains("Memory review"));
}

#[test]
fn voice_completed_review_is_retired_with_its_card() {
    for action in ["change", "lock", "withdraw", "reconnect"] {
        let (mut host, _requests, events) = unthreaded_native_host();
        host.gate.voice_text_supported = true;
        let old = observe(&mut host, 1);
        host.request_voice_text_review(&old, MemoryScope::Global)
            .unwrap();
        events
            .send(WorkerEvent::Reply(spoken_review(&old)))
            .unwrap();
        events
            .send(voice_status(1, "voice_text_review_ready"))
            .unwrap();
        assert!(host.poll());
        assert!(host.voice_text.status().contains("Memory review"));
        let revision = host.voice_text.revision();
        match action {
            "change" => {
                observe(&mut host, 2);
            }
            "lock" => events
                .send(WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
                    reason: "desktop_locked_or_unknown".into(),
                }))
                .unwrap(),
            "withdraw" => host.send(Request::Withdraw),
            _ => {
                events.send(WorkerEvent::Disconnected).unwrap();
                events.send(reconnect()).unwrap();
            }
        }
        host.poll();
        assert!(host.take_memory().is_none(), "{action}");
        assert!(host.voice_text.status().is_empty(), "{action}");
        assert_ne!(host.voice_text.revision(), revision);
    }
}

#[test]
fn voice_forget_is_global_and_remains_available_on_lock() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.voice_text_supported = true;
    let ctx = observe(&mut host, 1);
    host.request_voice_text_review(&ctx, MemoryScope::Global)
        .unwrap();
    let lock = || {
        WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
            reason: "desktop_locked_or_unknown".into(),
        })
    };
    events.send(lock()).unwrap();
    assert!(host.poll());
    assert!(!host.voice_text.pending());
    host.forget_voice_text(&ctx).unwrap();
    events
        .send(voice_status(1, "desktop_locked_or_unknown"))
        .unwrap();
    events
        .send(voice_status(2, "voice_text_requested"))
        .unwrap();
    events.send(lock()).unwrap();
    assert!(host.poll());
    observe(&mut host, 2);
    assert!(host.voice_text.pending());
    assert!(host.voice_text.status().contains("forget"));
    events
        .send(voice_status(2, "voice_text_forgotten"))
        .unwrap();
    assert!(host.poll());
    assert!(!host.voice_text.pending());
    assert!(host.voice_text.status().contains("dropped"));
}

#[test]
fn queued_private_requests_never_cross_a_new_worker_handshake() {
    let (mut host, requests, events) = unthreaded_native_host();
    host.gate.voice_text_supported = true;
    host.gate.history_supported = true;
    let worker = HostWorker {
        control: Arc::new(ControlWake::new().unwrap()),
        requests,
        events,
        stop: host.stop.clone(),
        metadata: host.metadata.clone(),
        host: host.gate.host.clone(),
        wake: || {},
        delegates: false,
        native_x11_window: None,
    };
    let flush = |admitted| {
        let mut sent = vec![];
        let remaining = worker
            .flush_pending(admitted, |request| {
                sent.push(request);
                Ok(())
            })
            .unwrap();
        (remaining, sent)
    };
    // The socket was replaced before the GUI processed its disconnect.
    let ctx = observe(&mut host, 1);
    host.send(Request::Focus { focused: true });
    host.send(Request::Geometry {
        revision: 2,
        viewport: Rect {
            x: 0.,
            y: 0.,
            width: 800.,
            height: 600.,
        },
        candidates: vec![],
        exclusions: vec![],
    });
    host.send(Request::Input {
        active: true,
        selecting: true,
    });
    let dialogue = Request::DialogueStart {
        turn_id: "private".into(),
        context: ctx.clone(),
        text: "for the original profile only".into(),
        approved_selection: None,
    };
    host.send(dialogue.clone());
    host.request_voice_text_review(&ctx, MemoryScope::Global)
        .unwrap();
    host.request_history(&ctx, false).unwrap();
    let activate = Request::ActivateHost {
        connection_nonce: "new".into(),
    };
    host.send(activate.clone());
    assert_eq!(flush(false), (false, vec![activate]));
    host.send(dialogue.clone());
    assert_eq!(flush(true), (true, vec![dialogue.clone()]));

    let token = host.gate.token().cloned().unwrap();
    let withdraw = Request::WithdrawIntent {
        connection_nonce: "connection".into(),
        intent: 1,
        previous_token: Some(token.clone()),
    };
    let retired = Request::Retired {
        token,
        presentation_serial: 7,
    };
    host.send(Request::Withdraw);
    host.send(dialogue);
    host.send(retired.clone());
    assert_eq!(flush(true), (false, vec![withdraw, retired]));
}

#[test]
fn disconnected_forget_reports_uncertainty_and_never_carries_into_the_next_profile() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.voice_text_supported = true;
    let ctx = observe(&mut host, 1);
    host.forget_voice_text(&ctx).unwrap();
    host.send(Request::Focus { focused: true });
    events.send(WorkerEvent::Disconnected).unwrap();
    assert!(host.poll());
    assert!(host.metadata.lock().unwrap().iter().all(Option::is_none));
    assert!(!host.voice_text.pending());
    assert!(host.voice_text.status().contains("could not be confirmed"));
    events.send(replacement(false)).unwrap();
    events
        .send(voice_status(1, "voice_text_forgotten"))
        .unwrap();
    assert!(host.poll());
    assert!(host.voice_text.status().is_empty());
}

fn selection(ctx: &ContextRef, text: &str) -> SelectionEvidence {
    SelectionEvidence {
        context: ctx.clone(),
        text: text.into(),
        source_event_id: "command".into(),
        captured_at_ms: 1234,
        consent_id: "approval".into(),
    }
}

fn request_selection(host: &mut SharedHost, evidence: &SelectionEvidence) {
    host.send(Request::ContextAccessRequested {
        context: evidence.context.clone(),
        text: evidence.text.clone(),
        source_event_id: evidence.source_event_id.clone(),
        captured_at_ms: evidence.captured_at_ms,
    });
}

fn begin_packet(host: &mut SharedHost, ctx: &ContextRef, id: &str) -> Reply {
    host.send(Request::WorkspaceContextBegin {
        context: ctx.clone(),
        packet_id: id.into(),
        conversation: "workspace".into(),
        revision: 1,
        bytes: 1,
        digest: "a".repeat(64),
    });
    Reply::WorkspaceContextProgress {
        context: ctx.clone(),
        packet_id: id.into(),
        next_index: 0,
        received_bytes: 0,
    }
}

#[test]
fn switching_panes_retires_queued_reviews_and_late_packets_before_queue_limits() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.workspace_context_supported = true;
    let first = observe(&mut host, 1);
    let evidence = selection(&first, "private selection");
    request_selection(&mut host, &evidence);
    let stale = begin_packet(&mut host, &first, "stale");
    events
        .send(WorkerEvent::Reply(Reply::ContextAccessReview { evidence }))
        .unwrap();
    events.send(WorkerEvent::Reply(stale.clone())).unwrap();
    assert!(host.poll());
    let current = observe(&mut host, 2);
    assert!(host.take_context_access().is_none());
    let expected = begin_packet(&mut host, &current, "live");
    for _ in 0..9 {
        events.send(WorkerEvent::Reply(stale.clone())).unwrap();
    }
    events.send(WorkerEvent::Reply(expected.clone())).unwrap();
    assert!(host.poll());
    assert_eq!(host.take_context_access(), Some(expected));
    assert!(host.take_context_access().is_none());
    assert!(host.gate.admits_work_card());
}

#[test]
fn same_pane_replacements_ignore_old_selections_and_cancel_only_the_named_packet() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.workspace_context_supported = true;
    let ctx = observe(&mut host, 1);
    let old = selection(&ctx, "first");
    let fresh = selection(&ctx, "second");
    request_selection(&mut host, &old);
    request_selection(&mut host, &fresh);
    let stale = begin_packet(&mut host, &ctx, "old");
    let expected = begin_packet(&mut host, &ctx, "new");
    host.send(Request::WorkspaceContextCancel {
        context: ctx.clone(),
        packet_id: "old".into(),
    });
    let latest = Reply::ContextAccessReview { evidence: fresh };
    for r in [
        stale,
        Reply::ContextAccessReview { evidence: old },
        latest.clone(),
        expected.clone(),
    ] {
        events.send(WorkerEvent::Reply(r)).unwrap();
    }
    assert!(host.poll());
    assert_eq!(host.take_context_access(), Some(latest));
    host.send(Request::WorkspaceContextCancel {
        context: ctx,
        packet_id: "new".into(),
    });
    events.send(WorkerEvent::Reply(expected)).unwrap();
    assert!(host.poll());
    assert!(host.take_context_access().is_none());
}

fn dialogue_request(context: &ContextRef, turn_id: &str) -> Request {
    Request::DialogueStart {
        context: context.clone(),
        turn_id: turn_id.into(),
        text: "hello".into(),
        approved_selection: None,
    }
}

fn conversation_sources(context: &ContextRef, id: &str) -> Reply {
    Reply::ConversationContext {
        context: context.clone(),
        conversation_id: "session".into(),
        paused: false,
        selection_expires_in_ms: None,
        turn_id: Some(id.into()),
        used_turn_ids: vec!["prior".into()],
        used_turns: vec![HistorySource {
            turn_id: "prior".into(),
            user: "private input".into(),
            assistant: "private reply".into(),
        }],
        used_compacted_turn_ids: vec![],
    }
}

#[test]
fn same_context_retires_old_turn_sources_and_progress_when_sending_or_clearing() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.conversation_supported = true;
    host.gate.conversation_sources_supported = true;
    host.gate.dialogue_progress_supported = true;
    let ctx = observe(&mut host, 1);
    let emit = |turn: &str| {
        events
            .send(WorkerEvent::Reply(conversation_sources(&ctx, turn)))
            .unwrap();
        events
            .send(WorkerEvent::Reply(Reply::DialogueProgress {
                turn_id: turn.into(),
                context: ctx.clone(),
                phase: DialoguePhase::WaitingProvider,
            }))
            .unwrap();
    };
    host.send(dialogue_request(&ctx, "old"));
    emit("old");
    host.poll();
    host.send(dialogue_request(&ctx, "fresh"));
    assert!(host.take_conversation().is_none());
    assert!(host.take_dialogue().is_none());
    emit("fresh");
    emit("old");
    host.poll();
    assert_eq!(
        host.take_conversation(),
        Some(conversation_sources(&ctx, "fresh"))
    );
    assert!(matches!(host.take_dialogue(),Some(Reply::Dialogue {turn_id, ..}) if turn_id=="fresh"));
    assert!(host.take_dialogue().is_none());
    host.send(Request::ConversationControl {
        context: ctx.clone(),
        action: ConversationAction::Clear,
    });
    emit("fresh");
    host.poll();
    assert!(host.take_conversation().is_none() && host.take_dialogue().is_none());
}

#[test]
fn lock_or_withdrawal_cannot_resurrect_an_inflight_selection() {
    for lock in [true, false] {
        let (mut host, _requests, events) = unthreaded_native_host();
        let ctx = observe(&mut host, 1);
        let evidence = selection(&ctx, "private");
        request_selection(&mut host, &evidence);
        if lock {
            events
                .send(WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
                    reason: "desktop_locked_or_unknown".into(),
                }))
                .unwrap();
        } else {
            host.send(Request::Withdraw);
        }
        events
            .send(WorkerEvent::Reply(Reply::ContextAccessReview { evidence }))
            .unwrap();
        assert!(host.poll());
        assert!(host.take_context_access().is_none());
        if lock {
            let fresh = selection(&ctx, "fresh");
            request_selection(&mut host, &fresh);
            let expected = Reply::ContextAccessReview { evidence: fresh };
            events.send(WorkerEvent::Reply(expected.clone())).unwrap();
            host.poll();
            assert_eq!(host.take_context_access(), Some(expected));
        }
    }
}

#[test]
fn completed_dialogue_keeps_the_original_card_without_reviving_its_progress() {
    let (mut host, _requests, events) = unthreaded_native_host();
    let source = observe(&mut host, 1);
    host.send(dialogue_request(&source, "earlier"));
    let reply = |status: &str| Reply::Dialogue {
        turn_id: "earlier".into(),
        context: source.clone(),
        status: status.into(),
        reply: Some("answer for the old card".into()),
    };
    events.send(WorkerEvent::Reply(reply("generated"))).unwrap();
    host.poll();
    let current = observe(&mut host, 2);
    host.send(dialogue_request(&current, "current"));
    assert_eq!(
        host.take_dialogue(),
        Some(reply("generated_for_previous_context"))
    );
    let earlier = Reply::Dialogue {
        turn_id: "other".into(),
        context: source.clone(),
        status: "generated_for_previous_context".into(),
        reply: Some("late completion".into()),
    };
    events.send(WorkerEvent::Reply(earlier.clone())).unwrap();
    let progress = Reply::Dialogue {
        turn_id: "current".into(),
        context: current,
        status: "generating".into(),
        reply: None,
    };
    events.send(WorkerEvent::Reply(progress.clone())).unwrap();
    host.poll();
    assert_eq!(host.take_dialogue(), Some(earlier));
    assert_eq!(host.take_dialogue(), Some(progress));
    events
        .send(WorkerEvent::Reply(reply("generated_for_previous_context")))
        .unwrap();
    host.poll();
    host.send(Request::Withdraw);
    assert!(host.take_dialogue().is_none());
}

#[test]
fn transfer_withdraws_sources_and_selection_only_when_the_conversation_moves() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.conversation_supported = true;
    host.gate.conversation_transfer_supported = true;
    host.gate.conversation_sources_supported = true;
    let ctx = observe(&mut host, 1);
    let transfer = |status: &str| {
        WorkerEvent::Reply(Reply::ConversationTransfer {
            context: ctx.clone(),
            status: status.into(),
            code: None,
        })
    };
    for (turn, status) in [("first", "transfer_busy"), ("second", "moved")] {
        host.send(dialogue_request(&ctx, turn));
        let evidence = selection(&ctx, turn);
        request_selection(&mut host, &evidence);
        events
            .send(WorkerEvent::Reply(conversation_sources(&ctx, turn)))
            .unwrap();
        if status == "transfer_busy" {
            host.send(Request::ConversationTransferExport {
                context: ctx.clone(),
            });
        }
        events.send(transfer(status)).unwrap();
        events
            .send(WorkerEvent::Reply(Reply::ContextAccessReview { evidence }))
            .unwrap();
        host.poll();
        assert_eq!(
            host.take_conversation().is_some(),
            status == "transfer_busy"
        );
        assert_eq!(
            host.take_context_access().is_some(),
            status == "transfer_busy"
        );
        assert!(
            matches!(host.take_conversation_transfer(),Some(Reply::ConversationTransfer {status:returned,..}) if returned==status)
        );
    }
}

#[test]
fn successful_transfer_survives_a_duplicate_import_failure_in_the_same_poll() {
    for history in [false, true] {
        for statuses in [
            ["imported", "transfer_unavailable"],
            ["transfer_unavailable", "imported"],
        ] {
            let (mut host, _requests, events) = unthreaded_native_host();
            host.gate.conversation_transfer_supported = true;
            host.gate.transferred_dialogue_history_supported = history;
            let ctx = observe(&mut host, 1);
            for _ in 0..2 {
                host.send(Request::ConversationTransferImport {
                    context: ctx.clone(),
                    code: "a".repeat(32),
                });
            }
            let reply = |status: &str| Reply::ConversationTransfer {
                context: ctx.clone(),
                status: status.into(),
                code: None,
            };
            for status in statuses {
                events.send(WorkerEvent::Reply(reply(status))).unwrap();
            }
            assert!(host.poll());
            assert_eq!(host.take_conversation_transfer(), Some(reply("imported")));
            assert!(host.take_conversation_transfer().is_none());
            // The next, separate import still reports its own outcome.
            host.send(Request::ConversationTransferImport {
                context: ctx.clone(),
                code: "b".repeat(32),
            });
            events
                .send(WorkerEvent::Reply(reply(
                    "transfer_destination_has_history",
                )))
                .unwrap();
            host.poll();
            assert_eq!(
                host.take_conversation_transfer(),
                Some(reply("transfer_destination_has_history"))
            );
        }
    }
}

#[test]
fn a_retired_import_cannot_clear_the_new_work_card_or_its_selection() {
    for history in [false, true] {
        for (action, already_received) in [
            (Some(ConversationAction::New), false),
            (Some(ConversationAction::Clear), true),
            (None, false),
        ] {
            let (mut host, _requests, events) = unthreaded_native_host();
            host.gate.conversation_transfer_supported = true;
            host.gate.transferred_dialogue_history_supported = history;
            host.gate.conversation_supported = true;
            let ctx = observe(&mut host, 1);
            host.send(Request::ConversationTransferImport {
                context: ctx.clone(),
                code: "a".repeat(32),
            });
            let imported = || {
                WorkerEvent::Reply(Reply::ConversationTransfer {
                    context: ctx.clone(),
                    status: "imported".into(),
                    code: None,
                })
            };
            if already_received {
                events.send(imported()).unwrap();
                assert!(host.poll());
            }
            if let Some(action) = action {
                host.send(Request::ConversationControl {
                    context: ctx.clone(),
                    action,
                });
            } else {
                events
                    .send(WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
                        reason: "desktop_locked_or_unknown".into(),
                    }))
                    .unwrap();
                assert!(host.poll());
            }
            let evidence = selection(&ctx, "new selection");
            request_selection(&mut host, &evidence);
            if !already_received {
                events.send(imported()).unwrap();
            }
            let expected = Reply::ContextAccessReview { evidence };
            events.send(WorkerEvent::Reply(expected.clone())).unwrap();
            assert!(host.poll());
            assert_eq!(host.take_context_access(), Some(expected));
            assert!(host.take_conversation_transfer().is_none());
        }
    }
}

#[test]
fn a_delayed_export_failure_cannot_retire_a_new_import() {
    for failure in ["transfer_busy", "transfer_unavailable"] {
        for reset in [false, true] {
            let (mut host, _requests, events) = unthreaded_native_host();
            host.gate.conversation_transfer_supported = true;
            host.gate.transferred_dialogue_history_supported = true;
            let ctx = observe(&mut host, 1);
            host.send(Request::ConversationTransferExport {
                context: ctx.clone(),
            });
            if reset {
                host.send(Request::ConversationControl {
                    context: ctx.clone(),
                    action: ConversationAction::New,
                });
            }
            host.send(Request::ConversationTransferImport {
                context: ctx.clone(),
                code: "a".repeat(32),
            });
            let reply = |status: &str| Reply::ConversationTransfer {
                context: ctx.clone(),
                status: status.into(),
                code: None,
            };
            for status in [failure, "imported"] {
                events.send(WorkerEvent::Reply(reply(status))).unwrap();
            }
            host.poll();
            assert_eq!(host.take_conversation_transfer(), Some(reply("imported")));
            events.send(WorkerEvent::Reply(reply("imported"))).unwrap();
            host.poll();
            assert!(host.take_conversation_transfer().is_none());
        }
    }
}

#[test]
fn an_imported_card_survives_immediate_revocation_of_outgoing_codes() {
    for order in [["imported", "revoked"], ["revoked", "imported"]] {
        let (mut host, _requests, events) = unthreaded_native_host();
        host.gate.conversation_transfer_supported = true;
        let ctx = observe(&mut host, 1);
        host.send(Request::ConversationTransferImport {
            context: ctx.clone(),
            code: "a".repeat(32),
        });
        host.send(Request::ConversationTransferRevoke {
            context: ctx.clone(),
        });
        let reply = |status: &str| Reply::ConversationTransfer {
            context: ctx.clone(),
            status: status.into(),
            code: None,
        };
        for status in order {
            events.send(WorkerEvent::Reply(reply(status))).unwrap();
        }
        host.poll();
        assert_eq!(host.take_conversation_transfer(), Some(reply("imported")));
    }
}

#[test]
fn an_unread_success_after_reset_cannot_be_used_for_another_attempt() {
    for switch in [false, true] {
        let (mut host, requests, events) = unthreaded_native_host();
        host.gate.conversation_transfer_supported = true;
        host.gate.transferred_dialogue_history_supported = true;
        host.gate.history_supported = true;
        let ctx = observe(&mut host, 1);
        let import = || Request::ConversationTransferImport {
            context: ctx.clone(),
            code: "a".repeat(32),
        };
        host.send(import());
        if switch {
            host.send(Request::ContextObserved {
                context: ContextRef {
                    pane_id: "other".into(),
                    ..ctx.clone()
                },
            });
            host.send(Request::ContextObserved {
                context: ctx.clone(),
            });
        } else {
            host.send(Request::ConversationControl {
                context: ctx.clone(),
                action: ConversationAction::Clear,
            });
        }
        host.send(import());
        let reply = |status: &str| Reply::ConversationTransfer {
            context: ctx.clone(),
            status: status.into(),
            code: None,
        };
        events.send(WorkerEvent::Reply(reply("imported"))).unwrap();
        host.poll();
        assert_eq!(
            host.take_conversation_transfer(),
            Some(reply("transfer_retry_after_reset"))
        );
        assert_eq!(
            requests
                .try_iter()
                .filter(|r| matches!(r, Request::ConversationTransferImport { .. }))
                .count(),
            1
        );
        host.send(import());
        events.send(WorkerEvent::Reply(reply("imported"))).unwrap();
        host.poll();
        assert_eq!(host.take_conversation_transfer(), Some(reply("imported")));
    }
}

#[test]
fn an_export_after_import_reaches_copy_without_losing_the_card_reset() {
    for revoke in [false, true] {
        let (mut host, _requests, events) = unthreaded_native_host();
        host.gate.conversation_transfer_supported = true;
        let ctx = observe(&mut host, 1);
        host.send(Request::ConversationTransferImport {
            context: ctx.clone(),
            code: "a".repeat(32),
        });
        host.send(Request::ConversationTransferExport {
            context: ctx.clone(),
        });
        let reply = |status: &str| Reply::ConversationTransfer {
            context: ctx.clone(),
            status: status.into(),
            code: (status == "exported").then(|| "c".repeat(32)),
        };
        for status in ["imported", "exported"] {
            events.send(WorkerEvent::Reply(reply(status))).unwrap();
        }
        if revoke {
            host.send(Request::ConversationTransferRevoke {
                context: ctx.clone(),
            });
            events.send(WorkerEvent::Reply(reply("revoked"))).unwrap();
        }
        assert!(host.poll());
        if !revoke {
            assert_eq!(host.take_conversation_transfer(), Some(reply("exported")));
            assert!(host.poll());
        }
        assert_eq!(host.take_conversation_transfer(), Some(reply("imported")));
        assert!(host.take_conversation_transfer().is_none());
    }
}

#[test]
fn rejected_or_unsent_imports_cannot_leave_a_retry_blocked() {
    for locked in [false, true] {
        let (mut host, requests, events) = unthreaded_native_host();
        host.gate.conversation_transfer_supported = true;
        host.gate.history_supported = true;
        let ctx = observe(&mut host, 1);
        let import = || Request::ConversationTransferImport {
            context: ctx.clone(),
            code: "a".repeat(32),
        };
        if !locked {
            drop(requests);
            host.send(import());
            assert!(host.failed);
            assert_eq!(host.history.transfers.pending(), 0);
            continue;
        }
        host.send(import());
        host.send(Request::ConversationControl {
            context: ctx.clone(),
            action: ConversationAction::New,
        });
        events
            .send(WorkerEvent::Reply(Reply::OperationError {
                operation: "privacy".into(),
                reason: "desktop_locked_or_unknown".into(),
            }))
            .unwrap();
        host.poll();
        assert_eq!(host.history.transfers.pending(), 0);
        host.send(import());
        assert!(host.take_conversation_transfer().is_none());
        assert_eq!(
            requests
                .try_iter()
                .filter(|r| matches!(r, Request::ConversationTransferImport { .. }))
                .count(),
            2
        );
    }
}

fn dialogue_event(context: &ContextRef, turn: &str, status: &str) -> Reply {
    Reply::Dialogue {
        turn_id: turn.into(),
        context: context.clone(),
        status: status.into(),
        reply: status
            .starts_with("generated")
            .then(|| format!("answer for {turn}")),
    }
}

#[test]
fn unread_progress_follows_the_latest_phase_and_yields_to_the_final_reply() {
    for terminal in [
        "generated",
        "provider_Timeout",
        "provider_Cancelled",
        "withheld_while_locked_or_unknown",
    ] {
        let (mut host, _requests, events) = unthreaded_native_host();
        host.gate.dialogue_progress_supported = true;
        let ctx = observe(&mut host, 1);
        host.send(dialogue_request(&ctx, "turn"));
        let progress = |phase| {
            WorkerEvent::Reply(Reply::DialogueProgress {
                context: ctx.clone(),
                turn_id: "turn".into(),
                phase,
            })
        };
        events
            .send(WorkerEvent::Reply(dialogue_event(
                &ctx,
                "turn",
                "generating",
            )))
            .unwrap();
        events
            .send(progress(DialoguePhase::WaitingProvider))
            .unwrap();
        host.poll();
        events
            .send(progress(DialoguePhase::UsingTool {
                name: "search_memory".into(),
            }))
            .unwrap();
        host.poll();
        assert_eq!(
            host.take_dialogue(),
            Some(dialogue_event(&ctx, "turn", "using_tool_search_memory"))
        );
        assert!(host.take_dialogue().is_none());
        events
            .send(progress(DialoguePhase::WaitingProvider))
            .unwrap();
        let completed = dialogue_event(&ctx, "turn", terminal);
        events.send(WorkerEvent::Reply(completed.clone())).unwrap();
        events
            .send(progress(DialoguePhase::WaitingProvider))
            .unwrap();
        host.poll();
        assert_eq!(host.take_dialogue(), Some(completed));
        assert!(host.take_dialogue().is_none());
    }
}

#[test]
fn a_reset_keeps_the_answer_on_its_old_conversation_even_on_the_same_pane() {
    for action in [ConversationAction::New, ConversationAction::Clear] {
        for already_polled in [false, true] {
            let (mut host, _requests, events) = unthreaded_native_host();
            host.gate.conversation_supported = true;
            let ctx = observe(&mut host, 1);
            host.send(dialogue_request(&ctx, "earlier"));
            events
                .send(WorkerEvent::Reply(dialogue_event(
                    &ctx,
                    "earlier",
                    "generated",
                )))
                .unwrap();
            if already_polled {
                host.poll();
            }
            host.send(Request::ConversationControl {
                context: ctx.clone(),
                action,
            });
            host.send(dialogue_request(&ctx, "fresh"));
            events
                .send(WorkerEvent::Reply(dialogue_event(
                    &ctx,
                    "fresh",
                    "generated",
                )))
                .unwrap();
            host.poll();
            assert_eq!(
                host.take_dialogue(),
                Some(dialogue_event(
                    &ctx,
                    "earlier",
                    "generated_for_previous_context"
                ))
            );
            assert_eq!(
                host.take_dialogue(),
                Some(dialogue_event(&ctx, "fresh", "generated"))
            );
            assert!(host.take_dialogue().is_none());
        }
    }
}

#[test]
fn progress_does_not_crowd_out_completed_answers_or_disconnect_the_window() {
    let (mut host, _requests, events) = unthreaded_native_host();
    let ctx = observe(&mut host, 1);
    for n in 0..32 {
        let turn = format!("turn-{n}");
        host.send(dialogue_request(&ctx, &turn));
        for status in ["generating", "generated"] {
            events
                .send(WorkerEvent::Reply(dialogue_event(&ctx, &turn, status)))
                .unwrap();
        }
        host.poll();
    }
    host.send(dialogue_request(&ctx, "next"));
    events
        .send(WorkerEvent::Reply(dialogue_event(
            &ctx,
            "next",
            "generating",
        )))
        .unwrap();
    host.poll();
    assert!(!host.failed);
    for n in 0..32 {
        assert_eq!(
            host.take_dialogue(),
            Some(dialogue_event(&ctx, &format!("turn-{n}"), "generated"))
        );
    }
    assert!(host.take_dialogue().is_none());
}

#[test]
fn pausing_or_inspecting_keeps_completed_answers_on_the_same_conversation() {
    for action in [
        ConversationAction::Inspect,
        ConversationAction::Pause,
        ConversationAction::RevokeSelection,
    ] {
        let (mut host, _requests, events) = unthreaded_native_host();
        host.gate.conversation_supported = true;
        let ctx = observe(&mut host, 1);
        let prior = dialogue_event(&ctx, "prior", "generated");
        let later = dialogue_event(&ctx, "later", "generated");
        host.send(dialogue_request(&ctx, "prior"));
        events.send(WorkerEvent::Reply(prior.clone())).unwrap();
        host.poll();
        host.send(dialogue_request(&ctx, "later"));
        host.send(Request::ConversationControl {
            context: ctx.clone(),
            action,
        });
        events.send(WorkerEvent::Reply(later.clone())).unwrap();
        host.poll();
        assert_eq!(host.take_dialogue(), Some(prior));
        assert_eq!(host.take_dialogue(), Some(later));
        assert!(host.take_dialogue().is_none());
    }
}

#[test]
fn cancelling_retires_only_the_named_turns_progress_and_waits_for_its_actual_result() {
    for terminal in ["provider_Cancelled", "generated", "provider_Timeout"] {
        let (mut host, requests, events) = unthreaded_native_host();
        host.gate.dialogue_progress_supported = true;
        host.gate.conversation_supported = true;
        host.gate.conversation_sources_supported = true;
        let ctx = observe(&mut host, 1);
        host.send(dialogue_request(&ctx, "first"));
        let waiting = dialogue_event(&ctx, "first", "waiting_provider");
        let send = |reply| events.send(WorkerEvent::Reply(reply)).unwrap();
        let cancel = |id: &str| Request::DialogueCancel { turn_id: id.into() };
        send(waiting.clone());
        host.poll();
        host.send(cancel("different"));
        assert_eq!(host.take_dialogue(), Some(waiting.clone()));

        send(waiting);
        host.poll();
        host.send(cancel("first"));
        assert!(requests.try_iter().any(|r| r == cancel("first")));
        assert!(host.take_dialogue().is_none());
        let sources = conversation_sources(&ctx, "first");
        send(sources.clone());
        for phase in [
            DialoguePhase::UsingTool {
                name: "search_memory".into(),
            },
            DialoguePhase::WaitingProvider,
        ] {
            send(Reply::DialogueProgress {
                turn_id: "first".into(),
                context: ctx.clone(),
                phase,
            });
            host.poll();
            assert!(host.take_dialogue().is_none());
        }
        assert_eq!(host.take_conversation(), Some(sources));
        let result = dialogue_event(&ctx, "first", terminal);
        send(result.clone());
        host.poll();
        host.send(dialogue_request(&ctx, "second"));
        let next = dialogue_event(&ctx, "second", "generating");
        send(next.clone());
        host.poll();
        host.send(cancel("first"));
        assert_eq!(host.take_dialogue(), Some(result));
        assert_eq!(host.take_dialogue(), Some(next));
        assert!(host.take_dialogue().is_none());
    }
}

#[test]
fn successful_moves_readdress_queued_answers_without_retiring_a_newer_send() {
    for status in ["moved", "imported", "transfer_unavailable", "revoked"] {
        let (mut host, _requests, events) = unthreaded_native_host();
        host.gate.conversation_transfer_supported = true;
        let ctx = observe(&mut host, 1);
        let send = |reply| events.send(WorkerEvent::Reply(reply)).unwrap();
        host.send(dialogue_request(&ctx, "prior"));
        send(dialogue_event(&ctx, "prior", "generated"));
        host.poll();
        match status {
            "revoked" => host.send(Request::ConversationTransferRevoke {
                context: ctx.clone(),
            }),
            "moved" => {}
            _ => host.send(Request::ConversationTransferImport {
                context: ctx.clone(),
                code: "b".repeat(32),
            }),
        }
        let transfer = Reply::ConversationTransfer {
            context: ctx.clone(),
            status: status.into(),
            code: None,
        };
        send(transfer.clone());
        // The daemon has finished moving the conversation. The renderer
        // sends again before its next poll processes the movement receipt.
        host.send(dialogue_request(&ctx, "next"));
        let fresh = dialogue_event(&ctx, "next", "generated");
        send(fresh.clone());
        host.poll();
        let earlier = if matches!(status, "moved" | "imported") {
            "generated_for_previous_context"
        } else {
            "generated"
        };
        assert_eq!(host.take_conversation_transfer(), Some(transfer));
        assert_eq!(
            host.take_dialogue(),
            Some(dialogue_event(&ctx, "prior", earlier))
        );
        assert_eq!(host.take_dialogue(), Some(fresh));
        assert!(host.take_dialogue().is_none());
    }
}

#[test]
fn a_move_while_away_readdresses_only_the_original_pane() {
    let (mut host, _requests, events) = unthreaded_native_host();
    host.gate.conversation_transfer_supported = true;
    let source = observe(&mut host, 1);
    host.send(dialogue_request(&source, "source"));
    let send = |reply| events.send(WorkerEvent::Reply(reply)).unwrap();
    send(dialogue_event(&source, "source", "generated"));
    host.poll();
    let other = ContextRef {
        pane_id: "other".into(),
        ..source.clone()
    };
    host.send(Request::ContextObserved {
        context: other.clone(),
    });
    host.send(dialogue_request(&other, "other"));
    let answer = dialogue_event(&other, "other", "generated");
    send(answer.clone());
    send(Reply::ConversationTransfer {
        context: source.clone(),
        status: "moved".into(),
        code: None,
    });
    host.poll();
    assert!(host.take_conversation_transfer().is_none());
    host.send(Request::ContextObserved {
        context: source.clone(),
    });
    assert_eq!(
        host.take_dialogue(),
        Some(dialogue_event(
            &source,
            "source",
            "generated_for_previous_context"
        ))
    );
    host.send(Request::ContextObserved { context: other });
    assert_eq!(host.take_dialogue(), Some(answer));
    assert!(host.take_dialogue().is_none());
}

#[test]
fn provider_checks_wait_for_the_first_receipt_and_handle_lock_refusals() {
    use provider::{ConnectionPhase, ConnectionTestView, ModelRole};
    let (mut host, requests, events) = unthreaded_native_host();
    host.gate.provider_controls_supported = true;
    let submit = |host: &mut SharedHost| {
        host.check_provider(ModelRole::Fast, true).unwrap();
        assert!(matches!(
            requests.try_recv(),
            Ok(Request::ProviderCheck {
                role: ModelRole::Fast,
                live: true
            })
        ));
        assert!(host.check_provider(ModelRole::Fast, true).is_err());
        assert!(host.check_provider(ModelRole::Work, false).is_err());
        assert!(requests.try_recv().is_err());
    };
    let locked = || {
        WorkerEvent::Reply(Reply::OperationError {
            operation: "privacy".into(),
            reason: "desktop_locked_or_unknown".into(),
        })
    };
    submit(&mut host);
    events.send(locked()).unwrap();
    host.poll();
    submit(&mut host);
    let result = |phase, status: &str| {
        WorkerEvent::Reply(Reply::ProviderCheckResult {
            view: ConnectionTestView {
                role: ModelRole::Fast,
                phase,
                status: status.into(),
                estimated_micro_usd: None,
                usage_reported: false,
            },
        })
    };
    events
        .send(result(ConnectionPhase::Checking, "checking"))
        .unwrap();
    events.send(locked()).unwrap();
    host.poll();
    assert!(host.check_provider(ModelRole::Work, false).is_err());
    assert!(requests.try_recv().is_err());
    events
        .send(result(ConnectionPhase::Finished, "provider_Cancelled"))
        .unwrap();
    host.poll();
    assert_eq!(
        host.provider_card.test().unwrap().status,
        "provider_Cancelled"
    );
    submit(&mut host);
    events
        .send(result(ConnectionPhase::Finished, "provider_Busy"))
        .unwrap();
    host.poll();
    assert_eq!(host.provider_card.test().unwrap().status, "provider_Busy");
    submit(&mut host);
}

#[test]
fn provider_settings_do_not_report_success_on_queue_failure() {
    use provider::{CloudMode, ModelRole};
    for change_mode in [false, true] {
        let (mut host, requests, _events) = unthreaded_native_host();
        host.gate.provider_controls_supported = true;
        drop(requests);
        let sent = if change_mode {
            host.set_cloud_mode(CloudMode::Local)
        } else {
            host.check_provider(ModelRole::Work, true)
        };
        assert!(sent.is_err());
        assert!(host.failed);
        assert!(host.provider_card.test().is_none());
    }
}
