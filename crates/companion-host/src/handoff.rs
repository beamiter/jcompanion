//! Window-owned agent handoffs (negotiated `CognitionDelegationV1`).
//!
//! An approved handoff only asks this window to open its own task composer
//! prefilled with a title and goal. The user still picks repository, provider
//! and validation and creates the task there; starting the agent and every
//! approval inside it stay with the task runtime. This board then reports what
//! actually happened: composer opened/closed, task created, and the task's own
//! lifecycle and validation. Reports are facts from the task runtime, never
//! commands to it.
use companion_protocol::{
    identifier, valid_handoff, AgentHandoff, AgentTaskState, AgentValidation, ContextRef,
    HandoffOutcome, Reply, Request,
};
use std::collections::{BTreeMap, VecDeque};

pub const MAX_PENDING: usize = 4;
pub const MAX_LINKS: usize = 32;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Link {
    origin: Option<ContextRef>,
    agent_task_id: Option<String>,
    last: Option<(AgentTaskState, AgentValidation)>,
    // Archiving clears a notice, but is not an operation outcome.
    settled: Option<(AgentTaskState, AgentValidation)>,
}

impl Link {
    fn record(&mut self, state: AgentTaskState, validation: AgentValidation) -> bool {
        use AgentTaskState::{Archived, Cancelled, Completed, Failed};
        if self.last == Some((state, validation)) {
            return false;
        }
        if let Some((outcome, previous)) = self.settled {
            // Mirror the coordinator's terminal receipts. Validation detail
            // may change, but the outcome and verified bit cannot. Cancelled
            // has no verification receipt. Archived is a separate signal.
            let verification_changed =
                (previous == AgentValidation::Passed) != (validation == AgentValidation::Passed);
            if state != Archived
                && (state != outcome || (state != Cancelled && verification_changed))
            {
                return false;
            }
        }
        self.last = Some((state, validation));
        if matches!(state, Completed | Failed | Cancelled) {
            self.settled = self.last;
        }
        true
    }
}

#[derive(Default)]
pub struct HandoffBoard {
    pending: VecDeque<AgentHandoff>,
    links: BTreeMap<String, Link>,
    // Closed editors have no task ID to report on reconnect. Keep only
    // their exact outcome, never the title, goal or editable draft.
    finished: VecDeque<(String, HandoffOutcome)>,
}

impl HandoffBoard {
    pub fn observe(&mut self, reply: &Reply) -> bool {
        let Reply::AgentHandoff { handoff } = reply else {
            return false;
        };
        if valid_handoff(handoff)
            && !self.links.contains_key(&handoff.operation_id)
            && !self
                .finished
                .iter()
                .any(|(id, _)| id == &handoff.operation_id)
            && self.links.len() < MAX_LINKS
        {
            if self.pending.len() >= MAX_PENDING {
                if let Some(old) = self.pending.pop_front() {
                    self.links.remove(&old.operation_id);
                }
            }
            // Active links take priority. Sharing the limit keeps a replay
            // within two requests per slot even at full occupancy.
            if self.links.len() + self.finished.len() >= MAX_LINKS {
                self.finished.pop_front();
            }
            self.links.insert(
                handoff.operation_id.clone(),
                Link {
                    origin: Some(handoff.context.clone()),
                    ..Link::default()
                },
            );
            self.pending.push_back(handoff.clone());
        }
        true
    }

    /// The next handoff for the window to open in its composer.
    pub fn take(&mut self) -> Option<AgentHandoff> {
        self.pending.pop_front()
    }

    /// The daemon-authored origin saved alongside a task before recovery.
    pub fn origin(&self, operation_id: &str) -> Option<&ContextRef> {
        self.links.get(operation_id)?.origin.as_ref()
    }

    fn composer_receipt(&self, operation_id: &str, outcome: HandoffOutcome) -> Option<Request> {
        if self.links.get(operation_id)?.agent_task_id.is_some() {
            return None;
        }
        Some(Request::AgentHandoffReceipt {
            operation_id: operation_id.into(),
            outcome,
        })
    }

    pub fn opened(&self, operation_id: &str) -> Option<Request> {
        self.composer_receipt(operation_id, HandoffOutcome::ComposerOpened)
    }

