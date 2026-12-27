//! Standard local operator CLI over the same shared plan review controller.
mod trace;
use companion_client::{
    plan_reports::{ReportBuffer, ReportCatalogBuffer},
    plans::{PlanController, ReviewedPlan},
    terminal_safe_json, Client,
};
use companion_protocol::{ContextRef, Reply};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

fn usage() -> io::Error {
    io::Error::other("usage: jcompaniond --plan-review PLAN_ID --context FILE [--summary] [--state STATE | --trace NODE_ID] [--zh] [--socket PATH]\n       STATE: ready|blocked|in_flight|completed|failed|cancelled|unknown\n       jcompaniond --plan-retire PLAN_ID --context FILE --confirm-digest OBSERVED_DIGEST [--socket PATH]\n       jcompaniond --plan-retire PLAN_ID --context FILE --retain-report [--confirm-digest RETENTION_DIGEST] [--socket PATH]")
}

fn read_context(path: Option<PathBuf>, usage: fn() -> io::Error) -> io::Result<ContextRef> {
    let mut bytes = Vec::new();
    std::fs::File::open(path.ok_or_else(usage)?)?
        .take(8193)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Err(usage());
    }
    companion_protocol::strict_json::parse(&bytes).map_err(|_| usage())?;
    serde_json::from_slice(&bytes).map_err(|_| usage())
}

fn connect_operator(socket: Option<PathBuf>, source_prefix: &str) -> io::Result<Client> {
    let session =
        std::env::var("XDG_SESSION_ID").map_err(|_| io::Error::other("XDG_SESSION_ID required"))?;
    let socket = socket
        .or_else(|| std::env::var_os("EVA_COMPANION_SOCKET").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(|path| PathBuf::from(path).join("jcompanion/eva.sock"))
        })
        .ok_or_else(|| io::Error::other("select the local daemon socket with --socket"))?;
    let source = format!(
        "{source_prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
    );
    Client::connect_operator(socket, session, source)
}

fn service_error(reply: &Reply) -> Option<io::Error> {
    match reply {
        Reply::Rejected { reason } | Reply::OperationError { reason, .. } => {
            Some(io::Error::other(reason.clone()))
        }
        _ => None,
    }
}
fn retention_review(
    reply: &Reply,
    plan: &str,
    expected: &ContextRef,
    expected_retirement: Option<&str>,
) -> io::Result<Option<(String, String)>> {
    let Reply::PlanReportRetentionReview {
        plan_id,
        context,
        report_digest,
        retention_digest,
        retirement_digest,
    } = reply
    else {
        return Ok(None);
    };
    if plan_id != plan
        || context != expected
        || !report_digest_valid(report_digest)
        || !report_digest_valid(retention_digest)
        || !report_digest_valid(retirement_digest)
        || Some(retirement_digest.as_str()) != expected_retirement
    {
        return Err(io::Error::other(
            "report retention preview identity or digest mismatch",
        ));
    }
    Ok(Some((report_digest.clone(), retention_digest.clone())))
}

const STATES: [(&str, &str); 7] = [
    ("ready", "就绪"),
    ("blocked", "受阻"),
    ("in_flight", "进行中"),
    ("completed", "已完成"),
    ("failed", "失败"),
    ("cancelled", "已取消"),
    ("unknown", "待核实"),
];

fn state_label(state: &str) -> Option<&'static str> {
    STATES
        .iter()
        .find(|(key, _)| *key == state)
        .map(|(_, label)| *label)
}

#[derive(Clone, Copy, serde::Serialize)]
struct NodeStatus<'a> {
    node_id: &'a str,
    state: &'a str,
}

impl NodeStatus<'_> {
    fn zh(&self) -> String {
        format!(
            "{} {}",
            state_label(self.state).unwrap_or("未知"),
            terminal_safe_json(&serde_json::json!(self.node_id))
        )
    }
}

#[derive(serde::Serialize)]
struct SummaryRow<'a> {
    #[serde(flatten)]
    node: NodeStatus<'a>,
    waiting_for: Vec<NodeStatus<'a>>,
}

