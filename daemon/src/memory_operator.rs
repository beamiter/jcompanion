//! Explicit local memory management through authenticated host IPC.
mod duplicates;
mod expiring;
mod preview;
mod stats;
mod write;
mod zh;
pub use expiring::expiring;
pub use preview::preview;
pub use stats::stats;
pub use write::{add, delete, edit, rename, set_expiry, set_kind};

use companion_client::{terminal_safe_json, Client};
use companion_protocol::*;
use std::{
    ffi::OsString,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

fn usage() -> io::Error {
    io::Error::other("usage: jcompaniond --memory-confidence ENTRY_ID --scope global|project:ID|task:ID --value 0..1000|unknown [--half-life-ms INTERVAL] [--socket PATH]")
}

#[derive(Clone, Copy)]
enum Action {
    Confidence(i64),
    Add,
    Edit,
    Delete,
    Index,
    Search,
    Stats,
    Preview { explain: bool },
    Expiring,
    SetExpiry,
    Duplicates,
    Rename,
    SetKind,
    ReadOnly(&'static str),
}

impl Action {
    fn wait(self, client: &mut Client, matches: impl Fn(&Reply) -> bool) -> io::Result<Reply> {
        wait_until(
            client,
            Instant::now() + Duration::from_secs(10),
            !matches!(self, Self::Confidence(_)),
            matches,
        )
    }
}

// Before approving a new entry, any lock invalidates the review. After
// submission a writer still needs the actual commit or rejection receipt.
fn wait_until(
    client: &mut Client,
    deadline: Instant,
    withdraw_on_lock: bool,
    matches: impl Fn(&Reply) -> bool,
) -> io::Result<Reply> {
    loop {
        let replies = client.poll_until(deadline)?;
        if withdraw_on_lock
            && replies
                .iter()
                .any(|r| matches!(r, Reply::DialogueHistoryWithdrawn { .. }))
        {
            return Err(io::Error::other("desktop_locked_or_unknown"));
        }
        for reply in replies {
            match &reply {
                Reply::Rejected { reason } | Reply::OperationError { reason, .. } => {
                    return Err(io::Error::other(reason.clone()));
                }
                Reply::MemoryResult { status, .. }
                    if !matches!(
                        status.as_str(),
                        "committed"
                            | "cancelled"
                            | "paused"
                            | "resumed"
                            | "management_scope_granted_not_model_access"
                    ) =>
                {
                    return Err(io::Error::other(status.clone()));
                }
                _ => {}
            }
            if matches(&reply) {
                return Ok(reply);
            }
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "memory outcome unknown; inspect the same entry before retrying",
            ));
        }
    }
}

fn confirm_on(mut output: impl Write, value: serde_json::Value) -> io::Result<bool> {
    writeln!(output, "{}", terminal_safe_json(&value))?;
    write!(output, "Approve this exact review? [y/N] ")?;
    output.flush()?;
    read_confirmation("y")
}

fn read_confirmation(expected: &str) -> io::Result<bool> {
    let mut answer = String::new();
    io::stdin().lock().take(257).read_line(&mut answer)?;
    Ok(answer.len() <= 256 && answer.trim() == expected)
}

fn parse_scope(argument: &str) -> Option<MemoryScope> {
    let scope = if argument == "global" {
        MemoryScope::Global
    } else if let Some(id) = argument.strip_prefix("project:") {
        MemoryScope::Project(id.into())
    } else {
        MemoryScope::Task(argument.strip_prefix("task:")?.into())
    };
    valid_scope(&scope).then_some(scope)
}

pub fn run(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let id: i64 = arguments
        .next()
        .and_then(|s| s.into_string().ok())
        .and_then(|s| s.parse().ok())
        .filter(|id| *id > 0 && *id < i64::MAX)
        .ok_or_else(usage)?;
    let (mut scope, mut value, mut socket) = (None, None, None);
    let mut half_life_ms = None;
    while let Some(flag) = arguments.next() {
        let argument = arguments.next().ok_or_else(usage)?;
        match flag.to_str() {
            Some("--scope") if scope.is_none() => {
                scope = Some(argument.to_str().and_then(parse_scope).ok_or_else(usage)?);
            }
            Some("--value") if value.is_none() => {
                value = Some(if argument == "unknown" {
                    None
                } else {
                    Some(
                        argument
                            .to_str()
                            .and_then(|s| s.parse::<u16>().ok())
                            .filter(|value| *value <= 1000)
                            .ok_or_else(usage)?,
                    )
                });
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(argument)),
            Some("--half-life-ms") if half_life_ms.is_none() => {
                half_life_ms = Some(
                    argument
                        .to_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .filter(|value| *value > 0 && *value <= i64::MAX as u64)
                        .ok_or_else(usage)?,
                );
            }
            _ => return Err(usage()),
        }
    }
    let scope = scope.ok_or_else(usage)?;
    let confidence_permille = value.ok_or_else(usage)?;
    if confidence_permille.is_none() && half_life_ms.is_some() {
        return Err(usage());
    }
    let action = Action::Confidence(id);
    let Some((mut client, context)) = management_client(socket, &scope, action)? else {
        return Ok(());
    };
    client.send(Request::MemoryList {
        context: context.clone(),
        scope: scope.clone(),
        query: String::new(),
        before_id: Some(id + 1),
    })?;
    let Reply::MemoryListWithMetadata {
        entries,
        context: listed_context,
        scope: listed_scope,
        ..
    } = action.wait(&mut client, |r| {
        matches!(r, Reply::MemoryListWithMetadata { .. })
    })?
    else {
        unreachable!()
    };
    if listed_context != context || listed_scope != scope {
        return Err(io::Error::other("memory list context changed"));
    }
    let row = entries
        .into_iter()
        .find(|row| row.entry.id == id)
        .ok_or_else(|| io::Error::other("memory entry is outside the reviewed scope"))?;
    client.send(Request::MemoryPropose {
        context: context.clone(),
        change: MemoryChange::SetConfidence {
            id,
            expected_revision: row.entry.revision,
            confidence_permille,
            half_life_ms,
        },
    })?;
    let Reply::MemoryReview {
        review,
        context: reviewed_context,
    } = action.wait(&mut client, |r| matches!(r, Reply::MemoryReview { .. }))?
    else {
        unreachable!()
    };
    if review.target.as_ref() != Some(&row.entry)
        || reviewed_context != context
        || !matches!(&review.change, MemoryChange::SetConfidence {
        id: reviewed_id, expected_revision, confidence_permille: reviewed_confidence, half_life_ms: reviewed_half_life
    } if *reviewed_id == id && *expected_revision == row.entry.revision && *reviewed_confidence == confidence_permille && *reviewed_half_life == half_life_ms)
    {
        return Err(io::Error::other("memory confidence review changed"));
    }
    if !confirm_on(
        io::stdout(),
        serde_json::json!({"previous_metadata":row.metadata,"half_life_ms":half_life_ms,"review":review}),
    )? {
        client.send(Request::MemoryCancel {
            review_id: review.id,
        })?;
        return Ok(());
    }
    commit_review(&mut client, context, review.id, review.digest)?;
    println!("memory_confidence_committed {id}");
    Ok(())
}