    fn finish_composer(&mut self, operation_id: &str, outcome: HandoffOutcome) -> Option<Request> {
        let receipt = self.composer_receipt(operation_id, outcome.clone())?;
        self.pending
            .retain(|item| item.operation_id != operation_id);
        self.links.remove(operation_id);
        self.finished.push_back((operation_id.into(), outcome));
        Some(receipt)
    }

    /// The user closed the composer without creating a task.
    pub fn closed(&mut self, operation_id: &str) -> Option<Request> {
        self.finish_composer(operation_id, HandoffOutcome::ComposerClosed)
    }

    pub fn unavailable(&mut self, operation_id: &str, reason: &str) -> Option<Request> {
        if !identifier(reason) {
            return None;
        }
        self.finish_composer(
            operation_id,
            HandoffOutcome::Unavailable {
                reason: reason.into(),
            },
        )
    }

    /// Task status callbacks carry only the runtime's task ID. Keep that
    /// association unique so a second composer cannot redirect them.
    pub fn created(&mut self, operation_id: &str, agent_task_id: &str) -> Option<Request> {
        if !identifier(agent_task_id) || self.linked_tasks().any(|task| task == agent_task_id) {
            return None;
        }
        let link = self.links.get_mut(operation_id)?;
        if link.agent_task_id.is_some() {
            return None;
        }
        link.agent_task_id = Some(agent_task_id.into());
        self.pending
            .retain(|item| item.operation_id != operation_id);
        Some(Request::AgentHandoffReceipt {
            operation_id: operation_id.into(),
            outcome: HandoffOutcome::TaskCreated {
                agent_task_id: agent_task_id.into(),
            },
        })
    }

    /// Report the task's current lifecycle; unchanged states are not resent.
    pub fn status(
        &mut self,
        agent_task_id: &str,
        state: AgentTaskState,
        validation: AgentValidation,
    ) -> Option<Request> {
        let (operation_id, link) = self
            .links
            .iter_mut()
            .find(|(_, l)| l.agent_task_id.as_deref() == Some(agent_task_id))?;
        if !link.record(state, validation) {
            return None;
        }
        Some(Request::AgentTaskStatus {
            operation_id: operation_id.clone(),
            agent_task_id: agent_task_id.into(),
            state,
            validation,
        })
    }

    /// Task ids this window reports on.
    pub fn linked_tasks(&self) -> impl Iterator<Item = &str> {
        self.links
            .values()
            .filter_map(|l| l.agent_task_id.as_deref())
    }

    /// After (re)admission: the coordinator may have restarted and marked these
    /// operations unknown. Replay the settled receipt if one was observed,
    /// otherwise the last state, after re-establishing the task association.
    /// Explicitly closed or unavailable composers have only a final receipt.
    pub fn reconnected(&self) -> Vec<Request> {
        let mut out = Vec::new();
        for (op, link) in &self.links {
            if let Some(task) = &link.agent_task_id {
                out.push(Request::AgentHandoffReceipt {
                    operation_id: op.clone(),
                    outcome: HandoffOutcome::TaskCreated {
                        agent_task_id: task.clone(),
                    },
                });
                if let Some((state, validation)) = link.settled.or(link.last) {
                    out.push(Request::AgentTaskStatus {
                        operation_id: op.clone(),
                        agent_task_id: task.clone(),
                        state,
                        validation,
                    });
                }
            }
        }
        out.extend(self.finished.iter().map(|(operation_id, outcome)| {
            Request::AgentHandoffReceipt {
                operation_id: operation_id.clone(),
                outcome: outcome.clone(),
            }
        }));
        out
    }

    /// The daemon accepts identical receipts idempotently but sends no ACK.
    /// Retry composer outcomes once on readmission, including when a stale
    /// queued write was lost before the GUI observed the disconnect.
    pub(crate) fn take_readmission_reports(&mut self) -> Vec<Request> {
        let reports = self.reconnected();
        self.finished.clear();
        reports
    }

