//! Compact, read-only history of authenticated Eva handoff validations.
//! Historical rows grant no operation, task or repair authority.
use crate::{
    operation_log::Binding,
    plan_runtime::PlanValidationGrant,
    shell_validation::{FindingKind, Receipt},
};
use companion_cognition::world::ValidationHistoryOutcome;
use companion_protocol::{identifier, ContextRef};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};

pub(crate) const MAX_ENTRIES: usize = 128;
pub(crate) const MAX_SERIALIZED_BYTES: usize = 128 * 1024;
const MAX_VISIBLE_ENTRIES: usize = 8;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finding {
    pub kind: FindingKind,
    pub count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_attempt: Option<u64>,
}

impl Finding {
    fn valid_for(&self, attempt: u64, exit_code: i32) -> bool {
        exit_code != 0
            && (1..=1024).contains(&self.count)
            && match self.kind {
                FindingKind::TestRegression => self
                    .baseline_attempt
                    .is_some_and(|baseline| baseline > 0 && baseline < attempt),
                _ => self.baseline_attempt.is_none(),
            }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub operation_id: String,
    pub host_id: String,
    pub project_id: String,
    pub attempt: u64,
    pub completed_at_ms: u64,
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding: Option<Finding>,
}

impl Entry {
    pub fn from_binding(operation: &str, binding: &Binding) -> Option<Self> {
        let receipt = binding.shell_validation.as_ref()?;
        Self::from_receipt(
            operation,
            binding,
            receipt,
            binding.validation_finding.as_ref(),
        )
    }

    pub fn from_receipt(
        operation: &str,
        binding: &Binding,
        receipt: &Receipt,
        finding: Option<&crate::shell_validation::Finding>,
    ) -> Option<Self> {
        if binding.created.is_none()
            || binding.origin_revision.is_none()
            || !receipt.valid_for(operation)
        {
            return None;
        }
        let entry = Self {
            operation_id: operation.into(),
            host_id: binding.host_id.clone(),
            project_id: binding.project_id.clone()?,
            attempt: receipt.validation_attempt,
            completed_at_ms: receipt.completed_at_ms,
            exit_code: receipt.exit_code,
            finding: finding
                .filter(|finding| finding.valid_for(receipt))
                .map(|finding| Finding {
                    kind: finding.kind,
                    count: finding.count,
                    baseline_attempt: finding.baseline_attempt,
                }),
        };
        entry.valid().then_some(entry)
    }

    pub fn valid(&self) -> bool {
        self.operation_id.strip_prefix("op-").is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }) && identifier(&self.host_id)
            && identifier(&self.project_id)
            && self.attempt > 0
            && self.completed_at_ms > 0
            && (0..=255).contains(&self.exit_code)
            && self
                .finding
                .as_ref()
                .is_none_or(|finding| finding.valid_for(self.attempt, self.exit_code))
    }

    fn same_result(&self, other: &Self) -> bool {
        self.operation_id == other.operation_id
            && self.host_id == other.host_id
            && self.project_id == other.project_id
            && self.attempt == other.attempt
            && self.completed_at_ms == other.completed_at_ms
            && self.exit_code == other.exit_code
    }

    pub fn agrees_with(&self, other: &Self) -> bool {
        self.same_result(other)
            && !matches!(
                (&self.finding, &other.finding),
                (Some(previous), Some(current)) if previous != current
            )
    }
}

pub(crate) fn valid(entries: &VecDeque<Entry>) -> bool {
    if entries.len() > MAX_ENTRIES {
        return false;
    }
    let mut identities = BTreeMap::new();
    let mut scopes = BTreeMap::new();
    for entry in entries {
        if !entry.valid()
            || identities
                .insert((&entry.operation_id, entry.attempt), ())
                .is_some()
        {
            return false;
        }
        if let Some(scope) = scopes.insert(&entry.operation_id, (&entry.host_id, &entry.project_id))
        {
            if scope != (&entry.host_id, &entry.project_id) {
                return false;
            }
        }
    }
    serde_json::to_vec(entries).is_ok_and(|bytes| bytes.len() <= MAX_SERIALIZED_BYTES)
}