fn commit_review(
    client: &mut Client,
    context: ContextRef,
    id: u64,
    digest: String,
) -> io::Result<()> {
    client.send(Request::MemoryApprove {
        context,
        review_id: id,
        digest,
    })?;
    let Reply::MemoryResult { status, review_id } = wait_until(
        client,
        Instant::now() + Duration::from_secs(10),
        false,
        |r| matches!(r, Reply::MemoryResult { .. }),
    )?
    else {
        unreachable!()
    };
    if status != "committed" || review_id != Some(id) {
        return Err(io::Error::other("invalid memory commit receipt"));
    }
    Ok(())
}

// A separate, non-rendering host has no ambient project or task access.
fn connect_management(
    socket: Option<PathBuf>,
    action: Action,
    include_metadata: bool,
) -> io::Result<(Client, ContextRef)> {
    let socket = socket
        .or_else(|| std::env::var_os("EVA_COMPANION_SOCKET").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(|p| PathBuf::from(p).join("jcompanion/eva.sock"))
        })
        .ok_or_else(|| io::Error::other("select the local daemon with --socket"))?;
    let session =
        std::env::var("XDG_SESSION_ID").map_err(|_| io::Error::other("XDG_SESSION_ID required"))?;
    let host_id = format!(
        "memory-review-{}-{}",
        std::process::id(),
        crate::storage::random_id()?
    );
    let context = ContextRef {
        host_id: host_id.clone(),
        pane_id: "memory-review".into(),
        task_id: None,
        project_id: None,
        revision: 1,
    };
    // Scope discovery needs withdrawal and lock notifications only.
    let mut requested = vec![
        HostFeature::WithdrawalResumeV1,
        HostFeature::DialogueHistoryV1,
    ];
    if include_metadata {
        requested.extend([
            HostFeature::VoiceTextV1,
            HostFeature::CognitionNoticeV1,
            HostFeature::CognitionProposalV1,
            HostFeature::MemoryManagementMetadataV1,
        ]);
        if !matches!(action, Action::Add | Action::Stats) {
            requested.push(HostFeature::MemoryConfidenceV1);
        }
        if matches!(action, Action::Index) {
            requested.push(HostFeature::MemoryIndexV1);
        } else if matches!(action, Action::Search) {
            requested.push(HostFeature::MemorySearchV1);
        } else if matches!(action, Action::Stats) {
            requested.push(HostFeature::MemoryStatsV1);
        } else if let Action::Preview { explain } = action {
            requested.push(HostFeature::MemoryPreviewV1);
            if explain {
                requested.push(HostFeature::MemoryPreviewExplainV1);
            }
        } else if matches!(action, Action::Expiring) {
            requested.push(HostFeature::MemoryExpiringV1);
        } else if matches!(action, Action::SetExpiry) {
            requested.push(HostFeature::MemorySetExpiryV1);
        } else if matches!(action, Action::Duplicates) {
            requested.push(HostFeature::MemoryDuplicatesV1);
        } else if matches!(action, Action::Rename) {
            requested.push(HostFeature::MemoryRenameV1);
        } else if matches!(action, Action::SetKind) {
            requested.push(HostFeature::MemorySetKindV1);
        }
        if matches!(action, Action::Add | Action::Edit) {
            requested.push(HostFeature::MemoryTypedV1);
        }
    }
    let mut client = Client::connect_with_features(
        socket,
        session,
        Host {
            id: host_id,
            incarnation: 1,
            surface_id: "local-memory-cli".into(),
            retirement: RetirementCapability::None,
        },
        requested.clone(),
    )?;
    let Reply::HostAccepted {
        features,
        connection_nonce,
        ..
    } = action
        .wait(&mut client, |r| matches!(r, Reply::HostAccepted { .. }))
        .map_err(|error| {
            // Only a schema rejection before admission permits a legacy read.
            if matches!(
                action,
                Action::Index
                    | Action::Search
                    | Action::Stats
                    | Action::Preview { .. }
                    | Action::Expiring
                    | Action::SetExpiry
                    | Action::Duplicates
                    | Action::Rename
                    | Action::SetKind
            ) && matches!(
                error.to_string().as_str(),
                "invalid_schema" | "invalid_host_features"
            ) {
                io::Error::new(io::ErrorKind::Unsupported, "memory index unavailable")
            } else {
                error
            }
        })?
    else {
        unreachable!()
    };
    if features != requested {
        return Err(io::Error::other("memory management features unavailable"));
    }
    client.send(Request::ActivateHost {
        connection_nonce: connection_nonce.clone(),
    })?;
    let Reply::HostActivated {
        admission_epoch, ..
    } = action.wait(&mut client, |r| matches!(r, Reply::HostActivated { .. }))?
    else {
        unreachable!()
    };
    client.send(Request::HostMetadata {
        connection_nonce,
        admission_epoch,
        metadata: HostMetadata::ContextObserved {
            context: context.clone(),
        },
    })?;
    Ok((client, context))
}