// Summarize only a fully assembled review. Filtering never hides a prerequisite
// from a displayed node, and the summary cannot supply a confirmation digest.
fn print_summary(
    review: &ReviewedPlan,
    filter: Option<&str>,
    trace: Option<&str>,
    zh: bool,
) -> io::Result<()> {
    let graph =
        crate::plan_runtime::graph(&review.graph().to_string()).map_err(io::Error::other)?;
    let mut counts: BTreeMap<_, usize> = STATES.iter().map(|(key, _)| (*key, 0)).collect();
    let mut states = BTreeMap::new();
    for node in review.nodes() {
        *counts
            .get_mut(node.state.as_str())
            .ok_or_else(|| io::Error::other("unexpected plan state"))? += 1;
        states.insert(node.node_id.as_str(), node.state.as_str());
    }
    let mut nodes = Vec::new();
    for task in graph.tasks() {
        let node_id = task.id().as_str();
        let state = *states
            .get(node_id)
            .ok_or_else(|| io::Error::other("missing plan node"))?;
        if filter.is_some_and(|selected| selected != state) {
            continue;
        }
        let mut waiting_for = Vec::new();
        for dependency in task.dependencies() {
            let node_id = dependency.as_str();
            let state = *states
                .get(node_id)
                .ok_or_else(|| io::Error::other("missing plan dependency"))?;
            if state != "completed" {
                waiting_for.push(NodeStatus { node_id, state });
            }
        }
        nodes.push(SummaryRow {
            node: NodeStatus { node_id, state },
            waiting_for,
        });
    }
    let total = review.nodes().len();
    let shown = nodes.len();
    let plan_id = review.plan_id();
    let mut out = io::stdout().lock();
    if let Some(target) = trace {
        return trace::print(&mut out, plan_id, &nodes, target, zh);
    }
    if !zh {
        let value = serde_json::json!({
            "plan_id": plan_id, "state_filter": filter, "total": total, "shown": shown,
            "counts": counts, "nodes": nodes
        });
        return writeln!(out, "{}", terminal_safe_json(&value));
    }
    write!(out, "计划 {plan_id} · 共 {total} 项 · 显示 {shown} 项")?;
    if let Some(label) = filter.and_then(state_label) {
        write!(out, " · 筛选 {label}")?;
    }
    writeln!(out)?;
    let totals = STATES
        .iter()
        .map(|(key, label)| format!("{label} {}", counts[key]))
        .collect::<Vec<_>>();
    writeln!(out, "{}", totals.join(" · "))?;
    for row in nodes {
        write!(out, "  {}", row.node.zh())?;
        if !row.waiting_for.is_empty() {
            let waiting = row
                .waiting_for
                .iter()
                .map(NodeStatus::zh)
                .collect::<Vec<_>>();
            write!(out, " · 等待 {}", waiting.join("、"))?;
        }
        writeln!(out)?;
    }
    Ok(())
}

