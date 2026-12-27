//! Local, user-authored additions, corrections and single-entry deletions. The daemon still owns
//! the review, generation check and atomic commit.
use super::*;
use companion_memory::MAX_VALUE_BYTES;
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Expiry {
    Keep,
    Never,
    After(u64),
}

impl Expiry {
    fn parse(text: &str) -> Option<Self> {
        if text == "never" {
            return Some(Self::Never);
        }
        let (unit, number) = text.as_bytes().split_last()?;
        let factor = match unit {
            b's' => 1_000,
            b'm' => 60_000,
            b'h' => 3_600_000,
            b'd' => 86_400_000,
            _ => return None,
        };
        if !number.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let n = text[..number.len()].parse::<u64>().ok()?;
        let ms = n.checked_mul(factor)?;
        (ms > 0 && ms <= i64::MAX as u64).then_some(Self::After(ms))
    }

    fn resolve(self, previous: Option<u64>, now: u64) -> io::Result<Option<u64>> {
        let at = match self {
            Self::Keep => previous,
            Self::Never => None,
            Self::After(ms) => Some(
                now.checked_add(ms)
                    .filter(|&at| now != 0 && at <= i64::MAX as u64)
                    .ok_or_else(|| io::Error::other("invalid memory expiry"))?,
            ),
        };
        if at.is_some_and(|at| now == 0 || at <= now) {
            return Err(io::Error::other(
                "memory expired; choose --expires-in explicitly to renew",
            ));
        }
        Ok(at)
    }
}

