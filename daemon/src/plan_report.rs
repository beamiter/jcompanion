//! Explicitly sealed reports of accepted plan results. Report files outlive
//! the active plan and the operation proof released by retirement.
use crate::{
    operation_log::Log, plan_runtime, repair_application, repair_history, shell_validation,
};
use companion_client::terminal_safe_json;
use companion_cognition::tools::parse_retained_report_cursor;
use companion_protocol::{
    AgentTaskState, AgentValidation, ContextRef, PlanNodeView, Reply, RetainedPlanReportEntry,
    RETAINED_PLAN_REPORTS_PAGE_SIZE,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_REPORT_BYTES: usize = 512 * 1024;
const PAGE_BYTES: usize = 4096;

pub struct Archive {
    directory: PathBuf,
}

/// The authorization checked for a connection-local page sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScopedReportAccess {
    Transferred(u64),
    Retained((u64, u64)),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ReportReader {
    Operator,
    RetainedHost,
}

struct ReadRequest<'a> {
    plan_id: String,
    context: ContextRef,
    offset: u32,
    report_digest: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub(crate) struct ScopedReportCursor {
    plan_id: String,
    context: ContextRef,
    access: ScopedReportAccess,
    report_digest: String,
}

pub(crate) struct RetainedProcedure {
    pub text: String,
    pub grant: (u64, u64),
}

pub(crate) struct ReportRetentionPreview {
    pub retirement_digest: String,
    pub report_digest: String,
    pub retention_digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    schema_version: u32,
    plan_id: String,
    context: ContextRef,
    plan_json: String,
    evidence_digest: String,
    control_revision: u64,
    nodes: Vec<AcceptedNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    repairs: Vec<repair_history::Record>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    applications: Vec<repair_application::Application>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptedNode {
    node: PlanNodeView,
    shell_validation: Option<shell_validation::Receipt>,
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn report_bytes(report: &Report) -> String {
    terminal_safe_json(&serde_json::to_value(report).expect("typed plan report"))
        // The shared review renderer escapes string contents. Remove only
        // the structural newlines and indentation for the byte-paged format.
        .lines()
        .map(str::trim_start)
        .collect()
}

fn verified_node(node: &PlanNodeView, context: &ContextRef) -> bool {
    node.state == "completed"
        && node
            .operation_id
            .as_deref()
            .is_some_and(companion_protocol::identifier)
        && node.proof.as_ref().is_some_and(|proof| {
            proof.owner_state == "succeeded"
                && proof.origin.project_id == context.project_id
                && (context.project_id.is_some() || same_scope(&proof.origin, context))
                && proof.task_id.as_ref().is_some_and(|task| {
                    proof.receipt.as_ref().is_some_and(|receipt| {
                        receipt.verified
                            && receipt.reference == *task
                            && receipt.executor == proof.origin.host_id
                    })
                })
        })
}

// The journal records approval and observation, never authority to execute again.
// Historical failed evidence need not match the later successful node receipt.
fn verified_repairs(report: &Report) -> bool {
    let mut operations = BTreeSet::new();
    report.repairs.len() <= repair_history::MAX_ENTRIES
        && report.repairs.iter().all(|repair| {
            repair.valid()
                && operations.insert(&repair.operation_id)
                && repair.origin.plan_id == report.plan_id
                && repair.origin.control_revision <= report.control_revision
                && repair.approved_context.project_id == report.context.project_id
                && !report.nodes.iter().any(|accepted| {
                    accepted.node.operation_id.as_ref() == Some(&repair.operation_id)
                })
                && report.nodes.iter().any(|accepted| {
                    accepted.node.node_id == repair.origin.node_id
                        && accepted.node.operation_id.as_ref()
                            == Some(&repair.origin.source_operation_id)
                        && accepted.node.proof.as_ref().is_some_and(|proof| {
                            proof.task_id.as_ref() == Some(&repair.origin.source_task_id)
                                && proof.origin == repair.origin.source_context
                                && proof.origin.project_id == report.context.project_id
                        })
                })
        })
}

fn verified_applications(report: &Report) -> bool {
    let mut identities = BTreeSet::new();
    report.applications.len() <= repair_history::MAX_ENTRIES
        && report.applications.iter().all(|application| {
            identities.insert(&application.application_id)
                && report.repairs.iter().any(|repair| {
                    let final_validation = report
                        .nodes
                        .iter()
                        .find(|accepted| accepted.node.node_id == repair.origin.node_id)
                        .and_then(|accepted| accepted.shell_validation.as_ref());
                    application.valid_for(repair, final_validation)
                })
        })
}

fn schema(report: &Report) -> u32 {
    if !report.applications.is_empty() {
        3
    } else if !report.repairs.is_empty() {
        2
    } else {
        1
    }
}

fn same_scope(a: &ContextRef, b: &ContextRef) -> bool {
    a.host_id == b.host_id && a.pane_id == b.pane_id && a.project_id == b.project_id
}

/// A reviewable authored workflow, never a transcript or execution permission.
fn procedure_text(plan_json: &str) -> Result<String, &'static str> {
    let graph = plan_runtime::graph(plan_json).map_err(|_| "plan_report_unreadable")?;
    let mut completed = BTreeSet::new();
    let mut lines = Vec::new();
    while completed.len() < graph.tasks().len() {
        let ready = graph
            .ready_tasks(&completed, &BTreeSet::new())
            .map_err(|_| "plan_report_unreadable")?;
        let task = ready.first().ok_or("plan_report_unreadable")?;
        let description: String = task
            .description()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
        let role = format!("{:?}", task.role()).to_ascii_lowercase();
        lines.push(format!("{}. {role}: {description}", lines.len() + 1));
        completed.insert(task.id().clone());
    }
    let limit = companion_protocol::MAX_PROPOSAL_VALUE;
    let full = format!(
        "Accepted workflow ({} steps). Review before reuse.\n{}",
        lines.len(),
        lines.join("\n")
    );
    if full.len() <= limit {
        return Ok(full);
    }
    // A topological prefix cannot omit a prerequisite of an included step.
    let mut excerpt = Vec::new();
    let mut bytes = 0;
    for line in &lines {
        let mut end = line.len().min(128);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        let line = if end < line.len() {
            format!("{}…", &line[..end])
        } else {
            line.clone()
        };
        if bytes + line.len() + 1 > limit.saturating_sub(256) {
            break;
        }
        bytes += line.len() + 1;
        excerpt.push(line);
    }
    let omitted = lines.len() - excerpt.len();
    let note = if omitted == 0 {
        "Step details shortened. Review the source report before reuse.".into()
    } else {
        format!("{omitted} further steps omitted. Review the source report before reuse.")
    };
    let text = format!(
        "Workflow excerpt ({} of {} accepted steps).\n{}\n{}",
        excerpt.len(),
        lines.len(),
        excerpt.join("\n"),
        note
    );
    if text.len() > limit {
        return Err("plan_report_unreadable");
    }
    Ok(text)
}

impl Archive {
    pub fn new(profile: &Path) -> Self {
        Self {
            directory: profile.join("plan-reports"),
        }
    }

    fn path(&self, plan_id: &str) -> PathBuf {
        self.directory
            .join(format!("{}.json", sha256(plan_id.as_bytes())))
    }

    fn directory_present(&self) -> Result<bool, &'static str> {
        match fs::symlink_metadata(&self.directory) {
            Ok(metadata)
                if metadata.is_dir()
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && metadata.mode() & 0o077 == 0 =>
            {
                Ok(true)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            _ => Err("plan_report_store_unavailable"),
        }
    }

    fn ensure_directory(&self) -> Result<(), &'static str> {
        if !self.directory_present()? {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&self.directory)
                .map_err(|_| "plan_report_store_unavailable")?;
            File::open(self.directory.parent().expect("profile directory"))
                .and_then(|profile| profile.sync_all())
                .map_err(|_| "plan_report_store_unavailable")?;
        }
        Ok(())
    }

    fn load_validated(&self, plan_id: &str) -> Result<Option<(Report, String)>, &'static str> {
        self.load_validated_digest(plan_id, None)
    }

    fn load_validated_digest(
        &self,
        plan_id: &str,
        expected: Option<&str>,
    ) -> Result<Option<(Report, String)>, &'static str> {
        if !self.directory_present()? {
            return Ok(None);
        }
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(plan_id))
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("plan_report_store_unavailable"),
        };
        let metadata = file
            .metadata()
            .map_err(|_| "plan_report_store_unavailable")?;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err("plan_report_store_unavailable");
        }
        let mut bytes = String::new();
        file.take(MAX_REPORT_BYTES as u64 + 1)
            .read_to_string(&mut bytes)
            .map_err(|_| "plan_report_unreadable")?;
        if bytes.len() > MAX_REPORT_BYTES {
            return Err("plan_report_unreadable");
        }
        if expected.is_some_and(|expected| sha256(bytes.as_bytes()) != expected) {
            return Err("plan_report_not_visible");
        }
        companion_protocol::strict_json::parse(bytes.as_bytes())
            .map_err(|_| "plan_report_unreadable")?;
        let report: Report = serde_json::from_str(&bytes).map_err(|_| "plan_report_unreadable")?;
        let graph = plan_runtime::graph(&report.plan_json).map_err(|_| "plan_report_unreadable")?;
        if report.schema_version != schema(&report)
            || !verified_applications(&report)
            || !verified_repairs(&report)
            || report.plan_id != plan_id
            || !companion_protocol::valid_context(&report.context)
            || report.nodes.len() != graph.tasks().len()
            || graph
                .tasks()
                .iter()
                .zip(&report.nodes)
                .any(|(task, accepted)| task.id().as_str() != accepted.node.node_id)
            || report.nodes.iter().any(|accepted| {
                !verified_node(&accepted.node, &report.context)
                    || accepted.shell_validation.as_ref().is_some_and(|proof| {
                        proof.exit_code != 0
                            || !accepted
                                .node
                                .operation_id
                                .as_deref()
                                .is_some_and(|id| proof.valid_for(id))
                    })
            })
            || report_bytes(&report) != bytes
        {
            return Err("plan_report_unreadable");
        }
        let nodes: Vec<_> = report
            .nodes
            .iter()
            .map(|accepted| accepted.node.clone())
            .collect();
        if plan_runtime::evidence_digest(
            plan_id,
            &report.context,
            &report.plan_json,
            &nodes,
            report.control_revision,
        ) != report.evidence_digest
        {
            return Err("plan_report_unreadable");
        }
        Ok(Some((report, bytes)))
    }

    fn load(
        &self,
        plan_id: &str,
        context: &ContextRef,
    ) -> Result<Option<(Report, String)>, &'static str> {
        let loaded = self.load_validated(plan_id)?;
        if loaded
            .as_ref()
            .is_some_and(|(report, _)| !same_scope(&report.context, context))
        {
            return Err("plan_scope_mismatch");
        }
        Ok(loaded)
    }

    pub fn seal(
        &self,
        plans: &plan_runtime::Store,
        log: &Log,
        plan_id: &str,
        context: &ContextRef,
        evidence_digest: &str,
    ) -> Result<(), &'static str> {
        if let Some((previous, _)) = self.load(plan_id, context)? {
            return if previous.context == *context && previous.evidence_digest == evidence_digest {
                File::open(&self.directory)
                    .and_then(|directory| directory.sync_all())
                    .map_err(|_| "plan_report_store_unavailable")
            } else {
                Err("plan_report_already_sealed")
            };
        }
        let (plan_json, nodes) = plans.view(plan_id, context, log)?;
        let control_revision = plans.control_revision(plan_id, context)?;
        if plan_runtime::evidence_digest(plan_id, context, &plan_json, &nodes, control_revision)
            != evidence_digest
        {
            return Err("plan_report_stale");
        }
        if nodes.is_empty() || nodes.iter().any(|node| !verified_node(node, context)) {
            return Err("plan_report_incomplete");
        }
        let nodes = nodes
            .into_iter()
            .map(|node| {
                let shell_validation = node.operation_id.as_deref().and_then(|operation| {
                    let binding = log.binding(operation)?;
                    if binding.terminal_detail
                        != Some((AgentTaskState::Completed, AgentValidation::Passed))
                    {
                        return None;
                    }
                    binding
                        .shell_validation
                        .as_ref()
                        .filter(|receipt| receipt.exit_code == 0 && receipt.valid_for(operation))
                        .cloned()
                });
                AcceptedNode {
                    node,
                    shell_validation,
                }
            })
            .collect();
        let repairs = log.repair_records(plan_id)?;
        let mut report = Report {
            schema_version: if repairs.is_empty() { 1 } else { 2 },
            plan_id: plan_id.into(),
            context: context.clone(),
            plan_json,
            evidence_digest: evidence_digest.into(),
            control_revision,
            nodes,
            repairs,
            applications: Vec::new(),
        };
        if !verified_repairs(&report) {
            return Err("plan_report_repair_mismatch");
        }
        report.applications = repair_application::inspect(&report.repairs);
        report.applications.retain(|application| {
            report.repairs.iter().any(|repair| {
                let final_validation = report
                    .nodes
                    .iter()
                    .find(|accepted| accepted.node.node_id == repair.origin.node_id)
                    .and_then(|accepted| accepted.shell_validation.as_ref());
                application.valid_for(repair, final_validation)
            })
        });
        report.schema_version = schema(&report);
        let bytes = report_bytes(&report);
        if bytes.len() > MAX_REPORT_BYTES {
            return Err("plan_report_too_large");
        }
        self.ensure_directory()?;
        // The daemon owns an exclusive lock on the profile. The seal is
        // present before acknowledgement and is never replaced on retry.
        plan_runtime::write_atomic(&self.path(plan_id), bytes.as_bytes())
            .map_err(|_| "plan_report_store_unavailable")
    }

    fn transferred_revision(
        plans: &plan_runtime::Store,
        report: &Report,
        context: &ContextRef,
    ) -> Option<u64> {
        plans.transferred_report_revision(
            &report.plan_id,
            context,
            &report.context,
            report.control_revision,
            &report.plan_json,
            report.nodes.iter().map(|accepted| &accepted.node),
        )
    }

    pub(crate) fn prepare_report_retention(
        &self,
        plans: &plan_runtime::Store,
        log: &Log,
        plan_id: &str,
        context: &ContextRef,
    ) -> Result<ReportRetentionPreview, &'static str> {
        let retirement_digest = plans.retirement_digest(plan_id, context, log)?;
        let (report, bytes) = self
            .load_validated(plan_id)?
            .ok_or("plan_report_not_found")?;
        if !same_scope(&report.context, context)
            && Self::transferred_revision(plans, &report, context).is_none()
        {
            return Err("plan_scope_mismatch");
        }
        let report_digest = sha256(bytes.as_bytes());
        let approval = serde_json::to_vec(&(
            "retire-plan-retaining-sealed-report-v1",
            &retirement_digest,
            &report_digest,
        ))
        .map_err(|_| "plan_report_retention_proof")?;
        Ok(ReportRetentionPreview {
            retirement_digest,
            report_digest,
            retention_digest: sha256(&approval),
        })
    }

    pub(crate) fn retained_catalog_page(
        &self,
        plans: &plan_runtime::Store,
        context: ContextRef,
        offset: u32,
        expected_digest: Option<&str>,
    ) -> Result<Reply, &'static str> {
        let catalog = plans.retained_report_catalog(&context)?;
        let catalog_digest = plan_runtime::retained_report_catalog_digest(&context, &catalog)?;
        if expected_digest.is_some_and(|expected| expected != catalog_digest) {
            return Err("plan_report_catalog_stale");
        }
        let start = offset as usize;
        if (start == 0) != expected_digest.is_none() || (start != 0 && start >= catalog.len()) {
            return Err("invalid_plan_report_catalog_cursor");
        }
        let end = (start + RETAINED_PLAN_REPORTS_PAGE_SIZE).min(catalog.len());
        let reports = catalog[start..end]
            .iter()
            .map(|&(plan_id, report_digest, _)| {
                let label = self
                    .load_validated(plan_id)
                    .ok()
                    .flatten()
                    .filter(|(_, bytes)| sha256(bytes.as_bytes()) == report_digest)
                    .and_then(|(report, _)| plan_runtime::graph(&report.plan_json).ok())
                    .map(|graph| plan_runtime::plan_label(&graph));
                RetainedPlanReportEntry {
                    plan_id: plan_id.into(),
                    report_digest: report_digest.into(),
                    available: label.is_some(),
                    label,
                }
            })
            .collect();
        Ok(Reply::PlanReportCatalogPage {
            context,
            offset,
            catalog_digest,
            reports,
            next_offset: (end < catalog.len()).then_some(end as u32),
        })
    }

    /// Dialogue reads the current retained-host grant, including after a
    /// recovery. It never uses the operator's independent sealer access.
    pub(crate) fn conversation_report(
        &self,
        plans: &plan_runtime::Store,
        context: &ContextRef,
        plan_id: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<(serde_json::Value, String), &'static str> {
        let catalog = plans.retained_report_catalog(context)?;
        match (plan_id, cursor, catalog.as_slice()) {
            (Some(id), None, _) => {
                let entry = catalog
                    .iter()
                    .find(|&&(plan_id, _, _)| plan_id == id)
                    .ok_or("plan_report_not_visible")?;
                self.conversation_report_detail(plans, context, entry.0, entry.1)
            }
            (None, None, &[(id, digest, _)]) => {
                self.conversation_report_detail(plans, context, id, digest)
            }
            (None, cursor, _) => Self::conversation_report_catalog(context, &catalog, cursor),
            (Some(_), Some(_), _) => Err("invalid_plan_report_catalog_cursor"),
        }
    }

    pub(crate) fn retained_procedure(
        &self,
        plans: &plan_runtime::Store,
        context: &ContextRef,
        plan_id: &str,
        report_digest: &str,
    ) -> Result<RetainedProcedure, &'static str> {
        let grant = plans
            .retained_report_scope(plan_id, context, report_digest)
            .filter(|_| {
                context
                    .project_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty())
            })
            .ok_or("plan_report_not_visible")?;
        let (report, _) = self
            .load_validated_digest(plan_id, Some(report_digest))?
            .filter(|(report, _)| report.context.project_id == context.project_id)
            .ok_or("plan_report_not_visible")?;
        Ok(RetainedProcedure {
            text: procedure_text(&report.plan_json)?,
            grant,
        })
    }

    pub(crate) fn verify_procedure_source(
        &self,
        plans: &plan_runtime::Store,
        context: &ContextRef,
        plan_id: &str,
        report_digest: &str,
        grant: (u64, u64),
    ) -> Result<(), &'static str> {
        if context.project_id.as_deref().is_none_or(str::is_empty)
            || plans.retained_report_scope(plan_id, context, report_digest) != Some(grant)
        {
            return Err("plan_report_not_visible");
        }
        self.load_validated_digest(plan_id, Some(report_digest))?
            .filter(|(report, _)| report.context.project_id == context.project_id)
            .map(|_| ())
            .ok_or("plan_report_not_visible")
    }

    fn conversation_report_detail(
        &self,
        plans: &plan_runtime::Store,
        context: &ContextRef,
        plan_id: &str,
        report_digest: &str,
    ) -> Result<(serde_json::Value, String), &'static str> {
        let (control_revision, access_revision) = plans
            .retained_report_scope(plan_id, context, report_digest)
            .ok_or("plan_report_not_visible")?;
        let (report, _) = self
            .load_validated(plan_id)
            .ok()
            .flatten()
            .filter(|(report, bytes)| {
                report.context.project_id == context.project_id
                    && sha256(bytes.as_bytes()) == report_digest
            })
            .ok_or("plan_report_unavailable")?;
        let validations = report
            .nodes
            .iter()
            .filter_map(|accepted| accepted.shell_validation.as_ref());
        let last_validation = validations.clone().map(|proof| proof.completed_at_ms).max();
        let workspace_applied = report
            .applications
            .iter()
            .filter(|application| {
                application.confirmation == repair_application::Confirmation::WorkspaceApplied
            })
            .count();
        let data = serde_json::json!({
            "kind": "report",
            "plan_id": plan_id,
            "report_digest": report_digest,
            "schema_version": report.schema_version,
            "accepted_nodes": report.nodes.len(),
            "verified_shell_validations": validations.count(),
            "last_shell_validation_completed_at_ms": last_validation,
            "reviewed_repairs": report.repairs.len(),
            "workspace_applied_repairs": workspace_applied,
            "reconciled_postimage_repairs": report.applications.len() - workspace_applied,
        });
        let identity = serde_json::to_vec(&(
            "retained-plan-report-detail-v1",
            context,
            plan_id,
            report_digest,
            control_revision,
            access_revision,
        ))
        .map_err(|_| "plan_report_unavailable")?;
        Ok((data, sha256(&identity)))
    }

    fn conversation_report_catalog(
        context: &ContextRef,
        catalog: &[plan_runtime::RetainedReportEntry<'_>],
        cursor: Option<&str>,
    ) -> Result<(serde_json::Value, String), &'static str> {
        let catalog_digest = plan_runtime::retained_report_catalog_digest(context, catalog)?;
        let start = match cursor {
            None => 0,
            Some(cursor) => {
                let (expected, start) = parse_retained_report_cursor(cursor)
                    .ok_or("invalid_plan_report_catalog_cursor")?;
                if expected != catalog_digest || start >= catalog.len() {
                    return Err("plan_report_catalog_stale");
                }
                start
            }
        };
        let end = (start + RETAINED_PLAN_REPORTS_PAGE_SIZE).min(catalog.len());
        let reports: Vec<_> = catalog[start..end]
            .iter()
            .map(|&(plan_id, report_digest, _)| {
                serde_json::json!({"plan_id": plan_id, "report_digest": report_digest})
            })
            .collect();
        let next_cursor = (end < catalog.len()).then(|| format!("rr1:{catalog_digest}:{end}"));
        let data = serde_json::json!({
            "kind": "catalog",
            "total": catalog.len(),
            "reports": reports,
            "next_cursor": next_cursor,
        });
        let identity = serde_json::to_vec(&(
            "retained-plan-report-catalog-page-v1",
            catalog_digest,
            start,
        ))
        .map_err(|_| "plan_report_catalog_unavailable")?;
        Ok((data, sha256(&identity)))
    }

    pub(crate) fn read_page_with_access(
        &self,
        plan_id: String,
        context: ContextRef,
        offset: u32,
        report_digest: Option<&str>,
        plans: &plan_runtime::Store,
        cursor: &mut Option<ScopedReportCursor>,
    ) -> Result<Reply, &'static str> {
        self.read_authorized_page(
            ReadRequest {
                plan_id,
                context,
                offset,
                report_digest,
            },
            plans,
            cursor,
            ReportReader::Operator,
        )
    }

    pub(crate) fn read_retained_page(
        &self,
        plan_id: String,
        context: ContextRef,
        offset: u32,
        report_digest: Option<&str>,
        plans: &plan_runtime::Store,
        cursor: &mut Option<ScopedReportCursor>,
    ) -> Result<Reply, &'static str> {
        self.read_authorized_page(
            ReadRequest {
                plan_id,
                context,
                offset,
                report_digest,
            },
            plans,
            cursor,
            ReportReader::RetainedHost,
        )
    }

    fn read_authorized_page(
        &self,
        ReadRequest {
            plan_id,
            context,
            offset,
            report_digest,
        }: ReadRequest<'_>,
        plans: &plan_runtime::Store,
        cursor: &mut Option<ScopedReportCursor>,
        reader: ReportReader,
    ) -> Result<Reply, &'static str> {
        let result = (|| {
            if (offset != 0 || reader == ReportReader::RetainedHost) && report_digest.is_none() {
                return Err("invalid_plan_report_cursor");
            }
            if reader == ReportReader::RetainedHost
                && report_digest.is_none_or(|expected| {
                    plans
                        .retained_report_scope(&plan_id, &context, expected)
                        .is_none()
                })
            {
                return Err("plan_scope_mismatch");
            }
            let (report, bytes) = self
                .load_validated(&plan_id)?
                .ok_or("plan_report_not_found")?;
            let digest = sha256(bytes.as_bytes());
            if reader == ReportReader::Operator && same_scope(&report.context, &context) {
                *cursor = None;
                return Self::page(plan_id, context, offset, report_digest, &bytes, digest);
            }
            let transferred = (reader == ReportReader::Operator)
                .then(|| Self::transferred_revision(plans, &report, &context))
                .flatten();
            let access = transferred
                .map(ScopedReportAccess::Transferred)
                .or_else(|| {
                    plans
                        .retained_report_scope(&plan_id, &context, &digest)
                        .map(ScopedReportAccess::Retained)
                })
                .ok_or("plan_scope_mismatch")?;
            if offset != 0
                && !cursor.as_ref().is_some_and(|previous| {
                    previous.plan_id == plan_id
                        && previous.context == context
                        && previous.access == access
                        && previous.report_digest == digest
                })
            {
                return Err("plan_report_cursor_stale");
            }
            let reply = Self::page(
                plan_id.clone(),
                context.clone(),
                offset,
                report_digest,
                &bytes,
                digest.clone(),
            )?;
            *cursor = Some(ScopedReportCursor {
                plan_id,
                context,
                access,
                report_digest: digest,
            });
            Ok(reply)
        })();
        if result.is_err() {
            *cursor = None;
        }
        result
    }

    #[cfg(test)]
    fn read_page(
        &self,
        plan_id: String,
        context: ContextRef,
        offset: u32,
        report_digest: Option<&str>,
    ) -> Result<Reply, &'static str> {
        if offset != 0 && report_digest.is_none() {
            return Err("invalid_plan_report_cursor");
        }
        let (_, bytes) = self
            .load(&plan_id, &context)?
            .ok_or("plan_report_not_found")?;
        let digest = sha256(bytes.as_bytes());
        Self::page(plan_id, context, offset, report_digest, &bytes, digest)
    }

    fn page(
        plan_id: String,
        context: ContextRef,
        offset: u32,
        report_digest: Option<&str>,
        bytes: &str,
        digest: String,
    ) -> Result<Reply, &'static str> {
        if report_digest.is_some_and(|requested| requested != digest) {
            return Err("plan_report_changed");
        }
        let start = offset as usize;
        if start >= bytes.len() || !bytes.is_char_boundary(start) {
            return Err("invalid_plan_report_cursor");
        }
        let mut end = (start + PAGE_BYTES).min(bytes.len());
        while !bytes.is_char_boundary(end) {
            end -= 1;
        }
        Ok(Reply::PlanReportPage {
            plan_id,
            context,
            digest,
            offset,
            data: bytes[start..end].into(),
            next_offset: (end < bytes.len()).then_some(end as u32),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_protocol::{PlanOperationProof, PlanReceiptView};

    #[test]
    fn retained_procedure_requires_exact_project_grant_and_unchanged_verified_bytes() {
        let profile = Profile::new();
        let archive = Archive::new(&profile.0);
        archive.ensure_directory().unwrap();
        let report = report_with_repair();
        let bytes = report_bytes(&report);
        let digest = sha256(bytes.as_bytes());
        let path = archive.path(&report.plan_id);
        plan_runtime::write_atomic(&path, bytes.as_bytes()).unwrap();
        let mut receiver = context();
        receiver.host_id = "receiver".into();
        let book = serde_json::json!({"schema":4,"plans":{},"retained_reports":{
            report.plan_id.clone(): {"scope":receiver,"report_digest":digest,"control_revision":1}
        }});
        plan_runtime::write_atomic(
            &profile.0.join("plans.json"),
            &serde_json::to_vec(&book).unwrap(),
        )
        .unwrap();
        let plans = plan_runtime::Store::open(&profile.0);
        let book_before = fs::read(profile.0.join("plans.json")).unwrap();
        let procedure = archive
            .retained_procedure(&plans, &receiver, &report.plan_id, &digest)
            .unwrap();
        assert!(procedure.text.starts_with("Accepted workflow"));
        assert!(procedure.text.contains("testing: Review exact evidence."));
        assert!(procedure.text.len() <= companion_protocol::MAX_PROPOSAL_VALUE);
        for hidden in [
            "original-task",
            "separate-repair-task",
            "source_args_digest",
            "validation_operation_id",
        ] {
            assert!(!procedure.text.contains(hidden));
        }
        archive
            .verify_procedure_source(&plans, &receiver, &report.plan_id, &digest, procedure.grant)
            .unwrap();
        assert!(archive
            .verify_procedure_source(
                &plans,
                &receiver,
                &report.plan_id,
                &digest,
                (procedure.grant.0 + 1, procedure.grant.1)
            )
            .is_err());
        assert!(archive
            .retained_procedure(&plans, &context(), &report.plan_id, &digest)
            .is_err());
        assert!(archive
            .retained_procedure(&plans, &receiver, &report.plan_id, &"0".repeat(64))
            .is_err());
        let mut wrong = receiver.clone();
        wrong.project_id = Some("other-project".into());
        assert!(archive
            .retained_procedure(&plans, &wrong, &report.plan_id, &digest)
            .is_err());
        wrong.project_id = None;
        assert!(archive
            .retained_procedure(&plans, &wrong, &report.plan_id, &digest)
            .is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes.as_bytes());
        assert_eq!(fs::read(profile.0.join("plans.json")).unwrap(), book_before);
        plan_runtime::write_atomic(&path, b"{malformed").unwrap();
        assert!(
            matches!(
                archive.load_validated_digest(&report.plan_id, Some(&digest)),
                Err("plan_report_not_visible")
            ),
            "digest is checked before parsing changed bytes"
        );
        assert!(archive
            .verify_procedure_source(&plans, &receiver, &report.plan_id, &digest, procedure.grant)
            .is_err());
    }

    #[test]
    fn procedure_drafts_keep_topological_order_and_bound_all_32_utf8_steps() {
        let json = serde_json::json!({"schema_version":1,"tasks":[
            {"id":"finish","role":"review","description":"Finish review","dependencies":["start"]},
            {"id":"start","role":"coding","description":"Start implementation","dependencies":[]}
        ]})
        .to_string();
        let text = procedure_text(&json).unwrap();
        assert!(text.find("Start implementation").unwrap() < text.find("Finish review").unwrap());
        let make = |description: &str| {
            serde_json::json!({"schema_version":1,"tasks":(0..32).map(|n| serde_json::json!({
            "id":format!("node-{n}"),"role":"testing","description":description,"dependencies":[]
        })).collect::<Vec<_>>()})
            .to_string()
        };
        let complete = procedure_text(&make("Check")).unwrap();
        assert!(complete.contains("32 steps"));
        assert!(complete.contains("32. testing: Check"));
        assert!(!complete.contains("excerpt"));
        let excerpt = procedure_text(&make(&"検証".repeat(40))).unwrap();
        assert!(excerpt.starts_with("Workflow excerpt"));
        assert!(excerpt.contains("further steps omitted"));
        assert!(!excerpt.contains('�'));
        assert!(excerpt.len() <= companion_protocol::MAX_PROPOSAL_VALUE);
        assert_eq!(excerpt, procedure_text(&make(&"検証".repeat(40))).unwrap());
    }

    #[test]
    fn retained_catalog_pages_exact_grants_and_checks_archived_bytes() {
        let profile = Profile::new();
        let archive = Archive::new(&profile.0);
        archive.ensure_directory().unwrap();
        let mut report = report_with_repair();
        let original = report_bytes(&report);
        let digest = sha256(original.as_bytes());
        let path = archive.path(&report.plan_id);
        plan_runtime::write_atomic(&path, original.as_bytes()).unwrap();

        let mut receiver = context();
        receiver.host_id = "receiver".into();
        let grant = serde_json::json!({"scope": receiver, "report_digest": digest,
                                      "control_revision": 1});
        let mut retained = serde_json::Map::new();
        for index in 0..RETAINED_PLAN_REPORTS_PAGE_SIZE {
            retained.insert(format!("plan-{index:02}"), grant.clone());
        }
        retained.insert(report.plan_id.clone(), grant.clone());
        let mut book = serde_json::json!({"schema": 4, "plans": {}, "retained_reports": retained});
        let save_book = |book: &serde_json::Value| {
            plan_runtime::write_atomic(
                &profile.0.join("plans.json"),
                &serde_json::to_vec(book).unwrap(),
            )
            .unwrap();
            plan_runtime::Store::open(&profile.0)
        };
        let plans = save_book(&book);
        let first = archive
            .retained_catalog_page(&plans, receiver.clone(), 0, None)
            .unwrap();
        let Reply::PlanReportCatalogPage {
            reports,
            catalog_digest,
            next_offset: Some(next),
            ..
        } = first
        else {
            panic!("expected a full first catalog page");
        };
        assert_eq!(reports.len(), RETAINED_PLAN_REPORTS_PAGE_SIZE);
        assert!(reports
            .iter()
            .all(|row| !row.available && row.label.is_none()));

        let last_page = |store: &plan_runtime::Store| {
            archive.retained_catalog_page(store, receiver.clone(), next, Some(&catalog_digest))
        };
        let Reply::PlanReportCatalogPage {
            reports,
            next_offset: None,
            ..
        } = last_page(&plans).unwrap()
        else {
            panic!("expected a final catalog page");
        };
        assert_eq!(reports.len(), 1);
        assert!(reports[0].available);
        assert_eq!(reports[0].plan_id, report.plan_id);
        assert_eq!(reports[0].report_digest, digest);
        assert!(reports[0]
            .label
            .as_deref()
            .unwrap()
            .starts_with("Review exact evidence."));
        assert!(
            matches!(archive.retained_catalog_page(&plans, context(), 0, None),
            Ok(Reply::PlanReportCatalogPage { reports, next_offset: None, .. }) if reports.is_empty())
        );

        let (dialogue_catalog, first_stamp) = archive
            .conversation_report(&plans, &receiver, None, None)
            .unwrap();
        assert_eq!(dialogue_catalog["kind"], "catalog");
        assert_eq!(dialogue_catalog["reports"].as_array().unwrap().len(), 8);
        let cursor = format!("rr1:{catalog_digest}:{next}");
        assert_eq!(dialogue_catalog["next_cursor"], cursor);
        let (next_catalog, next_stamp) = archive
            .conversation_report(&plans, &receiver, None, Some(&cursor))
            .unwrap();
        assert_ne!(first_stamp, next_stamp);
        assert_eq!(next_catalog["reports"][0]["plan_id"], report.plan_id);
        assert!(next_catalog["next_cursor"].is_null());

        let detail = |store: &plan_runtime::Store, context: &ContextRef| {
            archive.conversation_report(store, context, Some("plan-repaired"), None)
        };
        let (projection, stamp) = detail(&plans, &receiver).unwrap();
        assert_eq!(
            projection,
            serde_json::json!({
                "kind": "report",
                "plan_id": report.plan_id,
                "report_digest": digest,
                "schema_version": 2,
                "accepted_nodes": 1,
                "verified_shell_validations": 0,
                "last_shell_validation_completed_at_ms": null,
                "reviewed_repairs": 1,
                "workspace_applied_repairs": 0,
                "reconciled_postimage_repairs": 0,
            })
        );
        assert_eq!(detail(&plans, &context()), Err("plan_report_not_visible"));
        let mut next_context = receiver.clone();
        next_context.revision += 1;
        assert_ne!(stamp, detail(&plans, &next_context).unwrap().1);
        assert_eq!(
            archive.conversation_report(&plans, &next_context, None, Some(&cursor)),
            Err("plan_report_catalog_stale")
        );

        book["schema"] = 6.into();
        book["retained_reports"]["plan-repaired"]["access_revision"] = 2.into();
        let recovered = save_book(&book);
        let (recovered_projection, recovered_stamp) = detail(&recovered, &receiver).unwrap();
        assert_eq!(projection, recovered_projection);
        assert_ne!(stamp, recovered_stamp);
        assert_eq!(
            archive.conversation_report(&recovered, &receiver, None, Some(&cursor)),
            Err("plan_report_catalog_stale")
        );

        report.repairs[0].approved_at_ms += 1;
        plan_runtime::write_atomic(&path, report_bytes(&report).as_bytes()).unwrap();
        assert!(archive.load_validated(&report.plan_id).unwrap().is_some());
        assert_eq!(
            detail(&recovered, &receiver),
            Err("plan_report_unavailable")
        );
        assert!(
            matches!(last_page(&plans), Ok(Reply::PlanReportCatalogPage { reports, .. })
            if !reports[0].available && reports[0].label.is_none())
        );

        book["retained_reports"]["plan-added"] = grant;
        let changed = save_book(&book);
        assert!(matches!(
            last_page(&changed),
            Err("plan_report_catalog_stale")
        ));
    }

    struct Profile(PathBuf);
    impl Profile {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "eva-report-{}",
                crate::storage::random_id().unwrap()
            ));
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn context() -> ContextRef {
        ContextRef {
            host_id: "terminal".into(),
            pane_id: "project-pane".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision: 3,
        }
    }

    fn graph(count: usize) -> String {
        let tasks: Vec<_> = (0..count)
            .map(|index| {
                serde_json::json!({
                    "id": format!("node-{index}"),
                    "role": "testing",
                    "description": "Review exact evidence. ".repeat(24),
                    "dependencies": [],
                })
            })
            .collect();
        serde_json::json!({"schema_version": 1, "tasks": tasks}).to_string()
    }

    fn report_with_repair() -> Report {
        let context = context();
        let operation = format!("op-{}", "1".repeat(32));
        let mut origin = repair_history::Origin {
            plan_id: "plan-repaired".into(),
            node_id: "node-0".into(),
            source_operation_id: operation.clone(),
            source_task_id: "original-task".into(),
            source_context: context.clone(),
            plan_digest: "a".repeat(64),
            control_revision: 0,
            source_args_digest: format!("sha256:{}", "b".repeat(64)),
            review_digest: String::new(),
            shell_validation: shell_validation::Receipt {
                schema_version: 1,
                origin_operation_id: operation.clone(),
                validation_operation_id: "11111111-1111-1111-1111-111111111111".into(),
                run_id: "validation-22222222-2222-2222-2222-222222222222".into(),
                validation_attempt: 1,
                started_at_ms: 10,
                completed_at_ms: 20,
                duration_ms: 10,
                exit_code: 1,
            },
            validation_finding: None,
        };
        origin.review_digest = sha256(
            &serde_json::to_vec(&(
                &origin.plan_digest,
                &origin.node_id,
                &origin.source_operation_id,
                &origin.source_args_digest,
                &origin.shell_validation,
                &origin.validation_finding,
            ))
            .unwrap(),
        );
        let node = PlanNodeView {
            node_id: "node-0".into(),
            operation_id: Some(operation),
            state: "completed".into(),
            proof: Some(PlanOperationProof {
                origin: context.clone(),
                task_id: Some("original-task".into()),
                owner_state: "succeeded".into(),
                report_revision: 2,
                receipt: Some(PlanReceiptView {
                    executor: context.host_id.clone(),
                    reference: "original-task".into(),
                    verified: true,
                }),
            }),
        };
        let json = graph(1);
        let evidence = plan_runtime::evidence_digest(
            "plan-repaired",
            &context,
            &json,
            std::slice::from_ref(&node),
            0,
        );
        Report {
            schema_version: 2,
            plan_id: "plan-repaired".into(),
            context: context.clone(),
            plan_json: json,
            evidence_digest: evidence,
            control_revision: 0,
            nodes: vec![AcceptedNode {
                node,
                shell_validation: None,
            }],
            applications: Vec::new(),
            repairs: vec![repair_history::Record {
                operation_id: format!("op-{}", "2".repeat(32)),
                approved_context: context,
                approved_at_ms: 30,
                origin,
                outcome: Some(repair_history::Outcome {
                    state: companion_cognition::operation::State::Succeeded,
                    task_id: Some("separate-repair-task".into()),
                    verified: true,
                }),
            }],
        }
    }

    fn borrowed_store(
        profile: &Path,
        report: &Report,
        receiver: &ContextRef,
        revision: u64,
    ) -> plan_runtime::Store {
        let bindings: serde_json::Map<String, serde_json::Value> = report
            .nodes
            .iter()
            .map(|accepted| {
                (
                    accepted.node.node_id.clone(),
                    serde_json::json!({
                        "operation_id":accepted.node.operation_id.as_ref().unwrap(),
                        "context":accepted.node.proof.as_ref().unwrap().origin,
                    }),
                )
            })
            .collect();
        let book = serde_json::json!({"schema":3,"plans":{
            report.plan_id.clone(): {"origin":report.context,"control":receiver,
                "control_revision":revision,"plan_json":report.plan_json,"bindings":bindings}
        },"retirements":{}});
        plan_runtime::write_atomic(
            &profile.join("plans.json"),
            serde_json::to_vec(&book).unwrap().as_slice(),
        )
        .unwrap();
        plan_runtime::Store::open(profile)
    }

    #[test]
    fn borrowed_report_pages_require_the_same_live_controller_epoch_and_connection() {
        let profile = Profile::new();
        let archive = Archive::new(&profile.0);
        archive.ensure_directory().unwrap();
        let mut report = report_with_repair();
        report.plan_json = graph(12);
        let first = report.nodes[0].node.clone();
        report.nodes = (0..12)
            .map(|index| {
                let mut node = first.clone();
                node.node_id = format!("node-{index}");
                if index != 0 {
                    node.operation_id = Some(format!("op-{index:032x}"));
                    let proof = node.proof.as_mut().unwrap();
                    proof.task_id = Some(format!("task-{index}"));
                    proof.receipt.as_mut().unwrap().reference = format!("task-{index}");
                }
                AcceptedNode {
                    node,
                    shell_validation: None,
                }
            })
            .collect();
        // Keep the original node operation unique across all test nodes.
        report.nodes[1].node.operation_id = Some(format!("op-{}", "f".repeat(32)));
        let nodes: Vec<_> = report
            .nodes
            .iter()
            .map(|accepted| accepted.node.clone())
            .collect();
        report.evidence_digest = plan_runtime::evidence_digest(
            &report.plan_id,
            &report.context,
            &report.plan_json,
            &nodes,
            report.control_revision,
        );
        let bytes = report_bytes(&report);
        assert!(bytes.len() > PAGE_BYTES);
        plan_runtime::write_atomic(&archive.path(&report.plan_id), bytes.as_bytes()).unwrap();
        let mut receiver = report.context.clone();
        receiver.host_id = "receiving-terminal".into();
        receiver.pane_id = "receiving-pane".into();
        let plans = borrowed_store(&profile.0, &report, &receiver, 1);
        let mut cursor = None;
        let Reply::PlanReportPage {
            digest,
            data,
            next_offset: Some(next),
            ..
        } = archive
            .read_page_with_access(
                report.plan_id.clone(),
                receiver.clone(),
                0,
                None,
                &plans,
                &mut cursor,
            )
            .unwrap()
        else {
            panic!("first borrowed page")
        };
        assert_eq!(data, bytes[..next as usize]);
        assert_eq!(digest, sha256(bytes.as_bytes()));
        assert!(archive
            .read_page_with_access(
                report.plan_id.clone(),
                receiver.clone(),
                next,
                Some(&digest),
                &plans,
                &mut cursor
            )
            .is_ok());
        let mut new_connection = None;
        assert!(archive
            .read_page_with_access(
                report.plan_id.clone(),
                receiver.clone(),
                next,
                Some(&digest),
                &plans,
                &mut new_connection
            )
            .is_err());
        // Exact ContextRef substitution invalidates an established cursor.
        let mut changed = receiver.clone();
        changed.revision += 1;
        assert!(archive
            .read_page_with_access(
                report.plan_id.clone(),
                changed,
                next,
                Some(&digest),
                &plans,
                &mut cursor
            )
            .is_err());
        assert!(cursor.is_none());
        archive
            .read_page_with_access(
                report.plan_id.clone(),
                receiver.clone(),
                0,
                None,
                &plans,
                &mut cursor,
            )
            .unwrap();
        let returned = borrowed_store(&profile.0, &report, &receiver, 3);
        assert!(archive
            .read_page_with_access(
                report.plan_id.clone(),
                receiver.clone(),
                next,
                Some(&digest),
                &returned,
                &mut cursor
            )
            .is_err());
        archive
            .read_page_with_access(
                report.plan_id.clone(),
                receiver.clone(),
                0,
                None,
                &returned,
                &mut cursor,
            )
            .unwrap();
        let transferred_out = borrowed_store(&profile.0, &report, &report.context, 4);
        assert!(archive
            .read_page_with_access(
                report.plan_id.clone(),
                receiver.clone(),
                next,
                Some(&digest),
                &transferred_out,
                &mut cursor
            )
            .is_err());
        fs::remove_file(profile.0.join("plans.json")).unwrap();
        let retired = plan_runtime::Store::open(&profile.0);
        assert!(archive
            .read_page_with_access(
                report.plan_id.clone(),
                receiver,
                next,
                Some(&digest),
                &retired,
                &mut cursor
            )
            .is_err());
        // Permanent sealer scope retains legacy digest-only continuation after retirement.
        assert!(archive
            .read_page_with_access(
                report.plan_id.clone(),
                report.context.clone(),
                next,
                Some(&digest),
                &retired,
                &mut None
            )
            .is_ok());
        assert_eq!(
            fs::read_to_string(archive.path(&report.plan_id)).unwrap(),
            bytes
        );
    }

    #[test]
    fn application_schema_three_is_scoped_linked_and_immutable() {
        let profile = Profile::new();
        let archive = Archive::new(&profile.0);
        archive.ensure_directory().unwrap();
        let mut report = report_with_repair();
        let repair = &report.repairs[0];
        let application = repair_application::Application {
            repair_operation_id: repair.operation_id.clone(),
            target_task_id: repair.origin.source_task_id.clone(),
            source_task_id: repair.outcome.as_ref().unwrap().task_id.clone().unwrap(),
            application_id: "33333333-3333-3333-3333-333333333333".into(),
            review_digest: "c".repeat(64),
            target_head: "d".repeat(40),
            repair_head: "e".repeat(40),
            target_validation_run_id: repair.origin.shell_validation.run_id.clone(),
            source_validation_run_id: "validation-44444444-4444-4444-4444-444444444444".into(),
            target_validation_attempt: 1,
            source_validation_attempt: 1,
            resolution_digest: None,
            confirmation: repair_application::Confirmation::WorkspaceApplied,
        };
        report.applications.push(application.clone());
        report.schema_version = 3;
        let mut final_validation = report.repairs[0].origin.shell_validation.clone();
        final_validation.validation_attempt = 2;
        final_validation.exit_code = 0;
        final_validation.run_id = "validation-55555555-5555-5555-5555-555555555555".into();
        report.nodes[0].shell_validation = Some(final_validation);
        assert!(verified_applications(&report));
        let bytes = report_bytes(&report);
        plan_runtime::write_atomic(&archive.path(&report.plan_id), bytes.as_bytes()).unwrap();
        assert_eq!(
            archive
                .load(&report.plan_id, &report.context)
                .unwrap()
                .unwrap()
                .1,
            bytes
        );
        let plans = plan_runtime::Store::open(&profile.0);
        let log = Log::open(&profile.0);
        assert_eq!(
            archive.seal(
                &plans,
                &log,
                &report.plan_id,
                &report.context,
                &report.evidence_digest
            ),
            Ok(())
        );
        assert_eq!(
            archive
                .load(&report.plan_id, &report.context)
                .unwrap()
                .unwrap()
                .1,
            bytes
        );
        let mut foreign = report.context.clone();
        foreign.host_id = "foreign".into();
        assert!(matches!(
            archive.load(&report.plan_id, &foreign),
            Err("plan_scope_mismatch")
        ));
        for field in [
            "repair_operation_id",
            "target_task_id",
            "source_task_id",
            "application_id",
            "review_digest",
            "target_head",
            "source_validation_run_id",
        ] {
            let mut value = serde_json::to_value(&report).unwrap();
            value["applications"][0][field] = serde_json::json!("foreign");
            let changed: Report = serde_json::from_value(value).unwrap();
            assert!(!verified_applications(&changed), "{field}");
        }
        report.applications[0].target_validation_run_id =
            "validation-66666666-6666-6666-6666-666666666666".into();
        assert!(!verified_applications(&report));
        report.applications[0] = application.clone();
        report.applications[0].target_validation_attempt = 2;
        assert!(!verified_applications(&report));
        report.applications[0] = application.clone();
        report.applications[0].confirmation = repair_application::Confirmation::ReconciledPostimage;
        assert!(!verified_applications(&report));
        report.applications[0].resolution_digest = Some("f".repeat(64));
        assert!(verified_applications(&report));
        report.applications.push(application);
        assert!(!verified_applications(&report));
    }

    #[test]
    fn repair_reports_are_scoped_immutable_and_keep_the_original_accepted_node() {
        let profile = Profile::new();
        let archive = Archive::new(&profile.0);
        archive.ensure_directory().unwrap();
        let report = report_with_repair();
        assert!(verified_repairs(&report));
        assert!(verified_node(&report.nodes[0].node, &report.context));
        let bytes = report_bytes(&report);
        plan_runtime::write_atomic(&archive.path(&report.plan_id), bytes.as_bytes()).unwrap();
        let (stored, same_bytes) = archive
            .load(&report.plan_id, &report.context)
            .unwrap()
            .unwrap();
        assert_eq!(same_bytes, bytes);
        assert_eq!(stored.repairs[0], report.repairs[0]);
        let mut foreign = report.context.clone();
        foreign.pane_id = "other-pane".into();
        assert!(matches!(
            archive.load(&report.plan_id, &foreign),
            Err("plan_scope_mismatch")
        ));
        // A later observation cannot rewrite the first approved seal.
        let plans = plan_runtime::Store::open(&profile.0);
        let log = Log::open(&profile.0);
        assert_eq!(
            archive.seal(
                &plans,
                &log,
                &report.plan_id,
                &report.context,
                &report.evidence_digest
            ),
            Ok(())
        );
        assert_eq!(
            archive
                .load(&report.plan_id, &report.context)
                .unwrap()
                .unwrap()
                .1,
            bytes
        );
        let mut altered: Report = serde_json::from_str(&bytes).unwrap();
        altered.repairs[0].origin.source_task_id = "other-task".into();
        assert!(!verified_repairs(&altered));
        let mut altered: Report = serde_json::from_str(&bytes).unwrap();
        altered.repairs[0].origin.source_context.revision += 1;
        assert!(!verified_repairs(&altered));
        let mut altered: Report = serde_json::from_str(&bytes).unwrap();
        altered.repairs.push(altered.repairs[0].clone());
        assert!(!verified_repairs(&altered));
        let mut altered: Report = serde_json::from_str(&bytes).unwrap();
        altered.repairs = vec![altered.repairs[0].clone(); repair_history::MAX_ENTRIES + 1];
        assert!(!verified_repairs(&altered));
        let mut pending: Report = serde_json::from_str(&bytes).unwrap();
        pending.repairs[0].outcome = None;
        assert!(verified_repairs(&pending));
        let mut altered: Report = serde_json::from_str(&bytes).unwrap();
        altered.repairs[0].origin.control_revision = 1;
        assert!(!verified_repairs(&altered));
        let mut altered: Report = serde_json::from_str(&bytes).unwrap();
        altered.repairs[0].approved_context.project_id = Some("other-project".into());
        assert!(!verified_repairs(&altered));
        let mut altered: Report = serde_json::from_str(&bytes).unwrap();
        altered.schema_version = 1;
        plan_runtime::write_atomic(
            &archive.path(&report.plan_id),
            report_bytes(&altered).as_bytes(),
        )
        .unwrap();
        assert!(matches!(
            archive.load(&report.plan_id, &report.context),
            Err("plan_report_unreadable")
        ));
    }

    #[test]
    fn an_unfinished_plan_cannot_create_a_report_even_with_its_current_digest() {
        let profile = Profile::new();
        let mut plans = plan_runtime::Store::open(&profile.0);
        let log = Log::open(&profile.0);
        let context = context();
        let plan = plans.create(&context, &graph(1)).unwrap();
        let (json, nodes) = plans.view(&plan, &context, &log).unwrap();
        let digest = plan_runtime::evidence_digest(&plan, &context, &json, &nodes, 0);
        let archive = Archive::new(&profile.0);
        assert_eq!(
            archive.seal(&plans, &log, &plan, &context, &"0".repeat(64)),
            Err("plan_report_stale")
        );
        assert_eq!(
            archive.seal(&plans, &log, &plan, &context, &digest),
            Err("plan_report_incomplete")
        );
        assert!(!archive.directory_present().unwrap());
    }

    #[test]
    fn report_remains_scoped_and_pageable_without_a_live_plan() {
        let profile = Profile::new();
        let context = context();
        let plan_id = "plan-stored";
        let json = graph(12);
        let graph = plan_runtime::graph(&json).unwrap();
        let views: Vec<_> = graph
            .tasks()
            .iter()
            .map(|task| PlanNodeView {
                node_id: task.id().as_str().into(),
                operation_id: Some(format!("operation-{}", task.id().as_str())),
                state: "completed".into(),
                proof: Some(PlanOperationProof {
                    origin: context.clone(),
                    task_id: Some(format!("task-{}", task.id().as_str())),
                    owner_state: "succeeded".into(),
                    report_revision: 1,
                    receipt: Some(PlanReceiptView {
                        executor: context.host_id.clone(),
                        reference: format!("task-{}", task.id().as_str()),
                        verified: true,
                    }),
                }),
            })
            .collect();
        let evidence = plan_runtime::evidence_digest(plan_id, &context, &json, &views, 0);
        let report = Report {
            schema_version: 1,
            plan_id: plan_id.into(),
            context: context.clone(),
            plan_json: json,
            evidence_digest: evidence.clone(),
            control_revision: 0,
            nodes: views
                .into_iter()
                .map(|node| AcceptedNode {
                    node,
                    shell_validation: None,
                })
                .collect(),
            repairs: Vec::new(),
            applications: Vec::new(),
        };
        let archive = Archive::new(&profile.0);
        archive.ensure_directory().unwrap();
        let expected = report_bytes(&report);
        assert!(!expected.contains("\"repairs\""));
        assert!(!expected.contains("\"applications\""));
        assert!(!expected.chars().any(char::is_control));
        plan_runtime::write_atomic(&archive.path(plan_id), expected.as_bytes()).unwrap();
        let archive = Archive::new(&profile.0);
        let log = Log::open(&profile.0);
        let plans = plan_runtime::Store::open(&profile.0);
        assert_eq!(
            archive.seal(&plans, &log, plan_id, &context, &evidence),
            Ok(())
        );
        assert_eq!(
            archive.seal(&plans, &log, plan_id, &context, &"f".repeat(64)),
            Err("plan_report_already_sealed")
        );
        let mut returned = String::new();
        let observed_digest = sha256(expected.as_bytes());
        let mut offset = 0;
        let mut current = context.clone();
        current.revision += 1;
        loop {
            let Reply::PlanReportPage {
                digest,
                data,
                next_offset,
                ..
            } = archive
                .read_page(
                    plan_id.into(),
                    current.clone(),
                    offset,
                    Some(&observed_digest),
                )
                .unwrap()
            else {
                panic!("report page")
            };
            assert_eq!(digest, observed_digest);
            returned.push_str(&data);
            let Some(next) = next_offset else { break };
            assert_eq!(next as usize, returned.len());
            offset = next;
        }
        assert!(offset > 0);
        assert_eq!(returned, expected);
        current.project_id = Some("foreign".into());
        assert!(matches!(
            archive.read_page(plan_id.into(), current, 0, None),
            Err("plan_scope_mismatch")
        ));
        assert!(matches!(
            archive.read_page(plan_id.into(), context, 1, None),
            Err("invalid_plan_report_cursor")
        ));
    }
}