pub fn run(retire: bool, mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let plan = arguments
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(usage)?;
    let mut context_file = None;
    let mut socket = None;
    let mut confirmation = None;
    let mut retain_report = false;
    let mut summary = false;
    let mut zh = false;
    let mut state = None;
    let mut trace = None;
    while let Some(flag) = arguments.next() {
        if !retire && flag == "--summary" && !summary {
            summary = true;
            continue;
        }
        if !retire && flag == "--zh" && !zh {
            zh = true;
            continue;
        }
        if flag == "--retain-report" {
            if !retire || retain_report {
                return Err(usage());
            }
            retain_report = true;
            continue;
        }
        let value = arguments.next().ok_or_else(usage)?;
        match flag.to_str() {
            Some("--context") if context_file.is_none() => {
                context_file = Some(PathBuf::from(value))
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(value)),
            Some("--trace") if !retire && state.is_none() && trace.is_none() => {
                let id = value.into_string().map_err(|_| usage())?;
                trace = Some(jagent::planning::PlanTaskId::new(id).map_err(|_| usage())?);
            }
            Some("--state") if !retire && state.is_none() && trace.is_none() => {
                let selected = value.into_string().map_err(|_| usage())?;
                state_label(&selected).ok_or_else(usage)?;
                state = Some(selected);
            }
            Some("--confirm-digest") if retire && confirmation.is_none() => {
                confirmation = Some(value.into_string().map_err(|_| usage())?)
            }
            _ => return Err(usage()),
        }
    }
    if retire && !retain_report && confirmation.is_none() {
        return Err(usage());
    }
    let context = read_context(context_file, usage)?;
    let mut controller = PlanController::default();
    let request = controller
        .begin_review(plan.clone(), context.clone())
        .map_err(io::Error::other)?;
    let mut client = connect_operator(socket, "plan-operator")?;
    client.send(request)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while controller.reviewed().is_none() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "plan review timed out",
            ));
        }
        for reply in client.poll_until(deadline)? {
            if let Some(error) = service_error(&reply) {
                return Err(error);
            }
            if let Some(next) = controller.observe(&reply).map_err(io::Error::other)? {
                client.send(next)?;
            }
        }
    }
    if summary || zh || state.is_some() || trace.is_some() {
        return print_summary(
            controller.reviewed().expect("review completed"),
            state.as_deref(),
            trace.as_ref().map(|id| id.as_str()),
            zh,
        );
    }
    let retention = if retain_report {
        client.send(companion_protocol::Request::PlanReportRetentionPreview {
            context: context.clone(),
            plan_id: plan.clone(),
        })?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let review = loop {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "report retention preview timed out",
                ));
            }
            let mut observed = None;
            for reply in client.poll_until(deadline)? {
                if let Some(error) = service_error(&reply) {
                    return Err(error);
                }
                if let Reply::PlanResult { status, .. } = &reply {
                    return Err(io::Error::other(status.clone()));
                }
                if let Some(review) = retention_review(
                    &reply,
                    &plan,
                    &context,
                    controller
                        .reviewed()
                        .and_then(|review| review.retirement_digest()),
                )? {
                    observed = Some(review);
                }
            }
            if let Some(review) = observed {
                break review;
            }
        };
        Some(review)
    } else {
        None
    };
    let mut rendered = controller.reviewed().expect("review completed").render();
    if let Some((report_digest, retention_digest)) = &retention {
        let mut value: serde_json::Value =
            serde_json::from_str(&rendered).map_err(io::Error::other)?;
        value["report_digest"] = serde_json::json!(report_digest);
        value["retention_digest"] = serde_json::json!(retention_digest);
        rendered = companion_client::terminal_safe_json(&value);
    }
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{rendered}")?;
    stdout.flush()?;
    if !retire || (retain_report && confirmation.is_none()) {
        return Ok(());
    }
    let confirmation = confirmation.expect("explicit argument required");
    let request = if let Some((_, retention_digest)) = retention {
        if confirmation != retention_digest {
            return Err(io::Error::other(
                "report retention confirmation digest mismatch",
            ));
        }
        companion_protocol::Request::PlanRetireRetainingReport {
            context,
            plan_id: plan.clone(),
            retention_digest,
        }
    } else {
        controller
            .confirm_retirement(&confirmation)
            .map_err(io::Error::other)?
    };
    client.send(request)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "retirement outcome unknown; inspect the same plan before any retry",
            ));
        }
        for reply in client.poll_until(deadline)? {
            if let Some(error) = service_error(&reply) {
                return Err(error);
            }
            if let Reply::PlanResult {
                plan_id: Some(id),
                status,
            } = reply
            {
                if id != plan {
                    return Err(io::Error::other("retirement reply identifies another plan"));
                }
                let expected = if retain_report {
                    "plan_retired_report_retained"
                } else {
                    "plan_retired"
                };
                if status != expected {
                    return Err(io::Error::other(status));
                }
                eprintln!("{expected} {id}");
                return Ok(());
            }
        }
    }
}