struct Options {
    scope: MemoryScope,
    socket: Option<PathBuf>,
    revision: Option<u64>,
    kind: Option<MemoryManagementKind>,
    expiry: Expiry,
    multiline: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum WriteMode {
    Add,
    Edit,
    Delete,
    SetExpiry,
    Rename,
    SetKind,
}

fn usage(mode: WriteMode) -> io::Error {
    let command = match mode {
        WriteMode::Add => "--memory-add",
        WriteMode::Edit => "--memory-edit ID --revision N",
        WriteMode::SetKind => return io::Error::other("usage: jcompaniond --memory-set-kind ID --revision N --scope global|project:ID|task:ID --kind note|preference|project_knowledge|experience|procedure [--socket PATH]"),
        WriteMode::Rename => return io::Error::other("usage: jcompaniond --memory-rename ID --revision N --scope global|project:ID|task:ID [--socket PATH]"),
        WriteMode::SetExpiry => return io::Error::other("usage: jcompaniond --memory-set-expiry ID --revision N --scope global|project:ID|task:ID --expires-in 45s|30m|2h|7d|never [--socket PATH]"),
        WriteMode::Delete => return io::Error::other("usage: jcompaniond --memory-delete ID --revision N --scope global|project:ID|task:ID [--socket PATH]"),
    };
    io::Error::other(format!("usage: jcompaniond {command} --scope global|project:ID|task:ID [--kind note|preference|project_knowledge|experience|procedure] [--expires-in 45s|30m|2h|7d|never] [--multiline] [--socket PATH]"))
}

fn options(mut args: impl Iterator<Item = OsString>, mode: WriteMode) -> io::Result<Options> {
    let usage = || usage(mode);
    let writing_value = matches!(mode, WriteMode::Add | WriteMode::Edit);
    let (mut scope, mut socket, mut revision, mut kind) = (None, None, None, None);
    let mut expiry = Expiry::Keep;
    let mut multiline = false;
    while let Some(flag) = args.next() {
        if writing_value && flag == "--multiline" && !multiline {
            multiline = true;
            continue;
        }
        let argument = args.next().ok_or_else(usage)?;
        match flag.to_str() {
            Some("--scope") if scope.is_none() => {
                scope = Some(argument.to_str().and_then(parse_scope).ok_or_else(usage)?);
            }
            Some("--kind") if (writing_value || mode == WriteMode::SetKind) && kind.is_none() => {
                kind = Some(parse_kind(argument).ok_or_else(usage)?);
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(argument)),
            Some("--revision") if mode != WriteMode::Add && revision.is_none() => {
                revision = Some(
                    argument
                        .to_str()
                        .and_then(|v| v.parse::<u64>().ok())
                        .filter(|&v| v > 0 && v < i64::MAX as u64)
                        .ok_or_else(usage)?,
                );
            }
            Some("--expires-in")
                if (writing_value || mode == WriteMode::SetExpiry) && expiry == Expiry::Keep =>
            {
                expiry = argument
                    .to_str()
                    .and_then(Expiry::parse)
                    .ok_or_else(usage)?;
            }
            _ => return Err(usage()),
        }
    }
    if mode != WriteMode::Add && revision.is_none()
        || mode == WriteMode::SetExpiry && expiry == Expiry::Keep
        || mode == WriteMode::SetKind && kind.is_none()
    {
        return Err(usage());
    }
    Ok(Options {
        scope: scope.ok_or_else(usage)?,
        socket,
        revision,
        kind,
        expiry,
        multiline,
    })
}

// Linux canonical input silently drops bytes after the first 4095. A line
// filling that buffer is indistinguishable from a truncated paste.
const TERMINAL_LIMIT: usize = 4094;
fn read_value(mut input: impl BufRead, multiline: bool, terminal: bool) -> Option<String> {
    let limit = if terminal {
        TERMINAL_LIMIT
    } else {
        MAX_VALUE_BYTES
    };
    if !multiline {
        return read_line_field(input, limit, terminal).filter(|value| !value.trim().is_empty());
    }

    let mut value = String::new();
    let mut first = true;
    loop {
        // Allow one extra dot for quoting, within the terminal line limit.
        let max = if terminal { limit } else { limit + 1 };
        let line = read_line_field(&mut input, max, terminal)?;
        if line == "." {
            return (!value.trim().is_empty()).then_some(value);
        }
        let part = if line.starts_with("..") {
            &line[1..]
        } else {
            &line
        };
        if value.len() + usize::from(!first) + part.len() > MAX_VALUE_BYTES {
            return None;
        }
        if !first {
            value.push('\n');
        }
        value.push_str(part);
        first = false;
    }
}

fn prompt_value(multiline: bool) -> io::Result<String> {
    let terminal = cfg!(target_os = "linux") && io::stdin().is_terminal();
    let limit = if terminal {
        TERMINAL_LIMIT
    } else {
        MAX_VALUE_BYTES
    };
    if multiline {
        writeln!(io::stderr(), "Value (up to {MAX_VALUE_BYTES} UTF-8 bytes, {limit} per line). End with a single dot on its own line. Double a leading dot to keep it.")?;
    } else {
        write!(
            io::stderr(),
            "Value (one line, up to {limit} UTF-8 bytes): "
        )?;
    }
    read_value(io::stdin().lock(), multiline, terminal).ok_or_else(|| {
        io::Error::other(
            "invalid or incomplete memory value; check the byte limit and input format",
        )
    })
}

fn prompt_key() -> io::Result<String> {
    write!(
        io::stderr(),
        "New key (1–128 ASCII letters, digits, _, -, . or :): "
    )?;
    read_field(io::stdin().lock(), 128)
        .filter(|key| identifier(key))
        .ok_or_else(|| io::Error::other("invalid memory key"))
}

pub fn add(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut opts = options(args, WriteMode::Add)?;
    let key = prompt_key()?;
    let value = prompt_value(opts.multiline)?;
    let Some((mut client, context)) =
        management_client(opts.socket.take(), &opts.scope, Action::Add).map_err(prepare_error)?
    else {
        return Ok(());
    };
    submit(&mut client, context, opts, key, value, None)
}

fn target_id(args: &mut impl Iterator<Item = OsString>, mode: WriteMode) -> io::Result<i64> {
    args.next()
        .and_then(|arg| arg.into_string().ok())
        .and_then(|arg| arg.parse::<i64>().ok())
        .filter(|&v| v > 0)
        .ok_or_else(|| usage(mode))
}

pub fn edit(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let id = target_id(&mut args, WriteMode::Edit)?;
    let mut opts = options(args, WriteMode::Edit)?;
    let Some((mut client, context)) =
        management_client(opts.socket.take(), &opts.scope, Action::Edit).map_err(prepare_error)?
    else {
        return Ok(());
    };
    let Some((row, _)) =
        reviewed_entry(&mut client, &context, &opts.scope, id, opts.revision, true)?
    else {
        return Ok(());
    };
    let metadata = row.metadata.as_ref().ok_or_else(changed)?;
    let previous = &row.entry;
    let kind = *opts.kind.get_or_insert(metadata.kind);
    opts.expiry
        .resolve(previous.expires_at, crate::unix_millis())?;
    writeln!(
        io::stderr(),
        "{}",
        terminal_safe_json(&json!({
            "current_value": previous.value,
            "correction": "Replaces this value, marks it user-authored and clears evidence and confidence."
        }))
    )?;
    let value = prompt_value(opts.multiline)?;
    if value == previous.value
        && metadata.kind == kind
        && (opts.expiry == Expiry::Keep
            || (opts.expiry == Expiry::Never && previous.expires_at.is_none()))
    {
        return Err(io::Error::other("memory unchanged"));
    }
    submit(
        &mut client,
        context,
        opts,
        previous.key.clone(),
        value,
        Some(previous),
    )
}

// A delete review names the ID and revision. Bind them to the full row on
// this connection without printing the value or its evidence.
pub fn delete(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let id = target_id(&mut args, WriteMode::Delete)?;
    let opts = options(args, WriteMode::Delete)?;
    let Some((mut client, context)) =
        management_client(opts.socket, &opts.scope, Action::Delete).map_err(prepare_error)?
    else {
        return Ok(());
    };
    let (row, _) = exact_entry(&mut client, &context, &opts.scope, id, opts.revision)?;
    let revision = row.entry.revision;
    let change = MemoryChange::Delete {
        id,
        expected_revision: revision,
    };
    client
        .send(Request::MemoryPropose {
            context: context.clone(),
            change: change.clone(),
        })
        .map_err(prepare_error)?;
    let Reply::MemoryReview {
        context: returned,
        review,
    } = Action::Delete
        .wait(&mut client, |r| matches!(r, Reply::MemoryReview { .. }))
        .map_err(prepare_error)?
    else {
        unreachable!()
    };
    if returned != context || review.change != change {
        return Err(changed());
    }
    let prompt = json!({
        "action": "delete_permanently", "scope": opts.scope,
        "entry": summary(&row), "model_retrieval_granted": false,
    });
    if !confirm_change(&mut client, &review, &prompt, "delete permanently")? {
        return Ok(());
    }
    // Deletion is allowed while paused. Recheck identity after confirmation
    // to catch a lock or a replacement with the same ID and revision.
    let (current, _) = exact_entry(&mut client, &context, &opts.scope, id, Some(revision))?;
    if current.entry != row.entry {
        return Err(changed());
    }
    commit_review(&mut client, context, review.id, review.digest)
        .map_err(|error| write_error(error, true))?;
    let receipt = json!({"status":"committed","action":"delete","id":id,"revision":revision});
    writeln!(io::stdout().lock(), "{receipt}")
}

pub fn rename(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    change_metadata(args, WriteMode::Rename)
}

pub fn set_expiry(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    change_metadata(args, WriteMode::SetExpiry)
}

pub fn set_kind(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    change_metadata(args, WriteMode::SetKind)
}

// A metadata edit binds one proposed field to the reviewed entry. The CLI
// never needs the original body or evidence, even for the final pause check.
#[derive(PartialEq)]
enum MetadataEdit {
    Rename(String),
    Expiry(MemoryExpiry),
    Kind(MemoryManagementKind),
}

impl MetadataEdit {
    fn proposal(
        &self,
        context: ContextRef,
        scope: MemoryScope,
        id: i64,
        expected_revision: u64,
    ) -> Request {
        match self {
            Self::Rename(new_key) => Request::MemoryRenamePropose {
                context,
                scope,
                id,
                expected_revision,
                new_key: new_key.clone(),
            },
            Self::Expiry(expiry) => Request::MemoryExpiryPropose {
                context,
                scope,
                id,
                expected_revision,
                expiry: *expiry,
            },
            Self::Kind(new_kind) => Request::MemoryKindPropose {
                context,
                scope,
                id,
                expected_revision,
                new_kind: *new_kind,
            },
        }
    }
}

fn change_metadata(mut args: impl Iterator<Item = OsString>, mode: WriteMode) -> io::Result<()> {
    let (action, command, name) = match mode {
        WriteMode::Rename => (Action::Rename, "--memory-rename", "rename"),
        WriteMode::SetExpiry => (Action::SetExpiry, "--memory-set-expiry", "set_expiry"),
        WriteMode::SetKind => (Action::SetKind, "--memory-set-kind", "set_kind"),
        _ => return Err(usage(mode)),
    };
    let id = target_id(&mut args, mode)?;
    let opts = options(args, mode)?;
    let revision = opts.revision.ok_or_else(|| usage(mode))?;
    let Some((mut client, context)) =
        management_client(opts.socket, &opts.scope, action).map_err(|e| {
            if e.kind() == io::ErrorKind::Unsupported {
                io::Error::other(format!("upgrade the coordinator to use {command}"))
            } else {
                prepare_error(e)
            }
        })?
    else {
        return Ok(());
    };
    // Read the key only after scope consent. Resolve a relative expiry
    // exactly once, so time spent on the confirmation cannot move it.
    let edit = match mode {
        WriteMode::Rename => MetadataEdit::Rename(prompt_key()?),
        WriteMode::SetExpiry => {
            let at = opts.expiry.resolve(None, crate::unix_millis())?;
            MetadataEdit::Expiry(at.map_or(MemoryExpiry::Never, MemoryExpiry::At))
        }
        WriteMode::SetKind => MetadataEdit::Kind(opts.kind.ok_or_else(|| usage(mode))?),
        _ => return Err(usage(mode)),
    };
    client
        .send(edit.proposal(context.clone(), opts.scope.clone(), id, revision))
        .map_err(prepare_error)?;
    let reply = action
        .wait(&mut client, |r| {
            matches!(
                r,
                Reply::MemoryRenameReview { .. }
                    | Reply::MemoryExpiryReview { .. }
                    | Reply::MemoryKindReview { .. }
            )
        })
        .map_err(prepare_error)?;
    let (returned, scope, review_id, digest, as_of_ms, entry, reviewed) = match reply {
        Reply::MemoryRenameReview {
            context,
            scope,
            review_id,
            digest,
            as_of_ms,
            entry,
            new_key,
        } => (
            context,
            scope,
            review_id,
            digest,
            as_of_ms,
            entry,
            MetadataEdit::Rename(new_key),
        ),
        Reply::MemoryExpiryReview {
            context,
            scope,
            review_id,
            digest,
            as_of_ms,
            entry,
            expiry,
        } => (
            context,
            scope,
            review_id,
            digest,
            as_of_ms,
            entry,
            MetadataEdit::Expiry(expiry),
        ),
        Reply::MemoryKindReview {
            context,
            scope,
            review_id,
            digest,
            as_of_ms,
            entry,
            new_kind,
        } => (
            context,
            scope,
            review_id,
            digest,
            as_of_ms,
            entry,
            MetadataEdit::Kind(new_kind),
        ),
        _ => unreachable!(),
    };
    if returned != context
        || scope != opts.scope
        || entry.id != id
        || entry.revision != revision
        || reviewed != edit
        || !identifier(&entry.key)
        || !(1..=i64::MAX as u64).contains(&as_of_ms)
        || entry.expired != entry.expires_at.is_some_and(|at| at <= as_of_ms)
    {
        return Err(changed());
    }
    let mut prompt = json!({
        "action": name, "scope": scope, "entry": entry, "as_of_ms": as_of_ms,
        "model_retrieval_granted": false,
    });
    let mut receipt = json!({"status":"committed", "action":name, "id":id, "revision":revision+1});
    match edit {
        MetadataEdit::Rename(new_key) => {
            if entry.key == new_key {
                return Err(changed());
            }
            prompt["new_key"] = json!(new_key);
        }
        MetadataEdit::Kind(new_kind) => {
            if entry.kind == new_kind {
                return Err(changed());
            }
            prompt["new_kind"] = json!(new_kind);
            receipt["kind"] = json!(new_kind);
        }
        MetadataEdit::Expiry(expiry) => {
            let at = expiry.deadline();
            if entry.expires_at == at || at.is_some_and(|t| t <= as_of_ms) {
                return Err(changed());
            }
            prompt["new_expires_at"] = json!(at);
            prompt["remove_deadline"] = json!(at.is_none());
            prompt["reactivate_expired_entry"] = json!(entry.expired);
            if let Expiry::After(ms) = opts.expiry {
                prompt["expires_in_seconds_at_review"] = json!(ms / 1000);
            }
            receipt["expires_at"] = json!(at);
        }
    }
    if !confirm_code(&mut client, review_id, &digest, &prompt, "save")? {
        return Ok(());
    }
    if check_pause(&mut client, &context, &scope)? {
        return Err(io::Error::other("memory_paused"));
    }
    if let MetadataEdit::Expiry(MemoryExpiry::At(at)) = reviewed {
        if at <= crate::unix_millis() {
            return Err(io::Error::other("memory expiry passed during review"));
        }
    }
    commit_review(&mut client, context, review_id, digest).map_err(|e| write_error(e, true))?;
    writeln!(io::stdout().lock(), "{receipt}")
}

// IDs start at 1. An empty page observes lock withdrawals and pause changes
// without requesting any existing entry.
fn check_pause(client: &mut Client, context: &ContextRef, scope: &MemoryScope) -> io::Result<bool> {
    fetch_page(
        client,
        context,
        scope,
        "",
        Some(1),
        Instant::now() + Duration::from_secs(10),
    )
    .map(|page| page.paused)
    .map_err(prepare_error)
}

fn confirm_change(
    client: &mut Client,
    review: &MemoryReview,
    prompt: &serde_json::Value,
    verb: &str,
) -> io::Result<bool> {
    if review.target.is_some() {
        return Err(io::Error::other("memory write review changed"));
    }
    confirm_code(client, review.id, &review.digest, prompt, verb)
}

fn confirm_code(
    client: &mut Client,
    review_id: u64,
    digest: &str,
    prompt: &serde_json::Value,
    verb: &str,
) -> io::Result<bool> {
    if review_id == 0 || digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("memory write review changed"));
    }
    // A delete digest can recur after a restart. Use a fresh prompt code
    // every time, keeping the full daemon digest for the approval request.
    let challenge = crate::storage::random_id()?;
    let code = &challenge[..6];
    write!(
        io::stderr(),
        "{}\nType {code} to {verb}, or press Enter to cancel: ",
        terminal_safe_json(prompt)
    )?;
    if read_confirmation(code)? {
        return Ok(true);
    }
    client
        .send(Request::MemoryCancel { review_id })
        .map_err(prepare_error)?;
    Ok(false)
}