// Non-global scopes always need a management-only review on this connection.
fn management_client(
    socket: Option<PathBuf>,
    scope: &MemoryScope,
    action: Action,
) -> io::Result<Option<(Client, ContextRef)>> {
    management_client_with_prompt(socket, scope, action, false)
}

fn management_client_with_prompt(
    socket: Option<PathBuf>,
    scope: &MemoryScope,
    action: Action,
    zh: bool,
) -> io::Result<Option<(Client, ContextRef)>> {
    let (mut client, context) = connect_management(socket, action, true)?;
    if *scope != MemoryScope::Global {
        client.send(Request::MemoryScopeReviewRequested {
            context: context.clone(),
            scope: scope.clone(),
        })?;
        let Reply::MemoryScopeReview {
            review_id,
            digest,
            context: reviewed_context,
            scope: reviewed_scope,
        } = action.wait(&mut client, |r| {
            matches!(r, Reply::MemoryScopeReview { .. })
        })?
        else {
            unreachable!()
        };
        if reviewed_context != context || &reviewed_scope != scope {
            return Err(io::Error::other("memory scope review changed"));
        }
        let prompt = |operation: &str| {
            let review = serde_json::json!({
                "management_scope":scope, "model_retrieval_granted":false, "action":operation
            });
            if !zh {
                return confirm_on(io::stderr(), review);
            }
            let mut output = io::stderr().lock();
            writeln!(output, "{}", terminal_safe_json(&review))?;
            write!(
                output,
                "仅在本地查看 {}，不授权模型检索。输入 y 继续，回车取消 [y/N] ",
                scope_name(scope)
            )?;
            output.flush()?;
            read_confirmation("y")
        };
        let approved = match action {
            Action::Confidence(id) => confirm_on(
                io::stdout(),
                serde_json::json!({
                    "management_scope":scope,"model_retrieval_granted":false,"entry_id":id
                }),
            )?,
            Action::ReadOnly(operation) => prompt(operation)?,
            Action::Add => prompt("add")?,
            Action::Edit => prompt("edit")?,
            Action::Delete => prompt("delete")?,
            Action::Index => prompt("list")?,
            Action::Search => prompt("search")?,
            Action::Stats => prompt("stats")?,
            Action::Preview { explain: true } => prompt("preview_explain")?,
            Action::Preview { explain: false } => prompt("preview")?,
            Action::Expiring => prompt("expiring")?,
            Action::SetExpiry => prompt("set_expiry")?,
            Action::Duplicates => prompt("duplicates")?,
            Action::Rename => prompt("rename")?,
            Action::SetKind => prompt("set_kind")?,
        };
        if !approved {
            return Ok(None);
        }
        client.send(Request::MemoryScopeApprove {
            context: context.clone(),
            review_id,
            digest,
        })?;
        let Reply::MemoryResult { status, .. } =
            action.wait(&mut client, |r| matches!(r, Reply::MemoryResult { .. }))?
        else {
            unreachable!()
        };
        if status != "management_scope_granted_not_model_access" {
            return Err(io::Error::other(status));
        }
    }
    Ok(Some((client, context)))
}

fn scopes_usage() -> io::Error {
    io::Error::other(
        "usage: jcompaniond --memory-scopes [--after global|project:ID|task:ID] [--zh] [--socket PATH]",
    )
}

/// Use the existing name-only discovery request. Do not open a scope
/// review, read entries, or collect multiple pages without the user's input.
pub fn scopes(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (mut after, mut socket) = (None, None);
    let mut zh = false;
    while let Some(flag) = arguments.next() {
        if flag == "--zh" && !zh {
            zh = true;
            continue;
        }
        let argument = arguments.next().ok_or_else(scopes_usage)?;
        match flag.to_str() {
            Some("--after") if after.is_none() => {
                let name = argument.into_string().map_err(|_| scopes_usage())?;
                parse_scope(&name).ok_or_else(scopes_usage)?;
                after = Some(name);
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(argument)),
            _ => return Err(scopes_usage()),
        }
    }
    let (mut client, _) =
        connect_management(socket, Action::ReadOnly("scopes"), false).map_err(read_error)?;
    client
        .send(Request::MemoryScopes {
            after: after.clone(),
        })
        .map_err(read_error)?;
    let Reply::MemoryScopes { scopes, next_after } = Action::ReadOnly("scopes")
        .wait(&mut client, |r| matches!(r, Reply::MemoryScopes { .. }))
        .map_err(read_error)?
    else {
        unreachable!()
    };
    let names = scope_names(&scopes, after.as_deref(), next_after.as_deref())?;
    if zh {
        return zh::scopes(io::stdout().lock(), &names, next_after.as_deref());
    }
    let report = serde_json::json!({"scopes": names, "next_after": next_after});
    writeln!(io::stdout().lock(), "{}", terminal_safe_json(&report))
}

