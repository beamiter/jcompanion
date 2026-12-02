//! Explicitly reviewed plans projected over the existing durable operation log.
//! Selecting a node never launches work. Only the existing handoff approval
//! path may dispatch, and its node binding is persisted before delivery.
use crate::operation_log::{Binding, Log};
use companion_protocol::{
    strict_json, ContextRef, PlanCatalogEntry, PlanNodeCounts, PlanNodeView, PlanOperationProof,
    PlanReceiptView,
};
use jagent::planning::TaskPlan;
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
const MAX_FILE_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug)]
pub struct Selection {
    pub plan_id: String,
    pub node_id: String,
    pub context: ContextRef,
    pub proposal_id: String,
    pub digest: String,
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
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retirement {
    origin: ContextRef,
    proofs: Vec<(String, ContextRef, String)>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    schema: u32,
    plans: BTreeMap<String, SavedPlan>,
    #[serde(default)]
    retirements: BTreeMap<String, Retirement>,
}

pub struct Store {
    path: PathBuf,
    book: Option<Book>,
}

fn graph(json: &str) -> Result<TaskPlan, &'static str> {
    if json.len() > MAX_PLAN_BYTES {
        return Err("plan_too_large");
    }
    let plan = TaskPlan::from_json(json).map_err(|_| "invalid_plan")?;
    if plan.tasks().is_empty() || plan.tasks().len() > MAX_NODES {
        return Err("plan_task_limit");
    }
    Ok(plan)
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
fn same_scope(a: &ContextRef, b: &ContextRef) -> bool {
    a.host_id == b.host_id && a.pane_id == b.pane_id && a.project_id == b.project_id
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

impl Store {
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("plans.json");
        let book = (|| {
            let file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Book {
                        schema: 2,
                        plans: BTreeMap::new(),
                        retirements: BTreeMap::new(),
                    })
                }
                Err(_) => return Err(()),
            };
            let mut bytes = Vec::new();
            file.take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| ())?;
            if bytes.len() as u64 > MAX_FILE_BYTES {
                return Err(());
            }
            strict_json::parse(&bytes).map_err(|_| ())?;
            let book: Book = serde_json::from_slice(&bytes).map_err(|_| ())?;
            if !matches!(book.schema, 1..=3)
                || book.plans.len() > MAX_PLANS
                || book.retirements.len() > MAX_PLANS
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
                            || (book.schema == 3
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
                            || (book.schema == 3 && same_project(&retired.origin, context)))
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

    fn persist(&mut self, mut next: Book) -> Result<(), &'static str> {
        next.schema =
            if next.schema == 3 || next.plans.values().any(|saved| saved.control.is_some()) {
                3
            } else {
                2
            };
        let result = (|| -> std::io::Result<()> {
            let bytes = serde_json::to_vec(&next).map_err(std::io::Error::other)?;
            if bytes.len() as u64 > MAX_FILE_BYTES {
                return Err(std::io::Error::other("plan_store_full"));
            }
            let temp = self.path.with_extension("next");
            let mut file = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(temp, &self.path)?;
            File::open(self.path.parent().expect("profile directory"))?.sync_all()
        })();
        if result.is_err() {
            self.book = None;
            return Err("plan_store_unavailable");
        }
        self.book = Some(next);
        Ok(())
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
        next.plans.insert(
            id.clone(),
            SavedPlan {
                origin: context.clone(),
                control: None,
                control_revision: 0,
                plan_json: canonical,
                bindings: BTreeMap::new(),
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
            let label = if label.trim().is_empty() {
                format!("Plan with {} tasks", graph.tasks().len())
            } else {
                label
            };
            let mut entry = PlanCatalogEntry {
                plan_id: id.clone(),
                label,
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
                    let mut counts = PlanNodeCounts::default();
                    for node in &nodes {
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
                    entry.state = if counts.unknown > 0 {
                        "unknown"
                    } else if counts.in_flight > 0 {
                        "in_flight"
                    } else if counts.failed > 0 {
                        "failed"
                    } else if counts.cancelled > 0 {
                        "cancelled"
                    } else if counts.completed == entry.node_count {
                        "completed"
                    } else if saved.bindings.is_empty() {
                        "unstarted"
                    } else if counts.ready > 0 {
                        "ready"
                    } else {
                        "blocked"
                    }
                    .into();
                    entry.counts = Some(counts);
                    entry.retirable = self.retirement_digest(id, context, log).is_ok();
                }
                Err(error) => entry.detail = Some(error.into()),
            }
            catalog.push(entry);
        }
        Ok(catalog)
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
                        proof = Some(PlanOperationProof {
                            origin: node_binding.expect("bound operation").context.clone(),
                            task_id: binding.created.clone(),
                            owner_state: format!("{:?}", op.state).to_ascii_lowercase(),
                            report_revision: binding.reports,
                            receipt: op.receipt.as_ref().map(|receipt| PlanReceiptView {
                                executor: receipt.executor.clone(),
                                reference: receipt.reference.clone(),
                                verified: receipt.verified,
                            }),
                        });
                        state = match op.state {
                            companion_cognition::operation::State::Succeeded
                                if op.verified_success()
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
                            | companion_cognition::operation::State::Running => "in_flight",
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
        for id in &completed {
            bound.remove(id);
        }
        let ready = plan
            .ready_tasks(&completed, &bound)
            .map_err(|_| "invalid_plan_projection")?;
        for node in &mut nodes {
            if ready.iter().any(|task| task.id().as_str() == node.node_id) {
                node.state = "ready".into();
            }
        }
        Ok((saved.plan_json.clone(), nodes))
    }

    pub fn control_revision(&self, id: &str, context: &ContextRef) -> Result<u64, &'static str> {
        Ok(self.saved(id, context)?.control_revision)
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
        let next_revision = saved
            .control_revision
            .checked_add(1)
            .ok_or("plan_control_revision_exhausted")?;
        let (graph, nodes) = self.view(id, source, log)?;
        if evidence_digest(id, source, &graph, &nodes, saved.control_revision) != expected_evidence
        {
            return Err("plan_evidence_stale");
        }
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        let saved = next.plans.get_mut(id).ok_or("plan_not_found")?;
        saved.control = Some(receiver.clone());
        saved.control_revision = next_revision;
        self.persist(next)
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

    pub fn select(&self, selection: &Selection, log: &Log) -> Result<(), &'static str> {
        let (_, nodes) = self.view(&selection.plan_id, &selection.context, log)?;
        if !nodes
            .iter()
            .any(|node| node.node_id == selection.node_id && node.state == "ready")
        {
            return Err("plan_node_not_ready");
        }
        Ok(())
    }