fn submit(
    client: &mut Client,
    context: ContextRef,
    opts: Options,
    key: String,
    value: String,
    previous: Option<&MemoryEntry>,
) -> io::Result<()> {
    let kind = opts.kind.unwrap_or(MemoryManagementKind::Note);
    let expires_at = opts
        .expiry
        .resolve(previous.and_then(|p| p.expires_at), crate::unix_millis())?;
    let change = MemoryChange::Put {
        scope: opts.scope.clone(),
        key,
        value,
        source_event_id: context.host_id.clone(),
        expected_revision: previous.map(|p| p.revision),
        expires_at,
    };
    let action = if previous.is_some() {
        Action::Edit
    } else {
        Action::Add
    };
    client
        .send(Request::MemoryProposeTyped {
            context: context.clone(),
            change: change.clone(),
            kind,
        })
        .map_err(prepare_error)?;
    let Reply::MemoryTypedReview {
        context: returned,
        kind: reviewed_kind,
        review,
    } = action
        .wait(client, |r| matches!(r, Reply::MemoryTypedReview { .. }))
        .map_err(prepare_error)?
    else {
        unreachable!()
    };
    if returned != context || reviewed_kind != kind || review.change != change {
        return Err(io::Error::other("memory write review changed"));
    }
    let MemoryChange::Put { key, value, .. } = change else {
        unreachable!()
    };
    let mut prompt = json!({
        "action": if previous.is_some() { "replace_value" } else { "create_only" },
        "scope": opts.scope, "kind": kind, "key": key, "value": value,
        "expires_at": expires_at, "model_retrieval_granted": false,
    });
    if let Some(old) = previous {
        prompt["entry_id"] = json!(old.id);
        prompt["expected_revision"] = json!(old.revision);
        prompt["origin"] = json!("user");
        prompt["clear_evidence_and_confidence"] = json!(true);
    }
    if let Expiry::After(ms) = opts.expiry {
        prompt["expires_in_seconds_at_review"] = json!(ms / 1000);
    }
    if !confirm_change(client, &review, &prompt, "save")? {
        return Ok(());
    }
    // Put is addressed by (scope, key, revision). Recheck the original row
    // on this connection *after* proposal and input, since a delete followed
    // by a new insert may reuse both ID and revision. Any later write
    // invalidates the review in the daemon's generation check.
    let paused = if let Some(old) = previous {
        let (current, paused) =
            exact_entry(client, &context, &opts.scope, old.id, Some(old.revision))?;
        if current.entry != *old {
            return Err(changed());
        }
        paused
    } else {
        check_pause(client, &context, &opts.scope)?
    };
    if paused {
        return Err(io::Error::other("memory_paused"));
    }
    if expires_at.is_some_and(|end| end <= crate::unix_millis()) {
        return Err(io::Error::other("memory expiry passed during review"));
    }
    commit_review(client, context, review.id, review.digest)
        .map_err(|error| write_error(error, true))?;
    let mut receipt = json!({"status":"committed","kind":kind});
    if let Some(old) = previous {
        receipt["id"] = json!(old.id);
        receipt["revision"] = json!(old.revision + 1);
    }
    if expires_at.is_some() {
        receipt["expires_at"] = json!(expires_at);
    }
    writeln!(io::stdout().lock(), "{receipt}")
}

