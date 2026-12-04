//! Metadata-only causal records of explicitly approved separate repairs.
use crate::shell_validation::{Finding, Receipt};
use companion_cognition::operation::State;
use companion_protocol::{identifier, valid_context, ContextRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, VecDeque};

pub(crate) const MAX_ENTRIES: usize = 128;
pub(crate) const MAX_SERIALIZED_BYTES: usize = 512 * 1024;

fn lowercase_hex(s: &str, length: usize) -> bool {
    s.len() == length
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn digest(s: &str) -> bool {
    lowercase_hex(s, 64)
}
fn operation_id(s: &str) -> bool {
    s.strip_prefix("op-")
        .is_some_and(|id| lowercase_hex(id, 32))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Origin {
    pub plan_id: String,
    pub node_id: String,
    pub source_operation_id: String,
    pub source_task_id: String,
    pub source_context: ContextRef,
    pub plan_digest: String,
    pub control_revision: u64,
    pub source_args_digest: String,
    pub review_digest: String,
    pub shell_validation: Receipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_finding: Option<Finding>,
}
impl Origin {
    pub fn valid(&self) -> bool {
        identifier(&self.plan_id)
            && !self.node_id.trim().is_empty()
            && self.node_id.len() <= 192
            && !self.node_id.chars().any(char::is_control)
            && operation_id(&self.source_operation_id)
            && identifier(&self.source_task_id)
            && valid_context(&self.source_context)
            && digest(&self.plan_digest)
            && digest(&self.review_digest)
            && self
                .source_args_digest
                .strip_prefix("sha256:")
                .is_some_and(digest)
            && self.shell_validation.valid_for(&self.source_operation_id)
            && self.shell_validation.exit_code != 0
            && self
                .validation_finding
                .as_ref()
                .is_none_or(|f| f.valid_for(&self.shell_validation))
            && serde_json::to_vec(&(
                &self.plan_digest,
                &self.node_id,
                &self.source_operation_id,
                &self.source_args_digest,
                &self.shell_validation,
                &self.validation_finding,
            ))
            .is_ok_and(|bytes| format!("{:x}", Sha256::digest(bytes)) == self.review_digest)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outcome {
    pub state: State,
    pub task_id: Option<String>,
    pub verified: bool,
}
impl Outcome {
    fn valid(&self) -> bool {
        !matches!(self.state, State::Proposed | State::Authorized)
            && self.task_id.as_deref().is_none_or(identifier)
            && (!self.verified || (self.state == State::Succeeded && self.task_id.is_some()))
            && (self.state != State::Running || self.task_id.is_some())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub operation_id: String,
    pub approved_context: ContextRef,
    pub approved_at_ms: u64,
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
}
impl Record {
    pub fn valid(&self) -> bool {
        operation_id(&self.operation_id)
            && self.operation_id != self.origin.source_operation_id
            && valid_context(&self.approved_context)
            && self.approved_at_ms > 0
            && self.approved_context.project_id == self.origin.source_context.project_id
            && (self.approved_context.project_id.is_some()
                || (self.approved_context.host_id == self.origin.source_context.host_id
                    && self.approved_context.pane_id == self.origin.source_context.pane_id))
            && self.origin.valid()
            && self.outcome.as_ref().is_none_or(Outcome::valid)
    }
}
pub(crate) fn valid(records: &VecDeque<Record>) -> bool {
    let mut ids = BTreeSet::new();
    records.len() <= MAX_ENTRIES
        && records
            .iter()
            .all(|r| r.valid() && ids.insert(&r.operation_id))
        && serde_json::to_vec(records).is_ok_and(|b| b.len() <= MAX_SERIALIZED_BYTES)
}