    /// Called only after the ordinary proposal identity/digest approval checks.
    /// Persistence precedes delivery. Failure leaves an undelivered operation
    /// for inspection; reopening never dispatches it or rebinds the node.
    pub fn dispatch_handoff(
        &mut self,
        selection: Option<Selection>,
        context: &ContextRef,
        approval: (&str, &str),
        goal: &str,
        binding: Binding,
        log: &mut Log,
    ) -> Result<String, &'static str> {
        let Some(selection) = selection else {
            return log.dispatch_bound("agent.handoff", goal, binding);
        };
        if selection.context != *context {
            return Err("plan_selection_stale");
        }
        if selection.proposal_id != approval.0 || selection.digest != approval.1 {
            return Err("plan_approval_mismatch");
        }
        self.select(&selection, log)?;
        if binding.host_id != context.host_id
            || binding.project_id != context.project_id
            || binding.origin_revision != Some(context.revision)
        {
            return Err("plan_binding_context_mismatch");
        }
        let op = log.dispatch_bound("agent.handoff", goal, binding)?;
        let mut next = self.book.clone().ok_or("plan_store_unavailable")?;
        next.plans
            .get_mut(&selection.plan_id)
            .ok_or("plan_not_found")?
            .bindings
            .insert(
                selection.node_id,
                NodeBinding {
                    operation_id: op.clone(),
                    context: context.clone(),
                },
            );
        self.persist(next)?;
        log.retain_for_plan(&op)?;
        Ok(op)
    }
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

    #[test]
    fn only_exact_verified_bound_receipt_unlocks_dependency() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::memory();
        let id = store.create(&context(), plan()).unwrap();
        assert_eq!(state(&store, &id, "build", &log), "ready");
        assert!(store.select(&selection(&id, "test"), &log).is_err());
        let operation = store
            .dispatch_handoff(
                Some(selection(&id, "build")),
                &context(),
                ("proposal-a", "digest-a"),
                "Build",
                binding(),
                &mut log,
            )
            .unwrap();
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
        let reopened = Store::open(&path);
        assert_eq!(state(&reopened, &id, "test", &log), "ready");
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
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn crash_unknown_and_failed_operations_never_reschedule_or_unlock() {
        let path = directory();
        let mut store = Store::open(&path);
        let mut log = Log::open(&path);
        let id = store.create(&context(), plan()).unwrap();
        let operation = store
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
        let operation = store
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
        let op = store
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
            let op = store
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
        let op = store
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
}
