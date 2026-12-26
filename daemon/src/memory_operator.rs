//! Explicit local memory management through authenticated host IPC.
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
    commit_review(&mut client, context, review)?;
    println!("memory_confidence_committed {id}");
    Ok(())
}

fn commit_review(client: &mut Client, context: ContextRef, review: MemoryReview) -> io::Result<()> {
    client.send(Request::MemoryApprove {
        context,
        review_id: review.id,
        digest: review.digest,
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
    if status != "committed" || review_id != Some(review.id) {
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
            if matches!(action, Action::Add) {
                HostFeature::MemoryTypedV1
            } else {
                HostFeature::MemoryConfidenceV1
            },
        ]);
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
    } = action.wait(&mut client, |r| matches!(r, Reply::HostAccepted { .. }))?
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
            confirm_on(
                io::stderr(),
                serde_json::json!({
                    "management_scope":scope, "model_retrieval_granted":false, "action":operation
                }),
            )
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

fn add_usage() -> io::Error {
    io::Error::other("usage: jcompaniond --memory-add --scope global|project:ID|task:ID [--kind note|preference|project_knowledge|experience|procedure] [--socket PATH]")
}

pub fn add(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (mut scope, mut kind, mut socket) = (None, None, None);
    while let Some(flag) = arguments.next() {
        let argument = arguments.next().ok_or_else(add_usage)?;
        match flag.to_str() {
            Some("--scope") if scope.is_none() => {
                scope = Some(
                    argument
                        .to_str()
                        .and_then(parse_scope)
                        .ok_or_else(add_usage)?,
                );
            }
            Some("--kind") if kind.is_none() => {
                let name = argument.into_string().map_err(|_| add_usage())?;
                kind = Some(
                    serde_json::from_value(serde_json::Value::String(name))
                        .map_err(|_| add_usage())?,
                );
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(argument)),
            _ => return Err(add_usage()),
        }
    }
    let scope = scope.ok_or_else(add_usage)?;
    let kind = kind.unwrap_or(MemoryManagementKind::Note);
    write!(
        io::stderr(),
        "New key (1–128 ASCII letters, digits, _, -, . or :): "
    )?;
    let key = read_field(io::stdin().lock(), 128)
        .filter(|key| identifier(key))
        .ok_or_else(|| io::Error::other("invalid memory key"))?;
    // Linux canonical terminals silently discard bytes after the first
    // 4095. A line that fills the buffer is indistinguishable from a
    // truncated paste. Keep the full protocol limit for redirected input.
    let terminal = cfg!(target_os = "linux") && io::stdin().is_terminal();
    let limit = if terminal {
        4094
    } else {
        companion_memory::MAX_VALUE_BYTES
    };
    write!(
        io::stderr(),
        "Value (one line, up to {limit} UTF-8 bytes): "
    )?;
    let value = read_line_field(io::stdin().lock(), limit, terminal).ok_or_else(|| {
        io::Error::other(format!(
            "expected a nonblank value of at most {limit} UTF-8 bytes"
        ))
    })?;

    let Some((mut client, context)) =
        management_client(socket, &scope, Action::Add).map_err(add_error)?
    else {
        return Ok(());
    };
    let change = MemoryChange::Put {
        scope: scope.clone(),
        key,
        value,
        source_event_id: context.host_id.clone(),
        expected_revision: None, // create only, even if the key appeared during review
        expires_at: None,
    };
    client
        .send(Request::MemoryProposeTyped {
            context: context.clone(),
            change: change.clone(),
            kind,
        })
        .map_err(add_error)?;
    let Reply::MemoryTypedReview {
        context: returned,
        kind: reviewed_kind,
        review,
    } = Action::Add
        .wait(&mut client, |r| {
            matches!(r, Reply::MemoryTypedReview { .. })
        })
        .map_err(add_error)?
    else {
        unreachable!()
    };
    if returned != context
        || reviewed_kind != kind
        || review.change != change
        || review.target.is_some()
        || review.id == 0
        || review.digest.len() != 64
        || !review.digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(io::Error::other("memory creation review changed"));
    }
    let MemoryChange::Put { key, value, .. } = change else {
        unreachable!()
    };
    // The key and value share stdin with the confirmation. A pasted extra
    // line such as "y" must never approve the truncated first line.
    let code = &review.digest[..6];
    let prompt = terminal_safe_json(&serde_json::json!({
        "action": "create_only", "scope": scope, "kind": kind,
        "key": key, "value": value, "expires_at": null, "model_retrieval_granted": false,
    }));
    let mut output = io::stderr().lock();
    write!(
        output,
        "{prompt}\nType {code} to save, or press Enter to cancel: "
    )?;
    output.flush()?;
    if !read_confirmation(code)? {
        client
            .send(Request::MemoryCancel {
                review_id: review.id,
            })
            .map_err(add_error)?;
        return Ok(());
    }

    // IDs start at 1. This empty page checks access and drains withdrawals
    // that arrived at the prompt without fetching any existing entry.
    let page = fetch_page(
        &mut client,
        &context,
        &scope,
        "",
        Some(1),
        Instant::now() + Duration::from_secs(10),
    )
    .map_err(add_error)?;
    if page.paused {
        return Err(io::Error::other("memory_paused"));
    }
    commit_review(&mut client, context, review).map_err(|error| creation_error(error, true))?;
    writeln!(
        io::stdout().lock(),
        "{}",
        serde_json::json!({"status":"committed","kind":kind})
    )
}

