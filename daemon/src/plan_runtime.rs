//! Explicitly reviewed plans projected over the existing durable operation log.
//! Selecting a node never launches work. Only the existing handoff approval
//! path may dispatch, and its node binding is persisted before delivery.
use crate::operation_log::{Binding, LegacyPreparedGoal, Log};
use crate::shell_validation::FindingKind;
use companion_protocol::{
    strict_json, ContextRef, PlanCatalogEntry, PlanNodeCounts, PlanNodeView, PlanOperationProof,
    PlanReceiptView, MAX_HANDOFF_GOAL, MAX_HANDOFF_TITLE, MAX_RETAINED_PLAN_REPORTS,
};
use jagent::planning::{AgentRole, TaskPlan};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const MAX_PLAN_BYTES: usize = 16 * 1024;
const MAX_PLANS: usize = 16;
const MAX_NODES: usize = 32;
const MAX_RETAINED_REPORT_BYTES: u64 = 128 * 1024;
const MAX_PLAN_BOOK_BYTES: u64 = 512 * 1024;
const RECOVERY_FIELD_BYTES: u64 = b",\"recovery_digest\":\"\"".len() as u64 + 64;
const ACCESS_REVISION_PREFIX_BYTES: u64 = b",\"access_revision\":".len() as u64;
const MAX_REPORT_RECOVERY_BYTES: u64 =
    MAX_RETAINED_PLAN_REPORTS as u64 * (RECOVERY_FIELD_BYTES + ACCESS_REVISION_PREFIX_BYTES + 20);
const MAX_FILE_BYTES: u64 = MAX_PLAN_BOOK_BYTES
    + MAX_RETAINED_REPORT_BYTES
    + MAX_PLANS as u64 * RECOVERY_FIELD_BYTES
    + MAX_REPORT_RECOVERY_BYTES;
const MAX_PENDING_BYTES: u64 = 4096;
const MAX_CONVERSATION_PROGRESS_BYTES: usize = 3900;

#[derive(Clone, Debug)]
pub struct Selection {
    pub plan_id: String,
    pub node_id: String,
    pub context: ContextRef,
    pub proposal_id: String,
    pub digest: String,
}

/// Read authority for one proven node of a currently controlled plan.
/// This metadata never authorizes executing, cancelling or repairing the task.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct PlanValidationGrant {
    pub(crate) plan_id: String,
    pub(crate) control_revision: u64,
    pub(crate) origin: ContextRef,
    pub(crate) task_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeBinding {
    operation_id: String,
    context: ContextRef,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedPlan {
    origin: ContextRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    control: Option<ContextRef>,
    #[serde(default, skip_serializing_if = "zero")]
    control_revision: u64,
    plan_json: String,
    bindings: BTreeMap<String, NodeBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery_digest: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retirement {
    origin: ContextRef,
    proofs: Vec<(String, ContextRef, String)>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetainedReport {
    scope: ContextRef,
    report_digest: String,
    control_revision: u64,
    #[serde(default, skip_serializing_if = "zero")]
    access_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery_digest: Option<String>,
}

pub(super) type RetainedReportEntry<'a> = (&'a str, &'a str, u64);

pub(super) struct ReportReleaseReview {
    pub(super) report_digest: String,
    pub(super) release_digest: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    schema: u32,
    plans: BTreeMap<String, SavedPlan>,
    #[serde(default)]
    retirements: BTreeMap<String, Retirement>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    retained_reports: BTreeMap<String, RetainedReport>,
}

impl Book {
    fn report_grant(&self, id: &str, context: &ContextRef) -> Option<&RetainedReport> {
        if self.plans.contains_key(id) || self.retirements.contains_key(id) {
            return None;
        }
        self.retained_reports
            .get(id)
            .filter(|grant| same_scope(&grant.scope, context))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingHandoff {
    plan_id: String,
    node_id: String,
    operation_id: String,
    context: ContextRef,
    args_digest: String,
    before_book_sha256: String,
    after_book_sha256: String,
}

#[derive(Serialize)]
struct VerifiedPrerequisite<'a> {
    node_id: &'a str,
    operation_id: &'a str,
    task_id: &'a str,
    executor: &'a str,
    report_revision: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RepairStamp {
    plan_id: String,
    node_id: String,
    digest: String,
}

impl RepairStamp {
    pub(crate) fn digest(&self) -> &str {
        &self.digest
    }
}

pub(crate) struct RepairProofPage {
    pub nodes: Vec<PlanNodeView>,
    pub next_offset: Option<u32>,
    pub repair_snapshot: String,
    pub repair_failures: Vec<companion_protocol::PlanRepairFailure>,
}

pub(crate) struct RepairPreview {
    pub plan_digest: String,
    pub stamp: RepairStamp,
    pub goal: String,
    pub origin: crate::repair_history::Origin,
}

#[derive(Serialize)]
struct FailedVerification<'a> {
    node_id: &'a str,
    operation_id: &'a str,
    task_id: &'a str,
    validation_operation_id: &'a str,
    run_id: &'a str,
    validation_attempt: u64,
    exit_code: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    validation_finding: Option<RepairFinding>,
}

#[derive(Serialize)]
struct RepairFinding {
    kind: FindingKind,
    count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline_attempt: Option<u64>,
}

pub struct Store {
    path: PathBuf,
    book: Option<Book>,
}

pub(crate) fn graph(json: &str) -> Result<TaskPlan, &'static str> {
    if json.len() > MAX_PLAN_BYTES {
        return Err("plan_too_large");
    }
    let plan = TaskPlan::from_json(json).map_err(|_| "invalid_plan")?;
    if plan.tasks().is_empty() || plan.tasks().len() > MAX_NODES {
        return Err("plan_task_limit");
    }
    Ok(plan)
}

pub(crate) fn plan_label(graph: &TaskPlan) -> String {
    let label: String = graph.tasks()[0]
        .description()
        .chars()
        .map(|character| {
            if character.is_whitespace() {
                ' '
            } else {
                character
            }
        })
        .filter(|character| !character.is_control())
        .take(120)
        .collect();
    if label.trim().is_empty() {
        format!("Plan with {} tasks", graph.tasks().len())
    } else {
        label
    }
}

fn zero(value: &u64) -> bool {
    *value == 0
}
fn controller(saved: &SavedPlan) -> &ContextRef {
    saved.control.as_ref().unwrap_or(&saved.origin)
}
fn same_project(a: &ContextRef, b: &ContextRef) -> bool {
    a.project_id.is_some() && a.project_id == b.project_id
}
pub(super) fn same_scope(a: &ContextRef, b: &ContextRef) -> bool {
    a.host_id == b.host_id && a.pane_id == b.pane_id && a.project_id == b.project_id
}

fn plan_status(nodes: &[PlanNodeView], has_bindings: bool) -> (PlanNodeCounts, &'static str) {
    let mut counts = PlanNodeCounts::default();
    for node in nodes {
        match node.state.as_str() {
            "ready" => counts.ready += 1,
            "blocked" => counts.blocked += 1,
            "in_flight" => counts.in_flight += 1,
            "completed" => counts.completed += 1,
            "failed" => counts.failed += 1,
            "cancelled" => counts.cancelled += 1,
            _ => counts.unknown += 1,
        }
    }
    let state = if counts.unknown > 0 {
        "unknown"
    } else if counts.in_flight > 0 {
        "in_flight"
    } else if counts.failed > 0 {
        "failed"
    } else if counts.cancelled > 0 {
        "cancelled"
    } else if counts.completed == nodes.len() as u32 {
        "completed"
    } else if !has_bindings {
        "unstarted"
    } else if counts.ready > 0 {
        "ready"
    } else {
        "blocked"
    };
    (counts, state)
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension("next");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&temp)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("plan temporary file is not regular"));
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(temp, path)?;
    File::open(path.parent().expect("profile directory"))?.sync_all()
}

/// Bind every proof page to the exact read-only snapshot, including unresolved
/// owner facts. This digest grants no retirement authorization.
pub fn evidence_digest(
    id: &str,
    context: &ContextRef,
    plan_json: &str,
    nodes: &[PlanNodeView],
    control_revision: u64,
) -> String {
    let bytes = serde_json::to_vec(&(id, context, plan_json, nodes, control_revision))
        .expect("serializable plan evidence");
    format!("{:x}", Sha256::digest(bytes))
}

fn require_ready(nodes: &[PlanNodeView], node_id: &str) -> Result<(), &'static str> {
    if nodes
        .iter()
        .any(|node| node.node_id == node_id && node.state == "ready")
    {
        Ok(())
    } else {
        Err("plan_node_not_ready")
    }
}

fn with_prerequisites(
    goal: String,
    task: &jagent::planning::PlanTask,
    nodes: &[PlanNodeView],
) -> Result<String, &'static str> {
    if task.dependencies().is_empty() {
        return Ok(goal);
    }
    let mut prerequisites = Vec::with_capacity(task.dependencies().len());
    for dependency in task.dependencies() {
        let node = nodes
            .iter()
            .find(|node| node.node_id == dependency.as_str() && node.state == "completed")
            .ok_or("plan_dependency_evidence_unavailable")?;
        let operation_id = node
            .operation_id
            .as_deref()
            .ok_or("plan_dependency_evidence_unavailable")?;
        let proof = node
            .proof
            .as_ref()
            .ok_or("plan_dependency_evidence_unavailable")?;
        let receipt = proof
            .receipt
            .as_ref()
            .filter(|receipt| {
                receipt.verified && proof.task_id.as_deref() == Some(receipt.reference.as_str())
            })
            .ok_or("plan_dependency_evidence_unavailable")?;
        prerequisites.push(VerifiedPrerequisite {
            node_id: &node.node_id,
            operation_id,
            task_id: &receipt.reference,
            executor: &receipt.executor,
            report_revision: proof.report_revision,
        });
    }
    // The same PlanNodeView fields are covered by the reviewed evidence
    // digest. The separate shell receipt can change without that digest.
    let evidence = serde_json::to_string(&prerequisites).expect("serializable prerequisites");
    let context = format!("Verified plan prerequisites\n{evidence}\n\n");
    if context.len() + goal.len() <= MAX_HANDOFF_GOAL {
        return Ok(context + &goal);
    }
    let digest = sha256(evidence.as_bytes());
    let context = format!(
        "Verified plan prerequisites\n{{\"count\":{},\"sha256\":\"{digest}\"}}\n\n",
        prerequisites.len()
    );
    if context.len() + goal.len() <= MAX_HANDOFF_GOAL {
        return Ok(context + &goal);
    }
    // Tight legacy handoff goals can still use the full plan review for proof.
    Ok(goal)
}

fn report_digest_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn recovery_field_bytes(book: &Book) -> Option<u64> {
    let mut digests = BTreeSet::new();
    for plan in book.plans.values() {
        if let Some(digest) = &plan.recovery_digest {
            if controller(plan).project_id.is_none()
                || !report_digest_valid(digest)
                || !digests.insert(digest.as_str())
            {
                return None;
            }
        }
    }
    Some(digests.len() as u64 * RECOVERY_FIELD_BYTES)
}

fn recovery_digest(code: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"eva-plan-recovery-v1\0");
    digest.update(code.as_bytes());
    format!("{:x}", digest.finalize())
}
fn report_recovery_digest(code: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"eva-retained-report-recovery-v1\0");
    digest.update(code.as_bytes());
    format!("{:x}", digest.finalize())
}

fn retained_report_field_bytes(book: &Book) -> Option<(u64, u64)> {
    if book.retained_reports.is_empty() {
        return Some((0, 0));
    }
    if book.retained_reports.len() > MAX_RETAINED_PLAN_REPORTS
        || book.retained_reports.iter().any(|(id, grant)| {
            !companion_protocol::identifier(id)
                || !companion_protocol::valid_context(&grant.scope)
                || !report_digest_valid(&grant.report_digest)
                || book.plans.contains_key(id)
                || book
                    .retirements
                    .get(id)
                    .is_some_and(|retired| !same_scope(&retired.origin, &grant.scope))
        })
    {
        return None;
    }
    let mut recovery = 0;
    let mut digests = BTreeSet::new();
    for (id, grant) in &book.retained_reports {
        if (grant.access_revision != 0 || grant.recovery_digest.is_some())
            && (grant.scope.project_id.is_none() || book.retirements.contains_key(id))
        {
            return None;
        }
        if grant.access_revision != 0 {
            recovery +=
                ACCESS_REVISION_PREFIX_BYTES + u64::from(grant.access_revision.ilog10()) + 1;
        }
        if let Some(digest) = &grant.recovery_digest {
            if !report_digest_valid(digest) || !digests.insert(digest.as_str()) {
                return None;
            }
            recovery += RECOVERY_FIELD_BYTES;
        }
    }
    // Only the serialized grant field draws from the separate archive budget.
    let map = serde_json::to_vec(&book.retained_reports).ok()?;
    let bytes = (b",\"retained_reports\":".len() + map.len()) as u64;
    (bytes <= MAX_RETAINED_REPORT_BYTES + recovery).then_some((bytes, recovery))
}

pub(super) fn retained_report_catalog_digest(
    context: &ContextRef,
    catalog: &[RetainedReportEntry<'_>],
) -> Result<String, &'static str> {
    let identity = serde_json::to_vec(&("retained-plan-reports-v1", context, catalog))
        .map_err(|_| "plan_report_catalog_unavailable")?;
    Ok(format!("{:x}", Sha256::digest(&identity)))
}