fn report_usage() -> io::Error {
    io::Error::other("usage: jcompaniond --plan-report PLAN_ID --context FILE --confirm-digest DIGEST [--socket PATH]\n       jcompaniond --plan-report-read PLAN_ID --context FILE [--socket PATH]")
}
fn report_digest_valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Explicit local-operator seal/read. Buffer and authenticate every byte before stdout.
pub fn run_report(seal: bool, mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let plan = arguments
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(report_usage)?;
    let (mut context_file, mut socket, mut confirmation) = (None, None, None);
    while let Some(flag) = arguments.next() {
        let value = arguments.next().ok_or_else(report_usage)?;
        match flag.to_str() {
            Some("--context") if context_file.is_none() => {
                context_file = Some(PathBuf::from(value))
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(value)),
            Some("--confirm-digest") if seal && confirmation.is_none() => {
                confirmation = Some(value.into_string().map_err(|_| report_usage())?)
            }
            _ => return Err(report_usage()),
        }
    }
    if seal
        && confirmation
            .as_ref()
            .is_none_or(|digest| !report_digest_valid(digest))
    {
        return Err(report_usage());
    }
    let context = read_context(context_file, report_usage)?;
    let mut report = ReportBuffer::new(plan.clone(), context.clone(), None);
    let first = if seal {
        companion_protocol::Request::PlanReportSeal {
            context: context.clone(),
            plan_id: plan.clone(),
            evidence_digest: confirmation.expect("explicit digest required"),
        }
    } else {
        report.request()
    };
    if !companion_protocol::identifier(&plan) || !companion_protocol::valid_context(&context) {
        return Err(report_usage());
    }
    let mut client = connect_operator(socket, "plan-report-operator")?;
    client.send(first)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut awaiting_seal = seal;
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "plan report outcome unknown. Read the same plan report before any retry.",
            ));
        }
        let mut completed = false;
        for reply in client.poll_until(deadline)? {
            if let Some(error) = service_error(&reply) {
                return Err(error);
            }
            match reply {
                Reply::PlanResult { plan_id, status } if awaiting_seal => {
                    if plan_id.as_deref() != Some(plan.as_str()) {
                        return Err(io::Error::other(
                            "plan report reply identifies another plan",
                        ));
                    }
                    if status != "plan_report_sealed" {
                        return Err(io::Error::other(status));
                    }
                    awaiting_seal = false;
                    client.send(report.request())?;
                }
                page @ Reply::PlanReportPage { .. } if !awaiting_seal && !completed => {
                    completed = report.page(page)?;
                    if !completed {
                        client.send(report.request())?;
                    }
                }
                Reply::PlanResult { plan_id, status } => {
                    if plan_id.as_deref() != Some(plan.as_str()) {
                        return Err(io::Error::other(
                            "plan report reply identifies another plan",
                        ));
                    }
                    return Err(io::Error::other(status));
                }
                Reply::PlanReportPage { .. } => {
                    return Err(io::Error::other("unexpected plan report response"))
                }
                _ => {}
            }
        }
        if completed {
            let mut stdout = io::stdout().lock();
            stdout.write_all(report.bytes().expect("verified complete report"))?;
            stdout.write_all(b"\n")?;
            return stdout.flush();
        }
    }
}

fn report_catalog_usage() -> io::Error {
    io::Error::other("usage: jcompaniond --plan-report-list --context FILE [--socket PATH]")
}

