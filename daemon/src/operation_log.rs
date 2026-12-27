//! Durable operation ledger (`PROFILE/operations.json`): which tool Eva asked
//! for, with which argument digest, and what actually happened. An operation
//! is written as dispatched *before* its executor runs and settled after it
//! returns. On reopen anything still dispatched becomes unknown (to be queried,
//! never re-sent). Only metadata is kept: no arguments, outputs or content.
use crate::{repair_history, validation_history};
use companion_cognition::operation::{Operation, Receipt, State};
use companion_protocol::{strict_json, AgentTaskState, AgentValidation, ContextRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const LIMIT: u64 = 1024 * 1024
    + validation_history::MAX_SERIALIZED_BYTES as u64
    + repair_history::MAX_SERIALIZED_BYTES as u64;
pub const MAX_OPERATIONS: usize = 128;
// At most 16 plans with 32 uniquely bound nodes each.
pub const MAX_PLAN_PROOFS: usize = 512;

/// Who may report on an external operation and what it became. Metadata only.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub host_id: String,
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_revision: Option<u64>,
    /// Only explicitly prepared plan-node handoffs require the saved brief proof.
    #[serde(default, skip_serializing_if = "flag_off")]
    pub prepared_goal_required: bool,
    /// Authenticated Workspace digest for this exact associated task/origin.
    /// A mismatch is retained as provenance but never grants completion credit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) saved_goal_digest: Option<String>,
    /// Normalized expected brief recognized from an exact pre-guard plan handoff.
    /// The immutable original operation argument digest is never rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) legacy_prepared_goal_digest: Option<String>,
    /// The executor's own id for what it created (e.g. the agent task id).
    pub created: Option<String>,
    /// Monotonic counter of reported states, used as the world-fact revision.
    pub reports: u64,
    /// Exact terminal owner evidence. A receipt only carries a verification
    /// bit; distinct validation states can share that same receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) terminal_detail: Option<(AgentTaskState, AgentValidation)>,
    /// Latest authenticated jsh validation receipt. This never settles a task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) shell_validation: Option<crate::shell_validation::Receipt>,
    /// The exact failed shell attempt's authenticated typed finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) validation_finding: Option<crate::shell_validation::Finding>,
}

fn flag_off(flag: &bool) -> bool {
    !flag
}