fn prepare_error(error: io::Error) -> io::Error {
    write_error(error, false)
}

fn write_error(error: io::Error, submitted: bool) -> io::Error {
    // Only known local statuses are safe to print verbatim. Never retry
    // automatically if a commit receipt is missing.
    let message = match error.to_string().as_str() {
        "memory_conflict" => "memory_conflict: key already exists or the review changed",
        "memory_paused" => "memory_paused",
        "memory_unchanged" => "memory unchanged",
        "memory_expiry_passed" => "memory expiry passed during review",
        "memory_review_not_owned" | "memory_stale_review" => "memory review expired",
        "desktop_locked_or_unknown" => "desktop_locked_or_unknown",
        "memory_invalid_or_limit" => "memory_invalid_or_limit",
        _ if submitted => "memory outcome unknown; check --memory-list before retrying",
        _ => "could not prepare the memory write; check the session, socket and memory permissions",
    };
    io::Error::new(error.kind(), message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_keeps_an_absolute_deadline_or_resolves_once_from_review_time() {
        let now = 1_700_000_000_000;
        let old = Some(now + 99);
        assert_eq!(Expiry::Keep.resolve(old, now).unwrap(), old);
        assert_eq!(Expiry::Never.resolve(old, now).unwrap(), None);
        assert!(Expiry::Keep.resolve(Some(now), now).is_err());
        for (text, ms) in [
            ("45s", 45_000),
            ("30m", 1_800_000),
            ("2h", 7_200_000),
            ("7d", 604_800_000),
        ] {
            assert_eq!(
                Expiry::parse(text).unwrap().resolve(old, now).unwrap(),
                Some(now + ms)
            );
        }
        for invalid in [
            "1",
            "1S",
            "0h",
            "+1d",
            " 4d",
            "-2d",
            "1.2h",
            "一天",
            "∞",
            "1µ",
            "never ",
            "18446744073709551615s",
        ] {
            assert!(Expiry::parse(invalid).is_none(), "{invalid}");
        }
        for now in [0, i64::MAX as u64 - 999, u64::MAX] {
            assert!(Expiry::After(1000).resolve(None, now).is_err());
        }
    }

    #[test]
    fn multiline_value_keeps_blank_lines_quoted_dots_and_the_next_answer() {
        let mut input = b"\r\n  note \r\n..\r\n...config\r\n\r\n.\r\ny\n".as_slice();
        assert_eq!(
            read_value(&mut input, true, false).unwrap(),
            "\n  note \n.\n..config\n"
        );
        assert_eq!(input, b"y\n");
        for raw in [
            b"\n\n.\n".as_slice(),
            b"missing\n",
            b"bad\xff\n.\n",
            b"bad\0\n.\n",
        ] {
            assert!(read_value(raw, true, false).is_none());
        }
    }

    #[test]
    fn multiline_bound_counts_normalized_bytes_and_rejects_truncated_terminal_lines() {
        let exact = format!("{}\r\n{}\r\nx\r\n.\r\n", "é".repeat(2047), "g".repeat(4095));
        assert_eq!(
            read_value(exact.as_bytes(), true, false).unwrap().len(),
            MAX_VALUE_BYTES
        );
        assert!(read_value(exact.as_bytes(), true, true).is_none());
        let exact_tty = format!("{}\n{}\nxx\n.\n", "a".repeat(4094), "b".repeat(4094));
        assert_eq!(
            read_value(exact_tty.as_bytes(), true, true).unwrap().len(),
            MAX_VALUE_BYTES
        );
        assert!(read_value(format!("x{exact_tty}").as_bytes(), true, false).is_none());
        let quoted = format!("..{}\n.\n", "a".repeat(8191));
        assert_eq!(
            read_value(quoted.as_bytes(), true, false).unwrap().len(),
            MAX_VALUE_BYTES
        );
        assert!(read_value("\n".repeat(8195).as_bytes(), true, false).is_none());
    }
}
