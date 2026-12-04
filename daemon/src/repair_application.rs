//! Best-effort, read-only evidence of a Workspace-owned reviewed repair application.
use crate::{handoff_recovery, repair_history, shell_validation};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Confirmation {
    WorkspaceApplied,
    ReconciledPostimage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Application {
    pub repair_operation_id: String,
    pub target_task_id: String,
    pub source_task_id: String,
    pub application_id: String,
    pub review_digest: String,
    pub target_head: String,
    pub repair_head: String,
    pub target_validation_run_id: String,
    pub source_validation_run_id: String,
    pub target_validation_attempt: u64,
    pub source_validation_attempt: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_digest: Option<String>,
    pub confirmation: Confirmation,
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        })
}
fn run(value: &str) -> bool {
    value.strip_prefix("validation-").is_some_and(uuid)
}
impl Application {
    pub(crate) fn valid_for(
        &self,
        record: &repair_history::Record,
        final_validation: Option<&shell_validation::Receipt>,
    ) -> bool {
        let failed = &record.origin.shell_validation;
        record.valid()
            && record.outcome.as_ref().is_some_and(|outcome| {
                outcome.verified && outcome.task_id.as_ref() == Some(&self.source_task_id)
            })
            && self.repair_operation_id == record.operation_id
            && self.target_task_id == record.origin.source_task_id
            && self.target_task_id != self.source_task_id
            && uuid(&self.application_id)
            && hex(&self.review_digest, 64)
            && (hex(&self.target_head, 40) || hex(&self.target_head, 64))
            && (hex(&self.repair_head, 40) || hex(&self.repair_head, 64))
            && run(&self.target_validation_run_id)
            && run(&self.source_validation_run_id)
            && self.source_validation_attempt > 0
            && self.target_validation_attempt >= failed.validation_attempt
            && (self.target_validation_attempt != failed.validation_attempt
                || self.target_validation_run_id == failed.run_id)
            && match self.confirmation {
                Confirmation::WorkspaceApplied => self.resolution_digest.is_none(),
                Confirmation::ReconciledPostimage => self
                    .resolution_digest
                    .as_deref()
                    .is_some_and(|d| hex(d, 64)),
            }
            && final_validation.is_none_or(|receipt| {
                receipt.valid_for(&record.origin.source_operation_id)
                    && receipt.exit_code == 0
                    && receipt.validation_attempt > self.target_validation_attempt
            })
    }
}

#[derive(Deserialize)]
enum Response {
    Reply(Result<WorkspaceReply, String>),
}
#[derive(Deserialize)]
enum WorkspaceReply {
    EvaRepairApplications { applications: Vec<Application> },
}

fn decode(
    value: serde_json::Value,
    records: &[repair_history::Record],
) -> Option<Vec<Application>> {
    let Response::Reply(Ok(WorkspaceReply::EvaRepairApplications { applications })) =
        serde_json::from_value(value).ok()?
    else {
        return None;
    };
    let mut identities = BTreeSet::new();
    if applications.len() > repair_history::MAX_ENTRIES
        || applications.iter().any(|row| {
            !identities.insert(&row.application_id)
                || !records.iter().any(|record| row.valid_for(record, None))
        })
    {
        return None;
    }
    Some(applications)
}

pub(crate) fn inspect(records: &[repair_history::Record]) -> Vec<Application> {
    if records.len() > repair_history::MAX_ENTRIES {
        return Vec::new();
    }
    let pairs: Vec<_> = records
        .iter()
        .filter_map(|record| {
            let outcome = record.outcome.as_ref().filter(|outcome| outcome.verified)?;
            let source_task_id = outcome.task_id.as_ref()?;
            if !record.valid() {
                return None;
            }
            let origin = &record.origin;
            Some(json!({
                "target_binding": {"operation_id":origin.source_operation_id,
                    "origin_host_id":origin.source_context.host_id,
                    "project_id":origin.source_context.project_id,
                    "origin_revision":origin.source_context.revision},
                "target_task_id":origin.source_task_id,
                "source_binding": {"operation_id":record.operation_id,
                    "origin_host_id":record.approved_context.host_id,
                    "project_id":record.approved_context.project_id,
                    "origin_revision":record.approved_context.revision},
                "source_task_id":source_task_id,
                "failed_validation_run_id":origin.shell_validation.run_id,
                "failed_validation_attempt":origin.shell_validation.validation_attempt
            }))
        })
        .collect();
    if pairs.is_empty() {
        return Vec::new();
    }
    let Some(socket) = handoff_recovery::workspace_socket() else {
        return Vec::new();
    };
    handoff_recovery::query_json(
        &socket,
        json!({"InspectEvaRepairApplications":{"pairs":pairs}}),
        256 * 1024,
    )
    .and_then(|value| decode(value, records))
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_bounded_reply_rows_are_application_evidence() {
        assert_eq!(
            decode(
                json!({"Reply":{"Ok":{"EvaRepairApplications":{"applications":[]}}}}),
                &[]
            ),
            Some(vec![])
        );
        for value in [
            json!({"Reply":{"Err":"unsupported"}}),
            json!({"Reply":{"Ok":{"EvaRepairApplications":{"applications":[{}]}}}}),
            json!({"Reply":{"Ok":{"EvaRepairApplications":{"applications":null}}}}),
            json!({"Reply":{"Ok":{"EvaHandoff":{"evidence":null}}}}),
        ] {
            assert!(decode(value, &[]).is_none());
        }
        assert!(!uuid("33333333-3333-3333-3333-33333333333A"));
        assert!(!run("33333333-3333-3333-3333-333333333333"));
    }
}