/// Enrichment never changes a row's order or completion time.
pub(crate) fn record(entries: &mut VecDeque<Entry>, entry: Entry) -> Result<bool, &'static str> {
    if !entry.valid()
        || entries.iter().any(|old| {
            old.operation_id == entry.operation_id
                && (old.host_id != entry.host_id || old.project_id != entry.project_id)
        })
    {
        return Err("validation_history_invalid");
    }
    if let Some(old) = entries
        .iter_mut()
        .find(|old| old.operation_id == entry.operation_id && old.attempt == entry.attempt)
    {
        if !old.same_result(&entry) {
            return Err("validation_history_conflict");
        }
        match (&old.finding, &entry.finding) {
            (Some(previous), Some(current)) if previous != current => {
                Err("validation_history_conflict")
            }
            (None, Some(_)) => {
                old.finding = entry.finding;
                Ok(true)
            }
            _ => Ok(false),
        }
    } else {
        if entries.len() >= MAX_ENTRIES {
            entries.pop_front();
        }
        entries.push_back(entry);
        Ok(true)
    }
}

pub(crate) fn project(
    context: &ContextRef,
    outcome: ValidationHistoryOutcome,
    history: &VecDeque<Entry>,
    fallback: impl IntoIterator<Item = Entry>,
    selected_plan: Option<(&str, u64)>,
    plan_access: &BTreeMap<String, PlanValidationGrant>,
) -> Result<(Value, String), &'static str> {
    let project_id = context
        .project_id
        .as_deref()
        .ok_or("project_scope_required")?;
    if history.len() > MAX_ENTRIES {
        return Err("validation_history_unavailable");
    }
    let plan_id = selected_plan.map(|(id, _)| id);
    let mut records = BTreeMap::new();
    for entry in history.iter().cloned().chain(fallback) {
        if entry.project_id != project_id {
            continue;
        }
        if (plan_id.is_some() || entry.host_id != context.host_id)
            && !plan_access.get(&entry.operation_id).is_some_and(|grant| {
                grant.origin.host_id == entry.host_id
                    && grant.origin.project_id.as_deref() == Some(project_id)
                    && plan_id.is_none_or(|id| grant.plan_id == id)
            })
        {
            continue;
        }
        if !entry.valid() {
            return Err("validation_history_unavailable");
        }
        let key = (entry.operation_id.clone(), entry.attempt);
        if let Some(old) = records.get(&key) {
            let old: &Entry = old;
            if !old.agrees_with(&entry) {
                return Err("validation_history_unavailable");
            }
            if old.finding.is_some() && entry.finding.is_none() {
                continue;
            }
        }
        records.insert(key, entry);
    }
    let mut latest = BTreeMap::<&str, u64>::new();
    for entry in records.values() {
        let attempt = latest.entry(&entry.operation_id).or_default();
        *attempt = (*attempt).max(entry.attempt);
    }
    let mut matching: Vec<_> = records
        .values()
        .filter(|entry| match outcome {
            ValidationHistoryOutcome::All => true,
            ValidationHistoryOutcome::Passed => entry.exit_code == 0,
            ValidationHistoryOutcome::Failed => entry.exit_code != 0,
        })
        .collect();
    matching.sort_by(|a, b| {
        b.completed_at_ms
            .cmp(&a.completed_at_ms)
            .then_with(|| a.operation_id.cmp(&b.operation_id))
            .then_with(|| b.attempt.cmp(&a.attempt))
    });
    let entries: Vec<_> = matching
        .iter()
        .take(MAX_VISIBLE_ENTRIES)
        .map(|entry| {
            let mut row = json!({
                "task_ref": format!("task:{}", entry.operation_id),
                "attempt": entry.attempt,
                "completed_at_ms": entry.completed_at_ms,
                "exit_code": entry.exit_code,
                "latest_recorded": latest.get(entry.operation_id.as_str()) == Some(&entry.attempt),
            });
            if let Some(finding) = &entry.finding {
                row["finding"] = json!(finding);
            }
            row
        })
        .collect();
    let output = json!({
        "coverage":"eva_handoff_validations",
        "matching_count":matching.len(),
        "entries":entries,
    });
    // A transfer back can restore the same rows with a new control revision.
    // Bind that revision for plan-scoped rows contributing to the response.
    let plan_stamps: BTreeMap<_, _> = matching
        .iter()
        .filter(|entry| plan_id.is_some() || entry.host_id != context.host_id)
        .filter_map(|entry| {
            plan_access
                .get(&entry.operation_id)
                .map(|grant| (entry.operation_id.as_str(), grant))
        })
        .collect();
    let bytes = serde_json::to_vec(&(context, outcome, selected_plan, &output, plan_stamps))
        .map_err(|_| "validation_history_unavailable")?;
    Ok((output, format!("{:x}", Sha256::digest(bytes))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> ContextRef {
        ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 1,
        }
    }

    pub(crate) fn entry(attempt: u64, exit_code: i32) -> Entry {
        Entry {
            operation_id: format!("op-{}", "a".repeat(32)),
            host_id: "host".into(),
            project_id: "project".into(),
            attempt,
            completed_at_ms: attempt * 10,
            exit_code,
            finding: None,
        }
    }

    fn local_project(
        context: &ContextRef,
        outcome: ValidationHistoryOutcome,
        history: &VecDeque<Entry>,
        fallback: impl IntoIterator<Item = Entry>,
    ) -> Result<(Value, String), &'static str> {
        project(context, outcome, history, fallback, None, &BTreeMap::new())
    }

    #[test]
    fn filtered_prior_failures_change_when_a_later_passing_attempt_is_recorded() {
        let mut history = VecDeque::new();
        record(&mut history, entry(1, 0)).unwrap();
        record(&mut history, entry(2, 7)).unwrap();
        let (failed, before) =
            local_project(&context(), ValidationHistoryOutcome::Failed, &history, []).unwrap();
        assert_eq!(failed["entries"][0]["attempt"], 2);
        assert_eq!(failed["entries"][0]["latest_recorded"], true);
        record(&mut history, entry(3, 0)).unwrap();
        let (failed, after) =
            local_project(&context(), ValidationHistoryOutcome::Failed, &history, []).unwrap();
        assert_eq!(failed["matching_count"], 1);
        assert_eq!(failed["entries"][0]["attempt"], 2);
        assert_eq!(failed["entries"][0]["latest_recorded"], false);
        assert_ne!(before, after);
        assert_eq!(
            local_project(&context(), ValidationHistoryOutcome::All, &history, [])
                .unwrap()
                .0["entries"][0]["attempt"],
            3
        );
    }

    #[test]
    fn history_scope_and_fallback_do_not_expose_other_hosts_or_projects() {
        let history = VecDeque::from([entry(1, 7)]);
        let mut foreign = entry(2, 7);
        foreign.host_id = "foreign".into();
        let (output, _) = local_project(
            &context(),
            ValidationHistoryOutcome::All,
            &history,
            [foreign],
        )
        .unwrap();
        assert_eq!(output["matching_count"], 1);
        let mut changed = context();
        changed.project_id = None;
        assert_eq!(
            local_project(&changed, ValidationHistoryOutcome::All, &history, []),
            Err("project_scope_required")
        );
        let mut history = history;
        let before = history.clone();
        local_project(
            &context(),
            ValidationHistoryOutcome::All,
            &history,
            [entry(1, 7)],
        )
        .unwrap();
        assert_eq!(history, before);
        for index in 2..=12 {
            record(&mut history, entry(index, 7)).unwrap();
        }
        let (output, _) =
            local_project(&context(), ValidationHistoryOutcome::All, &history, []).unwrap();
        assert_eq!(output["matching_count"], 12);
        assert_eq!(output["entries"].as_array().unwrap().len(), 8);
        assert!(serde_json::to_vec(&output).unwrap().len() < 3900);
    }

    #[test]
    fn transferred_rows_are_exact_and_the_control_revision_stales_the_same_view() {
        let viewer = ContextRef {
            host_id: "recipient".into(),
            pane_id: "receiving-pane".into(),
            ..context()
        };
        let failed = entry(1, 7);
        let passed = entry(2, 0);
        let id = failed.operation_id.clone();
        let mut unrelated = entry(3, 7);
        unrelated.operation_id = format!("op-{}", "b".repeat(32));
        let mut local = entry(4, 7);
        local.operation_id = format!("op-{}", "c".repeat(32));
        local.host_id = viewer.host_id.clone();
        let history = VecDeque::from([failed, passed.clone(), unrelated, local]);
        let (local_rows, _) =
            local_project(&viewer, ValidationHistoryOutcome::Failed, &history, []).unwrap();
        assert_eq!(local_rows["matching_count"], 1);

        let mut grants = BTreeMap::from([(
            id.clone(),
            PlanValidationGrant {
                plan_id: "plan-one".into(),
                control_revision: 1,
                origin: context(),
                task_id: "private-native-task".into(),
            },
        )]);
        let (rows, first) = project(
            &viewer,
            ValidationHistoryOutcome::Failed,
            &history,
            [passed],
            None,
            &grants,
        )
        .unwrap();
        assert_eq!(rows["matching_count"], 2);
        assert_eq!(rows["entries"][1]["task_ref"], format!("task:{id}"));
        assert_eq!(rows["entries"][1]["latest_recorded"], false);
        assert!(!rows.to_string().contains("private-native-task"));
        assert!(!rows.to_string().contains("plan-one"));

        let (selected, _) = project(
            &viewer,
            ValidationHistoryOutcome::Failed,
            &history,
            [],
            Some(("plan-one", 1)),
            &grants,
        )
        .unwrap();
        assert_eq!(selected["matching_count"], 1);
        assert_eq!(selected["entries"][0], rows["entries"][1]);

        grants.get_mut(&id).unwrap().control_revision = 3;
        let (returned, current) = project(
            &viewer,
            ValidationHistoryOutcome::Failed,
            &history,
            [],
            None,
            &grants,
        )
        .unwrap();
        assert_eq!(returned, rows);
        assert_ne!(current, first);

        let (_, empty_before) = project(
            &viewer,
            ValidationHistoryOutcome::Failed,
            &VecDeque::new(),
            [],
            Some(("plan-one", 1)),
            &grants,
        )
        .unwrap();
        let (_, empty_after) = project(
            &viewer,
            ValidationHistoryOutcome::Failed,
            &VecDeque::new(),
            [],
            Some(("plan-one", 3)),
            &grants,
        )
        .unwrap();
        assert_ne!(empty_before, empty_after);

        grants.get_mut(&id).unwrap().origin.host_id = "wrong-origin".into();
        assert_eq!(
            project(
                &viewer,
                ValidationHistoryOutcome::Failed,
                &history,
                [],
                None,
                &grants
            )
            .unwrap()
            .0,
            local_rows
        );
    }

    #[test]
    fn archive_bound_and_exact_replays_preserve_row_order() {
        let mut history = VecDeque::new();
        for attempt in 1..=MAX_ENTRIES as u64 + 1 {
            record(&mut history, entry(attempt, 7)).unwrap();
        }
        assert_eq!(history.len(), MAX_ENTRIES);
        assert_eq!(history.front().unwrap().attempt, 2);
        let before = history.clone();
        assert!(!record(&mut history, entry(2, 7)).unwrap());
        assert_eq!(history, before);
        let mut enriched = entry(2, 7);
        enriched.finding = Some(Finding {
            kind: FindingKind::CompilationFailed,
            count: 1,
            baseline_attempt: None,
        });
        assert!(record(&mut history, enriched.clone()).unwrap());
        assert_eq!(history.front(), Some(&enriched));
        let mut conflict = enriched;
        conflict.completed_at_ms += 1;
        let before = history.clone();
        assert_eq!(
            record(&mut history, conflict),
            Err("validation_history_conflict")
        );
        assert_eq!(history, before);
        let mut duplicate = history.clone();
        duplicate.push_back(history.front().unwrap().clone());
        assert!(!valid(&duplicate));
    }
}