/// Read the exact scope's explicitly retained report grants before rendering one JSON value.
pub fn run_report_catalog(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (mut context_file, mut socket) = (None, None);
    while let Some(flag) = arguments.next() {
        let value = arguments.next().ok_or_else(report_catalog_usage)?;
        match flag.to_str() {
            Some("--context") if context_file.is_none() => {
                context_file = Some(PathBuf::from(value))
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(value)),
            _ => return Err(report_catalog_usage()),
        }
    }
    let context = read_context(context_file, report_catalog_usage)?;
    if !companion_protocol::valid_context(&context) {
        return Err(report_catalog_usage());
    }
    let mut client = connect_operator(socket, "plan-report-list")?;
    let mut catalog = ReportCatalogBuffer::new(context);
    client.send(catalog.request())?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "retained plan report catalog timed out",
            ));
        }
        let mut completed = false;
        for reply in client.poll_until(deadline)? {
            if let Some(error) = service_error(&reply) {
                return Err(error);
            }
            match reply {
                page @ Reply::PlanReportCatalogPage { .. } if !completed => {
                    completed = catalog.page(page)?;
                    if !completed {
                        client.send(catalog.request())?;
                    }
                }
                Reply::PlanResult {
                    plan_id: None,
                    status,
                } => return Err(io::Error::other(status)),
                Reply::PlanResult { .. } | Reply::PlanReportCatalogPage { .. } => {
                    return Err(io::Error::other(
                        "unexpected retained plan report catalog response",
                    ));
                }
                _ => {}
            }
        }
        if completed {
            let catalog = catalog.into_catalog().expect("verified complete catalog");
            let value = serde_json::json!({
                "context": catalog.context,
                "catalog_digest": catalog.catalog_digest,
                "reports": catalog.reports,
            });
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{}", companion_client::terminal_safe_json(&value))?;
            return stdout.flush();
        }
    }
}

fn report_release_usage() -> io::Error {
    io::Error::other("usage: jcompaniond --plan-report-release PLAN_ID --context FILE [--confirm-digest RELEASE_DIGEST] [--socket PATH]")
}

fn release_review(
    reply: &Reply,
    plan: &str,
    expected: &ContextRef,
) -> io::Result<Option<(String, String)>> {
    let Reply::PlanReportReleaseReview {
        context,
        plan_id,
        report_digest,
        release_digest,
    } = reply
    else {
        return Ok(None);
    };
    if plan_id != plan
        || context != expected
        || !report_digest_valid(report_digest)
        || !report_digest_valid(release_digest)
    {
        return Err(io::Error::other(
            "report access release preview identity or digest mismatch",
        ));
    }
    Ok(Some((report_digest.clone(), release_digest.clone())))
}