impl Store {
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("plans.json");
        let book = (|| {
            let file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Book {
                        schema: 2,
                        plans: BTreeMap::new(),
                        retirements: BTreeMap::new(),
                        retained_reports: BTreeMap::new(),
                    })
                }
                Err(_) => return Err(()),
            };
            if !file.metadata().map_err(|_| ())?.is_file() {
                return Err(());
            }
            let mut bytes = Vec::new();
            file.take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| ())?;
            if bytes.len() as u64 > MAX_FILE_BYTES {
                return Err(());
            }
            strict_json::parse(&bytes).map_err(|_| ())?;
            let book: Book = serde_json::from_slice(&bytes).map_err(|_| ())?;
            let (grant_bytes, report_recovery_bytes) =
                retained_report_field_bytes(&book).ok_or(())?;
            let recovery_bytes = recovery_field_bytes(&book).ok_or(())?;
            if !matches!(book.schema, 1..=6)
                || book.plans.len() > MAX_PLANS
                || book.retirements.len() > MAX_PLANS
                || bytes.len() as u64 > MAX_PLAN_BOOK_BYTES + grant_bytes + recovery_bytes
                || (book.schema < 4 && !book.retained_reports.is_empty())
                || (book.schema == 4 && book.retained_reports.is_empty())
                || (book.schema == 5 && recovery_bytes == 0)
                || (book.schema < 5 && recovery_bytes != 0)
                || ((book.schema == 6) != (report_recovery_bytes != 0))
            {
                return Err(());
            }
            let mut operations = BTreeSet::new();
            for (id, saved) in &book.plans {
                if id.is_empty()
                    || id.len() > 128
                    || !companion_protocol::valid_context(&saved.origin)
                {
                    return Err(());
                }
                if saved.control.as_ref().is_some_and(|control| {
                    !companion_protocol::valid_context(control)
                        || !same_project(&saved.origin, control)
                        || saved.control_revision == 0
                }) || (saved.control.is_none() && saved.control_revision != 0)
                {
                    return Err(());
                }
                let plan = graph(&saved.plan_json).map_err(|_| ())?;
                for (node, operation) in &saved.bindings {
                    if !plan.tasks().iter().any(|task| task.id().as_str() == node)
                        || operation.operation_id.is_empty()
                        || !companion_protocol::valid_context(&operation.context)
                        || !(same_scope(&saved.origin, &operation.context)
                            || (book.schema >= 3
                                && same_project(&saved.origin, &operation.context)))
                        || !operations.insert(operation.operation_id.clone())
                    {
                        return Err(());
                    }
                }
            }
            for (id, retired) in &book.retirements {
                if book.plans.contains_key(id)
                    || !companion_protocol::identifier(id)
                    || !companion_protocol::valid_context(&retired.origin)
                    || retired.proofs.len() > MAX_NODES
                {
                    return Err(());
                }
                for (operation, context, digest) in &retired.proofs {
                    if !operations.insert(operation.clone())
                        || !(same_scope(&retired.origin, context)
                            || (book.schema >= 3 && same_project(&retired.origin, context)))
                        || !companion_protocol::identifier(operation)
                        || digest.len() != 64
                        || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                    {
                        return Err(());
                    }
                }
            }
            Ok(book)
        })()
        .ok();
        Self { path, book }
    }

    /// Upgrade existing node bindings before ordinary history may retire them.
    /// Missing or mismatched owner records remain unknown and grant no proof.
    pub fn retain_existing_operations(&mut self, log: &mut Log) -> Result<(), &'static str> {
        if let Err(error) = self.recover_pending_handoff(log) {
            self.book = None;
            return Err(error);
        }
        self.complete_retirements(log)?;
        let book = self.book.as_ref().ok_or("plan_store_unavailable")?;
        for saved in book.plans.values() {
            for node in saved.bindings.values() {
                if log.binding(&node.operation_id).is_some_and(|binding| {
                    binding.host_id == node.context.host_id
                        && binding.project_id == node.context.project_id
                        && binding.origin_revision == Some(node.context.revision)
                }) {
                    log.retain_for_plan(&node.operation_id)?;
                }
            }
        }
        Ok(())
    }

    /// Identify only byte-exact historical private plan handoffs. Snapshot
    /// every classification before the Log writes any migration metadata.
    pub fn recover_legacy_prepared_goals(&mut self, log: &mut Log) -> Result<usize, &'static str> {
        if log.failed() {
            return Err("operation_log_unavailable");
        }
        let book = self.book.as_ref().ok_or("plan_store_unavailable")?;
        let mut candidates = Vec::new();
        for (id, saved) in &book.plans {
            if book.retirements.contains_key(id) {
                continue;
            }
            let plan = graph(&saved.plan_json)?;
            // Unrelated malformed projections cannot invent prerequisite proof.
            // A root with no dependencies can still be classified exactly.
            let projection = self
                .view(id, controller(saved), log)
                .ok()
                .map(|(_, nodes)| nodes);
            for task in plan.tasks() {
                let Some(node) = saved.bindings.get(task.id().as_str()) else {
                    continue;
                };
                let (Some(op), Some(binding)) =
                    (log.get(&node.operation_id), log.binding(&node.operation_id))
                else {
                    continue;
                };
                if binding.prepared_goal_required
                    || op.tool != "agent.handoff"
                    || binding.host_id != node.context.host_id
                    || binding.project_id != node.context.project_id
                    || binding.origin_revision != Some(node.context.revision)
                {
                    continue;
                }
                let nodes = match projection.as_deref() {
                    Some(nodes) => nodes,
                    None if task.dependencies().is_empty() => &[],
                    None => continue,
                };
                let raw = node_handoff_body(task, None);
                if raw.len() > MAX_HANDOFF_GOAL
                    || raw.chars().any(|ch| ch.is_control() && ch != '\n')
                {
                    continue;
                }
                let Ok(raw) = with_prerequisites(raw, task, nodes) else {
                    continue;
                };
                let args_digest = format!("sha256:{}", sha256(raw.as_bytes()));
                if args_digest != op.args_digest {
                    continue;
                }
                candidates.push(LegacyPreparedGoal {
                    operation_id: node.operation_id.clone(),
                    context: node.context.clone(),
                    args_digest,
                    // Old native TaskBrief::new normalized the ENTIRE delivered
                    // body after the historical full/compact prefix choice.
                    expected_goal_digest: format!("sha256:{}", sha256(raw.trim().as_bytes())),
                });
            }
        }
        let result = log.require_legacy_prepared_goals(&candidates);
        if result.is_err() {
            self.book = None;
        }
        result
    }

    fn encode_book(mut next: Book) -> Result<(Book, Vec<u8>), &'static str> {
        let (grant_bytes, report_recovery_bytes) =
            retained_report_field_bytes(&next).ok_or("plan_report_access_full_or_invalid")?;
        let recovery_bytes = recovery_field_bytes(&next).ok_or("plan_recovery_unavailable")?;
        next.schema = if report_recovery_bytes != 0 {
            6
        } else if recovery_bytes != 0 {
            5
        } else if !next.retained_reports.is_empty() {
            4
        } else if next.schema >= 3 || next.plans.values().any(|saved| saved.control.is_some()) {
            3
        } else {
            2
        };
        let bytes = serde_json::to_vec(&next).map_err(|_| "plan_store_unavailable")?;
        if bytes.len() as u64 > MAX_PLAN_BOOK_BYTES + grant_bytes + recovery_bytes {
            return Err("plan_store_full");
        }
        Ok((next, bytes))
    }

    fn persist(&mut self, next: Book) -> Result<(), &'static str> {
        let (next, bytes) = Self::encode_book(next)?;
        self.persist_encoded(next, &bytes)
    }

    fn persist_encoded(&mut self, next: Book, bytes: &[u8]) -> Result<(), &'static str> {
        if write_atomic(&self.path, bytes).is_err() {
            self.book = None;
            return Err("plan_store_unavailable");
        }
        self.book = Some(next);
        Ok(())
    }

    fn pending_path(&self) -> PathBuf {
        self.path.with_file_name("plans-handoff.json")
    }

    fn persist_pending_handoff(&mut self, pending: &PendingHandoff) -> Result<(), &'static str> {
        let path = self.pending_path();
        let bytes = serde_json::to_vec(pending).map_err(|_| "plan_store_unavailable")?;
        if bytes.len() as u64 > MAX_PENDING_BYTES {
            return Err("plan_store_full");
        }
        if !matches!(fs::symlink_metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
            || write_atomic(&path, &bytes).is_err()
        {
            self.book = None;
            return Err("plan_store_unavailable");
        }
        Ok(())
    }

    fn clear_pending_handoff(&mut self) -> Result<(), &'static str> {
        if fs::remove_file(self.pending_path())
            .and_then(|_| File::open(self.path.parent().expect("profile directory"))?.sync_all())
            .is_err()
        {
            self.book = None;
            return Err("plan_store_unavailable");
        }
        Ok(())
    }

    fn book_with_binding(
        &self,
        plan_id: &str,
        node_id: &str,
        binding: NodeBinding,
    ) -> Result<Book, &'static str> {
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        let saved = next.plans.get_mut(plan_id).ok_or("plan_not_found")?;
        if saved.bindings.insert(node_id.into(), binding).is_some() {
            return Err("plan_node_not_ready");
        }
        Ok(next)
    }

    fn recover_pending_handoff(&mut self, log: &mut Log) -> Result<(), &'static str> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.pending_path())
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("plan_store_unavailable"),
        };
        if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return Err("plan_store_unavailable");
        }
        let mut bytes = Vec::new();
        file.take(MAX_PENDING_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "plan_store_unavailable")?;
        let mismatch = "plan_handoff_recovery_mismatch";
        if bytes.len() as u64 > MAX_PENDING_BYTES || strict_json::parse(&bytes).is_err() {
            return Err(mismatch);
        }
        let pending: PendingHandoff = serde_json::from_slice(&bytes).map_err(|_| mismatch)?;
        let hex = |s: &str| s.len() == 64 && s.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !companion_protocol::valid_context(&pending.context)
            || !companion_protocol::identifier(&pending.operation_id)
            || !pending.args_digest.strip_prefix("sha256:").is_some_and(hex)
            || !hex(&pending.before_book_sha256)
            || !hex(&pending.after_book_sha256)
        {
            return Err(mismatch);
        }
        if log.failed() {
            return Err("operation_log_unavailable");
        }
        let saved = self.saved(&pending.plan_id, &pending.context)?;
        if !graph(&saved.plan_json)?
            .tasks()
            .iter()
            .any(|task| task.id().as_str() == pending.node_id)
        {
            return Err(mismatch);
        }
        let book = self.book.as_ref().ok_or("plan_store_unavailable")?;
        let current = sha256(&serde_json::to_vec(book).map_err(|_| "plan_store_unavailable")?);
        let binding = NodeBinding {
            operation_id: pending.operation_id.clone(),
            context: pending.context.clone(),
        };
        let update = if current == pending.before_book_sha256 {
            let next = self.book_with_binding(&pending.plan_id, &pending.node_id, binding)?;
            let (next, bytes) = Self::encode_book(next)?;
            if sha256(&bytes) != pending.after_book_sha256 {
                return Err(mismatch);
            }
            Some((next, bytes))
        } else if current == pending.after_book_sha256
            && saved.bindings.get(&pending.node_id).is_some_and(|node| {
                node.operation_id == binding.operation_id && node.context == binding.context
            })
        {
            None
        } else {
            return Err(mismatch);
        };

        if log.get(&pending.operation_id).is_none() {
            if update.is_none() {
                return Err(mismatch);
            }
            return self.clear_pending_handoff();
        }
        // A durable marker can only exist before the handoff leaves the daemon.
        // Recovery records cancellation, then restores the original node binding.
        log.cancel_undelivered_plan_handoff(
            &pending.operation_id,
            &pending.context,
            &pending.args_digest,
        )?;
        if let Some((next, bytes)) = update {
            self.persist_encoded(next, &bytes)?;
        }
        self.clear_pending_handoff()
    }

    pub fn create(&mut self, context: &ContextRef, json: &str) -> Result<String, &'static str> {
        let plan = graph(json)?;
        let canonical = plan.to_json().map_err(|_| "invalid_plan")?;
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        if next.plans.len() >= MAX_PLANS {
            return Err("plan_store_full");
        }
        let id = format!(
            "plan-{}",
            crate::storage::random_id().map_err(|_| "plan_id_unavailable")?
        );
        if next.plans.contains_key(&id)
            || next.retirements.contains_key(&id)
            || next.retained_reports.contains_key(&id)
        {
            return Err("plan_id_unavailable");
        }
        next.plans.insert(
            id.clone(),
            SavedPlan {
                origin: context.clone(),
                control: None,
                control_revision: 0,
                plan_json: canonical,
                bindings: BTreeMap::new(),
                recovery_digest: None,
            },
        );
        self.persist(next)?;
        Ok(id)
    }

    fn saved(&self, id: &str, context: &ContextRef) -> Result<&SavedPlan, &'static str> {
        let saved = self
            .book
            .as_ref()
            .ok_or("plan_store_unavailable")?
            .plans
            .get(id)
            .ok_or("plan_not_found")?;
        if !same_scope(controller(saved), context) {
            return Err("plan_scope_mismatch");
        }
        Ok(saved)
    }

    /// A sealed report may be read by its exact current transferred controller.
    /// This grants observation only; archival authority remains with the sealer.
    pub(crate) fn transferred_report_revision<'a>(
        &self,
        plan_id: &str,
        requester: &ContextRef,
        sealed_context: &ContextRef,
        sealed_revision: u64,
        sealed_plan_json: &str,
        sealed_nodes: impl Iterator<Item = &'a PlanNodeView>,
    ) -> Option<u64> {
        if !companion_protocol::valid_context(requester)
            || !companion_protocol::valid_context(sealed_context)
            || !same_project(requester, sealed_context)
        {
            return None;
        }
        let book = self.book.as_ref()?;
        if book.retirements.contains_key(plan_id) {
            return None;
        }
        let saved = book.plans.get(plan_id)?;
        let control = saved.control.as_ref()?;
        if !same_scope(control, requester)
            || !same_project(&saved.origin, sealed_context)
            || saved.control_revision <= sealed_revision
            || saved.plan_json != sealed_plan_json
        {
            return None;
        }
        let graph = graph(&saved.plan_json).ok()?;
        let nodes: Vec<_> = sealed_nodes.take(MAX_NODES + 1).collect();
        if nodes.len() != graph.tasks().len()
            || nodes.len() != saved.bindings.len()
            || graph.tasks().iter().zip(nodes).any(|(task, node)| {
                if task.id().as_str() != node.node_id {
                    return true;
                }
                let Some(binding) = saved.bindings.get(&node.node_id) else {
                    return true;
                };
                node.operation_id.as_deref() != Some(binding.operation_id.as_str())
                    || node
                        .proof
                        .as_ref()
                        .is_none_or(|proof| proof.origin != binding.context)
            })
        {
            return None;
        }
        Some(saved.control_revision)
    }

    /// Read-only discovery for one host/pane/project scope. The daemon checks
    /// the exact currently observed context revision before calling this view.
    pub fn catalog(
        &self,
        context: &ContextRef,
        log: &Log,
    ) -> Result<Vec<PlanCatalogEntry>, &'static str> {
        if log.failed() {
            return Err("operation_log_unavailable");
        }
        let book = self.book.as_ref().ok_or("plan_store_unavailable")?;
        let mut catalog = Vec::new();
        for (id, saved) in book
            .plans
            .iter()
            .filter(|(_, saved)| same_scope(controller(saved), context))
        {
            let graph = graph(&saved.plan_json)?;
            let mut entry = PlanCatalogEntry {
                plan_id: id.clone(),
                label: plan_label(&graph),
                origin: saved.origin.clone(),
                control: saved.control.clone(),
                node_count: graph.tasks().len() as u32,
                state: "unknown".into(),
                counts: None,
                retirable: false,
                detail: None,
            };
            match self.view(id, context, log) {
                Ok((_, nodes)) => {
                    let (counts, state) = plan_status(&nodes, !saved.bindings.is_empty());
                    entry.state = state.into();
                    entry.counts = Some(counts);
                    entry.retirable = self.retirement_digest(id, context, log).is_ok();
                }
                Err(error) => entry.detail = Some(error.into()),
            }
            catalog.push(entry);
        }
        Ok(catalog)
    }

    /// Project only current controller-visible plan status for an explicit
    /// cognition turn. Author text and executor identities remain local.
    pub fn conversation_progress(
        &self,
        context: &ContextRef,
        log: &Log,
        plan_id: Option<&str>,
    ) -> Result<(serde_json::Value, String), &'static str> {
        if context.project_id.is_none() {
            return Err("project_scope_required");
        }
        if log.failed() {
            return Err("operation_log_unavailable");
        }
        let book = self.book.as_ref().ok_or("plan_store_unavailable")?;
        let visible: Vec<_> = book
            .plans
            .iter()
            .filter(|(_, saved)| same_scope(controller(saved), context))
            .collect();
        let selected = match plan_id {
            Some(id) => Some(
                visible
                    .iter()
                    .find(|(candidate, _)| candidate.as_str() == id)
                    .ok_or("plan_not_visible")?
                    .0
                    .as_str(),
            ),
            None if visible.len() == 1 => Some(visible[0].0.as_str()),
            None => None,
        };
        let mut summaries = Vec::new();
        let mut stamps = Vec::new();
        let mut detail = None;
        for (id, saved) in visible
            .into_iter()
            .filter(|(id, _)| plan_id.is_none_or(|requested| id.as_str() == requested))
        {
            let (plan_json, nodes) = self.view(id, context, log)?;
            let (counts, state) = plan_status(&nodes, !saved.bindings.is_empty());
            stamps.push(serde_json::json!([
                id,
                controller(saved),
                saved.control_revision,
                evidence_digest(id, context, &plan_json, &nodes, saved.control_revision,),
            ]));
            let mut summary = serde_json::json!({
                "plan_id": id,
                "state": state,
                "node_count": nodes.len(),
                "counts": counts,
            });
            if selected == Some(id.as_str()) {
                let plan = graph(&plan_json)?;
                if plan.tasks().len() != nodes.len() {
                    return Err("invalid_plan_projection");
                }
                let ordinals: BTreeMap<_, _> = nodes
                    .iter()
                    .enumerate()
                    .map(|(index, node)| (node.node_id.as_str(), (index + 1, node.state.as_str())))
                    .collect();
                let mut rows = Vec::new();
                for (index, (task, node)) in plan.tasks().iter().zip(&nodes).enumerate() {
                    if task.id().as_str() != node.node_id {
                        return Err("invalid_plan_projection");
                    }
                    let mut blockers = Vec::new();
                    for dependency in task.dependencies() {
                        let (ordinal, state) = ordinals
                            .get(dependency.as_str())
                            .ok_or("invalid_plan_projection")?;
                        if *state != "completed" {
                            blockers.push(*ordinal);
                        }
                    }
                    rows.push(serde_json::json!([
                        index + 1,
                        task.role(),
                        node.state,
                        blockers,
                    ]));
                }
                summary["node_columns"] =
                    serde_json::json!(["ordinal", "role", "state", "blocked_by"]);
                summary["nodes"] = serde_json::json!(rows);
                detail = Some(summary);
            } else {
                summaries.push(summary);
            }
        }
        let output = detail.unwrap_or_else(|| {
            serde_json::json!({
                "selection_required": summaries.len() > 1,
                "plans": summaries,
            })
        });
        if serde_json::to_vec(&output)
            .map_err(|_| "plan_progress_unavailable")?
            .len()
            > MAX_CONVERSATION_PROGRESS_BYTES
        {
            return Err("plan_progress_too_large");
        }
        let stamp = serde_json::to_vec(&(context, plan_id, stamps, &output))
            .map_err(|_| "plan_progress_unavailable")?;
        Ok((output, sha256(&stamp)))
    }

    pub fn view(
        &self,
        id: &str,
        context: &ContextRef,
        log: &Log,
    ) -> Result<(String, Vec<PlanNodeView>), &'static str> {
        if log.failed() {
            return Err("operation_log_unavailable");
        }
        let saved = self.saved(id, context)?;
        let plan = graph(&saved.plan_json)?;
        let mut completed = BTreeSet::new();
        let mut bound = BTreeSet::new();
        let mut nodes = Vec::new();
        let mut protected = BTreeSet::new();
        for task in plan.tasks() {
            let node_binding = saved.bindings.get(task.id().as_str());
            let op_id = node_binding.map(|binding| &binding.operation_id);
            let mut state = "blocked";
            let mut proof = None;
            if let Some(op_id) = op_id {
                bound.insert(task.id().clone());
                state = "unknown";
                if let (Some(op), Some(binding)) = (log.get(op_id), log.binding(op_id)) {
                    let scoped = node_binding.is_some_and(|node| {
                        binding.host_id == node.context.host_id
                            && binding.project_id == node.context.project_id
                    }) && binding.origin_revision
                        == node_binding.map(|node| node.context.revision);
                    if scoped && op.tool == "agent.handoff" {
                        let goal_satisfied = log.prepared_goal_satisfied(op_id);
                        if binding.legacy_prepared_goal_digest.is_some()
                            && op.state == companion_cognition::operation::State::Succeeded
                            && !goal_satisfied
                        {
                            protected.insert(task.id().clone());
                        }
                        proof = Some(PlanOperationProof {
                            origin: node_binding.expect("bound operation").context.clone(),
                            task_id: binding.created.clone(),
                            owner_state: format!("{:?}", op.state).to_ascii_lowercase(),
                            report_revision: binding.reports,
                            receipt: op.receipt.as_ref().map(|receipt| PlanReceiptView {
                                executor: receipt.executor.clone(),
                                reference: receipt.reference.clone(),
                                verified: receipt.verified && goal_satisfied,
                            }),
                        });
                        state = match op.state {
                            companion_cognition::operation::State::Succeeded
                                if op.verified_success()
                                    && goal_satisfied
                                    && binding.created.as_ref().is_some_and(|created| {
                                        op.receipt.as_ref().is_some_and(|receipt| {
                                            receipt.executor == binding.host_id
                                                && receipt.reference == *created
                                        })
                                    }) =>
                            {
                                completed.insert(task.id().clone());
                                "completed"
                            }
                            companion_cognition::operation::State::Failed => "failed",
                            companion_cognition::operation::State::Cancelled => "cancelled",
                            companion_cognition::operation::State::Dispatched
                            | companion_cognition::operation::State::Running
                                if goal_satisfied || binding.saved_goal_digest.is_none() =>
                            {
                                "in_flight"
                            }
                            _ => "unknown",
                        };
                    }
                }
            }
            nodes.push(PlanNodeView {
                node_id: task.id().as_str().into(),
                operation_id: op_id.cloned(),
                state: state.into(),
                proof,
            });
        }
        // Descendant receipts remain immutable in the operation audit, but
        // cannot establish plan credit while an ancestor is unattested.
        loop {
            let before = protected.len();
            for task in plan.tasks() {
                if task
                    .dependencies()
                    .iter()
                    .any(|dependency| protected.contains(dependency))
                {
                    protected.insert(task.id().clone());
                }
            }
            if protected.len() == before {
                break;
            }
        }
        for node in &mut nodes {
            if protected.iter().any(|id| id.as_str() == node.node_id) {
                if node.operation_id.is_some() {
                    node.state = "unknown".into();
                }
                if let Some(receipt) = node.proof.as_mut().and_then(|proof| proof.receipt.as_mut())
                {
                    receipt.verified = false;
                }
            }
        }
        completed.retain(|id| !protected.contains(id));
        let original_bound = bound.clone();
        for id in &completed {
            bound.remove(id);
        }
        // Only quarantine this dependency branch for the planner's invariant
        // check. All original bindings still suppress new dispatch readiness.
        // Unrelated ordinary contradictions keep their former rejection.
        bound.retain(|id| !protected.contains(id));
        let ready = plan
            .ready_tasks(&completed, &bound)
            .map_err(|_| "invalid_plan_projection")?;
        for node in &mut nodes {
            if !original_bound.iter().any(|id| id.as_str() == node.node_id)
                && ready.iter().any(|task| task.id().as_str() == node.node_id)
            {
                node.state = "ready".into();
            }
        }
        Ok((saved.plan_json.clone(), nodes))
    }

    pub fn control_revision(&self, id: &str, context: &ContextRef) -> Result<u64, &'static str> {
        Ok(self.saved(id, context)?.control_revision)
    }

    /// Default reads add only foreign operations explicitly transferred into
    /// this controller scope. An exact selected plan can also narrow local
    /// history to its own proven nodes.
    pub(crate) fn validation_history_access(
        &self,
        context: &ContextRef,
        log: &Log,
        plan_id: Option<&str>,
    ) -> Result<BTreeMap<String, PlanValidationGrant>, &'static str> {
        use companion_cognition::operation::State;

        if context.project_id.is_none() {
            return Err("project_scope_required");
        }
        let Some(book) = &self.book else {
            return if plan_id.is_some() {
                Err("plan_store_unavailable")
            } else {
                Ok(BTreeMap::new())
            };
        };
        if log.failed() {
            return if plan_id.is_some() {
                Err("operation_log_unavailable")
            } else {
                Ok(BTreeMap::new())
            };
        }
        if let Some(id) = plan_id {
            if !book
                .plans
                .get(id)
                .is_some_and(|saved| same_scope(controller(saved), context))
            {
                return Err("plan_not_visible");
            }
        }
        let mut grants = BTreeMap::new();
        for (id, saved) in book.plans.iter().filter(|(id, saved)| {
            same_scope(controller(saved), context)
                && plan_id.is_none_or(|requested| id.as_str() == requested)
        }) {
            let transferred = saved.control_revision > 0
                && saved
                    .control
                    .as_ref()
                    .is_some_and(|control| same_scope(control, context));
            for node in saved.bindings.values() {
                let foreign = node.context.host_id != context.host_id;
                if !same_project(&node.context, context)
                    || (foreign && !transferred)
                    || (plan_id.is_none() && !foreign)
                {
                    continue;
                }
                let Some((operation, binding)) = log
                    .get(&node.operation_id)
                    .zip(log.binding(&node.operation_id))
                else {
                    continue;
                };
                let Some(task_id) = binding.created.as_ref() else {
                    continue;
                };
                if operation.tool != "agent.handoff"
                    || !log.prepared_goal_satisfied(&node.operation_id)
                    || matches!(operation.state, State::Proposed | State::Authorized)
                    || binding.host_id != node.context.host_id
                    || binding.project_id != node.context.project_id
                    || binding.origin_revision != Some(node.context.revision)
                    || !companion_protocol::identifier(task_id)
                    || binding
                        .shell_validation
                        .as_ref()
                        .is_none_or(|receipt| !receipt.valid_for(&node.operation_id))
                    || operation.receipt.as_ref().is_some_and(|receipt| {
                        receipt.executor != binding.host_id || &receipt.reference != task_id
                    })
                {
                    continue;
                }
                let grant = PlanValidationGrant {
                    plan_id: id.clone(),
                    control_revision: saved.control_revision,
                    origin: node.context.clone(),
                    task_id: task_id.clone(),
                };
                if grants.insert(node.operation_id.clone(), grant).is_some() {
                    return Ok(BTreeMap::new());
                }
            }
        }
        Ok(grants)
    }

    fn repair_source(
        &self,
        id: &str,
        node_id: &str,
        context: &ContextRef,
        log: &Log,
        projection: (&str, &[PlanNodeView], &TaskPlan),
    ) -> Result<crate::repair_history::Origin, &'static str> {
        let (plan, nodes, authored) = projection;
        let task = authored
            .tasks()
            .iter()
            .find(|task| task.id().as_str() == node_id)
            .ok_or("plan_repair_unavailable")?;
        if task.dependencies().iter().any(|dependency| {
            !nodes
                .iter()
                .any(|node| node.node_id == dependency.as_str() && node.state == "completed")
        }) {
            return Err("plan_repair_unavailable");
        }
        let node = nodes
            .iter()
            .find(|node| node.node_id == node_id)
            .filter(|node| matches!(node.state.as_str(), "in_flight" | "unknown" | "failed"))
            .ok_or("plan_repair_unavailable")?;
        let operation_id = node
            .operation_id
            .as_deref()
            .ok_or("plan_repair_unavailable")?;
        if !log.prepared_goal_satisfied(operation_id) {
            return Err("plan_repair_unavailable");
        }
        let proof = node.proof.as_ref().ok_or("plan_repair_unavailable")?;
        let task_id = proof.task_id.as_deref().ok_or("plan_repair_unavailable")?;
        let binding = log
            .binding(operation_id)
            .filter(|binding| binding.created.as_deref() == Some(task_id))
            .ok_or("plan_repair_unavailable")?;
        let (operation, shell) = log
            .get(operation_id)
            .zip(binding.shell_validation.as_ref())
            .filter(|(_, shell)| shell.valid_for(operation_id) && shell.exit_code != 0)
            .ok_or("plan_repair_unavailable")?;
        let finding = binding
            .validation_finding
            .as_ref()
            .filter(|finding| finding.valid_for(shell));
        let control_revision = self.control_revision(id, context)?;
        let plan_digest = evidence_digest(id, context, plan, nodes, control_revision);
        // A new authenticated shell attempt does not necessarily change the
        // reviewed plan projection or the operation's report revision.
        let identity = serde_json::to_vec(&(
            &plan_digest,
            node_id,
            operation_id,
            &operation.args_digest,
            shell,
            finding,
        ))
        .expect("serializable repair evidence");
        let review_digest = sha256(&identity);
        Ok(crate::repair_history::Origin {
            plan_id: id.into(),
            node_id: node_id.into(),
            source_operation_id: operation_id.into(),
            source_task_id: task_id.into(),
            source_context: proof.origin.clone(),
            plan_digest,
            control_revision,
            source_args_digest: operation.args_digest.clone(),
            review_digest,
            shell_validation: shell.clone(),
            validation_finding: finding.cloned(),
        })
    }

    pub(crate) fn repair_preview(
        &self,
        id: &str,
        node_id: &str,
        context: &ContextRef,
        log: &Log,
    ) -> Result<RepairPreview, &'static str> {
        let (plan, nodes) = self.view(id, context, log)?;
        let authored = graph(&plan)?;
        let origin = self.repair_source(id, node_id, context, log, (&plan, &nodes, &authored))?;
        let shell = &origin.shell_validation;
        let evidence = FailedVerification {
            node_id,
            operation_id: &origin.source_operation_id,
            task_id: &origin.source_task_id,
            validation_operation_id: &shell.validation_operation_id,
            run_id: &shell.run_id,
            validation_attempt: shell.validation_attempt,
            exit_code: shell.exit_code,
            validation_finding: origin
                .validation_finding
                .as_ref()
                .map(|finding| RepairFinding {
                    kind: finding.kind,
                    count: finding.count,
                    baseline_attempt: finding.baseline_attempt,
                }),
        };
        let text = serde_json::to_string(&evidence).expect("serializable failed verification");
        Ok(RepairPreview {
            plan_digest: origin.plan_digest.clone(),
            stamp: RepairStamp { plan_id: id.into(), node_id: node_id.into(), digest: origin.review_digest.clone() },
            goal: format!(
                "Failed plan verification\n{text}\n\nReview the failed task and prepare a separate repair. Keep the verification criteria and verify the proposed fix in the repair worktree."
            ),
            origin,
        })
    }

    pub(crate) fn repair_origin_if_current(
        &self,
        stamp: &RepairStamp,
        context: &ContextRef,
        log: &Log,
    ) -> Option<crate::repair_history::Origin> {
        let preview = self
            .repair_preview(&stamp.plan_id, &stamp.node_id, context, log)
            .ok()?;
        (preview.stamp == *stamp).then_some(preview.origin)
    }

    #[cfg(test)]
    pub(crate) fn repair_is_current(
        &self,
        stamp: &RepairStamp,
        context: &ContextRef,
        log: &Log,
    ) -> bool {
        self.repair_origin_if_current(stamp, context, log).is_some()
    }

    /// Move only control metadata. Node bindings and their reporting hosts
    /// retain the exact identities under which execution was authorized.
    pub fn transfer_control(
        &mut self,
        id: &str,
        source: &ContextRef,
        receiver: &ContextRef,
        expected_revision: u64,
        expected_evidence: &str,
        log: &Log,
    ) -> Result<(), &'static str> {
        if !same_project(source, receiver) || same_scope(source, receiver) {
            return Err("plan_transfer_project_mismatch");
        }
        let saved = self.saved(id, source)?;
        if saved.control_revision != expected_revision {
            return Err("plan_transfer_stale");
        }
        let (graph, nodes) = self.view(id, source, log)?;
        if evidence_digest(id, source, &graph, &nodes, saved.control_revision) != expected_evidence
        {
            return Err("plan_evidence_stale");
        }
        self.persist_control_move(id, receiver)
    }

    fn persist_control_move(
        &mut self,
        id: &str,
        receiver: &ContextRef,
    ) -> Result<(), &'static str> {
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        let saved = next.plans.get_mut(id).ok_or("plan_not_found")?;
        saved.control_revision = saved
            .control_revision
            .checked_add(1)
            .ok_or("plan_control_revision_exhausted")?;
        saved.control = Some(receiver.clone());
        saved.recovery_digest = None;
        self.persist(next)
    }

    fn reviewed_recovery_plan(
        &self,
        id: &str,
        context: &ContextRef,
        expected_evidence: &str,
        log: &Log,
    ) -> Result<&SavedPlan, &'static str> {
        if context.project_id.is_none() {
            return Err("plan_recovery_project_required");
        }
        let saved = self.saved(id, context)?;
        let (graph, nodes) = self.view(id, context, log)?;
        if evidence_digest(id, context, &graph, &nodes, saved.control_revision) != expected_evidence
        {
            return Err("plan_evidence_stale");
        }
        Ok(saved)
    }

    pub(super) fn export_recovery_code(
        &mut self,
        id: &str,
        context: &ContextRef,
        expected_evidence: &str,
        log: &Log,
    ) -> Result<String, &'static str> {
        self.reviewed_recovery_plan(id, context, expected_evidence, log)?;
        let code = crate::storage::random_id().map_err(|_| "plan_recovery_unavailable")?;
        self.save_recovery_digest(id, Some(recovery_digest(&code)))?;
        Ok(code)
    }

    pub(super) fn cancel_recovery_code(
        &mut self,
        id: &str,
        context: &ContextRef,
        expected_evidence: &str,
        log: &Log,
    ) -> Result<(), &'static str> {
        let saved = self.reviewed_recovery_plan(id, context, expected_evidence, log)?;
        if saved.recovery_digest.is_some() {
            self.save_recovery_digest(id, None)?;
        }
        Ok(())
    }

    fn save_recovery_digest(
        &mut self,
        id: &str,
        digest: Option<String>,
    ) -> Result<(), &'static str> {
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        next.plans
            .get_mut(id)
            .ok_or("plan_not_found")?
            .recovery_digest = digest;
        self.persist(next)
    }

    pub(super) fn claim_recovery_code(
        &mut self,
        receiver: &ContextRef,
        code: &str,
        owner_connected: impl FnOnce(&str) -> bool,
        log: &Log,
    ) -> Result<String, &'static str> {
        if !companion_protocol::valid_transfer_code(code) {
            return Err("plan_recovery_unavailable");
        }
        let digest = recovery_digest(code);
        let book = self.book.as_ref().ok_or("plan_store_unavailable")?;
        let (id, saved) = book
            .plans
            .iter()
            .find(|(_, saved)| saved.recovery_digest.as_deref() == Some(digest.as_str()))
            .ok_or("plan_recovery_unavailable")?;
        let source = controller(saved);
        if !same_project(source, receiver) {
            return Err("plan_recovery_unavailable");
        }
        if owner_connected(&source.host_id) {
            return Err("plan_recovery_owner_connected");
        }
        self.view(id, source, log)?;
        let id = id.clone();
        self.persist_control_move(&id, receiver)?;
        Ok(id)
    }

    /// Sidecar for an already authenticated, digest-checked displayed proof page.
    pub fn prepared_goal_checks(
        nodes: &[PlanNodeView],
        log: &Log,
    ) -> Vec<companion_protocol::PreparedGoalCheck> {
        nodes
            .iter()
            .filter_map(|node| {
                let operation_id = node.operation_id.as_ref()?;
                let proof = node.proof.as_ref()?;
                let binding = log.binding(operation_id)?;
                if binding.host_id != proof.origin.host_id
                    || binding.project_id != proof.origin.project_id
                    || binding.origin_revision != Some(proof.origin.revision)
                    || binding.created != proof.task_id
                    || binding.reports != proof.report_revision
                {
                    return None;
                }
                Some(companion_protocol::PreparedGoalCheck {
                    node_id: node.node_id.clone(),
                    operation_id: operation_id.clone(),
                    verdict: log.prepared_goal_verdict(operation_id)?,
                })
            })
            .collect()
    }

    pub fn proof_page(
        &self,
        id: &str,
        context: &ContextRef,
        digest: &str,
        offset: u32,
        log: &Log,
    ) -> Result<(Vec<PlanNodeView>, Option<u32>), &'static str> {
        let (plan_json, nodes) = self.view(id, context, log)?;
        if evidence_digest(
            id,
            context,
            &plan_json,
            &nodes,
            self.control_revision(id, context)?,
        ) != digest
        {
            return Err("plan_evidence_stale");
        }
        let start = offset as usize;
        if start >= nodes.len() {
            return Err("invalid_plan_proof_cursor");
        }
        let end = (start + 8).min(nodes.len());
        let next = (end < nodes.len()).then_some(end as u32);
        Ok((nodes.into_iter().skip(start).take(8).collect(), next))
    }

    pub(crate) fn repair_proof_page(
        &self,
        id: &str,
        context: &ContextRef,
        digest: &str,
        offset: u32,
        repair_snapshot: Option<&str>,
        log: &Log,
    ) -> Result<RepairProofPage, &'static str> {
        let (plan, nodes) = self.view(id, context, log)?;
        let control = self.control_revision(id, context)?;
        if evidence_digest(id, context, &plan, &nodes, control) != digest {
            return Err("plan_evidence_stale");
        }
        let start = offset as usize;
        if start >= nodes.len()
            || !start.is_multiple_of(8)
            || (start == 0 && repair_snapshot.is_some())
            || (start != 0 && repair_snapshot.is_none())
            || repair_snapshot.is_some_and(|snapshot| !report_digest_valid(snapshot))
        {
            return Err("invalid_plan_proof_cursor");
        }
        let authored = graph(&plan)?;
        let mut failures = Vec::new();
        for node in &nodes {
            match self.repair_source(id, &node.node_id, context, log, (&plan, &nodes, &authored)) {
                Ok(origin) => failures.push(companion_protocol::PlanRepairFailure {
                    node_id: node.node_id.clone(),
                    operation_id: origin.source_operation_id,
                    repair_digest: origin.review_digest,
                    validation_attempt: origin.shell_validation.validation_attempt,
                    exit_code: origin.shell_validation.exit_code,
                }),
                Err("plan_repair_unavailable") => {}
                Err(error) => return Err(error),
            }
        }
        failures.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        // Includes absent eligible evidence, not merely the requested page.
        let snapshot = sha256(
            &serde_json::to_vec(&(
                "plan-repair-proof-v1",
                id,
                context,
                control,
                digest,
                &failures,
            ))
            .map_err(|_| "plan_progress_unavailable")?,
        );
        if repair_snapshot.is_some_and(|expected| expected != snapshot) {
            return Err("plan_repair_evidence_stale");
        }
        let end = (start + 8).min(nodes.len());
        let page_nodes: Vec<_> = nodes.into_iter().skip(start).take(8).collect();
        failures.retain(|failure| {
            page_nodes.iter().any(|node| {
                node.node_id == failure.node_id
                    && node.operation_id.as_deref() == Some(failure.operation_id.as_str())
            })
        });
        Ok(RepairProofPage {
            nodes: page_nodes,
            next_offset: (end < authored.tasks().len()).then_some(end as u32),
            repair_snapshot: snapshot,
            repair_failures: failures,
        })
    }

    fn retirement_proofs(
        &self,
        id: &str,
        context: &ContextRef,
        log: &Log,
    ) -> Result<Vec<(String, ContextRef, String)>, &'static str> {
        let saved = self.saved(id, context)?;
        saved
            .bindings
            .values()
            .map(|node| {
                let digest = log.plan_retirement_proof(&node.operation_id, &node.context)?;
                Ok((node.operation_id.clone(), node.context.clone(), digest))
            })
            .collect()
    }

    pub fn retirement_digest(
        &self,
        id: &str,
        context: &ContextRef,
        log: &Log,
    ) -> Result<String, &'static str> {
        if log.failed() {
            return Err("operation_log_unavailable");
        }
        let saved = self.saved(id, context)?;
        let proofs = self.retirement_proofs(id, context, log)?;
        let bytes = serde_json::to_vec(&(
            "retire-plan-and-release-terminal-proof",
            id,
            context,
            saved,
            proofs,
        ))
        .map_err(|_| "plan_retirement_proof")?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    fn complete_retirements(&mut self, log: &mut Log) -> Result<(), &'static str> {
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        if next.retirements.is_empty() {
            return Ok(());
        }
        for retired in next.retirements.values() {
            if let Err(error) = log.release_plan_proofs(&retired.proofs) {
                self.book = None;
                return Err(error);
            }
        }
        next.retirements.clear();
        self.persist(next)
    }

    /// Explicit retirement releases a reviewed plan's settled evidence only
    /// after its authorization is durable. Unresolved executions remain bound.
    pub fn retire(
        &mut self,
        id: &str,
        context: &ContextRef,
        digest: &str,
        log: &mut Log,
    ) -> Result<(), &'static str> {
        if self.retirement_digest(id, context, log)? != digest {
            return Err("plan_retirement_stale");
        }
        let proofs = self.retirement_proofs(id, context, log)?;
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        let saved = next.plans.remove(id).ok_or("plan_not_found")?;
        next.retirements.insert(
            id.into(),
            Retirement {
                origin: controller(&saved).clone(),
                proofs,
            },
        );
        self.persist(next)?;
        self.complete_retirements(log)
    }

    /// The caller has validated and explicitly reviewed these immutable report bytes.
    /// The grant and proof-release marker commit together before any log mutation.
    pub(super) fn retire_retaining_report(
        &mut self,
        id: &str,
        context: &ContextRef,
        retirement_digest: &str,
        report_digest: &str,
        log: &mut Log,
    ) -> Result<(), &'static str> {
        if !report_digest_valid(report_digest) {
            return Err("plan_report_digest_invalid");
        }
        if self.retirement_digest(id, context, log)? != retirement_digest {
            return Err("plan_retirement_stale");
        }
        let proofs = self.retirement_proofs(id, context, log)?;
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        if next.retained_reports.len() >= MAX_RETAINED_PLAN_REPORTS {
            return Err("plan_report_access_full");
        }
        if next.retained_reports.contains_key(id) {
            return Err("plan_report_access_conflict");
        }
        let saved = next.plans.remove(id).ok_or("plan_not_found")?;
        let grant = RetainedReport {
            scope: context.clone(),
            report_digest: report_digest.into(),
            control_revision: saved.control_revision,
            access_revision: 0,
            recovery_digest: None,
        };
        next.retirements.insert(
            id.into(),
            Retirement {
                origin: controller(&saved).clone(),
                proofs,
            },
        );
        next.retained_reports.insert(id.into(), grant);
        self.persist(next)?;
        self.complete_retirements(log)
    }

    /// Pending proof release never grants archival access, even after a restart.
    pub(super) fn retained_report_scope(
        &self,
        id: &str,
        ctx: &ContextRef,
        report_digest: &str,
    ) -> Option<(u64, u64)> {
        if !companion_protocol::valid_context(ctx) || !report_digest_valid(report_digest) {
            return None;
        }
        let grant = self.book.as_ref()?.report_grant(id, ctx)?;
        (grant.report_digest == report_digest)
            .then_some((grant.control_revision, grant.access_revision))
    }

    pub(super) fn retained_report_catalog(
        &self,
        context: &ContextRef,
    ) -> Result<Vec<RetainedReportEntry<'_>>, &'static str> {
        if !companion_protocol::valid_context(context) {
            return Err("invalid_plan_report_context");
        }
        let book = self.book.as_ref().ok_or("plan_store_unavailable")?;
        Ok(book
            .retained_reports
            .keys()
            .filter_map(|id| {
                let grant = book.report_grant(id, context)?;
                Some((
                    id.as_str(),
                    grant.report_digest.as_str(),
                    grant.access_revision,
                ))
            })
            .collect())
    }

    fn reviewed_report_recovery(
        &self,
        id: &str,
        context: &ContextRef,
        report_digest: &str,
        catalog_digest: &str,
    ) -> Result<&RetainedReport, &'static str> {
        if context.project_id.is_none() {
            return Err("report_recovery_project_required");
        }
        let catalog = self.retained_report_catalog(context)?;
        if retained_report_catalog_digest(context, &catalog)? != catalog_digest {
            return Err("report_recovery_catalog_stale");
        }
        self.book
            .as_ref()
            .and_then(|book| book.report_grant(id, context))
            .filter(|grant| grant.report_digest == report_digest)
            .ok_or("report_recovery_unavailable")
    }

    pub(super) fn export_report_recovery_code(
        &mut self,
        id: &str,
        context: &ContextRef,
        report_digest: &str,
        catalog_digest: &str,
    ) -> Result<String, &'static str> {
        self.reviewed_report_recovery(id, context, report_digest, catalog_digest)?;
        let code = crate::storage::random_id().map_err(|_| "report_recovery_unavailable")?;
        self.save_report_recovery_digest(id, Some(report_recovery_digest(&code)))?;
        Ok(code)
    }

    pub(super) fn cancel_report_recovery_code(
        &mut self,
        id: &str,
        context: &ContextRef,
        report_digest: &str,
        catalog_digest: &str,
    ) -> Result<(), &'static str> {
        let grant = self.reviewed_report_recovery(id, context, report_digest, catalog_digest)?;
        if grant.recovery_digest.is_some() {
            self.save_report_recovery_digest(id, None)?;
        }
        Ok(())
    }

    fn save_report_recovery_digest(
        &mut self,
        id: &str,
        digest: Option<String>,
    ) -> Result<(), &'static str> {
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        next.retained_reports
            .get_mut(id)
            .ok_or("report_recovery_unavailable")?
            .recovery_digest = digest;
        self.persist(next)
    }

    pub(super) fn claim_report_recovery_code(
        &mut self,
        receiver: &ContextRef,
        code: &str,
        owner_connected: impl FnOnce(&str) -> bool,
    ) -> Result<String, &'static str> {
        if !companion_protocol::valid_transfer_code(code) {
            return Err("report_recovery_unavailable");
        }
        let digest = report_recovery_digest(code);
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        let Some((id, grant)) = next.retained_reports.iter_mut().find(|(id, grant)| {
            grant.recovery_digest.as_deref() == Some(digest.as_str())
                && same_project(&grant.scope, receiver)
                && !next.retirements.contains_key(*id)
        }) else {
            return Err("report_recovery_unavailable");
        };
        if owner_connected(&grant.scope.host_id) {
            return Err("report_recovery_owner_connected");
        }
        grant.access_revision = grant
            .access_revision
            .checked_add(1)
            .ok_or("report_access_revision_exhausted")?;
        grant.scope = receiver.clone();
        grant.recovery_digest = None;
        let id = id.clone();
        self.persist(next)?;
        Ok(id)
    }

    pub(super) fn review_report_release(
        &self,
        id: &str,
        context: &ContextRef,
    ) -> Result<ReportReleaseReview, &'static str> {
        if !companion_protocol::valid_context(context) {
            return Err("invalid_plan_report_context");
        }
        let book = self.book.as_ref().ok_or("plan_store_unavailable")?;
        let grant = book
            .report_grant(id, context)
            .ok_or("plan_report_access_unavailable")?;
        let identity = serde_json::to_vec(&("release-retained-plan-report-v1", id, context, grant))
            .map_err(|_| "plan_store_unavailable")?;
        Ok(ReportReleaseReview {
            report_digest: grant.report_digest.clone(),
            release_digest: format!("{:x}", Sha256::digest(&identity)),
        })
    }

    pub(super) fn release_retained_report(
        &mut self,
        id: &str,
        context: &ContextRef,
        release_digest: &str,
    ) -> Result<String, &'static str> {
        let review = self.review_report_release(id, context)?;
        if review.release_digest != release_digest {
            return Err("plan_report_release_digest_mismatch");
        }
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        next.retained_reports.remove(id);
        self.persist(next)?;
        Ok(review.report_digest)
    }

    pub fn select(&self, selection: &Selection, log: &Log) -> Result<(), &'static str> {
        let (_, nodes) = self.view(&selection.plan_id, &selection.context, log)?;
        require_ready(&nodes, &selection.node_id)
    }

    pub fn prepare_node(
        &self,
        plan_id: &str,
        node_id: &str,
        context: &ContextRef,
        expected_evidence: &str,
        log: &Log,
    ) -> Result<(String, String), &'static str> {
        let (plan_json, nodes) = self.view(plan_id, context, log)?;
        let revision = self.control_revision(plan_id, context)?;
        if evidence_digest(plan_id, context, &plan_json, &nodes, revision) != expected_evidence {
            return Err("plan_evidence_stale");
        }
        require_ready(&nodes, node_id)?;
        node_handoff_draft(&plan_json, &nodes, node_id, None)
    }

    /// Called only after the ordinary proposal identity/digest approval checks.
    /// Complete both durable records and remove the recovery marker before
    /// delivery. Recovery never sends a handoff.
    pub fn dispatch_handoff(
        &mut self,
        selection: Option<Selection>,
        context: &ContextRef,
        approval: (&str, &str),
        goal: &str,
        binding: Binding,
        log: &mut Log,
    ) -> Result<(String, String), &'static str> {
        let Some(selection) = selection else {
            let operation = log.dispatch_bound("agent.handoff", goal, binding)?;
            return Ok((operation, goal.to_owned()));
        };
        if selection.context != *context {
            return Err("plan_selection_stale");
        }
        if selection.proposal_id != approval.0 || selection.digest != approval.1 {
            return Err("plan_approval_mismatch");
        }
        let (plan_json, nodes) = self.view(&selection.plan_id, context, log)?;
        require_ready(&nodes, &selection.node_id)?;
        if binding.host_id != context.host_id
            || binding.project_id != context.project_id
            || binding.origin_revision != Some(context.revision)
        {
            return Err("plan_binding_context_mismatch");
        }
        let (_, goal) = node_handoff_draft(
            &plan_json,
            &nodes,
            &selection.node_id,
            (!goal.is_empty()).then_some(goal),
        )?;

        let op = Log::allocate_operation_id()?;
        if log.get(&op).is_some() {
            return Err("operation_id_unavailable");
        }
        let next = self.book_with_binding(
            &selection.plan_id,
            &selection.node_id,
            NodeBinding {
                operation_id: op.clone(),
                context: context.clone(),
            },
        )?;
        let (next, bytes) = Self::encode_book(next)?;
        let before = serde_json::to_vec(self.book.as_ref().ok_or("plan_store_unavailable")?)
            .map_err(|_| "plan_store_unavailable")?;
        self.persist_pending_handoff(&PendingHandoff {
            plan_id: selection.plan_id,
            node_id: selection.node_id,
            operation_id: op.clone(),
            context: context.clone(),
            args_digest: format!("sha256:{}", sha256(goal.as_bytes())),
            before_book_sha256: sha256(&before),
            after_book_sha256: sha256(&bytes),
        })?;
        if let Err(error) = log.prepare_plan_handoff(op.clone(), &goal, binding) {
            if log.failed() {
                self.book = None;
            } else {
                self.clear_pending_handoff()?;
            }
            return Err(error);
        }
        self.persist_encoded(next, &bytes)?;
        if let Err(error) = log.retain_for_plan(&op) {
            self.book = None;
            return Err(error);
        }
        self.clear_pending_handoff()?;
        log.dispatch_prepared_plan_handoff(&op)?;
        Ok((op, goal))
    }
}