fn goal_digest_valid(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|value| {
        value.len() == 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

impl Binding {
    fn same_runtime_report(&self, other: &Self) -> bool {
        self.host_id == other.host_id
            && self.project_id == other.project_id
            && self.origin_revision == other.origin_revision
            && self.created == other.created
            && self.reports == other.reports
            && self.terminal_detail == other.terminal_detail
            && self.prepared_goal_required == other.prepared_goal_required
            && self.saved_goal_digest == other.saved_goal_digest
            && self.legacy_prepared_goal_digest == other.legacy_prepared_goal_digest
    }
}

#[derive(Clone, Debug)]
pub struct RecoveryCandidate {
    pub operation_id: String,
    pub binding: Binding,
}

/// Exact recognition supplied by the plan store, not by a host report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyPreparedGoal {
    pub operation_id: String,
    pub context: ContextRef,
    pub args_digest: String,
    pub expected_goal_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Record {
    op: Operation,
    binding: Option<Binding>,
}

#[derive(Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct File1 {
    schema: u32,
    operations: VecDeque<Operation>,
}

#[derive(Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct File2 {
    schema: u32,
    records: VecDeque<Record>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerFile {
    schema: u32,
    records: VecDeque<Record>,
    retained: BTreeMap<String, Record>,
    plan_pins: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    validation_history: VecDeque<validation_history::Entry>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    repair_history: VecDeque<repair_history::Record>,
}

pub struct Log {
    path: Option<PathBuf>,
    ops: VecDeque<Operation>,
    retained: BTreeMap<String, Record>,
    plan_pins: BTreeSet<String>,
    validation_history: VecDeque<validation_history::Entry>,
    repair_history: VecDeque<repair_history::Record>,
    bindings: std::collections::HashMap<String, Binding>,
    last_reports: std::collections::HashMap<String, Report>,
    failed: bool,
    #[cfg(test)]
    persistence_attempts: usize,
}

#[derive(Clone, PartialEq, Eq)]
struct Report {
    state: State,
    receipt: Option<Receipt>,
    created: Option<String>,
    detail: Option<(AgentTaskState, AgentValidation)>,
}

impl Log {
    #[cfg(test)]
    pub fn memory() -> Self {
        Self {
            path: None,
            ops: VecDeque::new(),
            retained: BTreeMap::new(),
            plan_pins: BTreeSet::new(),
            validation_history: VecDeque::new(),
            repair_history: VecDeque::new(),
            bindings: Default::default(),
            last_reports: Default::default(),
            failed: false,
            #[cfg(test)]
            persistence_attempts: 0,
        }
    }

    pub fn open(dir: &Path) -> Self {
        let path = dir.join("operations.json");
        let loaded = (|| -> Result<LedgerFile, ()> {
            match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
            {
                Ok(f) => {
                    let metadata = f.metadata().map_err(|_| ())?;
                    if !metadata.is_file()
                        || metadata.uid() != unsafe { libc::geteuid() }
                        || metadata.mode() & 0o077 != 0
                    {
                        return Err(());
                    }
                    let mut b = vec![];
                    f.take(LIMIT + 1).read_to_end(&mut b).map_err(|_| ())?;
                    if b.len() as u64 > LIMIT {
                        return Err(());
                    }
                    let v = strict_json::parse(&b).map_err(|_| ())?;
                    let file = match v["schema"].as_u64() {
                        Some(1) => {
                            let file: File1 = serde_json::from_slice(&b).map_err(|_| ())?;
                            LedgerFile {
                                schema: 3,
                                records: file
                                    .operations
                                    .into_iter()
                                    .map(|op| Record { op, binding: None })
                                    .collect(),
                                ..Default::default()
                            }
                        }
                        Some(2) => {
                            let file: File2 = serde_json::from_slice(&b).map_err(|_| ())?;
                            LedgerFile {
                                schema: 3,
                                records: file.records,
                                ..Default::default()
                            }
                        }
                        Some(3..=10) => serde_json::from_slice::<LedgerFile>(&b).map_err(|_| ())?,
                        _ => return Err(()),
                    };
                    let has_legacy_prepared_goal = file
                        .records
                        .iter()
                        .chain(file.retained.values())
                        .any(|record| {
                            record.binding.as_ref().is_some_and(|binding| {
                                binding.legacy_prepared_goal_digest.is_some()
                            })
                        });
                    if (file.schema < 10 && has_legacy_prepared_goal)
                        || (file.schema == 10 && !has_legacy_prepared_goal)
                    {
                        return Err(());
                    }
                    let has_prepared_goal =
                        file.records
                            .iter()
                            .chain(file.retained.values())
                            .any(|record| {
                                record.binding.as_ref().is_some_and(|binding| {
                                    binding.prepared_goal_required
                                        || binding.saved_goal_digest.is_some()
                                })
                            });
                    if (file.schema < 9 && has_prepared_goal)
                        || (file.schema == 9 && !has_prepared_goal)
                    {
                        return Err(());
                    }
                    if file.records.len() > MAX_OPERATIONS
                        || file.retained.len() > MAX_PLAN_PROOFS
                        || file.plan_pins.len() > MAX_PLAN_PROOFS
                        || !validation_history::valid(&file.validation_history)
                        || !repair_history::valid(&file.repair_history)
                        || (file.schema < 8 && !file.repair_history.is_empty())
                        || (file.schema == 8 && file.repair_history.is_empty())
                        || (file.schema < 7 && !file.validation_history.is_empty())
                        || (file.schema == 7 && file.validation_history.is_empty())
                    {
                        return Err(());
                    }
                    for record in file.records.iter().chain(file.retained.values()) {
                        if record.binding.as_ref().is_some_and(|binding| {
                            binding
                                .legacy_prepared_goal_digest
                                .as_ref()
                                .is_some_and(|digest| {
                                    !binding.prepared_goal_required || !goal_digest_valid(digest)
                                })
                                || (binding.prepared_goal_required
                                    && (record.op.tool != "agent.handoff"
                                        || binding.origin_revision.is_none()
                                        || !goal_digest_valid(&record.op.args_digest)))
                                || binding.saved_goal_digest.as_ref().is_some_and(|digest| {
                                    !binding.prepared_goal_required
                                        || binding.created.is_none()
                                        || !goal_digest_valid(digest)
                                })
                        }) {
                            return Err(());
                        }
                    }
                    for repair in &file.repair_history {
                        if let Some(target) = file
                            .records
                            .iter()
                            .find(|r| r.op.operation_id == repair.operation_id)
                            .or_else(|| file.retained.get(&repair.operation_id))
                        {
                            let projected =
                                Self::repair_outcome(&target.op, target.binding.as_ref(), repair)
                                    .map_err(|_| ())?;
                            if repair.outcome.as_ref() != Some(&projected) {
                                return Err(());
                            }
                        } else if !repair.outcome.as_ref().is_some_and(|o| o.state.terminal()) {
                            return Err(());
                        }
                    }
                    for record in file.records.iter().chain(file.retained.values()) {
                        if record.binding.as_ref().is_some_and(|binding| {
                            binding.validation_finding.as_ref().is_some_and(|finding| {
                                file.schema < 6
                                    || record.op.tool != "agent.handoff"
                                    || binding.created.is_none()
                                    || binding.origin_revision.is_none()
                                    || binding.shell_validation.as_ref().is_none_or(|receipt| {
                                        !receipt.valid_for(&record.op.operation_id)
                                            || !finding.valid_for(receipt)
                                    })
                            })
                        }) {
                            return Err(());
                        }
                        if record.binding.as_ref().is_some_and(|binding| {
                            binding.shell_validation.as_ref().is_some_and(|receipt| {
                                file.schema < 5
                                    || record.op.tool != "agent.handoff"
                                    || binding.created.is_none()
                                    || binding.origin_revision.is_none()
                                    || !receipt.valid_for(&record.op.operation_id)
                            })
                        }) {
                            return Err(());
                        }
                        if record.binding.as_ref().is_some_and(|binding| {
                            binding
                                .terminal_detail
                                .is_some_and(|(task_state, validation)| {
                                    file.schema < 4
                                        || record.op.tool != "agent.handoff"
                                        || binding.created.is_none()
                                        || !matches!(
                                            (record.op.state, task_state),
                                            (State::Succeeded, AgentTaskState::Completed)
                                                | (State::Failed, AgentTaskState::Failed)
                                                | (State::Cancelled, AgentTaskState::Cancelled)
                                        )
                                        || record.op.receipt.as_ref().is_some_and(|receipt| {
                                            receipt.verified
                                                != (validation == AgentValidation::Passed)
                                        })
                                })
                        }) {
                            return Err(());
                        }
                    }
                    for entry in &file.validation_history {
                        let record = file
                            .records
                            .iter()
                            .find(|record| record.op.operation_id == entry.operation_id)
                            .or_else(|| file.retained.get(&entry.operation_id));
                        if let Some(record) = record {
                            let binding = record.binding.as_ref().ok_or(())?;
                            if record.op.tool != "agent.handoff"
                                || record.op.state == State::Authorized
                                || binding.created.is_none()
                                || binding.origin_revision.is_none()
                                || binding.host_id != entry.host_id
                                || binding.project_id.as_ref() != Some(&entry.project_id)
                            {
                                return Err(());
                            }
                            let current = validation_history::Entry::from_binding(
                                &entry.operation_id,
                                binding,
                            )
                            .ok_or(())?;
                            if entry.attempt > current.attempt
                                || (entry.attempt == current.attempt
                                    && !entry.agrees_with(&current))
                            {
                                return Err(());
                            }
                        }
                    }
                    if file.schema == 6
                        && !file
                            .records
                            .iter()
                            .chain(file.retained.values())
                            .any(|record| {
                                record
                                    .binding
                                    .as_ref()
                                    .is_some_and(|binding| binding.validation_finding.is_some())
                            })
                    {
                        return Err(());
                    }
                    let mut identities = BTreeSet::new();
                    for record in &file.records {
                        if !identities.insert(record.op.operation_id.clone()) {
                            return Err(());
                        }
                    }
                    for (id, record) in &file.retained {
                        if id != &record.op.operation_id
                            || !record.op.state.terminal()
                            || !file.plan_pins.contains(id)
                            || !identities.insert(id.clone())
                        {
                            return Err(());
                        }
                    }
                    for id in &file.plan_pins {
                        let record = file
                            .records
                            .iter()
                            .find(|record| &record.op.operation_id == id)
                            .or_else(|| file.retained.get(id))
                            .ok_or(())?;
                        if record.op.tool != "agent.handoff"
                            || record
                                .binding
                                .as_ref()
                                .is_none_or(|binding| binding.origin_revision.is_none())
                        {
                            return Err(());
                        }
                    }
                    Ok(file)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LedgerFile {
                    schema: 3,
                    ..Default::default()
                }),
                Err(_) => Err(()),
            }
        })();
        let mut log = match loaded {
            Ok(file) => {
                let mut bindings = std::collections::HashMap::new();
                for (id, record) in &file.retained {
                    if let Some(binding) = &record.binding {
                        bindings.insert(id.clone(), binding.clone());
                    }
                }
                let ops = file
                    .records
                    .into_iter()
                    .map(|r| {
                        if let Some(b) = r.binding {
                            bindings.insert(r.op.operation_id.clone(), b);
                        }
                        r.op
                    })
                    .collect();
                Self {
                    path: Some(path),
                    ops,
                    retained: file.retained,
                    plan_pins: file.plan_pins,
                    validation_history: file.validation_history,
                    repair_history: file.repair_history,
                    bindings,
                    last_reports: Default::default(),
                    failed: false,
                    #[cfg(test)]
                    persistence_attempts: 0,
                }
            }
            Err(()) => Self {
                path: Some(path),
                ops: VecDeque::new(),
                retained: BTreeMap::new(),
                plan_pins: BTreeSet::new(),
                validation_history: VecDeque::new(),
                repair_history: VecDeque::new(),
                bindings: Default::default(),
                last_reports: Default::default(),
                failed: true,
                #[cfg(test)]
                persistence_attempts: 0,
            },
        };
        if !log.failed {
            let before: Vec<State> = log.ops.iter().map(|o| o.state).collect();
            log.ops.iter_mut().for_each(Operation::recover);
            if log.ops.iter().map(|o| o.state).ne(before) {
                log.persist();
            }
        }
        log
    }

    pub fn failed(&self) -> bool {
        self.failed
    }

    fn persist(&mut self) {
        #[cfg(test)]
        {
            self.persistence_attempts += 1;
        }
        if self.capture_repair_outcomes().is_err() {
            self.failed = true;
            return;
        }
        let Some(path) = &self.path else { return };
        let write = (|| -> std::io::Result<()> {
            if !repair_history::valid(&self.repair_history) {
                return Err(std::io::Error::other("repair_history_invalid"));
            }
            if !validation_history::valid(&self.validation_history) {
                return Err(std::io::Error::other("validation_history_invalid"));
            }
            let has_legacy_prepared_goal = self
                .ops
                .iter()
                .filter_map(|operation| self.bindings.get(&operation.operation_id))
                .chain(
                    self.retained
                        .values()
                        .filter_map(|record| record.binding.as_ref()),
                )
                .any(|binding| binding.legacy_prepared_goal_digest.is_some());
            let has_prepared_goal = self
                .ops
                .iter()
                .filter_map(|operation| self.bindings.get(&operation.operation_id))
                .chain(
                    self.retained
                        .values()
                        .filter_map(|record| record.binding.as_ref()),
                )
                .any(|binding| {
                    binding.prepared_goal_required || binding.saved_goal_digest.is_some()
                });
            let schema = if has_legacy_prepared_goal {
                10
            } else if has_prepared_goal {
                9
            } else if !self.repair_history.is_empty() {
                8
            } else if self.validation_history.is_empty() {
                self.ops
                    .iter()
                    .filter_map(|operation| self.bindings.get(&operation.operation_id))
                    .chain(
                        self.retained
                            .values()
                            .filter_map(|record| record.binding.as_ref()),
                    )
                    .map(|binding| {
                        if binding.validation_finding.is_some() {
                            6
                        } else if binding.shell_validation.is_some() {
                            5
                        } else if binding.terminal_detail.is_some() {
                            4
                        } else {
                            3
                        }
                    })
                    .max()
                    .unwrap_or(3)
            } else {
                7
            };
            let bytes = serde_json::to_vec(&LedgerFile {
                schema,
                retained: self.retained.clone(),
                plan_pins: self.plan_pins.clone(),
                validation_history: self.validation_history.clone(),
                repair_history: self.repair_history.clone(),
                records: self
                    .ops
                    .iter()
                    .map(|op| Record {
                        op: op.clone(),
                        binding: self.bindings.get(&op.operation_id).cloned(),
                    })
                    .collect(),
            })
            .map_err(std::io::Error::other)?;
            if bytes.len() as u64 > LIMIT {
                return Err(std::io::Error::other("operation_log_full"));
            }
            let temp = path.with_extension("next");
            let mut f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            fs::rename(temp, path)?;
            File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()
        })();
        if write.is_err() {
            self.failed = true;
        }
    }

    /// Record proposed → authorized → dispatched and persist it before the
    /// executor runs. Refuses when the ledger cannot be written.
    pub fn dispatch(&mut self, tool: &str, arguments: &str) -> Result<String, &'static str> {
        self.dispatch_record(tool, arguments, None, None, None)
    }

    pub(crate) fn allocate_operation_id() -> Result<String, &'static str> {
        crate::storage::random_id()
            .map(|id| format!("op-{id}"))
            .map_err(|_| "operation_id_unavailable")
    }

    fn dispatch_record(
        &mut self,
        tool: &str,
        arguments: &str,
        binding: Option<Binding>,
        prepared_plan_id: Option<String>,
        repair: Option<(ContextRef, repair_history::Origin, u64)>,
    ) -> Result<String, &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        let remove_repair =
            if repair.is_some() && self.repair_history.len() >= repair_history::MAX_ENTRIES {
                Some(
                    self.repair_history
                        .iter()
                        .position(|record| {
                            self.get(&record.operation_id).map_or_else(
                                || record.outcome.as_ref().is_some_and(|o| o.state.terminal()),
                                |op| op.state.terminal(),
                            )
                        })
                        .ok_or("repair_history_full")?,
                )
            } else {
                None
            };
        if binding.as_ref().is_some_and(|binding| {
            binding.saved_goal_digest.is_some()
                || binding.legacy_prepared_goal_digest.is_some()
                || (binding.prepared_goal_required
                    && (tool != "agent.handoff" || binding.origin_revision.is_none()))
        }) {
            return Err("prepared_goal_binding_invalid");
        }
        let prepare_only = prepared_plan_id.is_some();
        let id = prepared_plan_id.map_or_else(Self::allocate_operation_id, Ok)?;
        if self.get(&id).is_some() || self.repair_history.iter().any(|r| r.operation_id == id) {
            return Err("operation_id_unavailable");
        }
        let repair_record = if let Some((approved_context, origin, approved_at_ms)) = repair {
            let record = repair_history::Record {
                operation_id: id.clone(),
                approved_context,
                approved_at_ms,
                origin,
                outcome: None,
            };
            if !record.valid() {
                return Err("repair_origin_invalid");
            }
            Some(record)
        } else {
            None
        };
        let digest = format!("sha256:{:x}", Sha256::digest(arguments.as_bytes()));
        let mut op = Operation::propose(&id, tool, &digest);
        op.advance(State::Authorized, None)
            .map_err(|_| "operation_state")?;
        if !prepare_only {
            op.advance(State::Dispatched, None)
                .map_err(|_| "operation_state")?;
        }
        if self.ops.len() >= MAX_OPERATIONS {
            // Drop the oldest settled record; never an unsettled one.
            match self.ops.iter().position(|o| o.state.terminal()) {
                Some(i) => {
                    self.capture_repair_outcomes()?;
                    if let Some(old) = self.ops.get(i).filter(|old| old.tool == "agent.handoff") {
                        if let Some(entry) =
                            self.bindings.get(&old.operation_id).and_then(|binding| {
                                validation_history::Entry::from_binding(&old.operation_id, binding)
                            })
                        {
                            validation_history::record(&mut self.validation_history, entry)?;
                        }
                    }
                    if let Some(old) = self.ops.remove(i) {
                        self.last_reports.remove(&old.operation_id);
                        if self.plan_pins.contains(&old.operation_id) {
                            self.retained.insert(
                                old.operation_id.clone(),
                                Record {
                                    binding: self.bindings.get(&old.operation_id).cloned(),
                                    op: old,
                                },
                            );
                        } else {
                            self.bindings.remove(&old.operation_id);
                        }
                    }
                }
                None => return Err("operation_log_full"),
            }
        }
        if let Some(record) = repair_record {
            if let Some(index) = remove_repair {
                self.repair_history.remove(index);
            }
            self.repair_history.push_back(record);
        }
        self.ops.push_back(op);
        if let Some(binding) = binding {
            self.bindings.insert(id.clone(), binding);
        }
        self.persist();
        if self.failed {
            self.ops.pop_back();
            self.bindings.remove(&id);
            return Err("operation_log_unavailable");
        }
        Ok(id)
    }

    fn repair_outcome(
        op: &Operation,
        binding: Option<&Binding>,
        record: &repair_history::Record,
    ) -> Result<repair_history::Outcome, &'static str> {
        let binding = binding.ok_or("repair_history_unavailable")?;
        if op.tool != "agent.handoff"
            || op.operation_id != record.operation_id
            || binding.host_id != record.approved_context.host_id
            || binding.project_id != record.approved_context.project_id
            || binding.origin_revision != Some(record.approved_context.revision)
        {
            return Err("repair_history_unavailable");
        }
        let verified = op.verified_success()
            && binding.created.as_ref().is_some_and(|task| {
                op.receipt.as_ref().is_some_and(|receipt| {
                    receipt.executor == binding.host_id && receipt.reference == *task
                })
            });
        Ok(repair_history::Outcome {
            state: op.state,
            task_id: binding.created.clone(),
            verified,
        })
    }

    fn capture_repair_outcomes(&mut self) -> Result<(), &'static str> {
        let outcomes: Vec<_> = self
            .repair_history
            .iter()
            .map(|record| {
                self.get(&record.operation_id)
                    .map(|op| Self::repair_outcome(op, self.binding(&record.operation_id), record))
                    .transpose()
            })
            .collect::<Result<_, _>>()?;
        for (record, outcome) in self.repair_history.iter_mut().zip(outcomes) {
            if let Some(outcome) = outcome {
                record.outcome = Some(outcome);
            }
        }
        Ok(())
    }

    /// Record the reviewed cause and separate dispatch in one atomic ledger write.
    pub(crate) fn dispatch_repair(
        &mut self,
        goal: &str,
        binding: Binding,
        approved_context: &ContextRef,
        origin: repair_history::Origin,
        now_ms: u64,
    ) -> Result<String, &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        if !origin.valid()
            || !companion_protocol::valid_context(approved_context)
            || now_ms == 0
            || approved_context.project_id != origin.source_context.project_id
            || (approved_context.project_id.is_none()
                && (approved_context.host_id != origin.source_context.host_id
                    || approved_context.pane_id != origin.source_context.pane_id))
            || binding.host_id != approved_context.host_id
            || binding.project_id != approved_context.project_id
            || binding.origin_revision != Some(approved_context.revision)
            || binding.created.is_some()
            || binding.reports != 0
            || binding.terminal_detail.is_some()
            || binding.shell_validation.is_some()
            || binding.validation_finding.is_some()
        {
            return Err("repair_origin_invalid");
        }
        let source = self
            .get(&origin.source_operation_id)
            .ok_or("repair_origin_stale")?;
        let original = self
            .binding(&origin.source_operation_id)
            .ok_or("repair_origin_stale")?;
        if source.tool != "agent.handoff"
            || source.args_digest != origin.source_args_digest
            || original.host_id != origin.source_context.host_id
            || original.project_id != origin.source_context.project_id
            || original.origin_revision != Some(origin.source_context.revision)
            || original.created.as_deref() != Some(origin.source_task_id.as_str())
            || original.shell_validation.as_ref() != Some(&origin.shell_validation)
            || original.validation_finding != origin.validation_finding
        {
            return Err("repair_origin_stale");
        }
        self.dispatch_record(
            "agent.handoff",
            goal,
            Some(binding),
            None,
            Some((approved_context.clone(), origin, now_ms)),
        )
    }

    /// Caller separately verifies current plan visibility; archive rows grant no authority.
    pub(crate) fn repair_records(
        &self,
        plan_id: &str,
    ) -> Result<Vec<repair_history::Record>, &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        self.repair_history
            .iter()
            .filter(|record| record.origin.plan_id == plan_id)
            .map(|record| {
                let mut record = record.clone();
                if let Some(op) = self.get(&record.operation_id) {
                    record.outcome = Some(Self::repair_outcome(
                        op,
                        self.binding(&record.operation_id),
                        &record,
                    )?);
                }
                if !record.valid() {
                    return Err("repair_history_unavailable");
                }
                Ok(record)
            })
            .collect()
    }

    /// Settle with the local executor's receipt.
    pub fn settle(&mut self, id: &str, ok: bool, reference: &str) {
        if ok
            && self
                .bindings
                .get(id)
                .is_some_and(|binding| binding.prepared_goal_required)
            && !self.prepared_goal_satisfied(id)
        {
            return;
        }
        if let Some(op) = self.ops.iter_mut().find(|o| o.operation_id == id) {
            let receipt = Receipt {
                executor: format!("local:{}", op.tool),
                reference: reference.into(),
                verified: true,
            };
            let to = if ok { State::Succeeded } else { State::Failed };
            if op.advance(to, Some(receipt)).is_ok() {
                self.persist();
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<&Operation> {
        self.ops
            .iter()
            .find(|o| o.operation_id == id)
            .or_else(|| self.retained.get(id).map(|record| &record.op))
    }

    pub fn active_agent_progress(
        &self,
        id: &str,
        host: &str,
        agent_task_id: &str,
    ) -> Option<&Binding> {
        let op = self.get(id)?;
        let binding = self.binding(id)?;
        let report = self.last_reports.get(id)?;
        (!self.failed
            && op.tool == "agent.handoff"
            && op.state == State::Running
            && binding.host_id == host
            && binding.created.as_deref() == Some(agent_task_id)
            && matches!(
                report.detail,
                Some((AgentTaskState::Working, validation)) if validation != AgentValidation::Running
            ))
        .then_some(binding)
    }

    /// Retain the authoritative operation and its exact executor binding for a
    /// durable plan. Must commit before its handoff can be delivered.
    pub fn retain_for_plan(&mut self, id: &str) -> Result<(), &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        if self.plan_pins.contains(id) {
            return Ok(());
        }
        if self.plan_pins.len() >= MAX_PLAN_PROOFS {
            return Err("plan_proof_limit");
        }
        if self.get(id).is_none_or(|op| op.tool != "agent.handoff")
            || self
                .binding(id)
                .is_none_or(|binding| binding.origin_revision.is_none())
        {
            return Err("plan_operation_unbound");
        }
        self.plan_pins.insert(id.into());
        self.persist();
        if self.failed {
            return Err("operation_log_unavailable");
        }
        Ok(())
    }

    /// Exact terminal proof reviewed before a plan can release its retention.
    pub fn plan_retirement_proof(
        &self,
        id: &str,
        context: &ContextRef,
    ) -> Result<String, &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        let op = self.get(id).ok_or("plan_retirement_unresolved")?;
        let binding = self.binding(id).ok_or("plan_retirement_unresolved")?;
        if op.tool != "agent.handoff"
            || !op.state.terminal()
            || binding.host_id != context.host_id
            || binding.project_id != context.project_id
            || binding.origin_revision != Some(context.revision)
        {
            return Err("plan_retirement_unresolved");
        }
        if op.state == State::Succeeded
            && (!self.prepared_goal_satisfied(id)
                || !op.verified_success()
                || binding.created.as_ref().is_none_or(|created| {
                    op.receipt.as_ref().is_none_or(|receipt| {
                        receipt.executor != binding.host_id || receipt.reference != *created
                    })
                }))
        {
            return Err("plan_retirement_unresolved");
        }
        let bytes = serde_json::to_vec(&(op, binding)).map_err(|_| "plan_retirement_proof")?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    /// Release only proof whose retirement authorization is already durable.
    /// Unpinned IDs make recovery idempotent after the committed release.
    pub fn release_plan_proofs(
        &mut self,
        proofs: &[(String, ContextRef, String)],
    ) -> Result<(), &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        for (id, context, digest) in proofs {
            if self.plan_pins.contains(id) && self.plan_retirement_proof(id, context)? != *digest {
                return Err("plan_retirement_stale");
            }
        }
        let mut changed = false;
        for (id, _, _) in proofs {
            changed |= self.plan_pins.remove(id);
            if self.retained.remove(id).is_some() {
                self.bindings.remove(id);
                self.last_reports.remove(id);
            }
        }
        if changed {
            self.persist();
        }
        if self.failed {
            return Err("operation_log_unavailable");
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn recovery_candidates(&self, active: impl Fn(&str) -> bool) -> Vec<RecoveryCandidate> {
        if self.failed {
            return Vec::new();
        }
        self.ops
            .iter()
            .filter_map(|operation| {
                let binding = self.bindings.get(&operation.operation_id)?;
                if !matches!(operation.state, State::Unknown | State::Running)
                    || active(&binding.host_id)
                    || binding.origin_revision.is_none()
                {
                    return None;
                }
                Some(RecoveryCandidate {
                    operation_id: operation.operation_id.clone(),
                    binding: binding.clone(),
                })
            })
            .collect()
    }

    /// A delayed workspace read may only affect the operation revision it
    /// inspected. An original host can reconnect and publish newer evidence.
    pub fn recovery_current(&self, candidate: &RecoveryCandidate) -> bool {
        self.inspection_current(candidate)
            && self
                .get(&candidate.operation_id)
                .is_some_and(|operation| matches!(operation.state, State::Unknown | State::Running))
    }

    /// Include current and settled task bindings so normal live hosts can
    /// retain validation provenance without changing their report authority.
    pub fn inspection_candidates(
        &self,
        active: impl Fn(&str) -> bool,
    ) -> (Vec<RecoveryCandidate>, Vec<RecoveryCandidate>) {
        if self.failed {
            return (Vec::new(), Vec::new());
        }
        let candidate = |operation: &Operation| {
            let binding = self.bindings.get(&operation.operation_id)?;
            let recovery = matches!(operation.state, State::Unknown | State::Running)
                && !active(&binding.host_id);
            let prepared_without_task = binding.prepared_goal_required
                && binding.created.is_none()
                && matches!(
                    operation.state,
                    State::Dispatched | State::Unknown | State::Running
                );
            // A completed task cannot start another validation attempt. Its
            // retained provenance is stable once the matching receipt arrived.
            let completed_with_proof = operation.state == State::Succeeded
                && self.prepared_goal_satisfied(&operation.operation_id)
                && binding
                    .terminal_detail
                    .is_some_and(|(state, _)| state == AgentTaskState::Completed)
                && binding.shell_validation.is_some();
            if operation.tool != "agent.handoff"
                || binding.origin_revision.is_none()
                || (!recovery && !prepared_without_task && binding.created.is_none())
                || operation.state == State::Authorized
                || completed_with_proof
            {
                return None;
            }
            Some(RecoveryCandidate {
                operation_id: operation.operation_id.clone(),
                binding: binding.clone(),
            })
        };
        (
            self.ops.iter().filter_map(candidate).collect(),
            self.retained
                .values()
                .filter_map(|record| candidate(&record.op))
                .collect(),
        )
    }

    pub fn inspection_current(&self, candidate: &RecoveryCandidate) -> bool {
        !self.failed
            && self
                .bindings
                .get(&candidate.operation_id)
                .is_some_and(|binding| binding.same_runtime_report(&candidate.binding))
            && self.get(&candidate.operation_id).is_some()
    }

    pub fn record_shell_validation(
        &mut self,
        candidate: &RecoveryCandidate,
        receipt: crate::shell_validation::Receipt,
        finding: Option<crate::shell_validation::Finding>,
    ) -> Result<bool, &'static str> {
        if !self.inspection_current(candidate)
            || !receipt.valid_for(&candidate.operation_id)
            || candidate.binding.created.is_none()
            || candidate.binding.origin_revision.is_none()
            || self.get(&candidate.operation_id).is_none_or(|operation| {
                operation.tool != "agent.handoff" || operation.state == State::Authorized
            })
        {
            return Err("shell_validation_binding_changed");
        }
        let finding = finding.filter(|finding| finding.valid_for(&receipt));
        let binding = self.bindings.get(&candidate.operation_id).unwrap();
        if let Some(previous) = &binding.shell_validation {
            if previous == &receipt {
                match (&binding.validation_finding, &finding) {
                    (Some(previous), Some(current)) if previous != current => {
                        return Err("shell_validation_finding_changed");
                    }
                    (None, Some(_)) => {}
                    _ => return Ok(false),
                }
            } else if receipt.validation_attempt <= previous.validation_attempt {
                return Err("shell_validation_attempt_changed");
            }
        }
        let mut history = self.validation_history.clone();
        if let Some(previous) =
            validation_history::Entry::from_binding(&candidate.operation_id, binding)
        {
            validation_history::record(&mut history, previous)?;
        }
        let mut updated = binding.clone();
        updated.shell_validation = Some(receipt);
        updated.validation_finding = finding;
        if let Some(entry) =
            validation_history::Entry::from_binding(&candidate.operation_id, &updated)
        {
            validation_history::record(&mut history, entry)?;
        }
        self.bindings
            .insert(candidate.operation_id.clone(), updated.clone());
        self.validation_history = history;
        if let Some(record) = self.retained.get_mut(&candidate.operation_id) {
            record.binding = Some(updated);
        }
        self.persist();
        if self.failed {
            return Err("operation_log_unavailable");
        }
        Ok(true)
    }

    pub fn project_validation_history(
        &self,
        context: &ContextRef,
        outcome: companion_cognition::world::ValidationHistoryOutcome,
        selected_plan: Option<(&str, u64)>,
        plan_access: &BTreeMap<String, crate::plan_runtime::PlanValidationGrant>,
        cursor: Option<&str>,
    ) -> Result<(serde_json::Value, String), &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        let fallback = self
            .ops
            .iter()
            .chain(self.retained.values().map(|record| &record.op))
            .filter(|operation| operation.tool == "agent.handoff")
            .filter_map(|operation| {
                self.bindings
                    .get(&operation.operation_id)
                    .and_then(|binding| {
                        validation_history::Entry::from_binding(&operation.operation_id, binding)
                    })
            });
        validation_history::project(
            context,
            outcome,
            &self.validation_history,
            fallback,
            selected_plan,
            plan_access,
            cursor,
        )
    }

    pub fn recovery_unverified(&mut self, candidate: &RecoveryCandidate) -> Option<Binding> {
        if !self.recovery_current(candidate) {
            return None;
        }
        let operation = self
            .ops
            .iter_mut()
            .find(|operation| operation.operation_id == candidate.operation_id)?;
        if operation.state == State::Unknown {
            return None;
        }
        operation.recover();
        self.last_reports.remove(&candidate.operation_id);
        let binding = self.bindings.get_mut(&candidate.operation_id)?;
        binding.reports = binding.reports.saturating_add(1);
        let result = binding.clone();
        self.persist();
        Some(result)
    }

    pub fn binding(&self, id: &str) -> Option<&Binding> {
        self.bindings.get(id)
    }

    /// Dispatch an operation an external executor (a host) will report on.
    pub fn dispatch_bound(
        &mut self,
        tool: &str,
        arguments: &str,
        binding: Binding,
    ) -> Result<String, &'static str> {
        // Persist dispatch and its recovery authority in the same atomic record.
        self.dispatch_record(tool, arguments, Some(binding), None, None)
    }

    /// Reserve the operation whose exact identity was used to size the plan
    /// update. A partial plan transaction has no executor to report outcomes.
    pub(crate) fn prepare_plan_handoff(
        &mut self,
        id: String,
        arguments: &str,
        binding: Binding,
    ) -> Result<(), &'static str> {
        self.dispatch_record("agent.handoff", arguments, Some(binding), Some(id), None)
            .map(|_| ())
    }

    /// Called only after the plan binding, pin and marker removal are durable.
    pub(crate) fn dispatch_prepared_plan_handoff(&mut self, id: &str) -> Result<(), &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        if !self.plan_pins.contains(id) {
            return Err("plan_operation_unbound");
        }
        let op = self
            .ops
            .iter_mut()
            .find(|op| {
                op.operation_id == id && op.tool == "agent.handoff" && op.state == State::Authorized
            })
            .ok_or("plan_operation_unbound")?;
        op.advance(State::Dispatched, None)
            .map_err(|_| "operation_state")?;
        self.persist();
        if self.failed {
            return Err("operation_log_unavailable");
        }
        Ok(())
    }

    /// Settle a handoff proven by the plan journal to predate delivery. Pin it
    /// in the same write so history cannot drop it during a second recovery.
    pub(crate) fn cancel_undelivered_plan_handoff(
        &mut self,
        id: &str,
        context: &ContextRef,
        args_digest: &str,
    ) -> Result<(), &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        let matches = self.bindings.get(id).is_some_and(|binding| {
            binding.host_id == context.host_id
                && binding.project_id == context.project_id
                && binding.origin_revision == Some(context.revision)
                && binding.created.is_none()
                && binding.reports == 0
        });
        if !matches {
            return Err("plan_handoff_recovery_mismatch");
        }
        if !self.plan_pins.contains(id) && self.plan_pins.len() >= MAX_PLAN_PROOFS {
            return Err("plan_proof_limit");
        }
        let op = self
            .ops
            .iter_mut()
            .find(|op| op.operation_id == id)
            .ok_or("plan_handoff_recovery_mismatch")?;
        if op.tool != "agent.handoff"
            || op.idempotency_key != id
            || op.args_digest != args_digest
            || op.receipt.is_some()
            || !matches!(op.state, State::Authorized | State::Cancelled)
        {
            return Err("plan_handoff_recovery_mismatch");
        }
        let changed = op.state != State::Cancelled;
        if changed {
            op.advance(State::Cancelled, None)
                .map_err(|_| "plan_handoff_recovery_mismatch")?;
        }
        if self.plan_pins.insert(id.into()) || changed {
            self.persist();
        }
        if self.failed {
            return Err("operation_log_unavailable");
        }
        Ok(())
    }

    /// Atomically require proof only for exact legacy operations recognized by
    /// the plan store. Validate the entire batch before changing any record.
    pub fn require_legacy_prepared_goals(
        &mut self,
        candidates: &[LegacyPreparedGoal],
    ) -> Result<usize, &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        let mut unique = BTreeMap::new();
        for candidate in candidates {
            if !companion_protocol::identifier(&candidate.operation_id)
                || !companion_protocol::valid_context(&candidate.context)
                || !goal_digest_valid(&candidate.args_digest)
                || !goal_digest_valid(&candidate.expected_goal_digest)
                || !self.plan_pins.contains(&candidate.operation_id)
            {
                return Err("legacy_prepared_goal_invalid");
            }
            if let Some(previous) = unique.insert(candidate.operation_id.clone(), candidate) {
                if previous != candidate {
                    return Err("legacy_prepared_goal_conflict");
                }
            }
            let operation = self
                .get(&candidate.operation_id)
                .ok_or("legacy_prepared_goal_invalid")?;
            let binding = self
                .bindings
                .get(&candidate.operation_id)
                .ok_or("legacy_prepared_goal_invalid")?;
            if operation.tool != "agent.handoff"
                || operation.args_digest != candidate.args_digest
                || binding.host_id != candidate.context.host_id
                || binding.project_id != candidate.context.project_id
                || binding.origin_revision != Some(candidate.context.revision)
            {
                return Err("legacy_prepared_goal_binding_mismatch");
            }
            match binding.legacy_prepared_goal_digest.as_deref() {
                Some(expected)
                    if expected == candidate.expected_goal_digest
                        && binding.prepared_goal_required => {}
                Some(_) => return Err("legacy_prepared_goal_conflict"),
                None if binding.prepared_goal_required => {
                    return Err("legacy_prepared_goal_already_required")
                }
                None if binding.reports == u64::MAX => {
                    return Err("legacy_prepared_goal_revision_exhausted")
                }
                None => {}
            }
        }
        let changes: Vec<_> = unique
            .into_values()
            .filter(|candidate| {
                self.bindings
                    .get(&candidate.operation_id)
                    .is_some_and(|binding| binding.legacy_prepared_goal_digest.is_none())
            })
            .collect();
        if changes.is_empty() {
            return Ok(0);
        }
        for candidate in &changes {
            let binding = self
                .bindings
                .get_mut(&candidate.operation_id)
                .expect("validated operation");
            binding.prepared_goal_required = true;
            binding.legacy_prepared_goal_digest = Some(candidate.expected_goal_digest.clone());
            binding.reports += 1;
            if let Some(record) = self.retained.get_mut(&candidate.operation_id) {
                record.binding = Some(binding.clone());
            }
            self.last_reports.remove(&candidate.operation_id);
        }
        self.persist();
        if self.failed {
            return Err("operation_log_unavailable");
        }
        Ok(changes.len())
    }

    pub fn prepared_goal_verdict(
        &self,
        id: &str,
    ) -> Option<companion_protocol::PreparedGoalVerdict> {
        use companion_protocol::PreparedGoalVerdict;
        if self.failed {
            return None;
        }
        let operation = self.get(id)?;
        let binding = self.bindings.get(id)?;
        if operation.tool != "agent.handoff" || !binding.prepared_goal_required {
            return None;
        }
        Some(match binding.saved_goal_digest {
            None => PreparedGoalVerdict::Awaiting,
            Some(_) if self.prepared_goal_satisfied(id) => PreparedGoalVerdict::Matched,
            Some(_) => PreparedGoalVerdict::Mismatch,
        })
    }

    pub fn prepared_goal_satisfied(&self, id: &str) -> bool {
        if self.failed {
            return false;
        }
        let (Some(operation), Some(binding)) = (self.get(id), self.bindings.get(id)) else {
            return false;
        };
        let expected = binding
            .legacy_prepared_goal_digest
            .as_deref()
            .unwrap_or(&operation.args_digest);
        !binding.prepared_goal_required
            || (operation.tool == "agent.handoff"
                && binding.created.is_some()
                && goal_digest_valid(expected)
                && binding.saved_goal_digest.as_deref() == Some(expected))
    }

    /// Called only with an authenticated Workspace lookup for the exact binding.
    /// TaskCreated must already be associated through the normal state transition.
    /// Return a refreshed candidate because changing provenance fences older probes.
    pub fn observe_prepared_goal(
        &mut self,
        candidate: &RecoveryCandidate,
        task_id: &str,
        digest: &str,
    ) -> Result<(RecoveryCandidate, bool), &'static str> {
        if !self.inspection_current(candidate) {
            return Err("prepared_goal_binding_changed");
        }
        if !candidate.binding.prepared_goal_required {
            return Err("prepared_goal_not_required");
        }
        if candidate.binding.created.as_deref() != Some(task_id) {
            return Err("handoff_task_mismatch");
        }
        if !companion_protocol::identifier(task_id) || !goal_digest_valid(digest) {
            return Err("prepared_goal_proof_invalid");
        }
        let operation = self
            .get(&candidate.operation_id)
            .ok_or("handoff_unknown_operation")?;
        if operation.tool != "agent.handoff" || operation.state == State::Authorized {
            return Err("prepared_goal_binding_changed");
        }
        let expected = candidate
            .binding
            .legacy_prepared_goal_digest
            .as_deref()
            .unwrap_or(&operation.args_digest);
        let matches = expected == digest;
        if candidate.binding.saved_goal_digest.as_deref() == Some(digest) {
            return Ok((candidate.clone(), matches));
        }
        let binding = self
            .bindings
            .get_mut(&candidate.operation_id)
            .expect("current candidate");
        binding.saved_goal_digest = Some(digest.into());
        binding.reports = binding.reports.saturating_add(1);
        let binding = binding.clone();
        if let Some(record) = self.retained.get_mut(&candidate.operation_id) {
            record.binding = Some(binding.clone());
        }
        self.last_reports.remove(&candidate.operation_id);
        self.persist();
        if self.failed {
            return Err("operation_log_unavailable");
        }
        Ok((
            RecoveryCandidate {
                operation_id: candidate.operation_id.clone(),
                binding,
            },
            matches,
        ))
    }

    /// Apply a report from the bound executor. Replayed receipts do not
    /// advance the task's world-fact revision or re-notify its watchers.
    pub fn report(
        &mut self,
        id: &str,
        host_id: &str,
        to: State,
        receipt: Option<Receipt>,
        created: Option<&str>,
        detail: Option<(AgentTaskState, AgentValidation)>,
    ) -> Result<Option<Binding>, &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        let binding = self.bindings.get(id).ok_or("handoff_unknown_operation")?;
        if binding.host_id != host_id {
            return Err("handoff_unknown_operation");
        }
        if let (Some(have), Some(new)) = (binding.created.as_deref(), created) {
            if have != new {
                return Err("handoff_task_mismatch");
            }
        }
        // Editor closures and unavailability have neither a task ID nor
        // lifecycle detail. They cannot settle an already bound task, even
        // while it is Unknown after a restart or a lost host socket.
        if binding.created.is_some()
            && created.is_none()
            && detail.is_none()
            && matches!(to, State::Cancelled | State::Failed)
        {
            return Err("handoff_task_mismatch");
        }
        if to == State::Succeeded
            && binding.prepared_goal_required
            && !self.prepared_goal_satisfied(id)
        {
            return Err(if binding.saved_goal_digest.is_some() {
                "handoff_prepared_goal_mismatch"
            } else {
                "handoff_prepared_goal_unverified"
            });
        }
        if let Some(record) = self.retained.get(id) {
            let op = &record.op;
            if to == State::Running
                && detail.is_none()
                && created.is_some()
                && binding.created.as_deref() == created
            {
                return Ok(None);
            }
            if op.state == to
                && op.receipt == receipt
                && (binding.terminal_detail.is_none() || binding.terminal_detail == detail)
            {
                return Ok(None);
            }
            return Err("handoff_receipt_mismatch");
        }
        let op = self
            .ops
            .iter_mut()
            .find(|o| o.operation_id == id)
            .ok_or("handoff_unknown_operation")?;
        if op.state == State::Authorized {
            return Err("handoff_not_dispatched");
        }
        // A reconnecting host always sends TaskCreated before the current
        // status. An identical settled association has already accepted it.
        if (op.state.terminal() || op.state == State::Running)
            && to == State::Running
            && detail.is_none()
            && created.is_some()
            && binding.created.as_deref() == created
        {
            return Ok(None);
        }
        if op.state.terminal() && op.state == to && op.receipt != receipt {
            return Err("handoff_receipt_mismatch");
        }
        if detail.is_some() && binding.created.is_none() {
            return Err("handoff_task_not_created");
        }
        // The transient report cache is empty after restart. Compare durable
        // detail as well as the receipt so genuine evidence changes still
        // invalidate reviews, but an exact retransmission does not.
        if op.state.terminal()
            && op.state == to
            && (detail.is_none() || binding.terminal_detail == detail)
        {
            return Ok(None);
        }
        let report = Report {
            state: to,
            receipt: receipt.clone(),
            created: created.map(str::to_owned),
            detail,
        };
        if self.last_reports.get(id) == Some(&report) {
            return Ok(None);
        }
        if op.state != to {
            op.advance(to, receipt)
                .map_err(|_| "handoff_illegal_transition")?;
        }
        let binding = self.bindings.get_mut(id).expect("checked");
        if binding.created.is_none() {
            binding.created = created.map(str::to_owned);
        }
        if to.terminal() && detail.is_some() {
            binding.terminal_detail = detail;
        }
        binding.reports = binding.reports.saturating_add(1);
        let out = binding.clone();
        self.persist();
        if self.failed {
            return Err("operation_log_unavailable");
        }
        self.last_reports.insert(id.into(), report);
        Ok(Some(out))
    }

    /// A lost socket cannot prove whether a launched task is still running.
    /// Keep the original binding, but expose unknown until its host reports.
    pub fn host_disconnected(&mut self, host_id: &str) -> Vec<(String, Binding)> {
        let mut lost = vec![];
        for op in &mut self.ops {
            let Some(binding) = self.bindings.get_mut(&op.operation_id) else {
                continue;
            };
            if binding.host_id == host_id && matches!(op.state, State::Dispatched | State::Running)
            {
                op.recover();
                binding.reports = binding.reports.saturating_add(1);
                self.last_reports.remove(&op.operation_id);
                lost.push((op.operation_id.clone(), binding.clone()));
            }
        }
        if !lost.is_empty() {
            self.persist();
        }
        lost
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir() -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("eva-ops-{}", crate::storage::random_id().unwrap()));
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        p
    }

    fn scoped_validation(log: &mut Log) -> (String, RecoveryCandidate) {
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "approved task",
                Binding {
                    host_id: "history-host".into(),
                    project_id: Some("history-project".into()),
                    origin_revision: Some(7),
                    ..Default::default()
                },
            )
            .unwrap();
        log.report(
            &id,
            "history-host",
            State::Running,
            None,
            Some("native-task"),
            None,
        )
        .unwrap();
        let candidate = log
            .inspection_candidates(|_| true)
            .0
            .into_iter()
            .find(|candidate| candidate.operation_id == id)
            .unwrap();
        (id, candidate)
    }

    fn history_context() -> ContextRef {
        ContextRef {
            host_id: "history-host".into(),
            pane_id: "history-pane".into(),
            project_id: Some("history-project".into()),
            task_id: None,
            revision: 7,
        }
    }

    fn repair_fixture(log: &mut Log) -> (RecoveryCandidate, repair_history::Origin) {
        let (id, candidate) = scoped_validation(log);
        let mut shell = crate::shell_validation::tests::receipt(&id);
        shell.exit_code = 7;
        log.record_shell_validation(&candidate, shell.clone(), None)
            .unwrap();
        let mut origin = repair_history::Origin {
            plan_id: "plan-one".into(),
            node_id: "verify".into(),
            source_operation_id: id.clone(),
            source_task_id: "native-task".into(),
            source_context: history_context(),
            plan_digest: "a".repeat(64),
            control_revision: 1,
            source_args_digest: log.get(&id).unwrap().args_digest.clone(),
            review_digest: String::new(),
            shell_validation: shell,
            validation_finding: None,
        };
        origin.review_digest = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&(
                    &origin.plan_digest,
                    &origin.node_id,
                    &origin.source_operation_id,
                    &origin.source_args_digest,
                    &origin.shell_validation,
                    &origin.validation_finding
                ))
                .unwrap()
            )
        );
        assert!(origin.valid());
        (candidate, origin)
    }

    fn repair_binding() -> Binding {
        Binding {
            host_id: history_context().host_id,
            project_id: history_context().project_id,
            origin_revision: Some(history_context().revision),
            ..Default::default()
        }
    }

    #[test]
    fn approved_repair_is_atomic_reopens_unknown_and_keeps_historical_failure() {
        let path = dir();
        let mut log = Log::open(&path);
        let (candidate, origin) = repair_fixture(&mut log);
        let before = log.persistence_attempts;
        let id = log
            .dispatch_repair(
                "separate repair",
                repair_binding(),
                &history_context(),
                origin.clone(),
                123,
            )
            .unwrap();
        assert_eq!(log.persistence_attempts, before + 1);
        assert_eq!(
            log.get(&candidate.operation_id).unwrap().state,
            State::Running
        );
        assert_eq!(log.repair_records("plan-one").unwrap()[0].origin, origin);
        let encoded: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("operations.json")).unwrap()).unwrap();
        assert_eq!(encoded["schema"], 8);
        assert!(!encoded.to_string().contains("separate repair"));
        let mut newer = origin.shell_validation.clone();
        newer.validation_attempt += 1;
        newer.completed_at_ms += 1;
        newer.exit_code = 0;
        log.record_shell_validation(&candidate, newer, None)
            .unwrap();
        drop(log);
        let log = Log::open(&path);
        assert!(!log.failed());
        let records = log.repair_records("plan-one").unwrap();
        assert_eq!(records[0].origin, origin);
        assert_eq!(records[0].outcome.as_ref().unwrap().state, State::Unknown);
        assert!(!records[0].outcome.as_ref().unwrap().verified);
        assert_eq!(log.get(&id).unwrap().state, State::Unknown);
        assert!(log.repair_records("other-plan").unwrap().is_empty());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn repair_dispatch_rejects_author_scope_and_changed_source_without_writes() {
        let mut log = Log::memory();
        let (candidate, origin) = repair_fixture(&mut log);
        let before = log.persistence_attempts;
        let mut binding = repair_binding();
        binding.host_id = "wrong-host".into();
        assert_eq!(
            log.dispatch_repair("fix", binding, &history_context(), origin.clone(), 1),
            Err("repair_origin_invalid")
        );
        let mut invalid = origin.clone();
        invalid.review_digest = "b".repeat(64);
        assert_eq!(
            log.dispatch_repair("fix", repair_binding(), &history_context(), invalid, 1),
            Err("repair_origin_invalid")
        );
        assert_eq!(log.persistence_attempts, before);
        let mut newer = origin.shell_validation.clone();
        newer.validation_attempt += 1;
        newer.completed_at_ms += 1;
        log.record_shell_validation(&candidate, newer, None)
            .unwrap();
        let before = log.persistence_attempts;
        assert_eq!(
            log.dispatch_repair("fix", repair_binding(), &history_context(), origin, 1),
            Err("repair_origin_stale")
        );
        assert_eq!(log.persistence_attempts, before);
        assert!(log.repair_history.is_empty());
    }

    #[test]
    fn terminal_repair_archive_survives_source_and_target_operation_eviction() {
        let path = dir();
        let mut log = Log::open(&path);
        let (source, origin) = repair_fixture(&mut log);
        let id = log
            .dispatch_repair(
                "fix",
                repair_binding(),
                &history_context(),
                origin.clone(),
                1,
            )
            .unwrap();
        let mut passed = origin.shell_validation.clone();
        passed.validation_attempt += 1;
        passed.completed_at_ms += 1;
        passed.exit_code = 0;
        log.record_shell_validation(&source, passed, None).unwrap();
        for (op, task) in [(&source.operation_id, "native-task"), (&id, "repair-task")] {
            log.report(op, "history-host", State::Running, None, Some(task), None)
                .unwrap();
            log.report(
                op,
                "history-host",
                State::Succeeded,
                Some(Receipt {
                    executor: "history-host".into(),
                    reference: task.into(),
                    verified: true,
                }),
                None,
                Some((AgentTaskState::Completed, AgentValidation::Passed)),
            )
            .unwrap();
        }
        for _ in 0..MAX_OPERATIONS {
            let audit = log.dispatch("audit", "metadata").unwrap();
            log.settle(&audit, true, "done");
        }
        assert!(log.get(&id).is_none());
        assert!(log.get(&source.operation_id).is_none());
        let records = log.repair_records("plan-one").unwrap();
        assert_eq!(records[0].origin, origin);
        assert_eq!(records[0].outcome.as_ref().unwrap().state, State::Succeeded);
        assert!(records[0].outcome.as_ref().unwrap().verified);
        drop(log);
        let log = Log::open(&path);
        assert!(!log.failed());
        assert_eq!(log.repair_records("plan-one").unwrap(), records);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn unprojected_repair_requires_same_host_and_pane_and_accepts_wire_node_ids() {
        let mut log = Log::memory();
        let (source, mut origin) = repair_fixture(&mut log);
        origin.source_context.project_id = None;
        origin.node_id = "验证 / compile".into();
        origin.review_digest = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&(
                    &origin.plan_digest,
                    &origin.node_id,
                    &origin.source_operation_id,
                    &origin.source_args_digest,
                    &origin.shell_validation,
                    &origin.validation_finding
                ))
                .unwrap()
            )
        );
        assert!(origin.valid());
        log.bindings
            .get_mut(&source.operation_id)
            .unwrap()
            .project_id = None;
        log.validation_history.clear();
        let mut approved = history_context();
        approved.project_id = None;
        let mut binding = repair_binding();
        binding.project_id = None;
        let mut wrong_pane = approved.clone();
        wrong_pane.pane_id = "foreign-pane".into();
        assert_eq!(
            log.dispatch_repair("fix", binding.clone(), &wrong_pane, origin.clone(), 1),
            Err("repair_origin_invalid")
        );
        let mut wrong_host = approved.clone();
        wrong_host.host_id = "foreign-host".into();
        let mut foreign_binding = binding.clone();
        foreign_binding.host_id = wrong_host.host_id.clone();
        assert_eq!(
            log.dispatch_repair("fix", foreign_binding, &wrong_host, origin.clone(), 1),
            Err("repair_origin_invalid")
        );
        let id = log
            .dispatch_repair("fix", binding, &approved, origin, 1)
            .unwrap();
        assert_eq!(log.repair_records("plan-one").unwrap()[0].operation_id, id);
    }

    #[test]
    fn repair_dispatch_persistence_failure_never_commits_a_partial_causal_record() {
        let path = dir();
        let mut log = Log::open(&path);
        let (_, origin) = repair_fixture(&mut log);
        let bytes = fs::read(path.join("operations.json")).unwrap();
        log.path = Some(path.join("missing-directory").join("operations.json"));
        assert_eq!(
            log.dispatch_repair("fix", repair_binding(), &history_context(), origin, 1),
            Err("operation_log_unavailable")
        );
        assert!(log.failed());
        assert_eq!(fs::read(path.join("operations.json")).unwrap(), bytes);
        let reopened = Log::open(&path);
        assert!(!reopened.failed());
        assert!(reopened.repair_records("plan-one").unwrap().is_empty());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn repair_archive_cap_evicts_terminal_rows_without_dropping_live_proof() {
        let mut log = Log::memory();
        let (_, origin) = repair_fixture(&mut log);
        let live = log
            .dispatch_repair(
                "live",
                repair_binding(),
                &history_context(),
                origin.clone(),
                1,
            )
            .unwrap();
        for now in 2..=repair_history::MAX_ENTRIES as u64 + 3 {
            let id = log
                .dispatch_repair(
                    "cancelled",
                    repair_binding(),
                    &history_context(),
                    origin.clone(),
                    now,
                )
                .unwrap();
            log.report(&id, "history-host", State::Cancelled, None, None, None)
                .unwrap();
        }
        let records = log.repair_records("plan-one").unwrap();
        assert_eq!(records.len(), repair_history::MAX_ENTRIES);
        assert!(records.iter().any(|r| r.operation_id == live));
        assert!(repair_history::valid(&log.repair_history));
    }

    #[test]
    fn poisoned_repair_snapshot_fails_closed_on_reopen() {
        let path = dir();
        let mut log = Log::open(&path);
        let (_, origin) = repair_fixture(&mut log);
        log.dispatch_repair("fix", repair_binding(), &history_context(), origin, 1)
            .unwrap();
        drop(log);
        let file = path.join("operations.json");
        let mut encoded: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        encoded["repair_history"][0]["origin"]["shell_validation"]["exit_code"] =
            serde_json::json!(0);
        fs::write(&file, serde_json::to_vec(&encoded).unwrap()).unwrap();
        assert!(Log::open(&path).failed());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn validation_journal_keeps_prior_failure_after_success_and_restart() {
        use crate::shell_validation::{tests::finding, FindingKind};
        use companion_cognition::world::ValidationHistoryOutcome as Outcome;

        let path = dir();
        let mut log = Log::open(&path);
        let (id, candidate) = scoped_validation(&mut log);
        let mut receipt = crate::shell_validation::tests::receipt(&id);
        log.record_shell_validation(&candidate, receipt.clone(), None)
            .unwrap();
        receipt.validation_attempt = 2;
        receipt.completed_at_ms = 20;
        receipt.exit_code = 7;
        let typed = finding(&receipt, FindingKind::TestRegression);
        log.record_shell_validation(&candidate, receipt.clone(), Some(typed))
            .unwrap();
        let (failed, before) = log
            .project_validation_history(
                &history_context(),
                Outcome::Failed,
                None,
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        assert_eq!(failed["entries"][0]["attempt"], 2);
        assert_eq!(failed["entries"][0]["latest_recorded"], true);
        receipt.validation_attempt = 3;
        receipt.completed_at_ms = 30;
        receipt.exit_code = 0;
        log.record_shell_validation(&candidate, receipt, None)
            .unwrap();
        let (failed, after) = log
            .project_validation_history(
                &history_context(),
                Outcome::Failed,
                None,
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        assert_ne!(before, after);
        assert_eq!(failed["matching_count"], 1);
        assert_eq!(failed["entries"][0]["attempt"], 2);
        assert_eq!(failed["entries"][0]["latest_recorded"], false);
        assert_eq!(failed["entries"][0]["finding"]["kind"], "test_regression");
        assert_eq!(failed["entries"][0]["finding"]["baseline_attempt"], 1);
        assert_eq!(log.get(&id).unwrap().state, State::Running);
        assert!(log.get(&id).unwrap().receipt.is_none());
        let file = path.join("operations.json");
        let encoded: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(encoded["schema"], 7);
        assert_eq!(encoded["validation_history"].as_array().unwrap().len(), 3);
        let compact = encoded["validation_history"].to_string();
        for absent in [
            "run_id",
            "validation_operation_id",
            "native-task",
            "raw_command",
        ] {
            assert!(!compact.contains(absent), "{absent}");
        }
        drop(log);
        let reopened = Log::open(&path);
        assert!(!reopened.failed());
        let bytes = fs::read(&file).unwrap();
        assert_eq!(
            reopened
                .project_validation_history(
                    &history_context(),
                    Outcome::Failed,
                    None,
                    &BTreeMap::new(),
                    None
                )
                .unwrap(),
            (failed, after)
        );
        assert_eq!(fs::read(&file).unwrap(), bytes);
        for foreign in [
            ContextRef {
                host_id: "other-host".into(),
                ..history_context()
            },
            ContextRef {
                project_id: Some("other-project".into()),
                ..history_context()
            },
        ] {
            assert_eq!(
                reopened
                    .project_validation_history(
                        &foreign,
                        Outcome::All,
                        None,
                        &BTreeMap::new(),
                        None
                    )
                    .unwrap()
                    .0["matching_count"],
                0
            );
        }
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn legacy_receipt_fallback_is_read_only_and_survives_audit_eviction() {
        use companion_cognition::world::ValidationHistoryOutcome as Outcome;

        let path = dir();
        let mut log = Log::open(&path);
        let (id, candidate) = scoped_validation(&mut log);
        let mut receipt = crate::shell_validation::tests::receipt(&id);
        receipt.exit_code = 7;
        log.record_shell_validation(&candidate, receipt.clone(), None)
            .unwrap();
        log.report(
            &id,
            "history-host",
            State::Failed,
            Some(Receipt {
                executor: "history-host".into(),
                reference: "native-task".into(),
                verified: false,
            }),
            Some("native-task"),
            Some((AgentTaskState::Failed, AgentValidation::Failed)),
        )
        .unwrap();
        drop(log);
        let file = path.join("operations.json");
        let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        old["schema"] = 5.into();
        old.as_object_mut().unwrap().remove("validation_history");
        let old_bytes = serde_json::to_vec(&old).unwrap();
        fs::write(&file, &old_bytes).unwrap();
        let mut reopened = Log::open(&path);
        assert!(!reopened.failed());
        assert!(reopened.validation_history.is_empty());
        let (fallback, _) = reopened
            .project_validation_history(
                &history_context(),
                Outcome::Failed,
                None,
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        assert_eq!(fallback["matching_count"], 1);
        assert_eq!(fs::read(&file).unwrap(), old_bytes);
        for _ in 0..MAX_OPERATIONS {
            let audit = reopened.dispatch("get_task_status", "{}").unwrap();
            reopened.settle(&audit, true, "fixture");
        }
        assert!(reopened.get(&id).is_none());
        assert_eq!(reopened.validation_history.len(), 1);
        assert_eq!(
            reopened
                .project_validation_history(
                    &history_context(),
                    Outcome::Failed,
                    None,
                    &BTreeMap::new(),
                    None
                )
                .unwrap()
                .0,
            fallback
        );
        assert_eq!(
            reopened.record_shell_validation(&candidate, receipt, None),
            Err("shell_validation_binding_changed")
        );
        drop(reopened);
        let reopened = Log::open(&path);
        assert!(!reopened.failed());
        assert_eq!(
            reopened
                .project_validation_history(
                    &history_context(),
                    Outcome::Failed,
                    None,
                    &BTreeMap::new(),
                    None
                )
                .unwrap()
                .0,
            fallback
        );
        let stored: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(stored["schema"], 7);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn poisoned_validation_journal_cannot_override_authoritative_bindings() {
        let path = dir();
        let mut log = Log::open(&path);
        let (id, candidate) = scoped_validation(&mut log);
        let mut receipt = crate::shell_validation::tests::receipt(&id);
        receipt.exit_code = 7;
        log.record_shell_validation(&candidate, receipt, None)
            .unwrap();
        drop(log);
        let file = path.join("operations.json");
        let original: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        for mutate in [
            |value: &mut serde_json::Value| value["schema"] = 6.into(),
            |value: &mut serde_json::Value| value["validation_history"] = serde_json::json!([]),
            |value: &mut serde_json::Value| {
                value["validation_history"][0]["host_id"] = "other".into()
            },
            |value: &mut serde_json::Value| value["validation_history"][0]["attempt"] = 99.into(),
            |value: &mut serde_json::Value| value["validation_history"][0]["exit_code"] = 3.into(),
            |value: &mut serde_json::Value| {
                value["validation_history"][0]["completed_at_ms"] = 99.into()
            },
            |value: &mut serde_json::Value| {
                value["validation_history"][0]["raw_command"] = "unapproved".into()
            },
            |value: &mut serde_json::Value| {
                value["records"][0]["binding"]["shell_validation"] = serde_json::Value::Null
            },
            |value: &mut serde_json::Value| {
                let duplicate = value["validation_history"][0].clone();
                value["validation_history"]
                    .as_array_mut()
                    .unwrap()
                    .push(duplicate);
            },
        ] {
            let mut corrupt = original.clone();
            mutate(&mut corrupt);
            let bytes = serde_json::to_vec(&corrupt).unwrap();
            fs::write(&file, &bytes).unwrap();
            assert!(Log::open(&path).failed());
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn shell_validation_is_durable_idempotent_and_cannot_settle_an_operation() {
        let path = dir();
        let mut log = Log::open(&path);
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "approved task",
                Binding {
                    host_id: "host".into(),
                    origin_revision: Some(7),
                    ..Default::default()
                },
            )
            .unwrap();
        log.report(&id, "host", State::Running, None, Some("task"), None)
            .unwrap();
        let candidate = log.inspection_candidates(|_| true).0.remove(0);
        let receipt = crate::shell_validation::Receipt {
            schema_version: 1,
            origin_operation_id: id.clone(),
            validation_operation_id: "11111111-1111-4111-8111-111111111111".into(),
            run_id: "validation-22222222-2222-4222-8222-222222222222".into(),
            validation_attempt: 1,
            started_at_ms: 10,
            completed_at_ms: 15,
            duration_ms: 5,
            exit_code: 0,
        };
        assert_eq!(
            log.record_shell_validation(&candidate, receipt.clone(), None),
            Ok(true)
        );
        assert!(log.recovery_current(&candidate));
        assert_eq!(log.get(&id).unwrap().state, State::Running);
        assert!(log.get(&id).unwrap().receipt.is_none());
        assert_eq!(log.binding(&id).unwrap().reports, candidate.binding.reports);
        let bytes = fs::read(path.join("operations.json")).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["schema"],
            5
        );
        assert_eq!(
            log.record_shell_validation(&candidate, receipt.clone(), None),
            Ok(false)
        );
        assert_eq!(fs::read(path.join("operations.json")).unwrap(), bytes);
        let mut conflict = receipt.clone();
        conflict.exit_code = 7;
        assert_eq!(
            log.record_shell_validation(&candidate, conflict.clone(), None),
            Err("shell_validation_attempt_changed")
        );
        assert_eq!(fs::read(path.join("operations.json")).unwrap(), bytes);
        conflict.validation_attempt = 2;
        assert_eq!(
            log.record_shell_validation(&candidate, conflict.clone(), None),
            Ok(true)
        );
        assert_eq!(
            log.record_shell_validation(&candidate, receipt, None),
            Err("shell_validation_attempt_changed")
        );
        drop(log);
        let mut restored = Log::open(&path);
        assert!(!restored.failed());
        assert_eq!(
            restored.binding(&id).unwrap().shell_validation,
            Some(conflict.clone())
        );
        let current = restored.inspection_candidates(|_| true).0.remove(0);
        restored
            .report(
                &id,
                "host",
                State::Running,
                None,
                Some("task"),
                Some((AgentTaskState::Working, AgentValidation::Running)),
            )
            .unwrap();
        conflict.validation_attempt = 3;
        assert_eq!(
            restored.record_shell_validation(&current, conflict, None),
            Err("shell_validation_binding_changed")
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn typed_validation_enriches_once_survives_reopen_and_replaces_monotonically() {
        use crate::shell_validation::{tests::finding, FindingKind};

        let path = dir();
        let mut log = Log::open(&path);
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "approved task",
                Binding {
                    host_id: "host".into(),
                    origin_revision: Some(7),
                    ..Default::default()
                },
            )
            .unwrap();
        log.report(&id, "host", State::Running, None, Some("task"), None)
            .unwrap();
        let candidate = log.inspection_candidates(|_| true).0.remove(0);
        let mut receipt = crate::shell_validation::tests::receipt(&id);
        receipt.validation_attempt = 3;
        receipt.exit_code = 7;
        assert_eq!(
            log.record_shell_validation(&candidate, receipt.clone(), None),
            Ok(true)
        );
        let file = path.join("operations.json");
        let generic: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(generic["schema"], 5);
        let typed = finding(&receipt, FindingKind::TestRegression);
        assert_eq!(
            log.record_shell_validation(&candidate, receipt.clone(), Some(typed.clone())),
            Ok(true)
        );
        let bytes = fs::read(&file).unwrap();
        let durable: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(durable["schema"], 6);
        assert_eq!(
            durable["records"][0]["binding"]["validation_finding"]["baseline_attempt"],
            2
        );
        for repeated in [Some(typed.clone()), None] {
            assert_eq!(
                log.record_shell_validation(&candidate, receipt.clone(), repeated),
                Ok(false)
            );
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
        let mut invalid = typed.clone();
        invalid.run_id = "validation-stale".into();
        assert_eq!(
            log.record_shell_validation(&candidate, receipt.clone(), Some(invalid)),
            Ok(false)
        );
        let mut conflicting = typed.clone();
        conflicting.count += 1;
        assert_eq!(
            log.record_shell_validation(&candidate, receipt.clone(), Some(conflicting)),
            Err("shell_validation_finding_changed")
        );
        let mut stale = receipt.clone();
        stale.validation_attempt -= 1;
        assert_eq!(
            log.record_shell_validation(&candidate, stale, None),
            Err("shell_validation_attempt_changed")
        );
        assert_eq!(fs::read(&file).unwrap(), bytes);
        drop(log);

        let mut reopened = Log::open(&path);
        assert!(!reopened.failed());
        assert_eq!(
            reopened.binding(&id).unwrap().validation_finding,
            Some(typed)
        );
        assert_eq!(reopened.get(&id).unwrap().state, State::Unknown);
        assert!(reopened.get(&id).unwrap().receipt.is_none());
        let current = reopened.inspection_candidates(|_| true).0.remove(0);
        let mut next = receipt;
        next.validation_attempt += 1;
        next.exit_code = 0;
        assert_eq!(
            reopened.record_shell_validation(&current, next.clone(), None),
            Ok(true)
        );
        assert!(reopened.binding(&id).unwrap().validation_finding.is_none());
        assert_eq!(reopened.binding(&id).unwrap().shell_validation, Some(next));
        let generic: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(generic["schema"], 5);
        assert!(generic["records"][0]["binding"]
            .get("validation_finding")
            .is_none());
        drop(reopened);
        assert!(!Log::open(&path).failed());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn retained_typed_findings_choose_schema_six_and_invalid_fields_fail_closed() {
        use crate::shell_validation::{tests::finding, FindingKind};

        let path = dir();
        let mut log = Log::open(&path);
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "approved task",
                Binding {
                    host_id: "host".into(),
                    origin_revision: Some(7),
                    ..Default::default()
                },
            )
            .unwrap();
        log.retain_for_plan(&id).unwrap();
        log.report(&id, "host", State::Running, None, Some("task"), None)
            .unwrap();
        let candidate = log.inspection_candidates(|_| true).0.remove(0);
        let mut receipt = crate::shell_validation::tests::receipt(&id);
        receipt.exit_code = 7;
        let typed = finding(&receipt, FindingKind::CompilationFailed);
        log.record_shell_validation(&candidate, receipt.clone(), Some(typed.clone()))
            .unwrap();
        log.report(
            &id,
            "host",
            State::Failed,
            Some(Receipt {
                executor: "host".into(),
                reference: "task".into(),
                verified: false,
            }),
            Some("task"),
            Some((AgentTaskState::Failed, AgentValidation::Failed)),
        )
        .unwrap();
        for _ in 0..MAX_OPERATIONS {
            let other = log.dispatch("list_goals", "{}").unwrap();
            log.settle(&other, true, "fixture");
        }
        assert!(log.retained.contains_key(&id));
        drop(log);
        let restored = Log::open(&path);
        assert!(!restored.failed());
        assert_eq!(
            restored.binding(&id).unwrap().validation_finding,
            Some(typed)
        );
        assert_eq!(restored.get(&id).unwrap().state, State::Failed);
        drop(restored);

        let file = path.join("operations.json");
        let original: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(original["schema"], 6);
        for mutate in [
            |file: &mut serde_json::Value, _: &str| file["schema"] = 5.into(),
            |file: &mut serde_json::Value, id: &str| {
                file["retained"][id]["binding"]["shell_validation"] = serde_json::Value::Null;
            },
            |file: &mut serde_json::Value, id: &str| {
                file["retained"][id]["binding"]["validation_finding"]["origin_operation_id"] =
                    "foreign-operation".into();
            },
            |file: &mut serde_json::Value, id: &str| {
                file["retained"][id]["binding"]["validation_finding"]["count"] = 0.into();
            },
            |file: &mut serde_json::Value, id: &str| {
                file["retained"][id]["binding"]["validation_finding"]["raw_command"] =
                    "unapproved".into();
            },
            |file: &mut serde_json::Value, id: &str| {
                file["retained"][id]["binding"]["validation_finding"] = serde_json::Value::Null;
            },
        ] {
            let mut corrupt = original.clone();
            mutate(&mut corrupt, &id);
            let bytes = serde_json::to_vec(&corrupt).unwrap();
            fs::write(&file, &bytes).unwrap();
            assert!(Log::open(&path).failed());
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn older_metadata_only_ledger_schemas_remain_readable() {
        let path = dir();
        let file = path.join("operations.json");
        for schema in 1..=5 {
            let document = match schema {
                1 => serde_json::json!({"schema":schema,"operations":[]}),
                2 => serde_json::json!({"schema":schema,"records":[]}),
                _ => serde_json::json!({
                    "schema":schema,"records":[],"retained":{},"plan_pins":[]
                }),
            };
            let bytes = serde_json::to_vec(&document).unwrap();
            fs::write(&file, &bytes).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(!Log::open(&path).failed(), "schema {schema}");
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn retained_plan_provenance_survives_history_eviction_and_rejects_old_schema() {
        let path = dir();
        let mut log = Log::open(&path);
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "approved task",
                Binding {
                    host_id: "host".into(),
                    origin_revision: Some(7),
                    ..Default::default()
                },
            )
            .unwrap();
        log.retain_for_plan(&id).unwrap();
        log.report(&id, "host", State::Running, None, Some("task"), None)
            .unwrap();
        log.report(
            &id,
            "host",
            State::Succeeded,
            Some(Receipt {
                executor: "host".into(),
                reference: "task".into(),
                verified: true,
            }),
            Some("task"),
            Some((AgentTaskState::Completed, AgentValidation::Passed)),
        )
        .unwrap();
        for _ in 0..MAX_OPERATIONS {
            let other = log.dispatch("list_goals", "{}").unwrap();
            log.settle(&other, true, "fixture");
        }
        let candidate = log.inspection_candidates(|_| true).1.remove(0);
        let proof: crate::shell_validation::Receipt = serde_json::from_value(serde_json::json!({
            "schema_version":1, "origin_operation_id":id,
            "validation_operation_id":"11111111-1111-4111-8111-111111111111",
            "run_id":"validation-22222222-2222-4222-8222-222222222222",
            "validation_attempt":1, "started_at_ms":10, "completed_at_ms":15,
            "duration_ms":5, "exit_code":0
        }))
        .unwrap();
        assert_eq!(
            log.record_shell_validation(&candidate, proof.clone(), None),
            Ok(true)
        );
        drop(log);
        let restored = Log::open(&path);
        assert!(!restored.failed());
        assert_eq!(restored.binding(&id).unwrap().shell_validation, Some(proof));
        assert!(restored.get(&id).unwrap().verified_success());
        drop(restored);
        let file = path.join("operations.json");
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        data["schema"] = 4.into();
        let bytes = serde_json::to_vec(&data).unwrap();
        fs::write(&file, &bytes).unwrap();
        assert!(Log::open(&path).failed());
        assert_eq!(fs::read(&file).unwrap(), bytes);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn plan_proof_bound_does_not_exhaust_the_general_operation_ledger() {
        let mut log = Log::memory();
        let binding = Binding {
            host_id: "host".into(),
            origin_revision: Some(1),
            ..Default::default()
        };
        for _ in 0..MAX_PLAN_PROOFS {
            let id = log
                .dispatch_bound("agent.handoff", "fixture", binding.clone())
                .unwrap();
            log.retain_for_plan(&id).unwrap();
            log.report(&id, "host", State::Cancelled, None, None, None)
                .unwrap();
        }
        let over = log
            .dispatch_bound("agent.handoff", "fixture", binding)
            .unwrap();
        assert_eq!(log.retain_for_plan(&over), Err("plan_proof_limit"));
        log.report(&over, "host", State::Cancelled, None, None, None)
            .unwrap();
        for _ in 0..MAX_OPERATIONS {
            let id = log.dispatch("list_goals", "{}").unwrap();
            log.settle(&id, true, "fixture");
        }
        assert_eq!(log.retained.len(), MAX_PLAN_PROOFS);
        assert_eq!(log.plan_pins.len(), MAX_PLAN_PROOFS);
        assert_eq!(log.ops.len(), MAX_OPERATIONS);
    }

    #[test]
    fn archived_nonterminal_or_duplicate_owner_records_fail_closed() {
        let path = dir();
        let mut log = Log::open(&path);
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "fixture",
                Binding {
                    host_id: "host".into(),
                    origin_revision: Some(1),
                    ..Default::default()
                },
            )
            .unwrap();
        log.retain_for_plan(&id).unwrap();
        let mut file: LedgerFile =
            serde_json::from_slice(&fs::read(path.join("operations.json")).unwrap()).unwrap();
        let record = file.records.pop_front().unwrap();
        file.retained.insert(id.clone(), record.clone());
        fs::write(
            path.join("operations.json"),
            serde_json::to_vec(&file).unwrap(),
        )
        .unwrap();
        assert!(Log::open(&path).failed());
        file.retained.get_mut(&id).unwrap().op.state = State::Cancelled;
        file.records.push_back(record);
        fs::write(
            path.join("operations.json"),
            serde_json::to_vec(&file).unwrap(),
        )
        .unwrap();
        assert!(Log::open(&path).failed());
        fs::remove_dir_all(path).unwrap();
    }

    /// A09: a crash after dispatch leaves an unknown operation, never a re-send.
    #[test]
    fn archived_terminal_detail_is_compared_without_changing_the_proof() {
        let mut log = Log::memory();
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "fixture",
                Binding {
                    host_id: "owner".into(),
                    origin_revision: Some(1),
                    ..Default::default()
                },
            )
            .unwrap();
        log.retain_for_plan(&id).unwrap();
        log.report(&id, "owner", State::Running, None, Some("task"), None)
            .unwrap();
        let receipt = Receipt {
            executor: "owner".into(),
            reference: "task".into(),
            verified: false,
        };
        let failed = Some((AgentTaskState::Failed, AgentValidation::Failed));
        log.report(
            &id,
            "owner",
            State::Failed,
            Some(receipt.clone()),
            Some("task"),
            failed,
        )
        .unwrap();
        for _ in 0..MAX_OPERATIONS {
            let op = log.dispatch("fixture", "").unwrap();
            log.settle(&op, true, "fixture");
        }
        assert!(log.retained.contains_key(&id));
        let binding = log.binding(&id).unwrap().clone();
        assert_eq!(
            log.report(
                &id,
                "owner",
                State::Failed,
                Some(receipt.clone()),
                Some("task"),
                failed
            ),
            Ok(None)
        );
        assert_eq!(
            log.report(
                &id,
                "owner",
                State::Failed,
                Some(receipt),
                Some("task"),
                Some((AgentTaskState::Failed, AgentValidation::Inconclusive))
            ),
            Err("handoff_receipt_mismatch")
        );
        assert_eq!(log.binding(&id), Some(&binding));
    }

    #[test]
    fn dispatched_before_running_and_unknown_after_a_crash() {
        let d = dir();
        let mut log = Log::open(&d);
        let done = log
            .dispatch("get_task_status", r#"{"task_ref":"task:b"}"#)
            .unwrap();
        log.settle(&done, true, "call_1");
        let lost = log.dispatch("search_memory", "{}").unwrap();
        drop(log); // crash before settle
        let log = Log::open(&d);
        assert_eq!(log.get(&done).unwrap().state, State::Succeeded);
        assert!(log.get(&done).unwrap().verified_success());
        assert_eq!(log.get(&lost).unwrap().state, State::Unknown);
        let text = fs::read_to_string(d.join("operations.json")).unwrap();
        assert!(!text.contains("task:b"), "only an argument digest is kept");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn unwritable_or_corrupt_ledger_refuses_to_dispatch() {
        let d = dir();
        let mut log = Log::open(&d);
        fs::create_dir(d.join("operations.next")).unwrap();
        assert_eq!(
            log.dispatch("list_goals", "{}"),
            Err("operation_log_unavailable")
        );
        fs::remove_dir(d.join("operations.next")).unwrap();
        fs::write(d.join("operations.json"), b"{\"schema\":1,\"schema\":1}").unwrap();
        fs::set_permissions(d.join("operations.json"), fs::Permissions::from_mode(0o600)).unwrap();
        let mut log = Log::open(&d);
        assert!(log.failed());
        assert!(log.dispatch("list_goals", "{}").is_err());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn recovery_refuses_public_and_nonregular_ledgers_without_replacing_them() {
        let d = dir();
        let path = d.join("operations.json");
        let bytes = br#"{"schema":1,"operations":[]}"#;
        fs::write(&path, bytes).unwrap();
        for mode in [0o644, 0o620, 0o604] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let mut log = Log::open(&d);
            assert!(log.failed());
            assert_eq!(
                log.dispatch("list_goals", "{}"),
                Err("operation_log_unavailable")
            );
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        fs::remove_file(&path).unwrap();
        let fifo = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let mut log = Log::open(&d);
        assert!(log.failed());
        assert_eq!(
            log.dispatch("list_goals", "{}"),
            Err("operation_log_unavailable")
        );
        use std::os::unix::fs::FileTypeExt;
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_fifo());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn bound_dispatch_commits_recovery_authority_in_one_write() {
        let d = dir();
        let mut log = Log::open(&d);
        let binding = Binding {
            host_id: "anvil-1".into(),
            project_id: Some("alpha".into()),
            origin_revision: Some(3),
            ..Binding::default()
        };
        let id = log
            .dispatch_bound("agent.handoff", "goal", binding.clone())
            .unwrap();
        assert_eq!(log.persistence_attempts, 1);
        let file: LedgerFile =
            serde_json::from_slice(&fs::read(d.join("operations.json")).unwrap()).unwrap();
        assert_eq!(file.records[0].op.state, State::Dispatched);
        assert_eq!(file.records[0].binding.as_ref(), Some(&binding));
        drop(log); // No executor reply has arrived.
        let log = Log::open(&d);
        assert_eq!(log.get(&id).unwrap().state, State::Unknown);
        let candidates = log.recovery_candidates(|_| false);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].operation_id, id);
        assert_eq!(candidates[0].binding, binding);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn failed_bound_dispatch_keeps_previous_durable_record() {
        let d = dir();
        let mut log = Log::open(&d);
        let prior = log.dispatch("list_goals", "{}").unwrap();
        log.settle(&prior, true, "receipt");
        let before = fs::read(d.join("operations.json")).unwrap();
        fs::create_dir(d.join("operations.next")).unwrap();
        assert_eq!(
            log.dispatch_bound("agent.handoff", "goal", Binding::default()),
            Err("operation_log_unavailable")
        );
        assert_eq!(log.ops.len(), 1);
        assert!(log.bindings.is_empty());
        assert_eq!(fs::read(d.join("operations.json")).unwrap(), before);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn legacy_unbound_dispatch_remains_unknown_without_invented_authority() {
        let d = dir();
        let mut log = Log::open(&d);
        let id = log.dispatch("agent.handoff", "goal").unwrap();
        drop(log);
        let log = Log::open(&d);
        assert_eq!(log.get(&id).unwrap().state, State::Unknown);
        assert!(log.binding(&id).is_none());
        assert!(log.recovery_candidates(|_| false).is_empty());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn bound_reports_only_from_their_host_and_survive_restart_as_unknown() {
        let d = dir();
        let mut log = Log::open(&d);
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "goal text",
                Binding {
                    host_id: "anvil-1".into(),
                    project_id: Some("alpha".into()),
                    ..Binding::default()
                },
            )
            .unwrap();
        assert_eq!(
            log.report(&id, "ember-1", State::Running, None, Some("t-1"), None),
            Err("handoff_unknown_operation")
        );
        let b = log
            .report(&id, "anvil-1", State::Running, None, Some("t-1"), None)
            .unwrap()
            .unwrap();
        assert_eq!((b.created.as_deref(), b.reports), (Some("t-1"), 1));
        assert_eq!(
            log.report(&id, "anvil-1", State::Running, None, Some("t-2"), None),
            Err("handoff_task_mismatch")
        );
        drop(log);
        // Restart: the running operation is unknown until the host reports again.
        let mut log = Log::open(&d);
        assert_eq!(log.get(&id).unwrap().state, State::Unknown);
        assert_eq!(log.binding(&id).unwrap().created.as_deref(), Some("t-1"));
        let receipt = Receipt {
            executor: "anvil-1".into(),
            reference: "t-1".into(),
            verified: true,
        };
        log.report(
            &id,
            "anvil-1",
            State::Succeeded,
            Some(receipt),
            Some("t-1"),
            None,
        )
        .unwrap();
        assert!(log.get(&id).unwrap().verified_success());
        assert_eq!(
            log.report(&id, "anvil-1", State::Running, None, None, None),
            Err("handoff_illegal_transition"),
            "a finished operation stays finished"
        );
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_late_composer_result_cannot_settle_a_bound_task() {
        let mut log = Log::memory();
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "goal",
                Binding {
                    host_id: "owner".into(),
                    ..Binding::default()
                },
            )
            .unwrap();
        log.report(&id, "owner", State::Running, None, Some("task"), None)
            .unwrap();
        for state in [State::Running, State::Unknown] {
            if state == State::Unknown {
                log.host_disconnected("owner");
            }
            let before = log.binding(&id).unwrap().reports;
            for (to, receipt) in [
                (State::Cancelled, None),
                (
                    State::Failed,
                    Some(Receipt {
                        executor: "owner".into(),
                        reference: "disabled".into(),
                        verified: false,
                    }),
                ),
            ] {
                assert_eq!(
                    log.report(&id, "owner", to, receipt, None, None),
                    Err("handoff_task_mismatch")
                );
            }
            assert_eq!(log.binding(&id).unwrap().reports, before);
            assert_eq!(log.get(&id).unwrap().state, state);
        }
        let detail = Some((AgentTaskState::Cancelled, AgentValidation::NotRun));
        log.report(&id, "owner", State::Cancelled, None, Some("task"), detail)
            .unwrap();
        assert_eq!(log.get(&id).unwrap().state, State::Cancelled);
    }

    #[test]
    fn disconnect_marks_only_unsettled_host_operations_unknown_and_deduplicates_receipts() {
        let mut log = Log::memory();
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "goal",
                Binding {
                    host_id: "owner".into(),
                    ..Binding::default()
                },
            )
            .unwrap();
        log.report(&id, "owner", State::Running, None, Some("task-id"), None)
            .unwrap();
        let detail = Some((AgentTaskState::Working, AgentValidation::NotRun));
        let first = log
            .report(&id, "owner", State::Running, None, Some("task-id"), detail)
            .unwrap()
            .unwrap();
        assert!(log
            .report(&id, "owner", State::Running, None, Some("task-id"), None)
            .unwrap()
            .is_none());
        assert!(log
            .report(&id, "owner", State::Running, None, Some("task-id"), detail)
            .unwrap()
            .is_none());
        assert!(log.host_disconnected("other-host").is_empty());
        assert_eq!(
            log.host_disconnected("owner")[0].1.reports,
            first.reports + 1
        );
        assert_eq!(log.get(&id).unwrap().state, State::Unknown);
        assert_eq!(
            log.binding(&id).unwrap().created.as_deref(),
            Some("task-id")
        );
        assert!(log.host_disconnected("owner").is_empty());
        assert!(log
            .report(
                &id,
                "other-host",
                State::Running,
                None,
                Some("task-id"),
                detail
            )
            .is_err());
        assert!(log
            .report(
                &id,
                "owner",
                State::Running,
                None,
                Some("wrong-task"),
                detail
            )
            .is_err());
        log.report(&id, "owner", State::Running, None, Some("task-id"), detail)
            .unwrap();
        let receipt = Receipt {
            executor: "owner".into(),
            reference: "task-id".into(),
            verified: false,
        };
        log.report(
            &id,
            "owner",
            State::Succeeded,
            Some(receipt.clone()),
            Some("task-id"),
            None,
        )
        .unwrap();
        assert!(log.host_disconnected("owner").is_empty());
        assert!(log
            .report(
                &id,
                "owner",
                State::Succeeded,
                Some(Receipt {
                    verified: true,
                    ..receipt
                }),
                Some("task-id"),
                None
            )
            .is_err());
        assert!(!log.get(&id).unwrap().verified_success());
    }

    #[test]
    fn schema_one_ledgers_still_load() {
        let d = dir();
        fs::write(
            d.join("operations.json"),
            br#"{"schema":1,"operations":[]}"#,
        )
        .unwrap();
        fs::set_permissions(d.join("operations.json"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!Log::open(&d).failed());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn bounded_and_keeps_unsettled_operations() {
        let mut log = Log::memory();
        let first = log.dispatch("list_goals", "{}").unwrap();
        for _ in 1..MAX_OPERATIONS {
            let id = log.dispatch("list_goals", "{}").unwrap();
            log.settle(&id, true, "c");
        }
        let id = log.dispatch("list_goals", "{}").unwrap();
        assert!(
            log.get(&first).is_some(),
            "unsettled operations are never dropped"
        );
        assert!(log.get(&id).is_some());
        assert_eq!(log.ops.len(), MAX_OPERATIONS);
    }
    fn prepared_goal_fixture(log: &mut Log) -> (String, RecoveryCandidate, Receipt) {
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "approved exact task goal",
                Binding {
                    host_id: "prepared-host".into(),
                    project_id: Some("project".into()),
                    origin_revision: Some(7),
                    prepared_goal_required: true,
                    ..Default::default()
                },
            )
            .unwrap();
        log.report(
            &id,
            "prepared-host",
            State::Running,
            None,
            Some("native-task"),
            None,
        )
        .unwrap();
        let candidate = RecoveryCandidate {
            operation_id: id.clone(),
            binding: log.binding(&id).unwrap().clone(),
        };
        let receipt = Receipt {
            executor: "prepared-host".into(),
            reference: "native-task".into(),
            verified: true,
        };
        (id, candidate, receipt)
    }

    #[test]
    fn prepared_goal_sidecar_is_read_only_and_requires_exact_displayed_proof() {
        use companion_protocol::{PlanNodeView, PlanOperationProof, PreparedGoalVerdict};
        let path = dir();
        let mut log = Log::open(&path);
        let (id, candidate, _) = prepared_goal_fixture(&mut log);
        let binding = &candidate.binding;
        let node = PlanNodeView {
            node_id: "build".into(),
            operation_id: Some(id.clone()),
            state: "in_flight".into(),
            proof: Some(PlanOperationProof {
                origin: ContextRef {
                    host_id: binding.host_id.clone(),
                    pane_id: "review-pane".into(),
                    task_id: None,
                    project_id: binding.project_id.clone(),
                    revision: binding.origin_revision.unwrap(),
                },
                task_id: binding.created.clone(),
                owner_state: "running".into(),
                report_revision: binding.reports,
                receipt: None,
            }),
        };
        let before = fs::read(path.join("operations.json")).unwrap();
        let attempts = log.persistence_attempts;
        let checks =
            crate::plan_runtime::Store::prepared_goal_checks(std::slice::from_ref(&node), &log);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].node_id, "build");
        assert_eq!(checks[0].operation_id, id);
        assert_eq!(checks[0].verdict, PreparedGoalVerdict::Awaiting);
        for case in 0..5 {
            let mut stale = node.clone();
            match case {
                0 => stale.proof = None,
                1 => stale.proof.as_mut().unwrap().origin.host_id = "another-host".into(),
                2 => stale.proof.as_mut().unwrap().origin.revision += 1,
                3 => stale.proof.as_mut().unwrap().task_id = Some("another-task".into()),
                _ => stale.proof.as_mut().unwrap().report_revision += 1,
            }
            assert!(crate::plan_runtime::Store::prepared_goal_checks(&[stale], &log).is_empty());
        }
        assert_eq!(log.persistence_attempts, attempts);
        assert_eq!(fs::read(path.join("operations.json")).unwrap(), before);
        log.bindings.get_mut(&id).unwrap().prepared_goal_required = false;
        assert!(crate::plan_runtime::Store::prepared_goal_checks(&[node], &log).is_empty());
        assert!(log.prepared_goal_verdict("missing-operation").is_none());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn prepared_goal_defers_terminal_success_until_authentic_exact_task_digest_and_survives_restart(
    ) {
        let path = dir();
        let mut log = Log::open(&path);
        let (id, candidate, receipt) = prepared_goal_fixture(&mut log);
        let detail = Some((AgentTaskState::Completed, AgentValidation::Passed));
        let attempts = log.persistence_attempts;
        assert_eq!(
            log.report(
                &id,
                "prepared-host",
                State::Succeeded,
                Some(receipt.clone()),
                Some("native-task"),
                detail
            )
            .unwrap_err(),
            "handoff_prepared_goal_unverified"
        );
        assert_eq!(log.get(&id).unwrap().state, State::Running);
        assert_eq!(log.persistence_attempts, attempts);
        assert!(!log.prepared_goal_satisfied(&id));
        assert_eq!(
            log.prepared_goal_verdict(&id),
            Some(companion_protocol::PreparedGoalVerdict::Awaiting)
        );
        let mismatch = format!("sha256:{}", "0".repeat(64));
        let (candidate, matches) = log
            .observe_prepared_goal(&candidate, "native-task", &mismatch)
            .unwrap();
        assert!(!matches);
        assert_eq!(
            log.prepared_goal_verdict(&id),
            Some(companion_protocol::PreparedGoalVerdict::Mismatch)
        );
        assert_eq!(
            log.report(
                &id,
                "prepared-host",
                State::Succeeded,
                Some(receipt.clone()),
                Some("native-task"),
                detail
            )
            .unwrap_err(),
            "handoff_prepared_goal_mismatch"
        );
        let attempts = log.persistence_attempts;
        let (_, matches) = log
            .observe_prepared_goal(&candidate, "native-task", &mismatch)
            .unwrap();
        assert!(!matches);
        assert_eq!(
            log.persistence_attempts, attempts,
            "exact proof replay is idempotent"
        );
        let expected = log.get(&id).unwrap().args_digest.clone();
        let (refreshed, matches) = log
            .observe_prepared_goal(&candidate, "native-task", &expected)
            .unwrap();
        assert!(matches && log.inspection_current(&refreshed));
        assert!(
            !log.inspection_current(&candidate),
            "proof changes fence older probes"
        );
        assert!(log.prepared_goal_satisfied(&id));
        assert_eq!(
            log.prepared_goal_verdict(&id),
            Some(companion_protocol::PreparedGoalVerdict::Matched)
        );
        assert!(log
            .report(
                &id,
                "prepared-host",
                State::Succeeded,
                Some(receipt.clone()),
                Some("native-task"),
                detail
            )
            .unwrap()
            .is_some());
        let attempts = log.persistence_attempts;
        assert!(log
            .report(
                &id,
                "prepared-host",
                State::Succeeded,
                Some(receipt),
                Some("native-task"),
                detail
            )
            .unwrap()
            .is_none());
        assert_eq!(log.persistence_attempts, attempts);
        let encoded = fs::read_to_string(path.join("operations.json")).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&encoded).unwrap()["schema"],
            9
        );
        assert!(!encoded.contains("approved exact task goal"));
        drop(log);
        let reopened = Log::open(&path);
        assert!(!reopened.failed() && reopened.prepared_goal_satisfied(&id));
        assert!(reopened.get(&id).unwrap().verified_success());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn prepared_goal_proof_cannot_associate_task_cross_origin_or_accept_malformed_digest() {
        let mut log = Log::memory();
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "approved exact task goal",
                Binding {
                    host_id: "prepared-host".into(),
                    origin_revision: Some(7),
                    prepared_goal_required: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let unassociated = RecoveryCandidate {
            operation_id: id.clone(),
            binding: log.binding(&id).unwrap().clone(),
        };
        let expected = log.get(&id).unwrap().args_digest.clone();
        assert!(log
            .observe_prepared_goal(&unassociated, "native-task", &expected)
            .is_err());
        assert!(log.binding(&id).unwrap().created.is_none());
        log.report(
            &id,
            "prepared-host",
            State::Running,
            None,
            Some("native-task"),
            None,
        )
        .unwrap();
        let current = RecoveryCandidate {
            operation_id: id.clone(),
            binding: log.binding(&id).unwrap().clone(),
        };
        let mut foreign = current.clone();
        foreign.binding.origin_revision = Some(8);
        assert!(log
            .observe_prepared_goal(&foreign, "native-task", &expected)
            .is_err());
        assert!(log
            .observe_prepared_goal(&current, "other-task", &expected)
            .is_err());
        for digest in [
            String::new(),
            "a".repeat(64),
            format!("sha256:{}", "A".repeat(64)),
            format!("sha256:{}", "a".repeat(63)),
        ] {
            assert!(log
                .observe_prepared_goal(&current, "native-task", &digest)
                .is_err());
        }
        assert!(log.binding(&id).unwrap().saved_goal_digest.is_none());
    }

    #[test]
    fn retained_prepared_success_cannot_bypass_disputed_goal_on_duplicate_or_retirement() {
        let mut log = Log::memory();
        let (id, candidate, receipt) = prepared_goal_fixture(&mut log);
        let expected = log.get(&id).unwrap().args_digest.clone();
        log.observe_prepared_goal(&candidate, "native-task", &expected)
            .unwrap();
        let detail = Some((AgentTaskState::Completed, AgentValidation::Passed));
        log.report(
            &id,
            "prepared-host",
            State::Succeeded,
            Some(receipt.clone()),
            Some("native-task"),
            detail,
        )
        .unwrap();
        log.retain_for_plan(&id).unwrap();
        for _ in 0..MAX_OPERATIONS {
            let next = log.dispatch("fixture", "{}").unwrap();
            log.settle(&next, true, "local");
        }
        assert!(log.retained.contains_key(&id));
        let candidate = RecoveryCandidate {
            operation_id: id.clone(),
            binding: log.binding(&id).unwrap().clone(),
        };
        let (_, matches) = log
            .observe_prepared_goal(
                &candidate,
                "native-task",
                &format!("sha256:{}", "f".repeat(64)),
            )
            .unwrap();
        assert!(!matches && !log.prepared_goal_satisfied(&id));
        assert_eq!(
            log.report(
                &id,
                "prepared-host",
                State::Succeeded,
                Some(receipt),
                Some("native-task"),
                detail
            )
            .unwrap_err(),
            "handoff_prepared_goal_mismatch"
        );
        assert!(log
            .plan_retirement_proof(
                &id,
                &ContextRef {
                    host_id: "prepared-host".into(),
                    pane_id: "pane".into(),
                    task_id: None,
                    project_id: Some("project".into()),
                    revision: 7
                }
            )
            .is_err());
    }

    #[test]
    fn prepared_goal_schema_is_fail_closed_and_ordinary_reports_keep_legacy_shape() {
        let path = dir();
        let mut log = Log::open(&path);
        let (id, candidate, _) = prepared_goal_fixture(&mut log);
        let digest = log.get(&id).unwrap().args_digest.clone();
        log.observe_prepared_goal(&candidate, "native-task", &digest)
            .unwrap();
        let encoded: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("operations.json")).unwrap()).unwrap();
        for change in 0..3 {
            let mut bad = encoded.clone();
            if change == 0 {
                bad["schema"] = serde_json::json!(8);
            }
            if change == 1 {
                bad["records"][0]["binding"]["prepared_goal_required"] = serde_json::json!(false);
            }
            if change == 2 {
                bad["records"][0]["binding"]["saved_goal_digest"] = serde_json::json!("sha256:bad");
            }
            fs::write(
                path.join("operations.json"),
                serde_json::to_vec(&bad).unwrap(),
            )
            .unwrap();
            assert!(Log::open(&path).failed());
        }
        fs::remove_dir_all(&path).unwrap();
        let path = dir();
        let mut ordinary = Log::open(&path);
        let (id, _) = scoped_validation(&mut ordinary);
        ordinary
            .report(
                &id,
                "history-host",
                State::Succeeded,
                Some(Receipt {
                    executor: "history-host".into(),
                    reference: "native-task".into(),
                    verified: true,
                }),
                Some("native-task"),
                Some((AgentTaskState::Completed, AgentValidation::Passed)),
            )
            .unwrap();
        assert!(ordinary.prepared_goal_satisfied(&id));
        let bytes = fs::read_to_string(path.join("operations.json")).unwrap();
        assert!(!bytes.contains("prepared_goal_required") && !bytes.contains("saved_goal_digest"));
        assert!(
            serde_json::from_str::<serde_json::Value>(&bytes).unwrap()["schema"]
                .as_u64()
                .unwrap()
                <= 8
        );
        assert!(!Log::open(&path).failed());
        fs::remove_dir_all(path).unwrap();
    }
    fn legacy_goal_fixture(
        log: &mut Log,
        raw_goal: &str,
        completed: bool,
    ) -> (LegacyPreparedGoal, Receipt) {
        let context = ContextRef {
            host_id: "legacy-host".into(),
            pane_id: "legacy-pane".into(),
            project_id: Some("legacy-project".into()),
            task_id: None,
            revision: 7,
        };
        let id = log
            .dispatch_bound(
                "agent.handoff",
                raw_goal,
                Binding {
                    host_id: context.host_id.clone(),
                    project_id: context.project_id.clone(),
                    origin_revision: Some(context.revision),
                    ..Default::default()
                },
            )
            .unwrap();
        let task = format!("task-{id}");
        log.report(
            &id,
            &context.host_id,
            State::Running,
            None,
            Some(&task),
            None,
        )
        .unwrap();
        let receipt = Receipt {
            executor: context.host_id.clone(),
            reference: task.clone(),
            verified: true,
        };
        if completed {
            log.report(
                &id,
                &context.host_id,
                State::Succeeded,
                Some(receipt.clone()),
                Some(&task),
                Some((AgentTaskState::Completed, AgentValidation::Passed)),
            )
            .unwrap();
        }
        log.retain_for_plan(&id).unwrap();
        (
            LegacyPreparedGoal {
                operation_id: id.clone(),
                context,
                args_digest: log.get(&id).unwrap().args_digest.clone(),
                expected_goal_digest: format!(
                    "sha256:{:x}",
                    Sha256::digest(raw_goal.trim_end().as_bytes())
                ),
            },
            receipt,
        )
    }

    #[test]
    fn legacy_prepared_migration_validates_entire_batch_before_any_mutation() {
        let mut log = Log::memory();
        let (first, _) = legacy_goal_fixture(&mut log, "first approved task ", false);
        let (second, _) = legacy_goal_fixture(&mut log, "second approved task ", false);
        let first_before = log.binding(&first.operation_id).unwrap().clone();
        let second_before = log.binding(&second.operation_id).unwrap().clone();
        let cache_before = log.last_reports.clone();
        let attempts = log.persistence_attempts;
        for change in 0..7 {
            let mut bad = second.clone();
            match change {
                0 => bad.args_digest = format!("sha256:{}", "0".repeat(64)),
                1 => bad.context.host_id = "other-host".into(),
                2 => bad.context.project_id = Some("other-project".into()),
                3 => bad.context.revision += 1,
                4 => bad.expected_goal_digest = "sha256:bad".into(),
                5 => bad.context.pane_id = "bad pane".into(),
                _ => bad.operation_id = "unknown-operation".into(),
            }
            assert!(log
                .require_legacy_prepared_goals(&[first.clone(), bad])
                .is_err());
            assert_eq!(log.binding(&first.operation_id).unwrap(), &first_before);
            assert_eq!(log.binding(&second.operation_id).unwrap(), &second_before);
            assert!(log.last_reports == cache_before);
            assert_eq!(log.persistence_attempts, attempts);
        }
        let mut conflict = first.clone();
        conflict.expected_goal_digest = format!("sha256:{}", "f".repeat(64));
        assert!(log
            .require_legacy_prepared_goals(&[first.clone(), conflict])
            .is_err());
        assert!(
            !log.binding(&first.operation_id)
                .unwrap()
                .prepared_goal_required
        );
        log.plan_pins.remove(&first.operation_id);
        assert!(log.require_legacy_prepared_goals(&[first]).is_err());
        assert_eq!(log.persistence_attempts, attempts);
    }

    #[test]
    fn legacy_prepared_migration_is_atomic_idempotent_and_preserves_operations_and_unmarked_records(
    ) {
        let mut log = Log::memory();
        let (first, _) = legacy_goal_fixture(&mut log, "first approved task ", true);
        let (second, _) = legacy_goal_fixture(&mut log, "second approved task\n", false);
        let (ordinary, _) = legacy_goal_fixture(&mut log, "ordinary reviewed handoff", true);
        let ordinary_before = log.binding(&ordinary.operation_id).unwrap().clone();
        let first_operation = log.get(&first.operation_id).unwrap().clone();
        let second_operation = log.get(&second.operation_id).unwrap().clone();
        let first_before = log.binding(&first.operation_id).unwrap().clone();
        let attempts = log.persistence_attempts;
        assert_eq!(
            log.require_legacy_prepared_goals(&[first.clone(), first.clone(), second.clone()])
                .unwrap(),
            2
        );
        assert_eq!(
            log.persistence_attempts,
            attempts + 1,
            "batch persists once"
        );
        assert_eq!(log.get(&first.operation_id).unwrap(), &first_operation);
        assert_eq!(log.get(&second.operation_id).unwrap(), &second_operation);
        assert_eq!(
            log.binding(&ordinary.operation_id).unwrap(),
            &ordinary_before
        );
        assert!(!log.prepared_goal_satisfied(&first.operation_id));
        assert!(log.prepared_goal_satisfied(&ordinary.operation_id));
        let binding = log.binding(&first.operation_id).unwrap();
        assert!(binding.prepared_goal_required);
        assert_eq!(
            binding.legacy_prepared_goal_digest.as_deref(),
            Some(first.expected_goal_digest.as_str())
        );
        assert_eq!(binding.reports, first_before.reports + 1);
        assert!(!log.last_reports.contains_key(&first.operation_id));
        let attempts = log.persistence_attempts;
        let binding = binding.clone();
        assert_eq!(
            log.require_legacy_prepared_goals(&[first.clone(), second])
                .unwrap(),
            0
        );
        assert_eq!(log.binding(&first.operation_id).unwrap(), &binding);
        assert_eq!(log.persistence_attempts, attempts);
        let mut conflict = first.clone();
        conflict.expected_goal_digest = format!("sha256:{}", "0".repeat(64));
        assert!(log.require_legacy_prepared_goals(&[conflict]).is_err());
        let (modern, _, _) = prepared_goal_fixture(&mut log);
        log.retain_for_plan(&modern).unwrap();
        let binding = log.binding(&modern).unwrap().clone();
        let modern_candidate = LegacyPreparedGoal {
            operation_id: modern.clone(),
            context: ContextRef {
                host_id: binding.host_id.clone(),
                pane_id: "pane".into(),
                project_id: binding.project_id.clone(),
                task_id: None,
                revision: binding.origin_revision.unwrap(),
            },
            args_digest: log.get(&modern).unwrap().args_digest.clone(),
            expected_goal_digest: log.get(&modern).unwrap().args_digest.clone(),
        };
        assert_eq!(
            log.require_legacy_prepared_goals(&[modern_candidate])
                .unwrap_err(),
            "legacy_prepared_goal_already_required"
        );
        assert_eq!(log.binding(&modern).unwrap(), &binding);
    }

    #[test]
    fn retained_legacy_credit_uses_normalized_digest_without_rewriting_original_receipt() {
        let path = dir();
        let mut log = Log::open(&path);
        let (legacy, receipt) =
            legacy_goal_fixture(&mut log, "Plan task: exact approved work \n", true);
        let original = log.get(&legacy.operation_id).unwrap().clone();
        for _ in 0..MAX_OPERATIONS {
            let id = log.dispatch("fixture", "{}").unwrap();
            log.settle(&id, true, "local");
        }
        assert!(log.retained.contains_key(&legacy.operation_id));
        assert_eq!(
            log.require_legacy_prepared_goals(std::slice::from_ref(&legacy))
                .unwrap(),
            1
        );
        assert_eq!(
            log.retained[&legacy.operation_id].binding.as_ref().unwrap(),
            log.binding(&legacy.operation_id).unwrap()
        );
        let candidate = RecoveryCandidate {
            operation_id: legacy.operation_id.clone(),
            binding: log.binding(&legacy.operation_id).unwrap().clone(),
        };
        assert_eq!(
            log.report(
                &legacy.operation_id,
                "legacy-host",
                State::Succeeded,
                Some(receipt.clone()),
                Some(&receipt.reference),
                Some((AgentTaskState::Completed, AgentValidation::Passed))
            )
            .unwrap_err(),
            "handoff_prepared_goal_unverified"
        );
        let (candidate, matches) = log
            .observe_prepared_goal(&candidate, &receipt.reference, &legacy.args_digest)
            .unwrap();
        assert!(
            !matches,
            "raw pre-normalization digest cannot satisfy the saved normalized goal"
        );
        assert!(!log.prepared_goal_satisfied(&legacy.operation_id));
        let (_, matches) = log
            .observe_prepared_goal(&candidate, &receipt.reference, &legacy.expected_goal_digest)
            .unwrap();
        assert!(matches && log.prepared_goal_satisfied(&legacy.operation_id));
        assert_eq!(log.get(&legacy.operation_id).unwrap(), &original);
        assert!(log
            .report(
                &legacy.operation_id,
                "legacy-host",
                State::Succeeded,
                Some(receipt),
                Some(&original.receipt.as_ref().unwrap().reference),
                Some((AgentTaskState::Completed, AgentValidation::Passed))
            )
            .unwrap()
            .is_none());
        drop(log);
        let reopened = Log::open(&path);
        assert!(!reopened.failed() && reopened.prepared_goal_satisfied(&legacy.operation_id));
        assert_eq!(reopened.get(&legacy.operation_id).unwrap(), &original);
        assert_eq!(
            reopened
                .binding(&legacy.operation_id)
                .unwrap()
                .legacy_prepared_goal_digest
                .as_deref(),
            Some(legacy.expected_goal_digest.as_str())
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn legacy_prepared_schema_ten_is_required_only_for_migrated_fields() {
        let path = dir();
        let mut log = Log::open(&path);
        let (legacy, _) = legacy_goal_fixture(&mut log, "legacy task ", false);
        let before: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("operations.json")).unwrap()).unwrap();
        assert!(before["schema"].as_u64().unwrap() <= 9);
        assert!(!before.to_string().contains("legacy_prepared_goal_digest"));
        log.require_legacy_prepared_goals(&[legacy]).unwrap();
        let data: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("operations.json")).unwrap()).unwrap();
        assert_eq!(data["schema"], 10);
        for change in 0..4 {
            let mut bad = data.clone();
            match change {
                0 => bad["schema"] = serde_json::json!(9),
                1 => {
                    bad["records"][0]["binding"]["prepared_goal_required"] =
                        serde_json::json!(false)
                }
                2 => {
                    bad["records"][0]["binding"]["legacy_prepared_goal_digest"] =
                        serde_json::json!("sha256:bad")
                }
                _ => {
                    bad["records"][0]["binding"]
                        .as_object_mut()
                        .unwrap()
                        .remove("legacy_prepared_goal_digest");
                }
            }
            fs::write(
                path.join("operations.json"),
                serde_json::to_vec(&bad).unwrap(),
            )
            .unwrap();
            assert!(Log::open(&path).failed());
        }
        fs::remove_dir_all(path).unwrap();
    }
}