/// Preview the exact retained grant, then release it only with explicit confirmation.
pub fn run_report_release(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let plan = arguments
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(report_release_usage)?;
    let (mut context_file, mut socket, mut confirmation) = (None, None, None);
    while let Some(flag) = arguments.next() {
        let value = arguments.next().ok_or_else(report_release_usage)?;
        match flag.to_str() {
            Some("--context") if context_file.is_none() => {
                context_file = Some(PathBuf::from(value))
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(value)),
            Some("--confirm-digest") if confirmation.is_none() => {
                confirmation = Some(value.into_string().map_err(|_| report_release_usage())?)
            }
            _ => return Err(report_release_usage()),
        }
    }
    let context = read_context(context_file, report_release_usage)?;
    if !companion_protocol::identifier(&plan)
        || !companion_protocol::valid_context(&context)
        || confirmation
            .as_ref()
            .is_some_and(|digest| !report_digest_valid(digest))
    {
        return Err(report_release_usage());
    }
    let mut client = connect_operator(socket, "plan-report-release")?;
    client.send(companion_protocol::Request::PlanReportReleasePreview {
        context: context.clone(),
        plan_id: plan.clone(),
    })?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let (report_digest, release_digest) = loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "report access release preview timed out",
            ));
        }
        let mut observed = None;
        for reply in client.poll_until(deadline)? {
            if let Some(error) = service_error(&reply) {
                return Err(error);
            }
            if let Reply::PlanResult { plan_id, status } = &reply {
                if plan_id.as_deref() != Some(plan.as_str()) {
                    return Err(io::Error::other(
                        "report access release reply identifies another plan",
                    ));
                }
                return Err(io::Error::other(status.clone()));
            }
            if let Some(review) = release_review(&reply, &plan, &context)? {
                if observed.replace(review).is_some() {
                    return Err(io::Error::other("duplicate report access release preview"));
                }
            }
        }
        if let Some(review) = observed {
            break review;
        }
    };
    let value = serde_json::json!({
        "context": context,
        "plan_id": plan,
        "report_digest": report_digest,
        "release_digest": release_digest,
    });
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{}", companion_client::terminal_safe_json(&value))?;
    stdout.flush()?;
    let Some(confirmation) = confirmation else {
        return Ok(());
    };
    if confirmation != release_digest {
        return Err(io::Error::other(
            "report access release confirmation digest mismatch",
        ));
    }
    client.send(companion_protocol::Request::PlanReportRelease {
        context,
        plan_id: plan.clone(),
        release_digest,
    })?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "report access release outcome unknown; list retained reports in the same context before retrying",
            ));
        }
        for reply in client.poll_until(deadline)? {
            if let Some(error) = service_error(&reply) {
                return Err(error);
            }
            match reply {
                Reply::PlanResult { plan_id, status } => {
                    if plan_id.as_deref() != Some(plan.as_str()) {
                        return Err(io::Error::other(
                            "report access release reply identifies another plan",
                        ));
                    }
                    if status != "plan_report_access_released" {
                        return Err(io::Error::other(status));
                    }
                    eprintln!("plan_report_access_released {plan}");
                    return Ok(());
                }
                Reply::PlanReportReleaseReview { .. } => {
                    return Err(io::Error::other(
                        "unexpected report access release preview after confirmation",
                    ));
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod report_tests {
    use super::*;

    #[test]
    fn release_preview_requires_exact_scope_plan_and_canonical_digests() {
        let context = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision: 1,
        };
        let review = Reply::PlanReportReleaseReview {
            context: context.clone(),
            plan_id: "plan-1".into(),
            report_digest: "a".repeat(64),
            release_digest: "b".repeat(64),
        };
        assert_eq!(
            release_review(&review, "plan-1", &context).unwrap(),
            Some(("a".repeat(64), "b".repeat(64)))
        );
        assert!(release_review(&review, "another-plan", &context).is_err());
        let mut changed = context.clone();
        changed.revision += 1;
        assert!(release_review(&review, "plan-1", &changed).is_err());
        for field in ["report_digest", "release_digest"] {
            let mut value = serde_json::to_value(&review).unwrap();
            value[field] = serde_json::json!("A".repeat(64));
            let invalid = serde_json::from_value(value).unwrap();
            assert!(release_review(&invalid, "plan-1", &context).is_err());
        }
    }

    #[test]
    fn retention_preview_pins_exact_plan_context_and_both_digests() {
        let context = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision: 1,
        };
        let valid = Reply::PlanReportRetentionReview {
            plan_id: "plan-1".into(),
            context: context.clone(),
            report_digest: "a".repeat(64),
            retention_digest: "b".repeat(64),
            retirement_digest: "c".repeat(64),
        };
        assert_eq!(
            retention_review(&valid, "plan-1", &context, Some(&"c".repeat(64))).unwrap(),
            Some(("a".repeat(64), "b".repeat(64)))
        );
        assert!(retention_review(&valid, "other-plan", &context, Some(&"c".repeat(64))).is_err());
        assert!(retention_review(&valid, "plan-1", &context, Some(&"d".repeat(64))).is_err());
        assert!(retention_review(&valid, "plan-1", &context, None).is_err());
        let mut changed = context.clone();
        changed.revision += 1;
        assert!(retention_review(&valid, "plan-1", &changed, Some(&"c".repeat(64))).is_err());
        for report in [true, false] {
            let mut invalid = valid.clone();
            if let Reply::PlanReportRetentionReview {
                report_digest,
                retention_digest,
                ..
            } = &mut invalid
            {
                if report {
                    *report_digest = "INVALID".into();
                } else {
                    *retention_digest = "a".repeat(63);
                }
            }
            assert!(retention_review(&invalid, "plan-1", &context, Some(&"c".repeat(64))).is_err());
        }
    }
}