struct ScopeOptions {
    scope: MemoryScope,
    socket: Option<PathBuf>,
    zh: bool,
    explain: bool,
}

fn scope_options(
    mut arguments: impl Iterator<Item = OsString>,
    usage: fn() -> io::Error,
    allow_explain: bool,
) -> io::Result<ScopeOptions> {
    let (mut scope, mut socket, mut zh) = (None, None, false);
    let mut explain = false;
    while let Some(flag) = arguments.next() {
        match flag.to_str() {
            Some("--scope") if scope.is_none() => {
                let name = arguments.next().ok_or_else(usage)?;
                scope = Some(name.to_str().and_then(parse_scope).ok_or_else(usage)?);
            }
            Some("--socket") if socket.is_none() => {
                socket = Some(PathBuf::from(arguments.next().ok_or_else(usage)?));
            }
            Some("--zh") if !zh => zh = true,
            Some("--explain") if allow_explain && !explain => explain = true,
            _ => return Err(usage()),
        }
    }
    Ok(ScopeOptions {
        scope: scope.ok_or_else(usage)?,
        socket,
        zh,
        explain,
    })
}

// Emit only canonical --scope arguments, with a strictly advancing cursor.
fn scope_name(scope: &MemoryScope) -> String {
    match scope {
        MemoryScope::Global => "global".to_owned(),
        MemoryScope::Project(id) => format!("project:{id}"),
        MemoryScope::Task(id) => format!("task:{id}"),
    }
}

fn scope_names(
    scopes: &[MemoryScope],
    after: Option<&str>,
    next: Option<&str>,
) -> io::Result<Vec<String>> {
    let invalid = || io::Error::other("invalid memory scope page");
    if scopes.len() > 16 || !scopes.iter().all(valid_scope) {
        return Err(invalid());
    }
    let names: Vec<_> = scopes.iter().map(scope_name).collect();
    if names.windows(2).any(|pair| pair[0] >= pair[1])
        || after
            .zip(names.first())
            .is_some_and(|(cursor, first)| first.as_str() <= cursor)
        || next.is_some() && next != names.last().map(String::as_str)
    {
        return Err(invalid());
    }
    Ok(names)
}

fn search_usage() -> io::Error {
    io::Error::other("usage: jcompaniond --memory-search --scope global|project:ID|task:ID [--status active|expired] [--kind note|preference|project_knowledge|experience|procedure] [--no-excerpt] [--limit 1..20] [--before-id ID] [--zh] [--socket PATH]\nRead one literal search phrase from stdin (1–256 UTF-8 bytes).")
}

// Keep private terms out of argv and reject a truncated line instead of
// accidentally matching a shorter prefix. Accept both LF and CRLF.
fn read_query(input: impl BufRead) -> io::Result<String> {
    read_field(input, 256).ok_or_else(search_usage)
}

// Linux canonical input silently drops bytes after the first 4095. A line
// filling that buffer is indistinguishable from a truncated paste.
const TERMINAL_LIMIT: usize = 4094;

fn read_field(input: impl BufRead, max_bytes: usize) -> Option<String> {
    read_line_field(input, max_bytes, false).filter(|field| !field.trim().is_empty())
}

fn read_line_field(input: impl BufRead, max_bytes: usize, terminal: bool) -> Option<String> {
    let mut field = String::new();
    let size = input
        .take((max_bytes + 3) as u64) // CRLF and one byte to detect overflow
        .read_line(&mut field)
        .ok()?;
    if size == 0 {
        return None;
    }
    if field.ends_with('\n') {
        field.pop();
        // A literal CR may itself have filled the terminal's last byte.
        if terminal && field.len() > max_bytes {
            return None;
        }
        if field.ends_with('\r') {
            field.pop();
        }
    }
    if field.len() > max_bytes || field.contains('\0') {
        return None;
    }
    Some(field)
}

#[derive(Clone, Copy)]
pub enum ReadMode {
    List,
    Search,
    Show,
    Duplicates,
}

impl ReadMode {
    fn usage(self) -> io::Error {
        match self {
            Self::Search => search_usage(),
            Self::List => io::Error::other("usage: jcompaniond --memory-list --scope global|project:ID|task:ID [--status active|expired] [--kind note|preference|project_knowledge|experience|procedure] [--limit 1..20] [--before-id ID] [--zh] [--socket PATH]"),
            Self::Show => io::Error::other("usage: jcompaniond --memory-show ID --scope global|project:ID|task:ID [--revision N] [--socket PATH]"),
            Self::Duplicates => io::Error::other("usage: jcompaniond --memory-duplicates ID --revision N --scope global|project:ID|task:ID [--limit 1..20] [--before-id ID] [--zh] [--socket PATH]"),
        }
    }
}