fn add_error(error: io::Error) -> io::Error {
    creation_error(error, false)
}

fn creation_error(error: io::Error, submitted: bool) -> io::Error {
    // Only known local statuses are safe to print verbatim. Never retry
    // automatically if a commit receipt is missing.
    let message = match error.to_string().as_str() {
        "memory_conflict" => "memory_conflict: key already exists or the review changed",
        "memory_paused" => "memory_paused",
        "memory_review_not_owned" | "memory_stale_review" => "memory review expired",
        "desktop_locked_or_unknown" => "desktop_locked_or_unknown",
        "memory_invalid_or_limit" => "memory_invalid_or_limit",
        _ if submitted => "memory outcome unknown; check --memory-list before retrying",
        _ => "could not prepare the new memory; check the session, socket and memory permissions",
    };
    io::Error::new(error.kind(), message)
}

fn scopes_usage() -> io::Error {
    io::Error::other(
        "usage: jcompaniond --memory-scopes [--after global|project:ID|task:ID] [--socket PATH]",
    )
}

/// Use the existing name-only discovery request. Do not open a scope
/// review, read entries, or collect multiple pages without the user's input.
pub fn scopes(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (mut after, mut socket) = (None, None);
    while let Some(flag) = arguments.next() {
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
    let report = serde_json::json!({"scopes": names, "next_after": next_after});
    writeln!(io::stdout().lock(), "{}", terminal_safe_json(&report))
}

// Emit only canonical --scope arguments, with a strictly advancing cursor.
fn scope_names(
    scopes: &[MemoryScope],
    after: Option<&str>,
    next: Option<&str>,
) -> io::Result<Vec<String>> {
    let invalid = || io::Error::other("invalid memory scope page");
    if scopes.len() > 16 || !scopes.iter().all(valid_scope) {
        return Err(invalid());
    }
    let names: Vec<_> = scopes
        .iter()
        .map(|scope| match scope {
            MemoryScope::Global => "global".to_owned(),
            MemoryScope::Project(id) => format!("project:{id}"),
            MemoryScope::Task(id) => format!("task:{id}"),
        })
        .collect();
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
    io::Error::other("usage: jcompaniond --memory-search --scope global|project:ID|task:ID [--limit 1..20] [--before-id ID] [--socket PATH]\nRead one literal search phrase from stdin (1–256 UTF-8 bytes).")
}

// Keep private terms out of argv and reject a truncated line instead of
// accidentally matching a shorter prefix. Accept both LF and CRLF.
fn read_query(input: impl BufRead) -> io::Result<String> {
    read_field(input, 256).ok_or_else(search_usage)
}

fn read_field(input: impl BufRead, max_bytes: usize) -> Option<String> {
    read_line_field(input, max_bytes, false)
}

fn read_line_field(input: impl BufRead, max_bytes: usize, terminal: bool) -> Option<String> {
    let mut field = String::new();
    input
        .take((max_bytes + 3) as u64) // CRLF and one byte to detect overflow
        .read_line(&mut field)
        .ok()?;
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
    if field.trim().is_empty() || field.len() > max_bytes || field.contains('\0') {
        return None;
    }
    Some(field)
}

#[derive(Clone, Copy)]
pub enum ReadMode {
    List,
    Search,
    Show,
}

impl ReadMode {
    fn usage(self) -> io::Error {
        match self {
            Self::Search => search_usage(),
            Self::List => io::Error::other("usage: jcompaniond --memory-list --scope global|project:ID|task:ID [--limit 1..20] [--before-id ID] [--socket PATH]"),
            Self::Show => io::Error::other("usage: jcompaniond --memory-show ID --scope global|project:ID|task:ID [--revision N] [--socket PATH]"),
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
    let id = if matches!(mode, ReadMode::Show) {
        Some(positive(arguments.next().ok_or_else(usage)?)?)
    } else {
        None
    };
    let (mut scope, mut socket, mut limit, mut before, mut revision) =
        (None, None, None, None, None);
    while let Some(flag) = arguments.next() {
        let argument = arguments.next().ok_or_else(usage)?;
        match flag.to_str() {
            Some("--scope") if scope.is_none() => {
                scope = Some(argument.to_str().and_then(parse_scope).ok_or_else(usage)?);
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(argument)),
            Some("--limit") if id.is_none() && limit.is_none() => {
                let n = positive(argument)?;
                if n > 20 {
                    return Err(usage());
                }
                limit = Some(n as usize);
            }
            Some("--before-id") if id.is_none() && before.is_none() => {
                before = Some(positive(argument)?);
            }
            Some("--revision") if id.is_some() && revision.is_none() => {
                revision = Some(positive(argument)? as u64);
            }
            _ => return Err(usage()),
        }
    }
    let scope = scope.ok_or_else(usage)?;
    let (operation, query) = match mode {
        ReadMode::List => ("list", String::new()),
        ReadMode::Show => ("show", String::new()),
        ReadMode::Search => {
            write!(
                io::stderr(),
                "Literal search in keys and values (ASCII case-insensitive, up to 256 bytes): "
            )?;
            ("search", read_query(io::stdin().lock())?)
        }
    };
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
        read_page(
            &mut client,
            context,
            scope,
            query,
            before,
            limit.unwrap_or(8),
        )
        .map_err(read_error)?
    };
    writeln!(io::stdout().lock(), "{}", terminal_safe_json(&report))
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
    let needle = query.to_ascii_lowercase();
    let paused = loop {
        let page = fetch_page(client, &context, &scope, &query, before, deadline)?;
        if let Some(row) = page.row {
            results.push(if needle.is_empty() {
                summary(&row)
            } else {
                search_result(&row, &needle)?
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

fn show(
    client: &mut Client,
    context: &ContextRef,
    scope: &MemoryScope,
    id: i64,
    revision: Option<u64>,
) -> io::Result<Option<serde_json::Value>> {
    let changed = || io::Error::other("memory entry missing or changed; refresh --memory-list");
    let mut exact = || {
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
        Ok::<_, io::Error>((row, page.paused))
    };
    let (reviewed, _) = exact()?;
    if !confirm_on(
        io::stderr(),
        serde_json::json!({
            "action": "show_full_value", "management_scope": scope,
            "model_retrieval_granted": false, "entry": summary(&reviewed)
        }),
    )? {
        return Ok(None);
    }
    // Re-read on the same connection after user input. This also observes
    // withdrawals during the prompt and detects deleted/reused row IDs.
    let (row, paused) = exact()?;
    if row.entry != reviewed.entry {
        return Err(changed());
    }
    let mut entry = summary(&row);
    entry["value"] = serde_json::Value::String(row.entry.value);
    Ok(Some(
        serde_json::json!({"scope":scope, "paused":paused, "entry":entry}),
    ))
}

fn search_result(row: &MemoryManagementEntry, needle: &str) -> io::Result<serde_json::Value> {
    let entry = &row.entry;
    let mut fields = Vec::new();
    if entry.key.to_ascii_lowercase().contains(needle) {
        fields.push("key");
    }
    // SQLite lower() changes ASCII only, so offsets are valid in the original.
    let value = &entry.value;
    let (start, end) = if let Some(at) = value.to_ascii_lowercase().find(needle) {
        fields.push("value");
        let start = value[..at]
            .char_indices()
            .rev()
            .nth(31)
            .map_or(0, |(i, _)| i);
        let after = at + needle.len();
        let end = value[after..]
            .char_indices()
            .nth(32)
            .map_or(value.len(), |(i, _)| after + i);
        (start, end)
    } else {
        (
            0,
            value.char_indices().nth(64).map_or(value.len(), |(i, _)| i),
        )
    };
    if fields.is_empty() {
        return Err(io::Error::other("memory query mismatch"));
    }
    let mut excerpt = String::new();
    if start > 0 {
        excerpt.push('…');
    }
    excerpt.push_str(&value[start..end]);
    if end < value.len() {
        excerpt.push('…');
    }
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
