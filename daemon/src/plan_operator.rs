//! Standard local operator CLI over the same shared plan review controller.
use companion_client::{plans::PlanController, Client};
use companion_protocol::{ContextRef, Reply};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

fn usage() -> io::Error {
    io::Error::other("usage: jcompaniond --plan-review PLAN_ID --context FILE [--socket PATH]\n       jcompaniond --plan-retire PLAN_ID --context FILE --confirm-digest OBSERVED_DIGEST [--socket PATH]\n       jcompaniond --plan-retire PLAN_ID --context FILE --retain-report [--confirm-digest RETENTION_DIGEST] [--socket PATH]")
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

pub fn run(retire: bool, mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let plan = arguments
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(usage)?;
    let mut context_file = None;
    let mut socket = None;
    let mut confirmation = None;
    let mut retain_report = false;
    while let Some(flag) = arguments.next() {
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
        for reply in client.poll()? {
            if let Some(error) = service_error(&reply) {
                return Err(error);
            }
            if let Some(next) = controller.observe(&reply).map_err(io::Error::other)? {
                client.send(next)?;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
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
            for reply in client.poll()? {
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
            std::thread::sleep(Duration::from_millis(5));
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
        for reply in client.poll()? {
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
        std::thread::sleep(Duration::from_millis(5));
    }
}

const REPORT_LIMIT: usize = 512 * 1024;

fn report_usage() -> io::Error {
    io::Error::other("usage: jcompaniond --plan-report PLAN_ID --context FILE --confirm-digest DIGEST [--socket PATH]\n       jcompaniond --plan-report-read PLAN_ID --context FILE [--socket PATH]")
}
fn report_digest_valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct ReportBuffer {
    plan: String,
    context: ContextRef,
    digest: Option<String>,
    bytes: Vec<u8>,
}
impl ReportBuffer {
    fn request(&self) -> companion_protocol::Request {
        companion_protocol::Request::PlanReportRead {
            context: self.context.clone(),
            plan_id: self.plan.clone(),
            offset: self.bytes.len() as u32,
            report_digest: self.digest.clone(),
        }
    }
    fn page(&mut self, reply: Reply) -> io::Result<bool> {
        let Reply::PlanReportPage {
            plan_id,
            context,
            digest,
            offset,
            data,
            next_offset,
        } = reply
        else {
            return Err(io::Error::other("expected a plan report page"));
        };
        let end = self
            .bytes
            .len()
            .checked_add(data.len())
            .ok_or_else(|| io::Error::other("report too large"))?;
        if plan_id != self.plan
            || context != self.context
            || offset as usize != self.bytes.len()
            || !report_digest_valid(&digest)
            || self.digest.as_ref().is_some_and(|pinned| pinned != &digest)
            || data.is_empty()
            || end > REPORT_LIMIT
            || next_offset.is_some_and(|next| next as usize != end || end >= REPORT_LIMIT)
        {
            return Err(io::Error::other(
                "plan report identity, digest, size or cursor mismatch",
            ));
        }
        self.digest = Some(digest);
        self.bytes.extend_from_slice(data.as_bytes());
        if next_offset.is_some() {
            return Ok(false);
        }
        use sha2::{Digest, Sha256};
        if format!("{:x}", Sha256::digest(&self.bytes))
            != *self.digest.as_ref().expect("validated page digest")
        {
            return Err(io::Error::other("plan report content digest mismatch"));
        }
        companion_protocol::strict_json::parse(&self.bytes)
            .map_err(|_| io::Error::other("invalid plan report JSON"))?;
        let text = std::str::from_utf8(&self.bytes).map_err(io::Error::other)?;
        if text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }) {
            return Err(io::Error::other(
                "plan report is not terminal-safe compact JSON",
            ));
        }
        Ok(true)
    }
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
    let mut report = ReportBuffer {
        plan: plan.clone(),
        context: context.clone(),
        digest: None,
        bytes: Vec::new(),
    };
    let first = if seal {
        companion_protocol::Request::PlanReportSeal {
            context,
            plan_id: plan.clone(),
            evidence_digest: confirmation.expect("explicit digest required"),
        }
    } else {
        report.request()
    };
    if !companion_protocol::identifier(&plan) || !companion_protocol::valid_context(&report.context)
    {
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
        for reply in client.poll()? {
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
            stdout.write_all(&report.bytes)?;
            stdout.write_all(b"\n")?;
            return stdout.flush();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct ReportCatalogBuffer {
    context: ContextRef,
    digest: Option<String>,
    reports: Vec<companion_protocol::RetainedPlanReportEntry>,
}

impl ReportCatalogBuffer {
    fn request(&self) -> companion_protocol::Request {
        companion_protocol::Request::PlanReportCatalog {
            context: self.context.clone(),
            offset: self.reports.len() as u32,
            catalog_digest: self.digest.clone(),
        }
    }

    fn page(&mut self, reply: Reply) -> io::Result<bool> {
        let Reply::PlanReportCatalogPage {
            context,
            offset,
            catalog_digest,
            reports,
            next_offset,
        } = reply
        else {
            return Err(io::Error::other(
                "expected a retained plan report catalog page",
            ));
        };
        let end = self.reports.len() + reports.len();
        let mut previous = self.reports.last().map(|entry| entry.plan_id.as_str());
        for entry in &reports {
            if !companion_protocol::identifier(&entry.plan_id)
                || !report_digest_valid(&entry.report_digest)
                || entry.available != entry.label.is_some()
                || entry.label.as_ref().is_some_and(|label| {
                    label.trim().is_empty()
                        || label.chars().count() > 120
                        || label.chars().any(char::is_control)
                })
                || previous.is_some_and(|id| id >= entry.plan_id.as_str())
            {
                return Err(io::Error::other(
                    "invalid or unordered retained report entry",
                ));
            }
            previous = Some(&entry.plan_id);
        }
        if context != self.context
            || offset as usize != self.reports.len()
            || !report_digest_valid(&catalog_digest)
            || self
                .digest
                .as_ref()
                .is_some_and(|pinned| pinned != &catalog_digest)
            || reports.len() > companion_protocol::RETAINED_PLAN_REPORTS_PAGE_SIZE
            || end > companion_protocol::MAX_RETAINED_PLAN_REPORTS
            || (reports.is_empty() && offset != 0)
            || next_offset.is_some_and(|next| {
                next as usize != end
                    || reports.len() != companion_protocol::RETAINED_PLAN_REPORTS_PAGE_SIZE
                    || end >= companion_protocol::MAX_RETAINED_PLAN_REPORTS
            })
        {
            return Err(io::Error::other(
                "retained report catalog context, digest or cursor mismatch",
            ));
        }
        self.digest = Some(catalog_digest);
        self.reports.extend(reports);
        Ok(next_offset.is_none())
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
    let mut catalog = ReportCatalogBuffer {
        context,
        digest: None,
        reports: Vec::new(),
    };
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
        for reply in client.poll()? {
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
            let value = serde_json::json!({
                "context": catalog.context,
                "catalog_digest": catalog.digest.expect("validated catalog page"),
                "reports": catalog.reports,
            });
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{}", companion_client::terminal_safe_json(&value))?;
            return stdout.flush();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod report_tests {
    use super::*;
    use sha2::{Digest, Sha256};
    fn buffer() -> ReportBuffer {
        ReportBuffer {
            plan: "plan-1".into(),
            context: ContextRef {
                host_id: "host".into(),
                pane_id: "pane".into(),
                task_id: None,
                project_id: Some("project".into()),
                revision: 1,
            },
            digest: None,
            bytes: Vec::new(),
        }
    }
    fn page(
        buffer: &ReportBuffer,
        whole: &str,
        offset: u32,
        data: &str,
        next_offset: Option<u32>,
    ) -> Reply {
        Reply::PlanReportPage {
            plan_id: buffer.plan.clone(),
            context: buffer.context.clone(),
            digest: format!("{:x}", Sha256::digest(whole.as_bytes())),
            offset,
            data: data.into(),
            next_offset,
        }
    }
    #[test]
    fn retention_preview_pins_exact_plan_context_and_both_digests() {
        let context = buffer().context;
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

    fn catalog_buffer() -> ReportCatalogBuffer {
        ReportCatalogBuffer {
            context: buffer().context,
            digest: None,
            reports: Vec::new(),
        }
    }

    fn catalog_page(
        context: ContextRef,
        offset: u32,
        count: u32,
        next_offset: Option<u32>,
    ) -> Reply {
        Reply::PlanReportCatalogPage {
            context,
            offset,
            catalog_digest: "a".repeat(64),
            reports: (offset..offset + count)
                .map(|index| companion_protocol::RetainedPlanReportEntry {
                    plan_id: format!("plan-{index:03}"),
                    report_digest: "b".repeat(64),
                    label: Some(format!("Report {index}")),
                    available: true,
                })
                .collect(),
            next_offset,
        }
    }

    #[test]
    fn retained_report_catalog_collects_exact_bounded_pages_and_unavailable_rows() {
        let mut catalog = catalog_buffer();
        let first = catalog_page(catalog.context.clone(), 0, 8, Some(8));
        assert!(!catalog.page(first).unwrap());
        assert!(matches!(
            catalog.request(),
            companion_protocol::Request::PlanReportCatalog {
                offset: 8,
                catalog_digest: Some(_),
                ..
            }
        ));
        let mut final_page = catalog_page(catalog.context.clone(), 8, 1, None);
        if let Reply::PlanReportCatalogPage { reports, .. } = &mut final_page {
            reports[0].available = false;
            reports[0].label = None;
        }
        assert!(catalog.page(final_page).unwrap());
        assert_eq!(catalog.reports.len(), 9);
        let mut empty = catalog_buffer();
        assert!(empty
            .page(catalog_page(empty.context.clone(), 0, 0, None))
            .unwrap());
    }

    #[test]
    fn retained_report_catalog_rejects_stale_scope_digest_order_and_cursor() {
        for kind in 0..10 {
            let mut catalog = catalog_buffer();
            let mut page = catalog_page(catalog.context.clone(), 0, 8, Some(8));
            if let Reply::PlanReportCatalogPage {
                context,
                offset,
                catalog_digest,
                reports,
                next_offset,
            } = &mut page
            {
                match kind {
                    0 => context.revision += 1,
                    1 => *offset = 8,
                    2 => *catalog_digest = "A".repeat(64),
                    3 => reports[1].plan_id = reports[0].plan_id.clone(),
                    4 => reports[0].report_digest.clear(),
                    5 => *next_offset = Some(7),
                    6 => reports[0].label = None,
                    7 => reports[0].label = Some("x".repeat(121)),
                    8 => reports[0].label = Some("unsafe\nlabel".into()),
                    _ => reports.clear(),
                }
            }
            assert!(catalog.page(page).is_err(), "case {kind}");
            assert!(catalog.reports.is_empty());
        }
        let mut catalog = catalog_buffer();
        assert!(!catalog
            .page(catalog_page(catalog.context.clone(), 0, 8, Some(8)))
            .unwrap());
        let mut stale = catalog_page(catalog.context.clone(), 8, 1, None);
        if let Reply::PlanReportCatalogPage { catalog_digest, .. } = &mut stale {
            *catalog_digest = "c".repeat(64);
        }
        assert!(catalog.page(stale).is_err());
        assert_eq!(catalog.reports.len(), 8);
    }

    #[test]
    fn verified_report_uses_byte_offsets_and_preserves_json_bytes() {
        let mut b = buffer();
        let json = "{\"result\":\"验证\"}";
        let split = json.find('验').unwrap() + "验".len();
        assert!(!b
            .page(page(&b, json, 0, &json[..split], Some(split as u32)))
            .unwrap());
        assert!(
            matches!(b.request(),companion_protocol::Request::PlanReportRead{offset,report_digest:Some(_),..} if offset==split as u32)
        );
        assert!(b
            .page(page(&b, json, split as u32, &json[split..], None))
            .unwrap());
        assert_eq!(b.bytes, json.as_bytes());
    }
    #[test]
    fn verified_report_rejects_mismatches_empty_duplicate_and_unsafe_content() {
        let json = "{\"ok\":true}";
        for kind in 0..7 {
            let mut b = buffer();
            let mut p = page(&b, json, 0, json, None);
            if let Reply::PlanReportPage {
                plan_id,
                context,
                digest,
                offset,
                data,
                next_offset,
            } = &mut p
            {
                match kind {
                    0 => *plan_id = "other".into(),
                    1 => context.revision += 1,
                    2 => *digest = "a".repeat(64),
                    3 => *offset = 1,
                    4 => data.clear(),
                    5 => *next_offset = Some(1),
                    _ => *digest = "invalid".into(),
                }
            }
            assert!(b.page(p).is_err());
        }
        for text in [
            "not JSON",
            "{\"a\":1,\"a\":2}",
            "{\"x\":\"\u{202e}\"}",
            "{\"x\":1}\n",
        ] {
            let mut b = buffer();
            assert!(b.page(page(&b, text, 0, text, None)).is_err());
        }
        let mut b = buffer();
        assert!(!b.page(page(&b, json, 0, &json[..1], Some(1))).unwrap());
        assert!(b.page(page(&b, json, 0, &json[..1], Some(1))).is_err());
        let mut b = buffer();
        let large = "x".repeat(REPORT_LIMIT + 1);
        assert!(b.page(page(&b, &large, 0, &large, None)).is_err());
    }
}