pub fn read(mode: ReadMode, mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let usage = || mode.usage();
    let positive = |argument: OsString| {
        argument
            .to_str()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|n| *n > 0)
            .ok_or_else(usage)
    };
    let id = if matches!(mode, ReadMode::Show | ReadMode::Duplicates) {
        Some(positive(arguments.next().ok_or_else(usage)?)?)
    } else {
        None
    };
    let mut filters = IndexFilters::default();
    let mut zh = false;
    let (mut scope, mut socket, mut limit, mut before, mut revision) =
        (None, None, None, None, None);
    while let Some(flag) = arguments.next() {
        if !matches!(mode, ReadMode::Show) && flag == "--zh" && !zh {
            zh = true;
            continue;
        }
        if matches!(mode, ReadMode::Search) && flag == "--no-excerpt" && !filters.no_excerpt {
            filters.no_excerpt = true;
            continue;
        }
        let argument = arguments.next().ok_or_else(usage)?;
        match flag.to_str() {
            Some("--scope") if scope.is_none() => {
                scope = Some(argument.to_str().and_then(parse_scope).ok_or_else(usage)?);
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(argument)),
            Some("--status") if id.is_none() && filters.expired.is_none() => {
                filters.expired = Some(match argument.to_str() {
                    Some("expired") => true,
                    Some("active") => false,
                    _ => return Err(usage()),
                });
            }
            Some("--kind") if id.is_none() && filters.kind.is_none() => {
                filters.kind = Some(parse_kind(argument).ok_or_else(usage)?);
            }
            Some("--limit") if !matches!(mode, ReadMode::Show) && limit.is_none() => {
                let n = positive(argument)?;
                if n > 20 {
                    return Err(usage());
                }
                limit = Some(n as usize);
            }
            Some("--before-id") if !matches!(mode, ReadMode::Show) && before.is_none() => {
                before = Some(positive(argument)?);
            }
            Some("--revision") if id.is_some() && revision.is_none() => {
                revision = Some(positive(argument)? as u64);
            }
            _ => return Err(usage()),
        }
    }
    let scope = scope.ok_or_else(usage)?;
    let limit = limit.unwrap_or(8);
    let (operation, query) = match mode {
        ReadMode::Duplicates => {
            return duplicates::read(
                socket,
                scope,
                id.ok_or_else(usage)?,
                revision.ok_or_else(usage)?,
                before,
                limit,
                zh,
            );
        }
        ReadMode::List => ("list", String::new()),
        ReadMode::Show => ("show", String::new()),
        ReadMode::Search => {
            let prompt = if zh {
                "请输入要在键名和正文中查找的文字（ASCII 不区分大小写，最多 256 字节） "
            } else {
                "Literal search in keys and values (ASCII case-insensitive, up to 256 bytes): "
            };
            write!(io::stderr(), "{prompt}")?;
            ("search", read_query(io::stdin().lock())?)
        }
    };
    if id.is_none() {
        let action = if query.is_empty() {
            Action::Index
        } else {
            Action::Search
        };
        match management_client_with_prompt(socket.clone(), &scope, action, zh) {
            Ok(Some((mut client, context))) => {
                let page = read_index(&mut client, context, &scope, filters, before, limit, &query)
                    .map_err(read_error)?;
                if zh {
                    return zh::index(io::stdout().lock(), &scope, &page);
                }
                return writeln!(
                    io::stdout().lock(),
                    "{}",
                    terminal_safe_json(&page.json(scope))
                );
            }
            Ok(None) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                if zh {
                    return Err(io::Error::other("请升级协调器以使用中文记忆列表和搜索。"));
                }
                if filters != IndexFilters::default() {
                    return Err(io::Error::other(
                        "upgrade the coordinator to use filters or suppress excerpts",
                    ));
                }
                // Only the original unfiltered commands may receive legacy full records.
            }
            Err(e) => return Err(read_error(e)),
        }
    }
    let Some((mut client, context)) =
        management_client(socket, &scope, Action::ReadOnly(operation)).map_err(read_error)?
    else {
        return Ok(());
    };
    let report = if let Some(id) = id {
        let Some(report) = show(&mut client, &context, &scope, id, revision)? else {
            return Ok(());
        };
        report
    } else {
        read_page(&mut client, context, scope, query, before, limit).map_err(read_error)?
    };
    writeln!(io::stdout().lock(), "{}", terminal_safe_json(&report))
}

fn parse_kind(argument: OsString) -> Option<MemoryManagementKind> {
    serde_json::from_value(serde_json::Value::String(argument.into_string().ok()?)).ok()
}

#[derive(Default, PartialEq)]
struct IndexFilters {
    kind: Option<MemoryManagementKind>,
    expired: Option<bool>,
    no_excerpt: bool,
}

impl IndexFilters {
    // Validate all rows and the exclusive cursor before printing any part of the page.
    fn validate<'a>(
        &self,
        rows: impl ExactSizeIterator<Item = &'a MemoryIndexEntry>,
        mut before: Option<i64>,
        next: Option<i64>,
        limit: usize,
    ) -> io::Result<()> {
        if rows.len() > limit || next.is_some() && rows.len() != limit {
            return Err(changed());
        }
        for entry in rows {
            if entry.id <= 0
                || entry.revision == 0
                || !identifier(&entry.key)
                || before.is_some_and(|id| entry.id >= id)
                || self.kind.is_some_and(|kind| entry.kind != kind)
                || self.expired.is_some_and(|expired| entry.expired != expired)
                || entry.expired && entry.expires_at.is_none()
            {
                return Err(changed());
            }
            before = Some(entry.id);
        }
        if next.is_some() && next != before {
            return Err(changed());
        }
        Ok(())
    }
}