    /// Unopened handoffs are dropped (the coordinator then sees no receipt);
    /// created tasks stay linked so they are reported after reconnecting.
    pub fn disconnected(&mut self) {
        for h in self.pending.drain(..) {
            self.links.remove(&h.operation_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_protocol::ContextRef;

    fn handoff(op: &str) -> Reply {
        Reply::AgentHandoff {
            handoff: AgentHandoff {
                operation_id: op.into(),
                context: ContextRef {
                    host_id: "anvil-1".into(),
                    pane_id: "p".into(),
                    task_id: Some("build".into()),
                    project_id: Some("alpha".into()),
                    revision: 1,
                },
                title: "检查构建失败".into(),
                goal: "找出失败原因。".into(),
            },
        }
    }

    #[test]
    fn a_handoff_is_opened_created_and_reported_once_per_change() {
        let mut b = HandoffBoard::default();
        assert!(b.observe(&handoff("op-1")));
        b.observe(&handoff("op-1"));
        let h = b.take().unwrap();
        assert!(b.take().is_none(), "duplicates are not reopened");
        assert!(matches!(
            b.opened(&h.operation_id),
            Some(Request::AgentHandoffReceipt { .. })
        ));
        assert!(
            b.status("t-1", AgentTaskState::Working, AgentValidation::NotRun)
                .is_none(),
            "not linked yet"
        );
        assert!(b.created("op-1", "t-1").is_some());
        assert!(b.created("op-1", "t-2").is_none(), "created once");
        assert!(
            b.closed("op-1").is_none(),
            "a created task cannot be 'closed'"
        );
        assert!(b
            .status("t-1", AgentTaskState::Working, AgentValidation::NotRun)
            .is_some());
        assert!(b
            .status("t-1", AgentTaskState::Working, AgentValidation::NotRun)
            .is_none());
        let ready = b.status(
            "t-1",
            AgentTaskState::ReadyForReview,
            AgentValidation::Passed,
        );
        assert_eq!(
            ready,
            Some(Request::AgentTaskStatus {
                operation_id: "op-1".into(),
                agent_task_id: "t-1".into(),
                state: AgentTaskState::ReadyForReview,
                validation: AgentValidation::Passed
            })
        );
        assert_eq!(b.linked_tasks().collect::<Vec<_>>(), ["t-1"]);
        // After reconnecting, the creation and the last state are resent.
        assert_eq!(b.reconnected().len(), 2);
        b.disconnected();
        assert_eq!(b.linked_tasks().count(), 1);
    }

    #[test]
    fn closed_unavailable_invalid_and_bounds() {
        let mut b = HandoffBoard::default();
        b.observe(&handoff("op-1"));
        b.take();
        assert!(b.closed("op-1").is_some());
        assert!(
            b.created("op-1", "t-1").is_none(),
            "closed handoffs cannot create tasks"
        );
        b.observe(&handoff("op-2"));
        let h2 = b.take().unwrap();
        assert!(
            b.unavailable(&h2.operation_id, "agent tasks off").is_none(),
            "reason is an identifier"
        );
        assert!(b
            .unavailable(&h2.operation_id, "agent_tasks_disabled")
            .is_some());
        assert!(
            b.opened("op-2").is_none(),
            "an unavailable handoff is finished"
        );
        let Reply::AgentHandoff { handoff: mut bad } = handoff("op-3") else {
            unreachable!()
        };
        bad.title = "two\nlines".into();
        b.observe(&Reply::AgentHandoff { handoff: bad });
        assert!(b.take().is_none(), "an invalid handoff is never queued");
        for i in 0..6 {
            b.observe(&handoff(&format!("op-x{i}")));
        }
        assert!(b.pending.len() <= MAX_PENDING);
        b.disconnected();
        assert!(b.take().is_none());
        assert!(!b.observe(&Reply::Ack));
    }

    fn composer(board: &mut HandoffBoard, operation: &str) {
        assert!(board.observe(&handoff(operation)));
        assert_eq!(board.take().unwrap().operation_id, operation);
    }

    #[test]
    fn repeating_a_task_id_cannot_redirect_the_first_operations_reports() {
        let mut board = HandoffBoard::default();
        // The second id sorts first in the map. It must never steal the task.
        composer(&mut board, "z-first");
        composer(&mut board, "a-second");
        assert!(board.created("z-first", "native").is_some());
        assert!(board.created("a-second", "native").is_none());
        assert!(matches!(
            board.status("native",AgentTaskState::Working,AgentValidation::NotRun),
            Some(Request::AgentTaskStatus {operation_id, ..}) if operation_id == "z-first"
        ));
        assert!(board.created("a-second", "different").is_some());
        assert_eq!(board.linked_tasks().count(), 2);
    }

    #[test]
    fn late_composer_callbacks_cannot_detach_a_created_task() {
        let mut board = HandoffBoard::default();
        composer(&mut board, "operation");
        assert!(board.created("operation", "task").is_some());
        assert!(board.unavailable("operation", "busy").is_none());
        assert!(board.closed("operation").is_none());
        assert!(board.opened("operation").is_none());
        board.disconnected();
        assert!(board.origin("operation").is_some());
        assert!(board
            .status("task", AgentTaskState::Working, AgentValidation::Running)
            .is_some());
        assert_eq!(board.reconnected().len(), 2);
    }

    #[test]
    fn late_status_cannot_rewrite_a_final_receipt_or_upgrade_unverified_work() {
        use AgentTaskState::*;
        use AgentValidation as Check;
        for (state, validation, stale, later) in [
            (Completed, Check::Passed, Working, Check::Running),
            (Completed, Check::NotRun, Completed, Check::Passed),
            (Failed, Check::Failed, Completed, Check::Passed),
            (Cancelled, Check::NotRun, Starting, Check::NotRun),
        ] {
            let mut board = HandoffBoard::default();
            composer(&mut board, "operation");
            let created = board.created("operation", "task").unwrap();
            let settled = board.status("task", state, validation).unwrap();
            assert!(board.status("task", stale, later).is_none());
            board.disconnected();
            assert_eq!(board.reconnected(), [created, settled]);
        }
    }

    #[test]
    fn archive_can_clear_a_notice_without_erasing_the_outcome_needed_on_reconnect() {
        let mut board = HandoffBoard::default();
        composer(&mut board, "operation");
        let created = board.created("operation", "task").unwrap();
        board
            .status("task", AgentTaskState::Failed, AgentValidation::Failed)
            .unwrap();
        // A same-state validation update with the same unverified receipt is legal.
        let settled = board
            .status(
                "task",
                AgentTaskState::Failed,
                AgentValidation::Inconclusive,
            )
            .unwrap();
        assert!(matches!(
            board.status("task", AgentTaskState::Archived, AgentValidation::NotRun),
            Some(Request::AgentTaskStatus {
                state: AgentTaskState::Archived,
                ..
            })
        ));
        assert!(board
            .status("task", AgentTaskState::Archived, AgentValidation::NotRun)
            .is_none());
        board.disconnected();
        assert_eq!(board.reconnected(), [created, settled]);
    }

    #[test]
    fn resolved_pending_composers_do_not_reopen_or_lose_their_created_task() {
        let mut board = HandoffBoard::default();
        for operation in ["closed", "busy", "created"] {
            board.observe(&handoff(operation));
        }
        assert!(board.closed("closed").is_some());
        assert!(board.unavailable("busy", "unavailable").is_some());
        assert!(board.created("created", "task").is_some());
        assert!(board.take().is_none());
        board.disconnected();
        assert_eq!(board.linked_tasks().collect::<Vec<_>>(), ["task"]);
    }

    #[test]
    fn composer_receipts_yield_capacity_to_active_tasks_and_never_exceed_the_send_queue() {
        let mut board = HandoffBoard::default();
        for i in 0..MAX_LINKS + 4 {
            let op = format!("closed-{i}");
            composer(&mut board, &op);
            board.closed(&op).unwrap();
        }
        let replay = board.reconnected();
        assert_eq!(replay.len(), MAX_LINKS);
        assert!(
            matches!(&replay[0], Request::AgentHandoffReceipt { operation_id, .. } if operation_id == "closed-4")
        );
        board.observe(&handoff("closed-4"));
        assert!(board.take().is_none(), "a cached operation cannot reopen");
        for i in 0..MAX_LINKS {
            let op = format!("active-{i}");
            let task = format!("task-{i}");
            composer(&mut board, &op);
            board.created(&op, &task).unwrap();
            board
                .status(&task, AgentTaskState::Working, AgentValidation::Running)
                .unwrap();
            let replay = board.reconnected();
            assert_eq!(replay.len(), MAX_LINKS + i + 1);
            assert!(replay.len() <= crate::WORKER_QUEUE_CAPACITY);
        }
        assert_eq!(board.linked_tasks().count(), MAX_LINKS);
    }
}
