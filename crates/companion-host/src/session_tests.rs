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
        },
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
    events.send(state(1000)).unwrap();
    assert!(host.poll());
    assert!(host.proposals.latest().is_some() && host.proactivity(&ctx).is_some());
    events
        .send(WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
            reason: "desktop_locked_or_unknown".into(),
        }))
        .unwrap();
    assert!(host.poll());
    assert!(host.proactivity(&ctx).is_none());
    host.approve_proposal("suggestion");
    assert!(!requests
        .try_iter()
        .any(|r| matches!(r, Request::CognitionProposalApprove { .. })));
    events.send(state(800)).unwrap();
    assert!(host.poll());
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
    deliver(&old);
    assert!(host.poll());
    let current = observe(&mut host, 2);
    assert!(host.take_conversation().is_none());
    assert!(host.take_conversation_transfer().is_none());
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