enum IndexRows {
    List(Vec<MemoryIndexEntry>),
    Search(Vec<MemorySearchEntry>),
}

struct IndexPage {
    rows: IndexRows,
    next: Option<i64>,
    paused: bool,
}

impl IndexPage {
    fn json(self, scope: MemoryScope) -> serde_json::Value {
        let mut report = serde_json::json!({
            "scope": scope, "paused": self.paused, "next_before_id": self.next
        });
        report["entries"] = match self.rows {
            IndexRows::List(entries) => serde_json::json!(entries),
            IndexRows::Search(entries) => {
                serde_json::Value::Array(entries.into_iter().map(search_summary).collect())
            }
        };
        report
    }
}

fn read_index(
    client: &mut Client,
    context: ContextRef,
    scope: &MemoryScope,
    filters: IndexFilters,
    before_id: Option<i64>,
    limit: usize,
    query: &str,
) -> io::Result<IndexPage> {
    let request = if query.is_empty() {
        Request::MemoryIndex {
            context: context.clone(),
            scope: scope.clone(),
            before_id,
            limit: limit as u8,
            kind: filters.kind,
            expired: filters.expired,
        }
    } else {
        Request::MemorySearch {
            context: context.clone(),
            scope: scope.clone(),
            before_id,
            limit: limit as u8,
            kind: filters.kind,
            expired: filters.expired,
            query: query.to_owned(),
            include_excerpt: !filters.no_excerpt,
        }
    };
    client.send(request)?;
    let action = if query.is_empty() {
        Action::Index
    } else {
        Action::Search
    };
    let reply = action.wait(client, |r| {
        matches!(r, Reply::MemoryIndex { .. } | Reply::MemorySearch { .. })
    })?;
    let (rows, next, paused) = match reply {
        Reply::MemoryIndex {
            context: ctx,
            scope: returned,
            entries,
            next_before_id,
            paused,
        } if query.is_empty() && ctx == context && &returned == scope => {
            filters.validate(entries.iter(), before_id, next_before_id, limit)?;
            (IndexRows::List(entries), next_before_id, paused)
        }
        Reply::MemorySearch {
            context: ctx,
            scope: returned,
            entries,
            next_before_id,
            paused,
        } if !query.is_empty() && ctx == context && &returned == scope => {
            filters.validate(
                entries.iter().map(|row| &row.entry),
                before_id,
                next_before_id,
                limit,
            )?;
            let needle = query.to_ascii_lowercase();
            for row in &entries {
                validate_hit(row, &needle, filters.no_excerpt)?;
            }
            (IndexRows::Search(entries), next_before_id, paused)
        }
        _ => return Err(changed()),
    };
    Ok(IndexPage { rows, next, paused })
}

fn matched_fields(key: bool, value: bool) -> &'static [&'static str] {
    match (key, value) {
        (true, true) => &["key", "value"],
        (true, false) => &["key"],
        (false, true) => &["value"],
        _ => &[],
    }
}

fn valid_excerpt(text: &str, needle: &str, value_match: bool) -> bool {
    if text.is_empty() || text.contains('\0') {
        return false;
    }
    let len = text.chars().count();
    if !value_match {
        return len <= 64 || len == 65 && text.ends_with('…');
    }
    if len > needle.chars().count() + 66 {
        return false;
    }
    let folded = text.to_ascii_lowercase();
    let fits = |body: &str| {
        body.split_once(needle).is_some_and(|(left, right)| {
            left.chars().count() <= 32
                && right.strip_suffix('…').unwrap_or(right).chars().count() <= 32
        })
    };
    // A truncation mark may itself be the first character of the literal.
    fits(&folded) || folded.strip_prefix('…').is_some_and(fits)
}

fn validate_hit(row: &MemorySearchEntry, needle: &str, no_excerpt: bool) -> io::Result<()> {
    if !row.key_match && !row.value_match
        || row.key_match != row.entry.key.to_ascii_lowercase().contains(needle)
        || row.excerpt.is_none() != no_excerpt
        || row
            .excerpt
            .as_ref()
            .is_some_and(|text| !valid_excerpt(text, needle, row.value_match))
    {
        return Err(changed());
    }
    Ok(())
}

fn search_summary(row: MemorySearchEntry) -> serde_json::Value {
    let entry = row.entry;
    let fields = matched_fields(row.key_match, row.value_match);
    let mut summary = serde_json::json!({
        "id": entry.id, "revision": entry.revision, "key": entry.key,
        "matched_fields": fields, "expired": entry.expired,
        "kind": entry.kind, "origin": entry.origin, "confidence": entry.confidence,
    });
    if let Some(excerpt) = row.excerpt {
        summary["excerpt"] = serde_json::Value::String(excerpt);
    }
    summary
}

fn read_error(error: io::Error) -> io::Error {
    // Never print arbitrary strings from an unexpected or rejecting peer.
    let message = match error.kind() {
        io::ErrorKind::TimedOut => "local memory read timed out",
        _ if error.to_string() == "desktop_locked_or_unknown" => "desktop_locked_or_unknown",
        _ => "local memory read failed; check the session, socket and memory permissions",
    };
    io::Error::new(error.kind(), message)
}

struct Page {
    row: Option<MemoryManagementEntry>,
    next: Option<i64>,
    paused: bool,
}

