//! Operation lifecycle (design section 12): what the model said and what an
//! executor actually did are separate records. `accepted` is not `succeeded`;
//! a generated reply is not a completed task.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Proposed,
    Authorized,
    /// Handed to an executor, which may have only accepted it.
    Dispatched,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    /// Dispatched but the outcome was lost; must be queried, never re-sent.
    Unknown,
}
impl State {
    pub fn terminal(self) -> bool {
        matches!(self, State::Succeeded | State::Failed | State::Cancelled)
    }
}

pub fn can_transition(from: State, to: State) -> bool {
    use State::*;
    matches!(
        (from, to),
        (Proposed, Authorized | Cancelled)
            | (Authorized, Dispatched | Cancelled)
            | (
                Dispatched,
                Running | Succeeded | Failed | Cancelled | Unknown
            )
            | (Running, Succeeded | Failed | Cancelled | Unknown)
            | (Unknown, Running | Succeeded | Failed | Cancelled)
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub executor: String,
    pub reference: String,
    /// The post-condition was checked, not just reported.
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub operation_id: String,
    pub tool: String,
    pub args_digest: String,
    /// Passed to executors that support it; equal to the local operation id.
    pub idempotency_key: String,
    pub state: State,
    pub receipt: Option<Receipt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IllegalTransition {
    pub from: State,
    pub to: State,
}

impl Operation {
    pub fn propose(operation_id: &str, tool: &str, args_digest: &str) -> Self {
        Self {
            operation_id: operation_id.into(),
            tool: tool.into(),
            args_digest: args_digest.into(),
            idempotency_key: operation_id.into(),
            state: State::Proposed,
            receipt: None,
        }
    }

    /// A terminal success or failure needs an executor receipt.
    pub fn advance(
        &mut self,
        to: State,
        receipt: Option<Receipt>,
    ) -> Result<(), IllegalTransition> {
        let illegal = IllegalTransition {
            from: self.state,
            to,
        };
        if !can_transition(self.state, to) {
            return Err(illegal);
        }
        if matches!(to, State::Succeeded | State::Failed) && receipt.is_none() {
            return Err(illegal);
        }
        self.state = to;
        if receipt.is_some() {
            self.receipt = receipt;
        }
        Ok(())
    }

    /// Restart recovery: anything that may have left becomes unknown and must be
    /// queried; an authorization that never dispatched does not survive.
    pub fn recover(&mut self) {
        self.state = match self.state {
            State::Dispatched | State::Running => State::Unknown,
            State::Proposed | State::Authorized => State::Cancelled,
            s => s,
        };
    }

    pub fn may_dispatch(&self) -> bool {
        self.state == State::Authorized
    }

    /// The only state in which the body may celebrate or a reply may say "done".
    pub fn verified_success(&self) -> bool {
        self.state == State::Succeeded && self.receipt.as_ref().is_some_and(|r| r.verified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt(verified: bool) -> Receipt {
        Receipt {
            executor: "agent".into(),
            reference: "run-1".into(),
            verified,
        }
    }

    /// A05: an executor that only accepted the task is not success.
    #[test]
    fn accepted_is_not_succeeded() {
        let mut op = Operation::propose("op-1", "agent.submit_task", "sha256:x");
        op.advance(State::Authorized, None).unwrap();
        op.advance(State::Dispatched, None).unwrap();
        assert!(!op.verified_success());
        assert!(op.advance(State::Succeeded, None).is_err());
        op.advance(State::Succeeded, Some(receipt(false))).unwrap();
        assert!(!op.verified_success());
        let mut op = Operation::propose("op-2", "t", "d");
        op.advance(State::Authorized, None).unwrap();
        op.advance(State::Dispatched, None).unwrap();
        op.advance(State::Succeeded, Some(receipt(true))).unwrap();
        assert!(op.verified_success());
    }

    /// A09: a crash after dispatch is reconciled by query, never by re-sending.
    #[test]
    fn restart_after_dispatch_is_unknown_and_not_redispatchable() {
        let mut op = Operation::propose("op-1", "t", "d");
        op.advance(State::Authorized, None).unwrap();
        op.advance(State::Dispatched, None).unwrap();
        op.recover();
        assert_eq!(op.state, State::Unknown);
        assert!(!op.may_dispatch());
        assert!(op.advance(State::Dispatched, None).is_err());
        op.advance(State::Failed, Some(receipt(true))).unwrap();
        let mut pending = Operation::propose("op-2", "t", "d");
        pending.advance(State::Authorized, None).unwrap();
        pending.recover();
        assert_eq!(pending.state, State::Cancelled);
    }

    #[test]
    fn terminal_states_are_final() {
        use State::*;
        let all = [
            Proposed, Authorized, Dispatched, Running, Succeeded, Failed, Cancelled, Unknown,
        ];
        for from in [Succeeded, Failed, Cancelled] {
            assert!(from.terminal());
            for to in all {
                assert!(!can_transition(from, to));
            }
        }
        assert!(!can_transition(Proposed, Dispatched));
    }
}