fn node_handoff_body(task: &jagent::planning::PlanTask, proposal: Option<&str>) -> String {
    let role = match task.role() {
        AgentRole::Architect => "architect",
        AgentRole::Research => "research",
        AgentRole::Coding => "coding",
        AgentRole::Testing => "testing",
        AgentRole::Review => "review",
        AgentRole::Optimization => "optimization",
    };
    let mut goal = format!("Plan role: {role}\nPlan task: {}", task.description());
    if let Some(proposal) = proposal {
        goal.push_str("\n\nReviewed proposal:\n");
        goal.push_str(proposal);
    }
    goal
}

fn node_handoff_draft(
    plan_json: &str,
    nodes: &[PlanNodeView],
    node_id: &str,
    proposal: Option<&str>,
) -> Result<(String, String), &'static str> {
    let plan = graph(plan_json)?;
    let task = plan
        .tasks()
        .iter()
        .find(|task| task.id().as_str() == node_id)
        .ok_or("plan_node_not_ready")?;
    let description = task.description();
    let mut goal = node_handoff_body(task, proposal);
    if proposal.is_none() {
        // Match the saved native task brief's outer whitespace normalization.
        goal.truncate(goal.trim_end().len());
    }
    if goal.len() > MAX_HANDOFF_GOAL
        || goal
            .chars()
            .any(|character| character.is_control() && character != '\n')
    {
        return Err("plan_handoff_goal_invalid");
    }
    let mut title: String = description
        .trim()
        .lines()
        .next()
        .unwrap_or("Plan task")
        .trim()
        .chars()
        .take(80)
        .collect();
    while title.len() > MAX_HANDOFF_TITLE {
        title.pop();
    }
    Ok((title, with_prerequisites(goal, task, nodes)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_cognition::operation::{Receipt, State};
    use companion_protocol::{AgentTaskState, AgentValidation};

    fn directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "eva-plans-{}",
            crate::storage::random_id().unwrap()
        ));
        fs::create_dir(&path).unwrap();
        path
    }
    fn context() -> ContextRef {
        ContextRef {
            host_id: "host-a".into(),
            pane_id: "pane-a".into(),
            task_id: None,
            project_id: Some("project-a".into()),
            revision: 7,
        }
    }
    fn plan() -> &'static str {
        r#"{"schema_version":1,"tasks":[{"id":"build","role":"coding","description":"Build","dependencies":[]},{"id":"test","role":"testing","description":"Test","dependencies":["build"]}]}"#
    }
    fn selection(id: &str, node: &str) -> Selection {
        Selection {
            plan_id: id.into(),
            node_id: node.into(),
            context: context(),
            proposal_id: "proposal-a".into(),
            digest: "digest-a".into(),
        }
    }
    fn binding() -> Binding {
        Binding {
            host_id: "host-a".into(),
            project_id: Some("project-a".into()),
            origin_revision: Some(7),
            ..Default::default()
        }
    }
    fn state(store: &Store, id: &str, node: &str, log: &Log) -> String {
        store
            .view(id, &context(), log)
            .unwrap()
            .1
            .into_iter()
            .find(|view| view.node_id == node)
            .unwrap()
            .state
    }

    fn transfer_history_plan(
        store: &mut Store,
        id: &str,
        source: &ContextRef,
        receiver: &ContextRef,
        log: &Log,
    ) {
        let revision = store.control_revision(id, source).unwrap();
        let (graph, nodes) = store.view(id, source, log).unwrap();
        let digest = evidence_digest(id, source, &graph, &nodes, revision);
        store
            .transfer_control(id, source, receiver, revision, &digest, log)
            .unwrap();
    }

    fn history_plan(store: &mut Store, log: &mut Log) -> (String, String) {
        let id = store.create(&context(), plan()).unwrap();
        let (operation, _) = store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                log,
            )
            .unwrap();
        log.report(
            &operation,
            "host-a",
            State::Running,
            None,
            Some("task-a"),
            None,
        )
        .unwrap();
        let candidate = log
            .inspection_candidates(|_| true)
            .0
            .into_iter()
            .find(|candidate| candidate.operation_id == operation)
            .unwrap();
        let mut receipt = crate::shell_validation::tests::receipt(&operation);
        receipt.exit_code = 7;
        log.record_shell_validation(&candidate, receipt, None)
            .unwrap();
        (id, operation)
    }

    fn retained_report_fixture() -> (PathBuf, Store, Log, String, ContextRef) {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), r#"{"schema_version":1,"tasks":[{"id":"build","role":"coding","description":"Build","dependencies":[]}]}"#).unwrap();
        let (op, _) = store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log,
            )
            .unwrap();
        log.report(&op, "host-a", State::Running, None, Some("task-a"), None)
            .unwrap();
        log.report(
            &op,
            "host-a",
            State::Succeeded,
            Some(Receipt {
                executor: "host-a".into(),
                reference: "task-a".into(),
                verified: true,
            }),
            None,
            Some((AgentTaskState::Completed, AgentValidation::Passed)),
        )
        .unwrap();
        let receiver = ContextRef {
            host_id: "receiver".into(),
            pane_id: "receiver-pane".into(),
            ..context()
        };
        transfer_history_plan(&mut store, &id, &context(), &receiver, &log);
        (path, store, log, id, receiver)
    }

    #[test]
    fn retired_report_recovery_fences_scope_aba_and_preserves_ledger() {
        let (path, mut store, mut log, id, source) = retained_report_fixture();
        let report = "a".repeat(64);
        let retire = store.retirement_digest(&id, &source, &log).unwrap();
        store
            .retire_retaining_report(&id, &source, &retire, &report, &mut log)
            .unwrap();
        let source_epoch = store.retained_report_scope(&id, &source, &report).unwrap();
        let release = store.review_report_release(&id, &source).unwrap();
        let initial_catalog = retained_report_catalog_digest(
            &source,
            &store.retained_report_catalog(&source).unwrap(),
        )
        .unwrap();
        let operations = fs::read(path.join("operations.json")).unwrap();
        let code = store
            .export_report_recovery_code(&id, &source, &report, &initial_catalog)
            .unwrap();
        let saved = fs::read_to_string(path.join("plans.json")).unwrap();
        assert!(!saved.contains(&code));
        assert!(saved.contains(&report_recovery_digest(&code)));
        assert_ne!(recovery_digest(&code), report_recovery_digest(&code));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&saved).unwrap()["schema"],
            6
        );

        let mut reopened = Store::open(&path);
        let receiver = ContextRef {
            host_id: "recovered-window".into(),
            ..source.clone()
        };
        let other_project = ContextRef {
            project_id: Some("unrelated".into()),
            ..receiver.clone()
        };
        assert_eq!(
            reopened.claim_report_recovery_code(&receiver, &code, |_| true),
            Err("report_recovery_owner_connected")
        );
        assert_eq!(
            reopened.claim_report_recovery_code(&other_project, &code, |_| false),
            Err("report_recovery_unavailable")
        );
        assert_eq!(
            reopened.claim_report_recovery_code(&receiver, &code, |_| false),
            Ok(id.clone())
        );
        assert_eq!(reopened.retained_report_scope(&id, &source, &report), None);
        assert_eq!(
            reopened.claim_report_recovery_code(&receiver, &code, |_| false),
            Err("report_recovery_unavailable")
        );
        let receiver_catalog = retained_report_catalog_digest(
            &receiver,
            &reopened.retained_report_catalog(&receiver).unwrap(),
        )
        .unwrap();
        let replacement = reopened
            .export_report_recovery_code(&id, &receiver, &report, &receiver_catalog)
            .unwrap();
        assert_eq!(
            reopened.claim_report_recovery_code(&source, &replacement, |_| false),
            Ok(id.clone())
        );

        let mut reopened = Store::open(&path);
        let returned_rows = reopened.retained_report_catalog(&source).unwrap();
        assert_eq!(returned_rows, vec![(id.as_str(), report.as_str(), 2)]);
        assert_eq!(
            reopened.retained_report_scope(&id, &source, &report),
            Some((source_epoch.0, 2))
        );
        assert_ne!(
            initial_catalog,
            retained_report_catalog_digest(&source, &returned_rows).unwrap()
        );
        assert!(matches!(
            reopened.export_report_recovery_code(&id, &source, &report, &initial_catalog),
            Err("report_recovery_catalog_stale")
        ));
        assert_eq!(
            reopened.release_retained_report(&id, &source, &release.release_digest),
            Err("plan_report_release_digest_mismatch")
        );
        assert_eq!(fs::read(path.join("operations.json")).unwrap(), operations);
        assert!(reopened.book.as_ref().unwrap().plans.is_empty());
        assert!(reopened.book.as_ref().unwrap().retirements.is_empty());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn recovery_code_survives_reopen_without_changing_prior_execution_proof() {
        let (path, mut store, log, id, source) = retained_report_fixture();
        let (plan_json, nodes) = store.view(&id, &source, &log).unwrap();
        let revision = store.control_revision(&id, &source).unwrap();
        let evidence = evidence_digest(&id, &source, &plan_json, &nodes, revision);
        let code = store
            .export_recovery_code(&id, &source, &evidence, &log)
            .unwrap();
        assert!(companion_protocol::valid_transfer_code(&code));
        let path_plan = path.join("plans.json");
        let issued = fs::read_to_string(&path_plan).unwrap();
        assert!(!issued.contains(&code));
        assert!(issued.contains(&recovery_digest(&code)));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&issued).unwrap()["schema"],
            5
        );
        let receiver = ContextRef {
            host_id: "reopened-desktop".into(),
            pane_id: "new-pane".into(),
            ..source.clone()
        };
        let unrelated = ContextRef {
            project_id: Some("unrelated".into()),
            ..receiver.clone()
        };
        assert_eq!(
            store.claim_recovery_code(&unrelated, &code, |_| false, &log),
            Err("plan_recovery_unavailable")
        );
        assert_eq!(
            store.claim_recovery_code(&receiver, &code, |host| host == source.host_id, &log),
            Err("plan_recovery_owner_connected")
        );
        assert_eq!(fs::read_to_string(&path_plan).unwrap(), issued);
        let previous_operations = fs::read(path.join("operations.json")).unwrap();

        let mut reopened = Store::open(&path);
        assert_eq!(
            reopened.claim_recovery_code(&receiver, &code, |_| false, &log),
            Ok(id.clone())
        );
        assert_eq!(
            reopened.view(&id, &receiver, &log).unwrap(),
            (plan_json, nodes)
        );
        assert_eq!(reopened.control_revision(&id, &receiver), Ok(revision + 1));
        assert!(matches!(
            reopened.view(&id, &source, &log),
            Err("plan_scope_mismatch")
        ));
        assert_eq!(
            fs::read(path.join("operations.json")).unwrap(),
            previous_operations
        );
        let mut restarted = Store::open(&path);
        assert_eq!(restarted.control_revision(&id, &receiver), Ok(revision + 1));
        assert_eq!(
            restarted.claim_recovery_code(&source, &code, |_| false, &log),
            Err("plan_recovery_unavailable")
        );
        let after: serde_json::Value =
            serde_json::from_slice(&fs::read(&path_plan).unwrap()).unwrap();
        assert_eq!(after["schema"], 3);
        assert!(after["plans"][&id].get("recovery_digest").is_none());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn explicit_retained_report_scope_survives_retirement_and_restart() {
        let (path, mut store, mut log, id, receiver) = retained_report_fixture();
        let report = "a".repeat(64);
        let digest = store.retirement_digest(&id, &receiver, &log).unwrap();
        store
            .retire_retaining_report(&id, &receiver, &digest, &report, &mut log)
            .unwrap();
        assert_eq!(
            store.retained_report_scope(&id, &receiver, &report),
            Some((1, 0))
        );
        assert_eq!(store.retained_report_scope(&id, &context(), &report), None);
        assert_eq!(
            store.retained_report_scope(&id, &receiver, &"b".repeat(64)),
            None
        );
        let wrong = ContextRef {
            pane_id: "wrong".into(),
            ..receiver.clone()
        };
        assert_eq!(store.retained_report_scope(&id, &wrong, &report), None);
        let encoded: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("plans.json")).unwrap()).unwrap();
        assert_eq!(encoded["schema"], 4);
        assert!(encoded["retirements"].as_object().unwrap().is_empty());
        drop(store);
        let store = Store::open(&path);
        assert_eq!(
            store.retained_report_scope(&id, &receiver, &report),
            Some((1, 0))
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn retained_report_grant_stays_disabled_until_pending_proof_release_completes() {
        for released_before_restart in [false, true] {
            let (path, mut store, mut log, id, receiver) = retained_report_fixture();
            let report = "a".repeat(64);
            let proofs = store.retirement_proofs(&id, &receiver, &log).unwrap();
            let before_log = fs::read(path.join("operations.json")).unwrap();
            let mut next = store.book.clone().unwrap();
            let saved = next.plans.remove(&id).unwrap();
            next.retirements.insert(
                id.clone(),
                Retirement {
                    origin: controller(&saved).clone(),
                    proofs: proofs.clone(),
                },
            );
            next.retained_reports.insert(
                id.clone(),
                RetainedReport {
                    scope: receiver.clone(),
                    report_digest: report.clone(),
                    control_revision: saved.control_revision,
                    access_revision: 0,
                    recovery_digest: None,
                },
            );
            store.persist(next).unwrap();
            assert_eq!(fs::read(path.join("operations.json")).unwrap(), before_log);
            assert_eq!(store.retained_report_scope(&id, &receiver, &report), None);
            assert!(store.retained_report_catalog(&receiver).unwrap().is_empty());
            assert!(matches!(
                store.review_report_release(&id, &receiver),
                Err("plan_report_access_unavailable")
            ));
            if released_before_restart {
                log.release_plan_proofs(&proofs).unwrap();
            }
            drop(store);
            drop(log);
            let mut store = Store::open(&path);
            let mut log = Log::open(&path);
            assert_eq!(store.retained_report_scope(&id, &receiver, &report), None);
            assert!(store.retained_report_catalog(&receiver).unwrap().is_empty());
            assert!(matches!(
                store.review_report_release(&id, &receiver),
                Err("plan_report_access_unavailable")
            ));
            store.retain_existing_operations(&mut log).unwrap();
            assert_eq!(
                store.retained_report_scope(&id, &receiver, &report),
                Some((1, 0))
            );
            assert_eq!(
                store.retained_report_catalog(&receiver).unwrap(),
                vec![(id.as_str(), report.as_str(), 0)]
            );
            assert!(!store.book.as_ref().unwrap().plans.contains_key(&id));
            fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn release_checks_scope_and_review_before_persisting_without_report_bytes() {
        let (path, mut store, mut log, id, receiver) = retained_report_fixture();
        let digest = "a".repeat(64);
        let retire = store.retirement_digest(&id, &receiver, &log).unwrap();
        store
            .retire_retaining_report(&id, &receiver, &retire, &digest, &mut log)
            .unwrap();
        let plan_path = path.join("plans.json");
        let log_path = path.join("operations.json");
        let plans = fs::read(&plan_path).unwrap();
        let operations = fs::read(&log_path).unwrap();
        let review = store.review_report_release(&id, &receiver).unwrap();
        assert_eq!(review.report_digest, digest);
        let other_pane = ContextRef {
            pane_id: "other-pane".into(),
            ..receiver.clone()
        };
        assert!(matches!(
            store.review_report_release(&id, &other_pane),
            Err("plan_report_access_unavailable")
        ));
        let later = ContextRef {
            revision: receiver.revision + 1,
            ..receiver.clone()
        };
        assert_eq!(
            store.release_retained_report(&id, &later, &review.release_digest),
            Err("plan_report_release_digest_mismatch")
        );
        assert_eq!(
            store.release_retained_report(&id, &receiver, &"0".repeat(64)),
            Err("plan_report_release_digest_mismatch")
        );
        assert_eq!(fs::read(&plan_path).unwrap(), plans);
        assert_eq!(fs::read(&log_path).unwrap(), operations);

        let mut failed = Store::open(&path);
        failed.path = path.join("absent-directory/plans.json");
        assert_eq!(
            failed.release_retained_report(&id, &receiver, &review.release_digest),
            Err("plan_store_unavailable")
        );
        assert_eq!(fs::read(&plan_path).unwrap(), plans);
        assert_eq!(
            Store::open(&path).retained_report_scope(&id, &receiver, &digest),
            Some((1, 0))
        );

        assert_eq!(
            store.release_retained_report(&id, &receiver, &review.release_digest),
            Ok(digest.clone())
        );
        assert_eq!(
            store.release_retained_report(&id, &receiver, &review.release_digest),
            Err("plan_report_access_unavailable")
        );
        let reopened = Store::open(&path);
        assert!(reopened
            .retained_report_catalog(&receiver)
            .unwrap()
            .is_empty());
        let encoded: serde_json::Value =
            serde_json::from_slice(&fs::read(&plan_path).unwrap()).unwrap();
        assert_eq!(encoded["schema"], 3);
        assert!(encoded.get("retained_reports").is_none());
        assert_eq!(fs::read(&log_path).unwrap(), operations);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn released_report_grant_makes_room_at_the_retained_report_limit() {
        let (path, mut store, mut log, id, receiver) = retained_report_fixture();
        let report_digest = "b".repeat(64);
        let mut next = store.book.clone().unwrap();
        for index in 0..MAX_RETAINED_PLAN_REPORTS {
            next.retained_reports.insert(
                format!("plan-archived-{index}"),
                RetainedReport {
                    scope: receiver.clone(),
                    report_digest: report_digest.clone(),
                    control_revision: 1,
                    access_revision: 0,
                    recovery_digest: None,
                },
            );
        }
        store.persist(next).unwrap();
        let retire = store.retirement_digest(&id, &receiver, &log).unwrap();
        assert_eq!(
            store.retire_retaining_report(&id, &receiver, &retire, &report_digest, &mut log),
            Err("plan_report_access_full")
        );
        let review = store
            .review_report_release("plan-archived-0", &receiver)
            .unwrap();
        store
            .release_retained_report("plan-archived-0", &receiver, &review.release_digest)
            .unwrap();
        let mut reopened = Store::open(&path);
        reopened
            .retire_retaining_report(&id, &receiver, &retire, &report_digest, &mut log)
            .unwrap();
        let catalog = reopened.retained_report_catalog(&receiver).unwrap();
        assert_eq!(catalog.len(), MAX_RETAINED_PLAN_REPORTS);
        assert!(catalog.iter().any(|(plan_id, _, _)| *plan_id == id));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn full_report_grant_archive_does_not_block_ordinary_retirement_or_change_legacy_schema() {
        let (path, mut store, mut log, id, receiver) = retained_report_fixture();
        let report = "a".repeat(64);
        let digest = store.retirement_digest(&id, &receiver, &log).unwrap();
        let before = fs::read(path.join("plans.json")).unwrap();
        assert_eq!(
            store.retire_retaining_report(&id, &receiver, &digest, "invalid", &mut log),
            Err("plan_report_digest_invalid")
        );
        assert_eq!(fs::read(path.join("plans.json")).unwrap(), before);
        for index in 0..MAX_RETAINED_PLAN_REPORTS {
            store.book.as_mut().unwrap().retained_reports.insert(
                format!("plan-archived-{index}"),
                RetainedReport {
                    scope: receiver.clone(),
                    report_digest: report.clone(),
                    control_revision: 1,
                    access_revision: 0,
                    recovery_digest: None,
                },
            );
        }
        store.persist(store.book.clone().unwrap()).unwrap();
        let before = fs::read(path.join("plans.json")).unwrap();
        assert_eq!(
            store.retire_retaining_report(&id, &receiver, &digest, &report, &mut log),
            Err("plan_report_access_full")
        );
        assert_eq!(fs::read(path.join("plans.json")).unwrap(), before);
        store.retire(&id, &receiver, &digest, &mut log).unwrap();
        assert_eq!(store.retained_report_scope(&id, &receiver, &report), None);
        let mut poisoned: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("plans.json")).unwrap()).unwrap();
        poisoned["schema"] = serde_json::json!(3);
        fs::write(
            path.join("plans.json"),
            serde_json::to_vec(&poisoned).unwrap(),
        )
        .unwrap();
        assert!(Store::open(&path).book.is_none());
        fs::remove_dir_all(path).unwrap();

        let (path, mut store, mut log, id, receiver) = retained_report_fixture();
        let digest = store.retirement_digest(&id, &receiver, &log).unwrap();
        store.retire(&id, &receiver, &digest, &mut log).unwrap();
        let encoded: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("plans.json")).unwrap()).unwrap();
        assert_eq!(encoded["schema"], 3);
        assert!(encoded.get("retained_reports").is_none());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn transferred_report_grant_tracks_exact_binding_current_control_and_retirement() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let authored = r#"{"schema_version":1,"tasks":[{"id":"build","role":"coding","description":"Build","dependencies":[]}]}"#;
        let id = store.create(&context(), authored).unwrap();
        let (op, _) = store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log,
            )
            .unwrap();
        log.report(&op, "host-a", State::Running, None, Some("task-a"), None)
            .unwrap();
        log.report(
            &op,
            "host-a",
            State::Succeeded,
            Some(Receipt {
                executor: "host-a".into(),
                reference: "task-a".into(),
                verified: true,
            }),
            None,
            Some((AgentTaskState::Completed, AgentValidation::Passed)),
        )
        .unwrap();
        let (sealed_graph, sealed_nodes) = store.view(&id, &context(), &log).unwrap();
        let receiver = ContextRef {
            host_id: "receiver".into(),
            pane_id: "receiver-pane".into(),
            ..context()
        };
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &sealed_graph,
                sealed_nodes.iter()
            ),
            None
        );
        transfer_history_plan(&mut store, &id, &context(), &receiver, &log);
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &sealed_graph,
                sealed_nodes.iter()
            ),
            Some(1)
        );
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                1,
                &sealed_graph,
                sealed_nodes.iter()
            ),
            None
        );
        for changed in [
            ContextRef {
                pane_id: "wrong-pane".into(),
                ..receiver.clone()
            },
            ContextRef {
                project_id: Some("foreign".into()),
                ..receiver.clone()
            },
            ContextRef {
                project_id: None,
                ..receiver.clone()
            },
        ] {
            assert_eq!(
                store.transferred_report_revision(
                    &id,
                    &changed,
                    &context(),
                    0,
                    &sealed_graph,
                    sealed_nodes.iter()
                ),
                None
            );
        }
        let mut changed_nodes = sealed_nodes.clone();
        changed_nodes[0].proof.as_mut().unwrap().origin.revision += 1;
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &sealed_graph,
                changed_nodes.iter()
            ),
            None
        );
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &sealed_graph,
                std::iter::empty()
            ),
            None
        );
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &format!("{sealed_graph} "),
                sealed_nodes.iter()
            ),
            None
        );
        let next = ContextRef {
            host_id: "next-controller".into(),
            ..receiver.clone()
        };
        transfer_history_plan(&mut store, &id, &receiver, &next, &log);
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &sealed_graph,
                sealed_nodes.iter()
            ),
            None
        );
        transfer_history_plan(&mut store, &id, &next, &receiver, &log);
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &sealed_graph,
                sealed_nodes.iter()
            ),
            Some(3)
        );
        drop(store);
        let mut store = Store::open(&path);
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &sealed_graph,
                sealed_nodes.iter()
            ),
            Some(3)
        );
        let retirement = store.retirement_digest(&id, &receiver, &log).unwrap();
        store.retire(&id, &receiver, &retirement, &mut log).unwrap();
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &sealed_graph,
                sealed_nodes.iter()
            ),
            None
        );
        store.book = None;
        assert_eq!(
            store.transferred_report_revision(
                &id,
                &receiver,
                &context(),
                0,
                &sealed_graph,
                sealed_nodes.iter()
            ),
            None
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn selected_and_transferred_history_grants_are_exact_and_control_revision_bound() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let (id, operation) = history_plan(&mut store, &mut log);
        assert!(store
            .validation_history_access(&context(), &log, None)
            .unwrap()
            .is_empty());
        let local = store
            .validation_history_access(&context(), &log, Some(&id))
            .unwrap();
        assert_eq!(local.len(), 1);
        assert_eq!(local[&operation].task_id, "task-a");
        assert_eq!(local[&operation].control_revision, 0);
        let receiver = ContextRef {
            host_id: "receiver".into(),
            pane_id: "receiver-pane".into(),
            ..context()
        };
        assert_eq!(
            store.validation_history_access(&receiver, &log, Some(&id)),
            Err("plan_not_visible")
        );
        transfer_history_plan(&mut store, &id, &context(), &receiver, &log);
        let first = store
            .validation_history_access(&receiver, &log, None)
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[&operation].plan_id, id);
        assert_eq!(first[&operation].origin, context());
        assert_eq!(first[&operation].control_revision, 1);
        assert_eq!(
            store
                .validation_history_access(&receiver, &log, Some(&id))
                .unwrap(),
            first
        );
        let wrong_pane = ContextRef {
            pane_id: "other-pane".into(),
            ..receiver.clone()
        };
        assert!(store
            .validation_history_access(&wrong_pane, &log, None)
            .unwrap()
            .is_empty());
        assert_eq!(
            store.validation_history_access(&wrong_pane, &log, Some(&id)),
            Err("plan_not_visible")
        );
        let foreign = ContextRef {
            project_id: Some("other-project".into()),
            ..receiver.clone()
        };
        assert!(store
            .validation_history_access(&foreign, &log, None)
            .unwrap()
            .is_empty());
        assert_eq!(
            store.validation_history_access(&receiver, &log, Some("plan-unknown")),
            Err("plan_not_visible")
        );
        let other = store.create(&context(), plan()).unwrap();
        assert_eq!(
            store.validation_history_access(&receiver, &log, Some(&other)),
            Err("plan_not_visible")
        );
        let unrelated = log
            .dispatch_bound("agent.handoff", "unrelated task", binding())
            .unwrap();
        log.report(
            &unrelated,
            "host-a",
            State::Running,
            None,
            Some("unrelated-task"),
            None,
        )
        .unwrap();
        let candidate = log
            .inspection_candidates(|_| true)
            .0
            .into_iter()
            .find(|candidate| candidate.operation_id == unrelated)
            .unwrap();
        let receipt = crate::shell_validation::tests::receipt(&unrelated);
        log.record_shell_validation(&candidate, receipt, None)
            .unwrap();
        assert_eq!(
            store
                .validation_history_access(&receiver, &log, None)
                .unwrap(),
            first
        );

        transfer_history_plan(&mut store, &id, &receiver, &context(), &log);
        assert!(store
            .validation_history_access(&receiver, &log, None)
            .unwrap()
            .is_empty());
        assert!(store
            .validation_history_access(&context(), &log, None)
            .unwrap()
            .is_empty());
        transfer_history_plan(&mut store, &id, &context(), &receiver, &log);
        let returned = store
            .validation_history_access(&receiver, &log, None)
            .unwrap();
        assert_ne!(returned, first);
        assert_eq!(returned[&operation].control_revision, 3);
        let plans_before = fs::read(path.join("plans.json")).unwrap();
        let ledger_before = fs::read(path.join("operations.json")).unwrap();
        assert_eq!(
            store
                .validation_history_access(&receiver, &log, None)
                .unwrap(),
            returned
        );
        assert_eq!(fs::read(path.join("plans.json")).unwrap(), plans_before);
        assert_eq!(
            fs::read(path.join("operations.json")).unwrap(),
            ledger_before
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn retained_terminal_history_grants_survive_restart_and_end_at_plan_retirement() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let (id, operation) = history_plan(&mut store, &mut log);
        let receiver = ContextRef {
            host_id: "receiver".into(),
            ..context()
        };
        transfer_history_plan(&mut store, &id, &context(), &receiver, &log);
        log.report(
            &operation,
            "host-a",
            State::Failed,
            Some(Receipt {
                executor: "host-a".into(),
                reference: "task-a".into(),
                verified: false,
            }),
            Some("task-a"),
            Some((AgentTaskState::Failed, AgentValidation::Failed)),
        )
        .unwrap();
        for _ in 0..crate::operation_log::MAX_OPERATIONS {
            let audit = log.dispatch("list_goals", "{}").unwrap();
            log.settle(&audit, true, "fixture");
        }
        assert!(log
            .inspection_candidates(|_| true)
            .1
            .iter()
            .any(|candidate| candidate.operation_id == operation));
        let grants = store
            .validation_history_access(&receiver, &log, Some(&id))
            .unwrap();
        assert_eq!(grants.len(), 1);
        drop(store);
        drop(log);
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        assert_eq!(
            store
                .validation_history_access(&receiver, &log, Some(&id))
                .unwrap(),
            grants
        );
        let retirement = store.retirement_digest(&id, &receiver, &log).unwrap();
        store.retire(&id, &receiver, &retirement, &mut log).unwrap();
        assert!(store
            .validation_history_access(&receiver, &log, None)
            .unwrap()
            .is_empty());
        assert_eq!(
            store.validation_history_access(&receiver, &log, Some(&id)),
            Err("plan_not_visible")
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn history_grants_reject_mismatched_node_provenance_and_operation_receipts() {
        for (executor, task) in [("other-host", "task-a"), ("host-a", "other-task")] {
            let path = directory();
            let mut store = Store::open(&path);
            let mut log = Log::open(&path);
            let (id, operation) = history_plan(&mut store, &mut log);
            let receiver = ContextRef {
                host_id: "receiver".into(),
                ..context()
            };
            transfer_history_plan(&mut store, &id, &context(), &receiver, &log);
            assert_eq!(
                store
                    .validation_history_access(&receiver, &log, None)
                    .unwrap()
                    .len(),
                1
            );
            store
                .book
                .as_mut()
                .unwrap()
                .plans
                .get_mut(&id)
                .unwrap()
                .bindings
                .get_mut("build")
                .unwrap()
                .context
                .revision += 1;
            assert!(store
                .validation_history_access(&receiver, &log, None)
                .unwrap()
                .is_empty());
            store
                .book
                .as_mut()
                .unwrap()
                .plans
                .get_mut(&id)
                .unwrap()
                .bindings
                .get_mut("build")
                .unwrap()
                .context
                .revision -= 1;
            log.report(
                &operation,
                "host-a",
                State::Failed,
                Some(Receipt {
                    executor: executor.into(),
                    reference: task.into(),
                    verified: false,
                }),
                Some("task-a"),
                None,
            )
            .unwrap();
            assert!(store
                .validation_history_access(&receiver, &log, None)
                .unwrap()
                .is_empty());
            fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn conversation_progress_uses_ordinals_and_preserves_read_only_scope() {
        let path = directory();
        let mut store = Store::open(&path);
        let log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        let before = fs::read(path.join("plans.json")).unwrap();
        let (progress, stamp) = store.conversation_progress(&context(), &log, None).unwrap();
        assert_eq!(progress["plan_id"], id);
        assert_eq!(progress["state"], "unstarted");
        assert_eq!(progress["counts"]["ready"], 1);
        assert_eq!(progress["counts"]["blocked"], 1);
        assert_eq!(
            progress["nodes"],
            serde_json::json!([[1, "coding", "ready", []], [2, "testing", "blocked", [1]]])
        );
        let encoded = serde_json::to_string(&progress).unwrap();
        for author_data in [
            r#""build""#,
            r#""test""#,
            "Build",
            "host-a",
            "pane-a",
            "project-a",
        ] {
            assert!(!encoded.contains(author_data), "{author_data}");
        }
        assert_eq!(
            store.conversation_progress(&context(), &log, None).unwrap(),
            (progress.clone(), stamp.clone())
        );
        let mut revised = context();
        revised.revision += 1;
        let (same_progress, revised_stamp) =
            store.conversation_progress(&revised, &log, None).unwrap();
        assert_eq!(same_progress, progress);
        assert_ne!(revised_stamp, stamp);
        assert_eq!(fs::read(path.join("plans.json")).unwrap(), before);
        assert!(!path.join("operations.json").exists());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn conversation_progress_reuses_verified_completion_and_dependency_projection() {
        for verified in [false, true] {
            let path = directory();
            let mut store = Store::open(&path);
            let mut log = Log::open(&path);
            let id = store.create(&context(), plan()).unwrap();
            let (operation, _) = store
                .dispatch_handoff(
                    Some(selection(&id, "build")),
                    &context(),
                    ("proposal-a", "digest-a"),
                    "Build",
                    binding(),
                    &mut log,
                )
                .unwrap();
            log.report(
                &operation,
                "host-a",
                State::Running,
                None,
                Some("task-a"),
                None,
            )
            .unwrap();
            let (_, running_stamp) = store
                .conversation_progress(&context(), &log, Some(&id))
                .unwrap();
            log.report(
                &operation,
                "host-a",
                State::Succeeded,
                Some(Receipt {
                    executor: "host-a".into(),
                    reference: "task-a".into(),
                    verified,
                }),
                Some("task-a"),
                Some((
                    AgentTaskState::Completed,
                    if verified {
                        AgentValidation::Passed
                    } else {
                        AgentValidation::NotRun
                    },
                )),
            )
            .unwrap();
            let (progress, completed_stamp) = store
                .conversation_progress(&context(), &log, Some(&id))
                .unwrap();
            assert_ne!(completed_stamp, running_stamp);
            let expected = if verified {
                serde_json::json!([[1, "coding", "completed", []], [2, "testing", "ready", []]])
            } else {
                serde_json::json!([[1, "coding", "unknown", []], [2, "testing", "blocked", [1]]])
            };
            assert_eq!(progress["nodes"], expected);
            assert_eq!(progress["counts"]["completed"], u32::from(verified));
            assert_eq!(progress["counts"]["unknown"], u32::from(!verified));
            let before = fs::read(path.join("operations.json")).unwrap();
            store.conversation_progress(&context(), &log, None).unwrap();
            assert_eq!(fs::read(path.join("operations.json")).unwrap(), before);
            fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn conversation_progress_set_control_and_retirement_changes_invalidate_stamps() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::memory();
        let (empty, _) = store.conversation_progress(&context(), &log, None).unwrap();
        assert_eq!(
            empty,
            serde_json::json!({"plans":[], "selection_required":false})
        );
        let id = store.create(&context(), plan()).unwrap();
        let (detail, initial) = store.conversation_progress(&context(), &log, None).unwrap();
        let (_, selected_initial) = store
            .conversation_progress(&context(), &log, Some(&id))
            .unwrap();
        for changed in [
            ContextRef {
                host_id: "other-host".into(),
                ..context()
            },
            ContextRef {
                pane_id: "other-pane".into(),
                ..context()
            },
            ContextRef {
                project_id: Some("other-project".into()),
                ..context()
            },
        ] {
            assert_eq!(
                store.conversation_progress(&changed, &log, Some(&id)),
                Err("plan_not_visible")
            );
        }
        let personal = ContextRef {
            project_id: None,
            ..context()
        };
        assert_eq!(
            store.conversation_progress(&personal, &log, None),
            Err("project_scope_required")
        );
        assert_eq!(
            store.conversation_progress(&context(), &log, Some("plan-not-found")),
            Err("plan_not_visible")
        );
        let second = store.create(&context(), plan()).unwrap();
        let (catalog, multiple) = store.conversation_progress(&context(), &log, None).unwrap();
        assert_ne!(multiple, initial);
        assert_eq!(catalog["selection_required"], true);
        assert_eq!(catalog["plans"].as_array().unwrap().len(), 2);
        assert_eq!(
            store
                .conversation_progress(&context(), &log, Some(&id))
                .unwrap()
                .0,
            detail
        );

        let receiver = ContextRef {
            host_id: "receiver".into(),
            ..context()
        };
        let (graph, nodes) = store.view(&id, &context(), &log).unwrap();
        let proof = evidence_digest(&id, &context(), &graph, &nodes, 0);
        store
            .transfer_control(&id, &context(), &receiver, 0, &proof, &log)
            .unwrap();
        assert_eq!(
            store.conversation_progress(&context(), &log, Some(&id)),
            Err("plan_not_visible")
        );
        let (graph, nodes) = store.view(&id, &receiver, &log).unwrap();
        let proof = evidence_digest(&id, &receiver, &graph, &nodes, 1);
        store
            .transfer_control(&id, &receiver, &context(), 1, &proof, &log)
            .unwrap();
        let (_, returned) = store
            .conversation_progress(&context(), &log, Some(&id))
            .unwrap();
        assert_ne!(returned, selected_initial);
        let retire = store.retirement_digest(&id, &context(), &log).unwrap();
        store.retire(&id, &context(), &retire, &mut log).unwrap();
        assert_eq!(
            store.conversation_progress(&context(), &log, Some(&id)),
            Err("plan_not_visible")
        );
        assert_eq!(
            store
                .conversation_progress(&context(), &log, None)
                .unwrap()
                .0["plan_id"],
            second
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn conversation_progress_compact_dag_and_full_catalog_fit_the_tool_budget() {
        let path = directory();
        let mut store = Store::open(&path);
        let log = Log::memory();
        let tasks: Vec<_> = (0..MAX_NODES)
            .map(|index| {
                serde_json::json!({
                    "id": format!("private-node-{index:02}"),
                    "role": "optimization",
                    "description": "Private task description",
                    "dependencies": (0..index).map(|dependency| {
                        format!("private-node-{dependency:02}")
                    }).collect::<Vec<_>>(),
                })
            })
            .collect();
        let graph = serde_json::json!({"schema_version":1, "tasks":tasks}).to_string();
        let id = store.create(&context(), &graph).unwrap();
        let (progress, stamp) = store
            .conversation_progress(&context(), &log, Some(&id))
            .unwrap();
        assert_eq!(progress["nodes"].as_array().unwrap().len(), MAX_NODES);
        assert_eq!(
            progress["nodes"][31][3].as_array().unwrap().len(),
            MAX_NODES - 1
        );
        let wrapped = serde_json::json!({
            "untrusted_plan_progress": progress,
            "evidence_id": format!("evt:plan:{stamp}"),
        });
        let encoded = serde_json::to_vec(&wrapped).unwrap();
        assert!(encoded.len() < 4096);
        assert!(!String::from_utf8(encoded).unwrap().contains("private-node"));
        for _ in 1..MAX_PLANS {
            store.create(&context(), &graph).unwrap();
        }
        let (catalog, _) = store.conversation_progress(&context(), &log, None).unwrap();
        assert_eq!(catalog["plans"].as_array().unwrap().len(), MAX_PLANS);
        assert!(serde_json::to_vec(&catalog).unwrap().len() < 3900);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn failed_binding_write_recovers_original_undelivered_operation() {
        let path = directory();
        let id;
        let operation_id;
        let pending;
        {
            let mut store = Store::open(&path);
            let mut log = Log::open(&path);
            id = store.create(&context(), plan()).unwrap();
            fs::create_dir(path.join("plans.next")).unwrap();
            assert_eq!(
                store.dispatch_handoff(
                    Some(selection(&id, "build")),
                    &context(),
                    ("proposal-a", "digest-a"),
                    "Build",
                    binding(),
                    &mut log,
                ),
                Err("plan_store_unavailable")
            );
            let ledger = fs::read_to_string(path.join("operations.json")).unwrap();
            let ledger: serde_json::Value = serde_json::from_str(&ledger).unwrap();
            let records = ledger["records"].as_array().unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0]["op"]["state"], "authorized");
            operation_id = records[0]["op"]["operation_id"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(log.host_disconnected(&context().host_id).is_empty());
            assert_eq!(log.binding(&operation_id).unwrap().reports, 0);
            pending = fs::read(store.pending_path()).unwrap();
        }
        fs::remove_dir(path.join("plans.next")).unwrap();
        {
            let mut store = Store::open(&path);
            let mut log = Log::open(&path);
            let mut wrong: PendingHandoff = serde_json::from_slice(&pending).unwrap();
            wrong.args_digest = format!("sha256:{}", "f".repeat(64));
            let wrong = serde_json::to_vec(&wrong).unwrap();
            fs::write(store.pending_path(), &wrong).unwrap();
            let ledger = fs::read(path.join("operations.json")).unwrap();
            assert_eq!(
                store.retain_existing_operations(&mut log),
                Err("plan_handoff_recovery_mismatch")
            );
            assert!(store.book.is_none());
            assert_eq!(log.get(&operation_id).unwrap().state, State::Cancelled);
            assert_eq!(fs::read(path.join("operations.json")).unwrap(), ledger);
            assert_eq!(fs::read(store.pending_path()).unwrap(), wrong);
            fs::write(store.pending_path(), &pending).unwrap();
        }
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        store.retain_existing_operations(&mut log).unwrap();
        let (_, nodes) = store.view(&id, &context(), &log).unwrap();
        let build = nodes.iter().find(|node| node.node_id == "build").unwrap();
        assert_eq!(build.operation_id.as_deref(), Some(operation_id.as_str()));
        assert_eq!(build.state, "cancelled");
        assert_eq!(state(&store, &id, "test", &log), "blocked");
        assert_eq!(log.get(&operation_id).unwrap().state, State::Cancelled);
        assert_eq!(log.binding(&operation_id).unwrap().created, None);
        assert!(store.select(&selection(&id, "build"), &log).is_err());
        // A second recovery after the plan write is idempotent, including the
        // ledger bytes from the already cancelled and pinned operation.
        let ledger = fs::read(path.join("operations.json")).unwrap();
        fs::write(store.pending_path(), pending).unwrap();
        drop(store);
        drop(log);
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        store.retain_existing_operations(&mut log).unwrap();
        assert_eq!(fs::read(path.join("operations.json")).unwrap(), ledger);
        assert!(!store.pending_path().exists());
        let digest = store.retirement_digest(&id, &context(), &log).unwrap();
        store.retire(&id, &context(), &digest, &mut log).unwrap();
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn failed_operation_write_releases_unrecorded_intent_after_reopen() {
        let path = directory();
        let id;
        {
            let mut store = Store::open(&path);
            let mut log = Log::open(&path);
            id = store.create(&context(), plan()).unwrap();
            fs::create_dir(path.join("operations.next")).unwrap();
            assert_eq!(
                store.dispatch_handoff(
                    Some(selection(&id, "build")),
                    &context(),
                    ("proposal-a", "digest-a"),
                    "Build",
                    binding(),
                    &mut log,
                ),
                Err("operation_log_unavailable")
            );
            assert!(store.pending_path().is_file());
            assert!(!path.join("operations.json").exists());
        }
        fs::remove_dir(path.join("operations.next")).unwrap();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        store.retain_existing_operations(&mut log).unwrap();
        assert!(!store.pending_path().exists());
        assert_eq!(state(&store, &id, "build", &log), "ready");
        assert!(!path.join("operations.json").exists());
        store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log,
            )
            .unwrap();
        assert!(!store.pending_path().exists());
        assert_eq!(state(&store, &id, "build", &log), "in_flight");
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn pending_handoff_fifo_refuses_recovery_without_a_writer() {
        use std::os::unix::ffi::OsStrExt;

        let path = directory();
        let mut store = Store::open(&path);
        let pending_path = store.pending_path();
        let fifo = std::ffi::CString::new(pending_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let mut log = Log::open(&path);
        assert_eq!(
            store.retain_existing_operations(&mut log),
            Err("plan_store_unavailable")
        );
        assert!(store.book.is_none());
        assert!(!path.join("operations.json").exists());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn full_plan_book_leaves_approved_node_and_ledger_unchanged() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let context = ContextRef {
            host_id: "h".repeat(120),
            pane_id: "p".repeat(120),
            task_id: Some("t".repeat(120)),
            project_id: Some("j".repeat(120)),
            revision: 7,
        };
        let binding = Binding {
            host_id: context.host_id.clone(),
            project_id: context.project_id.clone(),
            origin_revision: Some(context.revision),
            ..Default::default()
        };
        let tasks: Vec<_> = (0..MAX_NODES)
            .map(|index| {
                serde_json::json!({"id": format!("n{index}"), "role": "testing",
                    "description": "\"".repeat(220), "dependencies": []})
            })
            .collect();
        // Every graph fits the wire limit. Its quotes are escaped again when
        // stored in the book, leaving little space for owner bindings.
        let graph = serde_json::json!({"schema_version": 1, "tasks": tasks}).to_string();
        let plans: Vec<_> = (0..MAX_PLANS)
            .map(|_| store.create(&context, &graph).unwrap())
            .collect();
        let file = path.join("plans.json");
        let ledger = path.join("operations.json");
        for index in 0..crate::operation_log::MAX_OPERATIONS {
            let mut approved = selection(
                &plans[index / MAX_NODES],
                &format!("n{}", index % MAX_NODES),
            );
            approved.context = context.clone();
            let before = fs::read(&file).unwrap();
            let operations = fs::read(&ledger).ok();
            if let Err(error) = store.dispatch_handoff(
                Some(approved.clone()),
                &context,
                ("proposal-a", "digest-a"),
                "Run the test",
                binding.clone(),
                &mut log,
            ) {
                assert_eq!(error, "plan_store_full");
                assert_eq!(fs::read(&file).unwrap(), before);
                assert_eq!(fs::read(&ledger).ok(), operations);
                store.select(&approved, &log).unwrap();
                let retire = plans.last().unwrap();
                let digest = store.retirement_digest(retire, &context, &log).unwrap();
                store.retire(retire, &context, &digest, &mut log).unwrap();
                store
                    .dispatch_handoff(
                        Some(approved),
                        &context,
                        ("proposal-a", "digest-a"),
                        "Run the test",
                        binding,
                        &mut log,
                    )
                    .unwrap();
                fs::remove_dir_all(path).unwrap();
                return;
            }
        }
        panic!("the fixture never reached the plan book's byte limit");
    }

    #[test]
    fn only_exact_verified_bound_receipt_unlocks_dependency() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        assert_eq!(state(&store, &id, "build", &log), "ready");
        assert!(store.select(&selection(&id, "test"), &log).is_err());
        let (operation, goal) = store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log,
            )
            .unwrap();
        assert_eq!(
            goal,
            "Plan role: coding\nPlan task: Build\n\nReviewed proposal:\nBuild"
        );
        assert_eq!(
            log.get(&operation).unwrap().args_digest,
            format!("sha256:{:x}", Sha256::digest(goal.as_bytes()))
        );
        assert_eq!(state(&store, &id, "build", &log), "in_flight");
        assert!(log
            .report(&operation, "other-host", State::Succeeded, None, None, None)
            .is_err());
        log.report(
            &operation,
            "host-a",
            State::Running,
            None,
            Some("task-a"),
            None,
        )
        .unwrap();
        let receipt = Receipt {
            executor: "host-a".into(),
            reference: "task-a".into(),
            verified: true,
        };
        log.report(
            &operation,
            "host-a",
            State::Succeeded,
            Some(receipt),
            Some("task-a"),
            Some((AgentTaskState::Completed, AgentValidation::Passed)),
        )
        .unwrap();
        assert_eq!(state(&store, &id, "build", &log), "completed");
        assert_eq!(state(&store, &id, "test", &log), "ready");
        drop(store);
        drop(log);
        let mut reopened = Store::open(&path);
        let mut log = Log::open(&path);
        assert_eq!(state(&reopened, &id, "test", &log), "ready");
        assert!(reopened
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log
            )
            .is_err());
        let (verification, goal) = reopened
            .dispatch_handoff(
                Some(selection(&id, "test")),
                &context(),
                ("proposal-a", "digest-a"),
                "Verify the build",
                binding(),
                &mut log,
            )
            .unwrap();
        let (summary, authored) = goal
            .strip_prefix("Verified plan prerequisites\n")
            .unwrap()
            .split_once("\n\n")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(summary).unwrap(),
            serde_json::json!([{
                "node_id": "build", "operation_id": operation, "task_id": "task-a",
                "executor": "host-a", "report_revision": 2,
            }])
        );
        assert_eq!(
            authored,
            "Plan role: testing\nPlan task: Test\n\nReviewed proposal:\nVerify the build"
        );
        assert_eq!(
            log.get(&verification).unwrap().args_digest,
            format!("sha256:{}", sha256(goal.as_bytes()))
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn prerequisite_context_respects_the_existing_goal_budget() {
        let plan = graph(plan()).unwrap();
        let dependent = &plan.tasks()[1];
        let nodes = [PlanNodeView {
            node_id: "build".into(),
            operation_id: Some("op-a".repeat(20)),
            state: "completed".into(),
            proof: Some(PlanOperationProof {
                origin: context(),
                task_id: Some("task-a".into()),
                owner_state: "succeeded".into(),
                report_revision: 2,
                receipt: Some(PlanReceiptView {
                    executor: "host-a".into(),
                    reference: "task-a".into(),
                    verified: true,
                }),
            }),
        }];
        let authored = "a".repeat(MAX_HANDOFF_GOAL - 128);
        let goal = with_prerequisites(authored.clone(), dependent, &nodes).unwrap();
        let (summary, suffix) = goal
            .strip_prefix("Verified plan prerequisites\n")
            .unwrap()
            .split_once("\n\n")
            .unwrap();
        let parsed = serde_json::from_str::<serde_json::Value>(summary).unwrap();
        let full = with_prerequisites(String::new(), dependent, &nodes).unwrap();
        let full_receipts = full
            .strip_prefix("Verified plan prerequisites\n")
            .unwrap()
            .strip_suffix("\n\n")
            .unwrap();
        assert_eq!(parsed["count"], 1);
        assert_eq!(parsed["sha256"], sha256(full_receipts.as_bytes()));
        assert_eq!(suffix, authored);
        assert!(goal.len() <= MAX_HANDOFF_GOAL);

        let at_limit = "a".repeat(MAX_HANDOFF_GOAL);
        assert_eq!(
            with_prerequisites(at_limit.clone(), dependent, &nodes),
            Ok(at_limit)
        );
    }

    #[test]
    fn repair_proof_pages_pin_all_attempts_and_absence_across_page_boundaries() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let context = context();
        let tasks: Vec<_> = (0..9).map(|n| serde_json::json!({
            "id": format!("verify{n}"), "role": "testing", "description": "Verify the build", "dependencies": []
        })).collect();
        let plan = store
            .create(
                &context,
                &serde_json::json!({"schema_version":1,"tasks":tasks}).to_string(),
            )
            .unwrap();
        let (operation, _) = store
            .dispatch_handoff(
                Some(selection(&plan, "verify8")),
                &context,
                ("proposal-a", "digest-a"),
                "Verify",
                binding(),
                &mut log,
            )
            .unwrap();
        log.report(
            &operation,
            "host-a",
            State::Running,
            None,
            Some("verify-task"),
            None,
        )
        .unwrap();
        let (graph, nodes) = store.view(&plan, &context, &log).unwrap();
        let digest = evidence_digest(
            &plan,
            &context,
            &graph,
            &nodes,
            store.control_revision(&plan, &context).unwrap(),
        );
        let book = fs::read(path.join("plans.json")).unwrap();
        let empty = store
            .repair_proof_page(&plan, &context, &digest, 0, None, &log)
            .unwrap();
        assert_eq!(empty.nodes.len(), 8);
        assert_eq!(empty.next_offset, Some(8));
        assert!(empty.repair_failures.is_empty());
        let mut receipt = crate::shell_validation::Receipt {
            schema_version: 1,
            origin_operation_id: operation.clone(),
            validation_operation_id: "11111111-1111-4111-8111-111111111111".into(),
            run_id: "validation-22222222-2222-4222-8222-222222222222".into(),
            validation_attempt: 1,
            started_at_ms: 100,
            completed_at_ms: 110,
            duration_ms: 10,
            exit_code: 7,
        };
        let candidate = log
            .inspection_candidates(|_| true)
            .0
            .into_iter()
            .next()
            .unwrap();
        log.record_shell_validation(&candidate, receipt.clone(), None)
            .unwrap();
        assert!(matches!(
            store.repair_proof_page(
                &plan,
                &context,
                &digest,
                8,
                Some(&empty.repair_snapshot),
                &log
            ),
            Err("plan_repair_evidence_stale")
        ));
        let first = store
            .repair_proof_page(&plan, &context, &digest, 0, None, &log)
            .unwrap();
        assert!(
            first.repair_failures.is_empty(),
            "failure is only on the second page"
        );
        let second = store
            .repair_proof_page(
                &plan,
                &context,
                &digest,
                8,
                Some(&first.repair_snapshot),
                &log,
            )
            .unwrap();
        assert_eq!(second.nodes.len(), 1);
        assert_eq!(second.next_offset, None);
        assert_eq!(second.repair_snapshot, first.repair_snapshot);
        assert_eq!(second.repair_failures.len(), 1);
        let failure = &second.repair_failures[0];
        assert_eq!(failure.node_id, "verify8");
        assert_eq!(failure.operation_id, operation);
        assert_eq!(failure.validation_attempt, 1);
        assert_eq!(failure.exit_code, 7);
        assert_eq!(
            failure.repair_digest,
            store
                .repair_preview(&plan, "verify8", &context, &log)
                .unwrap()
                .stamp
                .digest
        );
        let original_log = fs::read(path.join("operations.json")).unwrap();
        for (offset, snapshot) in [
            (0, Some(first.repair_snapshot.as_str())),
            (8, None),
            (1, None),
            (8, Some("bad")),
            (32, Some(first.repair_snapshot.as_str())),
        ] {
            assert!(matches!(
                store.repair_proof_page(&plan, &context, &digest, offset, snapshot, &log),
                Err("invalid_plan_proof_cursor")
            ));
        }
        assert_eq!(
            original_log,
            fs::read(path.join("operations.json")).unwrap()
        );
        receipt.validation_attempt = 2;
        receipt.validation_operation_id = "33333333-3333-4333-8333-333333333333".into();
        receipt.run_id = "validation-44444444-4444-4444-8444-444444444444".into();
        log.record_shell_validation(&candidate, receipt.clone(), None)
            .unwrap();
        assert!(matches!(
            store.repair_proof_page(
                &plan,
                &context,
                &digest,
                8,
                Some(&first.repair_snapshot),
                &log
            ),
            Err("plan_repair_evidence_stale")
        ));
        let changed = store
            .repair_proof_page(&plan, &context, &digest, 0, None, &log)
            .unwrap();
        assert_ne!(changed.repair_snapshot, first.repair_snapshot);
        receipt.validation_attempt = 3;
        receipt.validation_operation_id = "55555555-5555-4555-8555-555555555555".into();
        receipt.run_id = "validation-66666666-6666-4666-8666-666666666666".into();
        receipt.exit_code = 0;
        log.record_shell_validation(&candidate, receipt, None)
            .unwrap();
        assert!(matches!(
            store.repair_proof_page(
                &plan,
                &context,
                &digest,
                8,
                Some(&changed.repair_snapshot),
                &log
            ),
            Err("plan_repair_evidence_stale")
        ));
        let passed = store
            .repair_proof_page(&plan, &context, &digest, 0, None, &log)
            .unwrap();
        let tail = store
            .repair_proof_page(
                &plan,
                &context,
                &digest,
                8,
                Some(&passed.repair_snapshot),
                &log,
            )
            .unwrap();
        assert!(tail.repair_failures.is_empty());
        assert_eq!(
            passed.repair_snapshot, empty.repair_snapshot,
            "same current absence is canonical"
        );
        assert_eq!(book, fs::read(path.join("plans.json")).unwrap());
        assert_eq!(log.get(&operation).unwrap().state, State::Running);
        assert!(log.get(&operation).unwrap().receipt.is_none());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn repair_review_tracks_the_latest_authenticated_attempt_without_settling_it() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let context = context();
        let graph = r#"{"schema_version":1,"tasks":[{"id":"verify","role":"testing","description":"Verify the build","dependencies":[]}]} "#;
        let plan = store.create(&context, graph).unwrap();
        let (operation, _) = store
            .dispatch_handoff(
                Some(selection(&plan, "verify")),
                &context,
                ("proposal-a", "digest-a"),
                "Verify",
                binding(),
                &mut log,
            )
            .unwrap();
        log.report(
            &operation,
            "host-a",
            State::Running,
            None,
            Some("verify-task"),
            None,
        )
        .unwrap();
        assert!(matches!(
            store.repair_preview(&plan, "verify", &context, &log),
            Err("plan_repair_unavailable")
        ));

        let mut receipt = crate::shell_validation::Receipt {
            schema_version: 1,
            origin_operation_id: operation.clone(),
            validation_operation_id: "11111111-1111-4111-8111-111111111111".into(),
            run_id: "validation-22222222-2222-4222-8222-222222222222".into(),
            validation_attempt: 1,
            started_at_ms: 100,
            completed_at_ms: 110,
            duration_ms: 10,
            exit_code: 7,
        };
        let candidate = log
            .inspection_candidates(|_| true)
            .0
            .into_iter()
            .next()
            .unwrap();
        log.record_shell_validation(&candidate, receipt.clone(), None)
            .unwrap();
        let original_book = fs::read(path.join("plans.json")).unwrap();
        let original_log = fs::read(path.join("operations.json")).unwrap();
        let first = store
            .repair_preview(&plan, "verify", &context, &log)
            .unwrap();
        let evidence = first.goal.lines().nth(1).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(evidence).unwrap(),
            serde_json::json!({
                "node_id": "verify", "operation_id": operation,
                "task_id": "verify-task",
                "validation_operation_id": receipt.validation_operation_id,
                "run_id": receipt.run_id,
                "validation_attempt": 1, "exit_code": 7,
            })
        );
        assert_eq!(original_book, fs::read(path.join("plans.json")).unwrap());
        assert_eq!(
            original_log,
            fs::read(path.join("operations.json")).unwrap()
        );
        assert!(store.repair_is_current(&first.stamp, &context, &log));
        assert_eq!(first.origin.source_operation_id, operation);
        assert_eq!(first.origin.source_task_id, "verify-task");
        assert_eq!(first.origin.source_context, context);
        assert_eq!(first.origin.shell_validation, receipt);

        let compilation =
            crate::shell_validation::tests::finding(&receipt, FindingKind::CompilationFailed);
        assert!(log
            .record_shell_validation(&candidate, receipt.clone(), Some(compilation))
            .unwrap());
        let enriched = store
            .repair_preview(&plan, "verify", &context, &log)
            .unwrap();
        let enriched_evidence: serde_json::Value =
            serde_json::from_str(enriched.goal.lines().nth(1).unwrap()).unwrap();
        assert_eq!(
            enriched_evidence["validation_finding"],
            serde_json::json!({"kind":"compilation_failed","count":2})
        );
        assert_eq!(first.plan_digest, enriched.plan_digest);
        assert!(!store.repair_is_current(&first.stamp, &context, &log));
        assert!(store.repair_is_current(&enriched.stamp, &context, &log));
        assert_eq!(
            store.repair_origin_if_current(&enriched.stamp, &context, &log),
            Some(enriched.origin.clone())
        );
        assert!(!log
            .record_shell_validation(&candidate, receipt.clone(), None)
            .unwrap());
        assert!(store.repair_is_current(&enriched.stamp, &context, &log));

        receipt.validation_attempt = 2;
        receipt.validation_operation_id = "33333333-3333-4333-8333-333333333333".into();
        receipt.run_id = "validation-44444444-4444-4444-8444-444444444444".into();
        log.record_shell_validation(&candidate, receipt.clone(), None)
            .unwrap();
        let second = store
            .repair_preview(&plan, "verify", &context, &log)
            .unwrap();
        assert_eq!(first.plan_digest, second.plan_digest);
        assert!(!store.repair_is_current(&first.stamp, &context, &log));
        assert!(!store.repair_is_current(&enriched.stamp, &context, &log));
        let second_evidence: serde_json::Value =
            serde_json::from_str(second.goal.lines().nth(1).unwrap()).unwrap();
        assert!(second_evidence.get("validation_finding").is_none());
        assert!(store.repair_is_current(&second.stamp, &context, &log));
        assert!(!store.repair_is_current(
            &second.stamp,
            &ContextRef {
                revision: context.revision + 1,
                ..context.clone()
            },
            &log
        ));

        receipt.validation_attempt = 3;
        receipt.validation_operation_id = "55555555-5555-4555-8555-555555555555".into();
        receipt.run_id = "validation-66666666-6666-4666-8666-666666666666".into();
        receipt.exit_code = 0;
        log.record_shell_validation(&candidate, receipt.clone(), None)
            .unwrap();
        assert!(!store.repair_is_current(&second.stamp, &context, &log));
        assert!(matches!(
            store.repair_preview(&plan, "verify", &context, &log),
            Err("plan_repair_unavailable")
        ));

        receipt.validation_attempt = 4;
        receipt.validation_operation_id = "77777777-7777-4777-8777-777777777777".into();
        receipt.run_id = "validation-88888888-8888-4888-8888-888888888888".into();
        receipt.exit_code = 101;
        let regression =
            crate::shell_validation::tests::finding(&receipt, FindingKind::TestRegression);
        log.record_shell_validation(&candidate, receipt, Some(regression))
            .unwrap();
        let regressed = store
            .repair_preview(&plan, "verify", &context, &log)
            .unwrap();
        let regression_evidence: serde_json::Value =
            serde_json::from_str(regressed.goal.lines().nth(1).unwrap()).unwrap();
        assert_eq!(
            regression_evidence["validation_finding"],
            serde_json::json!({"kind":"test_regression","count":2,"baseline_attempt":3})
        );
        assert_eq!(second.plan_digest, regressed.plan_digest);
        assert!(!store.repair_is_current(&second.stamp, &context, &log));
        assert!(store.repair_is_current(&regressed.stamp, &context, &log));
        assert_eq!(state(&store, &plan, "verify", &log), "in_flight");
        assert!(log.get(&operation).unwrap().receipt.is_none());
        assert_eq!(original_book, fs::read(path.join("plans.json")).unwrap());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn crash_unknown_and_failed_operations_never_reschedule_or_unlock() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        let (operation, _) = store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log,
            )
            .unwrap();
        drop(log);
        let mut log = Log::open(&path);
        assert_eq!(state(&store, &id, "build", &log), "unknown");
        assert_eq!(state(&store, &id, "test", &log), "blocked");
        assert!(store.select(&selection(&id, "build"), &log).is_err());
        log.report(
            &operation,
            "host-a",
            State::Failed,
            Some(Receipt {
                executor: "host-a".into(),
                reference: "task-a".into(),
                verified: false,
            }),
            Some("task-a"),
            None,
        )
        .unwrap();
        assert_eq!(state(&store, &id, "build", &log), "failed");
        assert_eq!(state(&store, &id, "test", &log), "blocked");
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn scope_stale_context_and_failed_persistence_refuse_dispatch() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::memory();
        let id = store.create(&context(), plan()).unwrap();
        let mut wrong = context();
        wrong.project_id = Some("other".into());
        assert!(store.view(&id, &wrong, &log).is_err());
        let mut stale = context();
        stale.revision += 1;
        assert!(store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &stale,
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log
            )
            .is_err());
        let mut wrong_binding = binding();
        wrong_binding.origin_revision = Some(8);
        assert!(store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                wrong_binding,
                &mut log
            )
            .is_err());
        fs::create_dir(path.join("plans.next")).unwrap();
        assert!(store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log
            )
            .is_err());
        assert!(store.view(&id, &context(), &log).is_err());
        let restored = Store::open(&path);
        assert_eq!(state(&restored, &id, "build", &log), "ready");
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn terminal_owner_proof_survives_general_history_retirement_and_restart() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        let (operation, _) = store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log,
            )
            .unwrap();
        log.report(
            &operation,
            "host-a",
            State::Running,
            None,
            Some("task-a"),
            None,
        )
        .unwrap();
        let receipt = Receipt {
            executor: "host-a".into(),
            reference: "task-a".into(),
            verified: true,
        };
        log.report(
            &operation,
            "host-a",
            State::Succeeded,
            Some(receipt.clone()),
            Some("task-a"),
            Some((AgentTaskState::Completed, AgentValidation::Passed)),
        )
        .unwrap();
        // Existing plans and schema-2 owner ledgers predate proof retention.
        // Startup must pin those exact associations before history pruning.
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("operations.json")).unwrap()).unwrap();
        legacy["schema"] = serde_json::json!(2);
        legacy.as_object_mut().unwrap().remove("retained");
        legacy.as_object_mut().unwrap().remove("plan_pins");
        legacy["records"][0]["binding"]
            .as_object_mut()
            .unwrap()
            .remove("terminal_detail");
        fs::write(
            path.join("operations.json"),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
        drop(log);
        let mut log = Log::open(&path);
        store.retain_existing_operations(&mut log).unwrap();
        for _ in 0..(crate::operation_log::MAX_OPERATIONS * 2) {
            let other = log.dispatch("list_goals", "{}").unwrap();
            log.settle(&other, true, "fixture-local-call");
        }
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("operations.json")).unwrap()).unwrap();
        assert_eq!(
            raw["records"].as_array().unwrap().len(),
            crate::operation_log::MAX_OPERATIONS
        );
        assert_eq!(raw["retained"].as_object().unwrap().len(), 1);
        assert_eq!(state(&store, &id, "test", &log), "ready");
        drop(log);
        let mut log = Log::open(&path);
        let mut store = Store::open(&path);
        store.retain_existing_operations(&mut log).unwrap();
        assert_eq!(state(&store, &id, "build", &log), "completed");
        assert_eq!(state(&store, &id, "test", &log), "ready");
        assert!(log
            .report(
                &operation,
                "host-a",
                State::Succeeded,
                Some(receipt.clone()),
                Some("task-a"),
                Some((AgentTaskState::Completed, AgentValidation::Passed))
            )
            .unwrap()
            .is_none());
        let mut wrong = receipt;
        wrong.reference = "different-task".into();
        assert!(log
            .report(
                &operation,
                "host-a",
                State::Succeeded,
                Some(wrong),
                Some("task-a"),
                None
            )
            .is_err());
        let mut corrupt = raw;
        corrupt["retained"][&operation]["binding"]["created"] = serde_json::json!("different-task");
        fs::write(
            path.join("operations.json"),
            serde_json::to_vec(&corrupt).unwrap(),
        )
        .unwrap();
        let log = Log::open(&path);
        assert_eq!(state(&store, &id, "build", &log), "unknown");
        assert_eq!(state(&store, &id, "test", &log), "blocked");
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn retirement_reuses_plan_slots_only_after_exact_current_review() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let ids: Vec<_> = (0..MAX_PLANS)
            .map(|_| store.create(&context(), plan()).unwrap())
            .collect();
        assert_eq!(store.create(&context(), plan()), Err("plan_store_full"));
        let digest = store.retirement_digest(&ids[0], &context(), &log).unwrap();
        assert_eq!(
            store.retire(&ids[0], &context(), &"0".repeat(64), &mut log),
            Err("plan_retirement_stale")
        );
        let mut changed_context = context();
        changed_context.revision += 1;
        assert_eq!(
            store.retire(&ids[0], &changed_context, &digest, &mut log),
            Err("plan_retirement_stale")
        );
        store
            .retire(&ids[0], &context(), &digest, &mut log)
            .unwrap();
        assert!(store.view(&ids[0], &context(), &log).is_err());
        store.create(&context(), plan()).unwrap();
        let mut reopened = Store::open(&path);
        reopened.retain_existing_operations(&mut log).unwrap();
        assert_eq!(reopened.create(&context(), plan()), Err("plan_store_full"));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn retirement_refuses_live_unknown_and_changed_owner_evidence() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        let unstarted_digest = store.retirement_digest(&id, &context(), &log).unwrap();
        let (op, _) = store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log,
            )
            .unwrap();
        assert_eq!(
            store.retire(&id, &context(), &unstarted_digest, &mut log),
            Err("plan_retirement_unresolved")
        );
        drop(log);
        let mut log = Log::open(&path);
        assert_eq!(
            store.retirement_digest(&id, &context(), &log),
            Err("plan_retirement_unresolved")
        );
        assert_eq!(state(&store, &id, "build", &log), "unknown");
        log.report(&op, "host-a", State::Cancelled, None, None, None)
            .unwrap();
        let digest = store.retirement_digest(&id, &context(), &log).unwrap();
        store.retire(&id, &context(), &digest, &mut log).unwrap();
        assert!(
            log.get(&op).is_some(),
            "retirement keeps ordinary owner history"
        );
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("operations.json")).unwrap()).unwrap();
        assert!(raw["plan_pins"].as_array().unwrap().is_empty());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn durable_retirement_recovery_completes_before_or_after_proof_release() {
        for released in [false, true] {
            let path = directory();
            let mut store = Store::open(&path);
            let mut log = Log::open(&path);
            let id = store.create(&context(), plan()).unwrap();
            let (op, _) = store
                .dispatch_handoff(
                    Some(selection(&id, "build")),
                    &context(),
                    ("proposal-a", "digest-a"),
                    "Build",
                    binding(),
                    &mut log,
                )
                .unwrap();
            log.report(&op, "host-a", State::Cancelled, None, None, None)
                .unwrap();
            for _ in 0..crate::operation_log::MAX_OPERATIONS {
                let other = log.dispatch("list_goals", "{}").unwrap();
                log.settle(&other, true, "fixture");
            }
            let proofs = store.retirement_proofs(&id, &context(), &log).unwrap();
            let mut next = store.book.clone().unwrap();
            let saved = next.plans.remove(&id).unwrap();
            next.retirements.insert(
                id.clone(),
                Retirement {
                    origin: saved.origin,
                    proofs: proofs.clone(),
                },
            );
            store.persist(next).unwrap();
            if released {
                log.release_plan_proofs(&proofs).unwrap();
            }
            drop(log);
            drop(store);
            let mut log = Log::open(&path);
            let mut store = Store::open(&path);
            store.retain_existing_operations(&mut log).unwrap();
            assert!(store.view(&id, &context(), &log).is_err());
            assert!(store.book.as_ref().unwrap().retirements.is_empty());
            assert!(
                log.get(&op).is_none(),
                "only retired archived proof is released"
            );
            store.create(&context(), plan()).unwrap();
            fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn retirement_recovery_keeps_unresolved_owner_evidence() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        let (op, _) = store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log,
            )
            .unwrap();
        let mut next = store.book.clone().unwrap();
        let saved = next.plans.remove(&id).unwrap();
        next.retirements.insert(
            id,
            Retirement {
                origin: saved.origin,
                proofs: vec![(op.clone(), context(), "0".repeat(64))],
            },
        );
        store.persist(next).unwrap();
        drop(log);
        drop(store);
        let mut log = Log::open(&path);
        let mut store = Store::open(&path);
        assert_eq!(
            store.retain_existing_operations(&mut log),
            Err("plan_retirement_unresolved")
        );
        assert_eq!(log.get(&op).unwrap().state, State::Unknown);
        assert!(store.book.is_none());
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(path.join("operations.json")).unwrap()).unwrap();
        assert!(raw["plan_pins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == &op));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn catalog_is_bounded_readonly_metadata_for_the_exact_saved_scope() {
        let path = directory();
        let mut store = Store::open(&path);
        let log = Log::open(&path);
        let graph = serde_json::json!({"schema_version":1,"tasks":[{"id":"one","role":"coding",
            "description":"中".repeat(1000),"dependencies":[]}]})
        .to_string();
        let id = store.create(&context(), &graph).unwrap();
        let before = fs::read(path.join("plans.json")).unwrap();
        let catalog = store.catalog(&context(), &log).unwrap();
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].plan_id, id);
        assert_eq!(catalog[0].label.chars().count(), 120);
        assert!(catalog[0].label.len() <= 480);
        assert_eq!(catalog[0].state, "unstarted");
        assert_eq!(catalog[0].counts.as_ref().unwrap().ready, 1);
        assert!(catalog[0].retirable);
        let mut other = context();
        other.host_id = "other".into();
        assert!(store.catalog(&other, &log).unwrap().is_empty());
        other = context();
        other.pane_id = "other".into();
        assert!(store.catalog(&other, &log).unwrap().is_empty());
        other = context();
        other.project_id = Some("other".into());
        assert!(store.catalog(&other, &log).unwrap().is_empty());
        assert_eq!(fs::read(path.join("plans.json")).unwrap(), before);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn control_transfer_keeps_origin_and_rejects_old_owner_epochs_after_return() {
        let path = directory();
        let mut store = Store::open(&path);
        let log = Log::open(&path);
        let original = context();
        let id = store.create(&original, plan()).unwrap();
        let (graph, nodes) = store.view(&id, &original, &log).unwrap();
        let first = evidence_digest(&id, &original, &graph, &nodes, 0);
        let mut receiver = original.clone();
        receiver.host_id = "receiver".into();
        receiver.pane_id = "receiver-pane".into();
        store
            .transfer_control(&id, &original, &receiver, 0, &first, &log)
            .unwrap();
        assert!(store.view(&id, &original, &log).is_err());
        let catalog = store.catalog(&receiver, &log).unwrap();
        assert_eq!(catalog[0].origin, original);
        assert_eq!(catalog[0].control.as_ref(), Some(&receiver));
        let (graph, nodes) = store.view(&id, &receiver, &log).unwrap();
        let back = evidence_digest(&id, &receiver, &graph, &nodes, 1);
        store
            .transfer_control(&id, &receiver, &original, 1, &back, &log)
            .unwrap();
        assert_eq!(store.control_revision(&id, &original).unwrap(), 2);
        assert_eq!(
            store.transfer_control(&id, &original, &receiver, 0, &first, &log),
            Err("plan_transfer_stale")
        );
        drop(store);
        let store = Store::open(&path);
        assert_eq!(store.control_revision(&id, &original).unwrap(), 2);
        assert_eq!(store.catalog(&original, &log).unwrap()[0].origin, original);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn malformed_graph_or_store_is_rejected() {
        let path = directory();
        let mut store = Store::open(&path);
        assert!(store
            .create(
                &context(),
                &plan().replace("\"dependencies\":[]", "\"dependencies\":[\"test\"]")
            )
            .is_err());
        fs::write(
            path.join("plans.json"),
            br#"{"schema":1,"schema":1,"plans":{}}"#,
        )
        .unwrap();
        let mut corrupt = Store::open(&path);
        assert!(corrupt.create(&context(), plan()).is_err());
        fs::remove_dir_all(path).unwrap();
    }
    fn legacy_attach(
        store: &mut Store,
        log: &mut Log,
        plan_id: &str,
        node: &str,
        goal: &str,
        succeeded: bool,
    ) -> String {
        let operation = log
            .dispatch_bound("agent.handoff", goal, binding())
            .unwrap();
        let mut next = store.book.clone().unwrap();
        next.plans.get_mut(plan_id).unwrap().bindings.insert(
            node.into(),
            NodeBinding {
                operation_id: operation.clone(),
                context: context(),
            },
        );
        store.persist(next).unwrap();
        log.retain_for_plan(&operation).unwrap();
        if succeeded {
            let task_id = format!("task-{node}");
            log.report(
                &operation,
                "host-a",
                State::Running,
                None,
                Some(&task_id),
                None,
            )
            .unwrap();
            log.report(
                &operation,
                "host-a",
                State::Succeeded,
                Some(Receipt {
                    executor: "host-a".into(),
                    reference: task_id,
                    verified: true,
                }),
                None,
                Some((AgentTaskState::Completed, AgentValidation::Passed)),
            )
            .unwrap();
        }
        operation
    }
    fn legacy_raw(store: &Store, log: &Log, id: &str, node: &str) -> String {
        let (json, nodes) = store.view(id, &context(), log).unwrap();
        let plan = graph(&json).unwrap();
        let task = plan
            .tasks()
            .iter()
            .find(|task| task.id().as_str() == node)
            .unwrap();
        with_prerequisites(node_handoff_body(task, None), task, &nodes).unwrap()
    }
    #[test]
    fn legacy_prepared_exact_snapshot_marks_root_and_successor_then_masks_only_their_credit() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let json = r#"{"schema_version":1,"tasks":[{"id":"build","role":"coding","description":"Build","dependencies":[]},{"id":"test","role":"testing","description":"Test","dependencies":["build"]},{"id":"independent","role":"research","description":"Independent","dependencies":[]}]}"#;
        let id = store.create(&context(), json).unwrap();
        let first_goal = legacy_raw(&store, &log, &id, "build");
        let first = legacy_attach(&mut store, &mut log, &id, "build", &first_goal, true);
        let next_goal = legacy_raw(&store, &log, &id, "test");
        let second = legacy_attach(&mut store, &mut log, &id, "test", &next_goal, true);
        let audit = [
            log.get(&first).unwrap().clone(),
            log.get(&second).unwrap().clone(),
        ];
        let plan_bytes = fs::read(path.join("plans.json")).unwrap();
        assert_eq!(store.recover_legacy_prepared_goals(&mut log).unwrap(), 2);
        assert_eq!(fs::read(path.join("plans.json")).unwrap(), plan_bytes);
        assert_eq!(log.get(&first).unwrap(), &audit[0]);
        assert_eq!(log.get(&second).unwrap(), &audit[1]);
        assert_eq!(store.recover_legacy_prepared_goals(&mut log).unwrap(), 0);
        let (_, nodes) = store.view(&id, &context(), &log).unwrap();
        for name in ["build", "test"] {
            let node = nodes.iter().find(|node| node.node_id == name).unwrap();
            assert_eq!(node.state, "unknown");
            assert!(node.operation_id.is_some());
            assert!(
                !node
                    .proof
                    .as_ref()
                    .unwrap()
                    .receipt
                    .as_ref()
                    .unwrap()
                    .verified
            );
        }
        assert_eq!(
            nodes
                .iter()
                .find(|node| node.node_id == "independent")
                .unwrap()
                .state,
            "ready"
        );
        assert!(store.retirement_digest(&id, &context(), &log).is_err());
        assert!(store.repair_preview(&id, "test", &context(), &log).is_err());
        fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn legacy_prepared_raw_whitespace_uses_whole_historical_prefix_before_normalization() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let header = "Plan role: testing\nPlan task: ";
        let description =
            "x".repeat(MAX_HANDOFF_GOAL - 130 - header.len() - 200) + &" ".repeat(199) + "\u{3000}";
        // Full-width whitespace has three UTF-8 bytes; keep the same byte budget.
        let description = description.replacen("xx", "", 1);
        let json = serde_json::json!({"schema_version":1,"tasks":[
            {"id":"build","role":"coding","description":"Build","dependencies":[]},
            {"id":"test","role":"testing","description":description,"dependencies":["build"]}]})
        .to_string();
        let id = store.create(&context(), &json).unwrap();
        let root_goal = legacy_raw(&store, &log, &id, "build");
        let root_operation = legacy_attach(&mut store, &mut log, &id, "build", &root_goal, true);
        let raw = legacy_raw(&store, &log, &id, "test");
        assert!(raw.starts_with("Verified plan prerequisites\n{"));
        let (plan_json, nodes) = store.view(&id, &context(), &log).unwrap();
        let today = node_handoff_draft(&plan_json, &nodes, "test", None)
            .unwrap()
            .1;
        assert!(today.starts_with("Verified plan prerequisites\n["));
        assert_ne!(raw.trim(), today);
        let operation = legacy_attach(&mut store, &mut log, &id, "test", &raw, false);
        let args = log.get(&operation).unwrap().args_digest.clone();
        assert_eq!(store.recover_legacy_prepared_goals(&mut log).unwrap(), 2);
        assert_eq!(log.get(&operation).unwrap().args_digest, args);
        assert_eq!(
            log.binding(&operation).unwrap().legacy_prepared_goal_digest,
            Some(format!("sha256:{}", sha256(raw.trim().as_bytes())))
        );
        assert_eq!(
            state(&store, &id, "test", &log),
            "unknown",
            "its historical parent is not yet attested"
        );
        let candidate = log
            .inspection_candidates(|_| true)
            .0
            .into_iter()
            .find(|candidate| candidate.operation_id == root_operation)
            .unwrap();
        assert!(
            log.observe_prepared_goal(
                &candidate,
                "task-build",
                &format!("sha256:{}", sha256(root_goal.trim().as_bytes()))
            )
            .unwrap()
            .1
        );
        assert_eq!(
            state(&store, &id, "test", &log),
            "in_flight",
            "a pending successor retains its live state once its parent is attested"
        );
        fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn legacy_prepared_mismatch_and_ordinary_model_footer_do_not_become_private_preparations() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        let (json, nodes) = store.view(&id, &context(), &log).unwrap();
        let ordinary = node_handoff_draft(
            &json,
            &nodes,
            "build",
            Some("Keep the editable reviewed model goal"),
        )
        .unwrap()
        .1;
        let operation = legacy_attach(&mut store, &mut log, &id, "build", &ordinary, true);
        assert_eq!(store.recover_legacy_prepared_goals(&mut log).unwrap(), 0);
        assert!(!log.binding(&operation).unwrap().prepared_goal_required);
        assert_eq!(state(&store, &id, "build", &log), "completed");
        let modern_id = store.create(&context(), r#"{"schema_version":1,"tasks":[{"id":"strict","role":"coding","description":"Strict   ","dependencies":[]}]}"#).unwrap();
        let mut modern = binding();
        modern.prepared_goal_required = true;
        let raw = "Plan role: coding\nPlan task: Strict   ";
        let modern_op = log.dispatch_bound("agent.handoff", raw, modern).unwrap();
        let mut next = store.book.clone().unwrap();
        next.plans.get_mut(&modern_id).unwrap().bindings.insert(
            "strict".into(),
            NodeBinding {
                operation_id: modern_op.clone(),
                context: context(),
            },
        );
        store.persist(next).unwrap();
        log.retain_for_plan(&modern_op).unwrap();
        assert_eq!(store.recover_legacy_prepared_goals(&mut log).unwrap(), 0);
        assert!(log
            .binding(&modern_op)
            .unwrap()
            .legacy_prepared_goal_digest
            .is_none());
        fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn legacy_prepared_changed_predecessor_revision_is_not_guessed_and_descendants_stay_bound() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        let root_goal = legacy_raw(&store, &log, &id, "build");
        let first = legacy_attach(&mut store, &mut log, &id, "build", &root_goal, true);
        let child_goal = legacy_raw(&store, &log, &id, "test");
        let second = legacy_attach(&mut store, &mut log, &id, "test", &child_goal, true);
        let op_path = path.join("operations.json");
        let mut stored: serde_json::Value =
            serde_json::from_slice(&fs::read(&op_path).unwrap()).unwrap();
        let row = stored["records"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|row| row["op"]["operation_id"] == first)
            .unwrap();
        let revision = row["binding"]["reports"].as_u64().unwrap();
        row["binding"]["reports"] = (revision + 1).into();
        fs::write(&op_path, serde_json::to_vec(&stored).unwrap()).unwrap();
        let mut log = Log::open(&path);
        assert!(!log.failed());
        assert_eq!(store.recover_legacy_prepared_goals(&mut log).unwrap(), 1);
        assert!(
            !log.binding(&second).unwrap().prepared_goal_required,
            "no brute-force historical report revisions"
        );
        let (_, nodes) = store.view(&id, &context(), &log).unwrap();
        let child = nodes.iter().find(|node| node.node_id == "test").unwrap();
        assert_eq!(child.state, "unknown");
        assert_eq!(child.operation_id.as_deref(), Some(second.as_str()));
        assert!(
            !child
                .proof
                .as_ref()
                .unwrap()
                .receipt
                .as_ref()
                .unwrap()
                .verified
        );
        fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn legacy_prepared_transfer_preserves_origin_and_failed_atomic_upgrade_hides_available_credit()
    {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        let goal = legacy_raw(&store, &log, &id, "build");
        let operation = legacy_attach(&mut store, &mut log, &id, "build", &goal, true);
        let receiver = ContextRef {
            host_id: "receiver".into(),
            pane_id: "receiver-pane".into(),
            ..context()
        };
        transfer_history_plan(&mut store, &id, &context(), &receiver, &log);
        fs::rename(
            path.join("operations.json"),
            path.join("old-operations.json"),
        )
        .unwrap();
        fs::create_dir(path.join("operations.json")).unwrap();
        let before = fs::read(path.join("plans.json")).unwrap();
        assert!(store.recover_legacy_prepared_goals(&mut log).is_err());
        assert!(store.view(&id, &receiver, &log).is_err());
        assert_eq!(fs::read(path.join("plans.json")).unwrap(), before);
        assert_eq!(
            log.get(&operation).unwrap().args_digest,
            format!("sha256:{}", sha256(goal.as_bytes()))
        );
        fs::remove_dir_all(path).unwrap();
    }
}