// Management IPC carries one entry per page. Validate the entire envelope
// before displaying even the key or using its cursor in another request.
fn fetch_page(
    client: &mut Client,
    context: &ContextRef,
    scope: &MemoryScope,
    query: &str,
    before: Option<i64>,
    deadline: Instant,
) -> io::Result<Page> {
    client.send(Request::MemoryList {
        context: context.clone(),
        scope: scope.clone(),
        query: query.to_owned(),
        before_id: before,
    })?;
    let Reply::MemoryListWithMetadata {
        mut entries,
        context: listed_context,
        scope: listed_scope,
        next_before_id,
        paused,
    } = wait_until(client, deadline, true, |r| {
        matches!(r, Reply::MemoryListWithMetadata { .. })
    })?
    else {
        unreachable!()
    };
    if &listed_context != context
        || &listed_scope != scope
        || entries.len() > 1
        || next_before_id.is_some() && next_before_id != entries.first().map(|row| row.entry.id)
    {
        return Err(io::Error::other("memory page changed"));
    }
    let row = entries.pop();
    if let Some(row) = &row {
        if &row.entry.scope != scope
            || row.entry.id <= 0
            || row.entry.revision == 0
            || before.is_some_and(|id| row.entry.id >= id)
        {
            return Err(io::Error::other("memory entry changed"));
        }
    }
    Ok(Page {
        row,
        next: next_before_id,
        paused,
    })
}

fn read_page(
    client: &mut Client,
    context: ContextRef,
    scope: MemoryScope,
    query: String,
    mut before: Option<i64>,
    limit: usize,
) -> io::Result<serde_json::Value> {
    // A list uses the empty query. Searches reject empty input at the prompt.
    // Bound the entire walk and print nothing after a withdrawal.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut results = Vec::with_capacity(limit);
    let paused = loop {
        let page = fetch_page(client, &context, &scope, &query, before, deadline)?;
        if let Some(row) = page.row {
            results.push(if query.is_empty() {
                summary(&row)
            } else {
                search_result(&row, &query)?
            });
        }
        before = page.next;
        if before.is_none() || results.len() == limit {
            break page.paused;
        }
    };
    Ok(serde_json::json!({
        "scope": scope, "paused": paused, "entries": results, "next_before_id": before
    }))
}

// Only explicitly selected metadata may enter the list and review prompt.
// Source event IDs, evidence references and values stay out of both.
fn summary(row: &MemoryManagementEntry) -> serde_json::Value {
    let entry = &row.entry;
    let metadata = row.metadata.as_ref();
    serde_json::json!({
        "id": entry.id, "revision": entry.revision, "key": entry.key,
        "created_at": entry.created_at, "expires_at": entry.expires_at,
        "expired": entry.expires_at.is_some_and(|t| t <= crate::unix_millis()),
        "updated_at": metadata.and_then(|m| m.updated_at),
        "kind": metadata.map(|m| m.kind),
        "origin": metadata.map(|m| m.origin),
        "confidence": metadata.and_then(|m| m.confidence.as_ref()),
    })
}

fn changed() -> io::Error {
    io::Error::other("memory entry missing or changed; refresh --memory-list")
}

fn exact_entry(
    client: &mut Client,
    context: &ContextRef,
    scope: &MemoryScope,
    id: i64,
    revision: Option<u64>,
) -> io::Result<(MemoryManagementEntry, bool)> {
    // The first page also covers i64::MAX. A deleted ID may return the
    // next older record, which must never be substituted for this one.
    let page = fetch_page(
        client,
        context,
        scope,
        "",
        id.checked_add(1),
        Instant::now() + Duration::from_secs(10),
    )
    .map_err(read_error)?;
    let row = page
        .row
        .filter(|row| row.entry.id == id && revision.is_none_or(|r| row.entry.revision == r))
        .ok_or_else(changed)?;
    Ok((row, page.paused))
}

fn reviewed_entry(
    client: &mut Client,
    context: &ContextRef,
    scope: &MemoryScope,
    id: i64,
    revision: Option<u64>,
    editing: bool,
) -> io::Result<Option<(MemoryManagementEntry, bool)>> {
    let (reviewed, paused) = exact_entry(client, context, scope, id, revision)?;
    if editing && paused {
        return Err(io::Error::other("memory_paused"));
    }
    if !confirm_on(
        io::stderr(),
        serde_json::json!({
            "action": if editing { "show_for_edit" } else { "show_full_value" },
            "management_scope": scope, "model_retrieval_granted": false, "entry": summary(&reviewed)
        }),
    )? {
        return Ok(None);
    }
    // Read again after the prompt to observe withdrawals and identity changes,
    // including deletion and reuse of an ID at the same revision.
    let (row, paused) = exact_entry(client, context, scope, id, revision)?;
    if row.entry != reviewed.entry {
        return Err(changed());
    }
    if editing && paused {
        return Err(io::Error::other("memory_paused"));
    }
    Ok(Some((row, paused)))
}

fn show(
    client: &mut Client,
    context: &ContextRef,
    scope: &MemoryScope,
    id: i64,
    revision: Option<u64>,
) -> io::Result<Option<serde_json::Value>> {
    let Some((row, paused)) = reviewed_entry(client, context, scope, id, revision, false)? else {
        return Ok(None);
    };
    let mut entry = summary(&row);
    entry["value"] = serde_json::Value::String(row.entry.value);
    Ok(Some(
        serde_json::json!({"scope":scope, "paused":paused, "entry":entry}),
    ))
}

fn search_result(row: &MemoryManagementEntry, needle: &str) -> io::Result<serde_json::Value> {
    let entry = &row.entry;
    let hit = companion_memory::index::literal_match(&entry.key, &entry.value, needle)
        .ok_or_else(|| io::Error::other("memory query mismatch"))?;
    let fields = matched_fields(hit.key_match, hit.value_match);
    let excerpt = hit.excerpt;
    let metadata = row.metadata.as_ref();
    Ok(serde_json::json!({
        "id": entry.id, "revision": entry.revision, "key": entry.key,
        "matched_fields": fields, "excerpt": excerpt,
        "expired": entry.expires_at.is_some_and(|t| t <= crate::unix_millis()),
        "kind": metadata.map(|m| m.kind),
        "origin": metadata.map(|m| m.origin),
        "confidence": metadata.and_then(|m| m.confidence.as_ref()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_only_accepts_ordered_reusable_scope_names() {
        use MemoryScope::{Global, Project, Task};
        let scopes = [Global, Project("web:docs".into()), Task("build-1".into())];
        let names = scope_names(&scopes, None, Some("task:build-1")).unwrap();
        for (name, scope) in names.iter().zip(&scopes) {
            assert_eq!(parse_scope(name).as_ref(), Some(scope));
        }
        assert!(scope_names(&scopes, Some("global"), None).is_err());
        assert!(scope_names(&scopes, None, Some("project:web:docs")).is_err());
        assert!(scope_names(&[], None, Some("global")).is_err());
        assert!(scope_names(&[Global, Global], None, None).is_err());
        assert!(scope_names(&[Task("t".into()), Global], None, None).is_err());
        assert!(scope_names(&[Project("invalid id".into())], None, None).is_err());
        assert!(scope_names(&[], Some("project:missing"), None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn terminal_limit_counts_a_literal_cr_before_stripping_the_line_ending() {
        let input = format!("{}\r\n", "a".repeat(4094));
        assert!(read_line_field(input.as_bytes(), 4094, true).is_none());
        assert_eq!(read_field(input.as_bytes(), 4094).unwrap().len(), 4094);
    }

    #[test]
    fn query_limit_counts_utf8_bytes_without_consuming_approval() {
        let phrase = format!(" {} ", "é".repeat(127));
        let lines = format!("{phrase}\r\ny\n");
        let mut input = lines.as_bytes();
        assert_eq!(read_query(&mut input).unwrap(), phrase);
        assert_eq!(input, b"y\n");
        assert_eq!(read_query(phrase.as_bytes()).unwrap(), phrase);
        assert!(read_query(format!("{phrase}x\n").as_bytes()).is_err());
        assert!(read_query(&b"bad\xff\n"[..]).is_err());
        let long = [b'a'; 4096];
        let mut input = long.as_slice();
        assert!(read_query(&mut input).is_err());
        assert!(input.len() > 3800);
    }

    #[test]
    fn search_excerpts_respect_each_side_of_the_match_even_with_literal_ellipses() {
        let side = "中".repeat(32);
        assert!(valid_excerpt(&format!("…{side}RuSt{side}…"), "rust", true));
        assert!(valid_excerpt(&format!("…{side}…{side}…"), "…", true));
        assert!(!valid_excerpt(&format!("a{side}rust"), "rust", true));
        assert!(!valid_excerpt(&format!("rust{side}b"), "rust", true));
        assert!(!valid_excerpt("unrelated", "rust", true));
        assert!(valid_excerpt(&format!("{side}{side}…"), "rust", false));
        assert!(!valid_excerpt(&format!("{side}{side}a"), "rust", false));
        assert!(!valid_excerpt("rust\0", "rust", true));
    }

    #[test]
    fn suppressed_search_refuses_unexpected_text_and_inconsistent_match_flags() {
        let mut row = MemorySearchEntry {
            entry: MemoryIndexEntry {
                id: 1,
                revision: 1,
                key: "Rust".into(),
                created_at: 1,
                expires_at: None,
                updated_at: None,
                expired: false,
                kind: MemoryManagementKind::Note,
                origin: MemoryManagementOrigin::EvaSuggestion,
                confidence: None,
            },
            key_match: true,
            value_match: false,
            excerpt: Some("private".into()),
        };
        assert!(validate_hit(&row, "rust", true).is_err());
        row.excerpt = None;
        assert!(validate_hit(&row, "rust", false).is_err());
        assert!(validate_hit(&row, "rust", true).is_ok());
        assert!(search_summary(row.clone()).get("excerpt").is_none());
        row.key_match = false;
        assert!(validate_hit(&row, "rust", true).is_err());
        row.value_match = true;
        assert!(validate_hit(&row, "rust", true).is_err());
    }

    #[test]
    fn expired_entries_remain_visible_for_management_without_source_details() {
        let row = MemoryManagementEntry {
            entry: MemoryEntry {
                id: 1,
                scope: MemoryScope::Global,
                key: "résumé".into(),
                value: "École".into(),
                source_event_id: "private-source".into(),
                consent_status: "confirmed".into(),
                revision: 1,
                created_at: 1,
                expires_at: Some(2),
            },
            metadata: None,
        };
        let report = search_result(&row, "École").unwrap();
        assert_eq!(report["expired"], true);
        assert!(report["kind"].is_null());
        assert!(report["confidence"].is_null());
        assert!(!report.to_string().contains("private-source"));
        // SQLite's built-in lower() does not fold accented characters.
        assert!(search_result(&row, "école").is_err());
    }
}
