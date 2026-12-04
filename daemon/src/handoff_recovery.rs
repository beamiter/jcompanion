//! Read-only recovery through the same-UID workspace host. A local peer can
//! only prove the task whose durable origin is already in Eva's operation log.
use crate::operation_log::RecoveryCandidate;
use crate::shell_validation;
use companion_cognition::goals::GoalBook;
use companion_cognition::operation::{Receipt, State};
use companion_cognition::world::TaskEvent;
use companion_protocol::{strict_json, AgentTaskState, AgentValidation, TaskStatus};
use serde::Deserialize;
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

const MAX_REPLY_BYTES: usize = 16 * 1024;
const PROBE_INTERVAL: Duration = Duration::from_millis(500);
const SOCKET_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    workspace_id: String,
    task_id: String,
    incarnation: String,
    sequence: u64,
    pub status: Option<AgentTaskState>,
    pub validation: Option<AgentValidation>,
    #[serde(default)]
    shell_validation: Option<shell_validation::Receipt>,
    // Decode this independently so malformed typed findings cannot discard an
    // otherwise authenticated generic shell failure.
    #[serde(default)]
    validation_finding: Option<serde_json::Value>,
    #[serde(default)]
    saved_goal_digest: Option<String>,
}

impl Evidence {
    pub fn validation_finding(&self) -> Option<shell_validation::Finding> {
        if self.validation != Some(AgentValidation::Failed) {
            return None;
        }
        let finding: shell_validation::Finding =
            serde_json::from_value(self.validation_finding.clone()?).ok()?;
        finding
            .valid_for(self.shell_validation.as_ref()?)
            .then_some(finding)
    }

    pub fn has_failed_shell_validation(&self) -> bool {
        self.status.is_some_and(|status| {
            !matches!(
                status,
                AgentTaskState::Completed
                    | AgentTaskState::Failed
                    | AgentTaskState::Cancelled
                    | AgentTaskState::Archived
            )
        }) && self
            .shell_validation
            .as_ref()
            .is_some_and(|receipt| receipt.exit_code != 0)
    }
}

#[derive(Deserialize)]
enum Response {
    Reply(Result<WorkspaceReply, String>),
}

#[derive(Deserialize)]
enum WorkspaceReply {
    EvaHandoff { evidence: Option<Evidence> },
}

type ProbeResult = (RecoveryCandidate, Option<Evidence>);

pub fn classify(state: AgentTaskState, validation: AgentValidation) -> (Option<TaskStatus>, State) {
    match state {
        AgentTaskState::Created => (Some(TaskStatus::Unknown), State::Running),
        AgentTaskState::Starting
        | AgentTaskState::Working
        | AgentTaskState::WaitingForApproval
        | AgentTaskState::WaitingForHuman => (Some(TaskStatus::Running), State::Running),
        AgentTaskState::ReadyForReview => (Some(TaskStatus::NeedsReview), State::Running),
        AgentTaskState::Completed if validation == AgentValidation::Passed => {
            (Some(TaskStatus::Succeeded), State::Succeeded)
        }
        AgentTaskState::Completed => (Some(TaskStatus::Unknown), State::Succeeded),
        AgentTaskState::Failed => (Some(TaskStatus::Failed), State::Failed),
        AgentTaskState::Cancelled => (Some(TaskStatus::Unknown), State::Cancelled),
        AgentTaskState::Archived => (None, State::Running),
    }
}

/// Repair the read model if a terminal operation committed before its watch
/// did. This needs no report from an executor and never updates the ledger.
pub fn reconcile_terminal_goals(
    book: &mut GoalBook,
    operations: &crate::operation_log::Log,
    now_ms: u64,
) {
    if operations.failed() {
        return;
    }
    let mut outcomes = Vec::new();
    let mut cancelled = Vec::new();
    for goal in book.active() {
        let (Some(op), Some(binding)) = (
            operations.get(&goal.task_id),
            operations.binding(&goal.task_id),
        ) else {
            continue;
        };
        if op.tool != "agent.handoff"
            || binding.origin_revision.is_none()
            || goal.expires_at_ms <= now_ms
            || (goal.project_id.is_some() && goal.project_id != binding.project_id)
        {
            continue;
        }
        if op.state == State::Cancelled && op.receipt.is_none() {
            cancelled.push(goal.goal_id.clone());
            continue;
        }
        let Some(receipt) = op
            .receipt
            .as_ref()
            .filter(|receipt| receipt.executor == binding.host_id)
        else {
            continue;
        };
        if op.state == State::Failed && binding.created.is_none() && !receipt.verified {
            cancelled.push(goal.goal_id.clone());
            continue;
        }
        if binding.created.as_deref() != Some(receipt.reference.as_str()) {
            continue;
        }
        let status = match op.state {
            State::Succeeded
                if receipt.verified && operations.prepared_goal_satisfied(&op.operation_id) =>
            {
                TaskStatus::Succeeded
            }
            State::Failed => TaskStatus::Failed,
            _ => continue,
        };
        outcomes.push(TaskEvent {
            task_id: goal.task_id.clone(),
            host_id: binding.host_id.clone(),
            project_id: binding.project_id.clone(),
            revision: binding.reports,
            status,
            observed_at_ms: now_ms,
        });
    }
    for id in cancelled {
        book.cancel(&id);
    }
    for event in outcomes {
        book.observe(&event);
    }
}

pub fn apply(
    operations: &mut crate::operation_log::Log,
    candidate: &RecoveryCandidate,
    evidence: Option<Evidence>,
    executor_active: bool,
) -> Option<(crate::operation_log::Binding, TaskStatus, State)> {
    let prepared = candidate.binding.prepared_goal_required;
    if prepared
        && operations.inspection_current(candidate)
        && operations
            .get(&candidate.operation_id)
            .is_some_and(|operation| operation.state.terminal())
    {
        return verify_terminal_prepared_goal(operations, candidate, evidence?);
    }
    let associate_prepared = prepared && candidate.binding.created.is_none();
    let awaiting_association = associate_prepared
        && operations.inspection_current(candidate)
        && operations
            .get(&candidate.operation_id)
            .is_some_and(|operation| operation.state == State::Dispatched);
    if (!operations.recovery_current(candidate) && !awaiting_association)
        || (executor_active && !prepared)
    {
        return None;
    }
    let Some(proof) = evidence else {
        if executor_active {
            return None;
        }
        return operations
            .recovery_unverified(candidate)
            .map(|binding| (binding, TaskStatus::Unknown, State::Unknown));
    };
    if candidate
        .binding
        .created
        .as_deref()
        .is_some_and(|id| id != proof.task_id)
    {
        return None;
    }
    // A crash after SQLite committed but before the GUI sent TaskCreated
    // still leaves an exact single association. The same Created evidence
    // also restores a known draft after the coordinator lost its live host;
    // its previous TaskCreated receipt must not leave it Unknown forever.
    // report() suppresses an identical already-running association.
    let attached = if associate_prepared
        || (!executor_active
            && (candidate.binding.created.is_none()
                || proof.status == Some(AgentTaskState::Created)))
    {
        operations
            .report(
                &candidate.operation_id,
                &candidate.binding.host_id,
                State::Running,
                None,
                Some(&proof.task_id),
                None,
            )
            .ok()?
    } else {
        None
    };
    let mut current = RecoveryCandidate {
        operation_id: candidate.operation_id.clone(),
        binding: attached.as_ref().unwrap_or(&candidate.binding).clone(),
    };
    let goal_matches = if let Some(digest) = proof.saved_goal_digest.as_deref().filter(|_| prepared)
    {
        let (updated, matches) = operations
            .observe_prepared_goal(&current, &proof.task_id, digest)
            .ok()?;
        current = updated;
        matches
    } else {
        false
    };
    let Some((task_state, validation)) = proof
        .status
        .zip(proof.validation)
        .filter(|(state, _)| !matches!(state, AgentTaskState::Created | AgentTaskState::Archived))
    else {
        if let Some(binding) = attached {
            return Some((binding, TaskStatus::Unknown, State::Running));
        }
        if executor_active || proof.status == Some(AgentTaskState::Created) {
            return None;
        }
        return operations
            .recovery_unverified(&current)
            .map(|binding| (binding, TaskStatus::Unknown, State::Unknown));
    };
    let (fact, state) = classify(task_state, validation);
    // The live executor owns ordinary lifecycle updates. For a prepared node,
    // the persisted Workspace completion can also settle a deferred report.
    if executor_active && (state != State::Succeeded || validation != AgentValidation::Passed) {
        return None;
    }
    if prepared
        && state == State::Succeeded
        && (validation != AgentValidation::Passed || !goal_matches)
    {
        return operations
            .recovery_unverified(&current)
            .map(|binding| (binding, TaskStatus::Unknown, State::Unknown));
    }
    let receipt = matches!(state, State::Succeeded | State::Failed).then(|| Receipt {
        executor: candidate.binding.host_id.clone(),
        reference: proof.task_id.clone(),
        verified: validation == AgentValidation::Passed,
    });
    let binding = operations
        .report(
            &candidate.operation_id,
            &candidate.binding.host_id,
            state,
            receipt,
            Some(&proof.task_id),
            Some((task_state, validation)),
        )
        .ok()??;
    Some((binding, fact?, state))
}

fn verify_terminal_prepared_goal(
    operations: &mut crate::operation_log::Log,
    candidate: &RecoveryCandidate,
    evidence: Evidence,
) -> Option<(crate::operation_log::Binding, TaskStatus, State)> {
    let operation = operations.get(&candidate.operation_id)?;
    let succeeded = operation.state == State::Succeeded;
    if succeeded
        && (evidence.status != Some(AgentTaskState::Completed)
            || evidence.validation != Some(AgentValidation::Passed))
    {
        return None;
    }
    let verified_receipt = operation.receipt.as_ref().is_some_and(|receipt| {
        receipt.verified
            && receipt.executor == candidate.binding.host_id
            && receipt.reference == evidence.task_id
    });
    let digest = evidence.saved_goal_digest.as_deref()?;
    let changed = candidate.binding.saved_goal_digest.as_deref() != Some(digest);
    let (updated, matches) = operations
        .observe_prepared_goal(candidate, &evidence.task_id, digest)
        .ok()?;
    (changed && succeeded && verified_receipt && matches).then_some((
        updated.binding,
        TaskStatus::Succeeded,
        State::Succeeded,
    ))
}

/// Retain provenance independently of the lifecycle owned by the reporting
/// host. A shell exit alone cannot complete a task or unblock a plan node.
pub fn retain_shell_validation<'a>(
    operations: &mut crate::operation_log::Log,
    candidate: &RecoveryCandidate,
    evidence: Option<&'a Evidence>,
) -> Option<(
    &'a shell_validation::Receipt,
    Option<shell_validation::Finding>,
)> {
    let evidence = evidence?;
    let receipt = evidence.shell_validation.as_ref()?;
    let finding = evidence.validation_finding();
    operations
        .record_shell_validation(candidate, receipt.clone(), finding.clone())
        .ok()?
        .then_some((receipt, finding))
}

pub struct Worker {
    requests: SyncSender<RecoveryCandidate>,
    results: Receiver<ProbeResult>,
    next_probe: Instant,
    cursor: usize,
    cold_cursor: usize,
    polls: u8,
    pending: bool,
}

impl Worker {
    pub fn new() -> Option<Self> {
        let socket = workspace_socket()?;
        let (requests, pending) = mpsc::sync_channel(1);
        let (settled, results) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("eva-workspace-read".into())
            .spawn(move || {
                while let Ok(candidate) = pending.recv() {
                    let evidence = inspect(&socket, &candidate);
                    if settled.send((candidate, evidence)).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            requests,
            results,
            next_probe: Instant::now(),
            cursor: 0,
            cold_cursor: 0,
            polls: 0,
            pending: false,
        })
    }

    pub fn poll(&mut self) -> Option<ProbeResult> {
        let result = self.results.try_recv().ok()?;
        self.pending = false;
        Some(result)
    }

    pub fn refresh(
        &mut self,
        candidates: impl FnOnce() -> (Vec<RecoveryCandidate>, Vec<RecoveryCandidate>),
    ) {
        let now = Instant::now();
        if self.pending || self.next_probe > now {
            return;
        }
        self.next_probe = now + PROBE_INTERVAL;
        let (recent, retained) = candidates();
        self.polls = self.polls.wrapping_add(1);
        // Keep current task/recovery polling responsive when hundreds of old
        // plan proofs remain pinned, while still revisiting retained bindings.
        let (entries, cursor) =
            if recent.is_empty() || (!retained.is_empty() && self.polls.is_multiple_of(8)) {
                (retained, &mut self.cold_cursor)
            } else {
                (recent, &mut self.cursor)
            };
        if entries.is_empty() {
            return;
        }
        let index = *cursor % entries.len();
        if let Some(candidate) = entries.into_iter().nth(index) {
            self.pending = self.requests.try_send(candidate).is_ok();
            *cursor = cursor.wrapping_add(1);
        }
    }
}

pub(crate) fn workspace_socket() -> Option<PathBuf> {
    let state = std::env::var_os("JTERM_WORKSPACE_STATE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_STATE_HOME")
                .map(|path| PathBuf::from(path).join("jterm/agent-workspace"))
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|path| PathBuf::from(path).join(".local/state/jterm/agent-workspace"))
        })?;
    if !state.is_absolute() {
        return None;
    }
    // Matches jterm_core::agent_workspace's socket locator. Long state paths
    // use the existing bounded temporary socket name. The exact binding is
    // always verified by the workspace, including after a path hash collision.
    let runtime = if state.as_os_str().len() < 70 {
        state.join("run")
    } else {
        let mut a = 0xcbf29ce484222325u64;
        let mut b = 0x84222325cbf29ce4u64;
        for byte in state.to_string_lossy().bytes() {
            a = (a ^ u64::from(byte)).wrapping_mul(0x100000001b3);
            b = (b ^ u64::from(byte))
                .rotate_left(7)
                .wrapping_mul(0x9e3779b185ebca87);
        }
        std::env::temp_dir().join(format!("jterm-session-{}-{a:016x}{b:016x}", unsafe {
            libc::geteuid()
        }))
    };
    Some(runtime.join("host.sock"))
}

pub(crate) fn connect(socket: &std::path::Path) -> Option<UnixStream> {
    let uid = unsafe { libc::geteuid() };
    let parent = fs::symlink_metadata(socket.parent()?).ok()?;
    let endpoint = fs::symlink_metadata(socket).ok()?;
    if !parent.is_dir()
        || parent.uid() != uid
        || parent.mode() & 0o077 != 0
        || !endpoint.file_type().is_socket()
        || endpoint.uid() != uid
        || endpoint.mode() & 0o077 != 0
    {
        return None;
    }
    let bytes = socket.as_os_str().as_bytes();
    let mut address = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
    if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return None;
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (target, byte) in address.sun_path.iter_mut().zip(bytes) {
        *target = *byte as libc::c_char;
    }
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // A full local accept queue can block connect. A later probe gets a new
    // connection, while this one never waits for the peer to become ready.
    if unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            std::mem::size_of_val(&address) as libc::socklen_t,
        )
    } != 0
    {
        return None;
    }
    let stream = UnixStream::from(fd);
    let mut peer = unsafe { std::mem::zeroed::<libc::ucred>() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut peer as *mut libc::ucred).cast(),
            &mut length,
        )
    } != 0
        || peer.uid != uid
        || peer.pid <= 0
    {
        return None;
    }
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    Some(stream)
}

fn inspect(socket: &std::path::Path, candidate: &RecoveryCandidate) -> Option<Evidence> {
    let binding = json!({
        "operation_id": candidate.operation_id, "origin_host_id": candidate.binding.host_id,
        "project_id": candidate.binding.project_id, "origin_revision": candidate.binding.origin_revision?,
    });
    let prepared = candidate
        .binding
        .prepared_goal_required
        .then(|| {
            query(
                socket,
                json!({"InspectEvaHandoffWithPreparedGoal": {"binding": binding}}),
            )
        })
        .flatten();
    let goal_supported = matches!(&prepared, Some(Ok(_)));
    let typed = if goal_supported {
        prepared
    } else {
        query(
            socket,
            json!({"InspectEvaHandoffWithValidationFindings": {"binding": binding}}),
        )
    };
    let typed_supported = matches!(&typed, Some(Ok(_)));
    let result = if typed_supported {
        typed
    } else {
        query(
            socket,
            json!({"InspectEvaHandoffWithShellValidation": {"binding": binding}}),
        )
    };
    let (reply, shell_supported) = match result {
        Some(Ok(reply)) => (reply, true),
        // Older hosts close the socket when they cannot decode a new command.
        // A fresh legacy query can still prove only the original task status.
        Some(Err(_)) | None => {
            let command = match candidate.binding.created.as_ref() {
                Some(task_id) => {
                    json!({"InspectEvaHandoff": {"id": null, "task_id": task_id, "binding": binding}})
                }
                None => json!({"InspectEvaHandoffByOperation": {"binding": binding}}),
            };
            (query(socket, command)?.ok()?, false)
        }
    };
    let WorkspaceReply::EvaHandoff {
        evidence: Some(mut evidence),
    } = reply
    else {
        return None;
    };
    // A legacy status query grants no shell provenance, even if a peer adds
    // an unexpected optional field to its reply.
    if !shell_supported {
        evidence.shell_validation = None;
    }
    if !typed_supported {
        evidence.validation_finding = None;
    }
    if !goal_supported {
        evidence.saved_goal_digest = None;
    }
    let exact_id = match candidate.binding.created.as_deref() {
        Some(id) => evidence.task_id == id,
        None => {
            evidence.task_id.len() == 36
                && evidence
                    .task_id
                    .bytes()
                    .enumerate()
                    .all(|(index, byte)| match index {
                        8 | 13 | 18 | 23 => byte == b'-',
                        _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
                    })
        }
    };
    (exact_id
        && !evidence.workspace_id.is_empty()
        && !evidence.incarnation.is_empty()
        && evidence.sequence > 0
        && evidence.status.is_some() == evidence.validation.is_some()
        && evidence.shell_validation.as_ref().is_none_or(|receipt| {
            receipt.valid_for(&candidate.operation_id)
                && receipt.matches_validation(evidence.validation)
        }))
    .then_some(evidence)
}

fn query(
    socket: &std::path::Path,
    command: serde_json::Value,
) -> Option<Result<WorkspaceReply, String>> {
    let parsed = query_json(socket, command, MAX_REPLY_BYTES)?;
    let Response::Reply(result) = serde_json::from_value(parsed).ok()?;
    Some(result)
}

pub(crate) fn query_json(
    socket: &std::path::Path,
    command: serde_json::Value,
    max_reply_bytes: usize,
) -> Option<serde_json::Value> {
    let mut stream = connect(socket)?;
    let request = json!({"Command": {"version": 2, "command": command}});
    let mut request = serde_json::to_vec(&request).ok()?;
    request.push(b'\n');
    stream.write_all(&request).ok()?;
    let mut bytes = Vec::new();
    let deadline = Instant::now() + SOCKET_TIMEOUT;
    let mut chunk = [0; 1024];
    loop {
        let time_left = deadline.checked_duration_since(Instant::now())?;
        stream.set_read_timeout(Some(time_left)).ok()?;
        let length = stream.read(&mut chunk).ok()?;
        if length == 0 || bytes.len() + length > max_reply_bytes {
            return None;
        }
        bytes.extend_from_slice(&chunk[..length]);
        if bytes.contains(&b'\n') {
            if bytes.last() != Some(&b'\n') {
                return None;
            }
            break;
        }
    }
    strict_json::parse(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation_log::{Binding, Log};
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    const TASK: &str = "11111111-1111-1111-1111-111111111111";

    fn lost_draft(created: bool) -> (Log, RecoveryCandidate) {
        let mut log = Log::memory();
        let operation = log
            .dispatch_bound(
                "agent.handoff",
                "synthetic draft",
                Binding {
                    host_id: "fixture-origin".into(),
                    project_id: Some("project:alpha".into()),
                    origin_revision: Some(7),
                    ..Binding::default()
                },
            )
            .unwrap();
        if created {
            log.report(
                &operation,
                "fixture-origin",
                State::Running,
                None,
                Some(TASK),
                None,
            )
            .unwrap();
        }
        log.host_disconnected("fixture-origin");
        let candidate = log.recovery_candidates(|_| false).remove(0);
        assert_eq!(log.get(&operation).unwrap().state, State::Unknown);
        (log, candidate)
    }

    fn created_proof() -> Evidence {
        Evidence {
            workspace_id: "fixture-workspace-task".into(),
            task_id: TASK.into(),
            incarnation: "fixture-incarnation".into(),
            sequence: 2,
            status: Some(AgentTaskState::Created),
            validation: Some(AgentValidation::NotRun),
            shell_validation: None,
            validation_finding: None,
            saved_goal_digest: None,
        }
    }

    fn workspace_probe_reply(shell: serde_json::Value, legacy: bool) -> Option<Evidence> {
        workspace_probe_reply_fields(shell, None, legacy)
    }

    fn workspace_probe_reply_fields(
        shell: serde_json::Value,
        finding: Option<serde_json::Value>,
        legacy: bool,
    ) -> Option<Evidence> {
        let directory = std::env::temp_dir().join(format!(
            "eva-shell-probe-{}",
            crate::storage::random_id().unwrap()
        ));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.join("host.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        let (log, candidate) = lost_draft(true);
        let operation = candidate.operation_id.clone();
        let response = std::thread::spawn(move || {
            let mut shell = shell;
            if shell["origin_operation_id"] == "$operation" {
                shell["origin_operation_id"] = operation.clone().into();
            }
            let mut finding = finding;
            if let Some(value) = finding.as_mut() {
                if value.get("origin_operation_id") == Some(&json!("$operation")) {
                    value["origin_operation_id"] = operation.clone().into();
                }
            }
            let typed = finding.is_some();
            let requests = if typed { 1 } else { 2 + usize::from(legacy) };
            for index in 0..requests {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = String::new();
                BufReader::new(&mut stream).read_line(&mut request).unwrap();
                let request: serde_json::Value = serde_json::from_str(&request).unwrap();
                let kind = match index {
                    0 => "InspectEvaHandoffWithValidationFindings",
                    1 => "InspectEvaHandoffWithShellValidation",
                    _ => "InspectEvaHandoff",
                };
                assert_eq!(
                    request["Command"]["command"][kind]["binding"]["operation_id"],
                    operation
                );
                let reply = if (!typed && index == 0) || (legacy && index == 1) {
                    json!({"Reply":{"Err":"unknown workspace command"}})
                } else {
                    let validation = if shell["exit_code"].as_i64().unwrap_or(0) == 0 {
                        "passed"
                    } else {
                        "failed"
                    };
                    json!({"Reply":{"Ok":{"EvaHandoff":{"evidence":{
                        "workspace_id":"workspace", "task_id":TASK, "incarnation":"incarnation",
                        "sequence":3, "status":"ready_for_review", "validation":validation,
                        "shell_validation":shell, "validation_finding":finding
                    }}}}})
                };
                writeln!(stream, "{reply}").unwrap();
            }
        });
        let result = inspect(&socket, &candidate);
        response.join().unwrap();
        drop(log);
        fs::remove_dir_all(directory).unwrap();
        result
    }

    #[test]
    fn workspace_shell_query_keeps_legacy_status_without_claiming_provenance() {
        let evidence = workspace_probe_reply(serde_json::Value::Null, true).unwrap();
        assert!(evidence.shell_validation.is_none());
        assert_eq!(evidence.validation, Some(AgentValidation::Passed));
    }

    #[test]
    fn saved_goal_digest_requires_the_opt_in_workspace_reply() {
        let directory = std::env::temp_dir().join(format!(
            "eva-goal-probe-{}",
            crate::storage::random_id().unwrap()
        ));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.join("host.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        let (_, mut candidate) = lost_draft(true);
        candidate.binding.prepared_goal_required = true;
        let digest = format!("sha256:{}", "a".repeat(64));
        let proof = json!({"Reply":{"Ok":{"EvaHandoff":{"evidence":{
            "workspace_id":"workspace", "task_id":TASK, "incarnation":"incarnation",
            "sequence":3, "status":"completed", "validation":"passed",
            "saved_goal_digest":digest,
        }}}}});
        let replies = [
            ("InspectEvaHandoffWithPreparedGoal", proof.clone()),
            (
                "InspectEvaHandoffWithPreparedGoal",
                json!({"Reply":{"Err":"unknown workspace command"}}),
            ),
            ("InspectEvaHandoffWithValidationFindings", proof),
        ];
        let operation = candidate.operation_id.clone();
        let server = std::thread::spawn(move || {
            for (command, reply) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = String::new();
                BufReader::new(&mut stream).read_line(&mut request).unwrap();
                let request: serde_json::Value = serde_json::from_str(&request).unwrap();
                assert_eq!(
                    request["Command"]["command"][command]["binding"]["operation_id"],
                    operation
                );
                writeln!(stream, "{reply}").unwrap();
            }
        });
        assert_eq!(
            inspect(&socket, &candidate)
                .unwrap()
                .saved_goal_digest
                .as_deref(),
            Some(digest.as_str())
        );
        let legacy = inspect(&socket, &candidate).unwrap();
        assert_eq!(legacy.validation, Some(AgentValidation::Passed));
        assert!(legacy.saved_goal_digest.is_none());
        server.join().unwrap();
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn live_prepared_handoff_recovers_the_exact_task_if_the_created_receipt_is_missing() {
        let mut log = Log::memory();
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "synthetic draft",
                Binding {
                    host_id: "fixture-origin".into(),
                    project_id: Some("project:alpha".into()),
                    origin_revision: Some(7),
                    prepared_goal_required: true,
                    ..Binding::default()
                },
            )
            .unwrap();
        let (mut candidates, _) = log.inspection_candidates(|_| true);
        let candidate = candidates
            .pop()
            .expect("live prepared handoff must be inspected");
        assert_eq!(candidate.operation_id, id);
        assert!(candidate.binding.created.is_none());
        let mut proof = created_proof();
        proof.status = Some(AgentTaskState::Completed);
        proof.validation = Some(AgentValidation::Passed);
        proof.saved_goal_digest = Some(log.get(&id).unwrap().args_digest.clone());
        let (binding, fact, state) =
            apply(&mut log, &candidate, Some(proof), true).expect("verified Workspace completion");
        assert_eq!(binding.created.as_deref(), Some(TASK));
        assert_eq!(fact, TaskStatus::Succeeded);
        assert_eq!(state, State::Succeeded);
        assert!(log.get(&id).unwrap().verified_success());
    }

    #[test]
    fn legacy_terminal_receipt_needs_a_current_completed_workspace_goal_proof() {
        use crate::operation_log::LegacyPreparedGoal;
        use companion_protocol::ContextRef;
        use sha2::{Digest, Sha256};

        let context = ContextRef {
            host_id: "fixture-origin".into(),
            project_id: Some("project:alpha".into()),
            revision: 7,
            pane_id: "fixture-pane".into(),
            task_id: None,
        };
        let mut log = Log::memory();
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "synthetic draft　",
                Binding {
                    host_id: context.host_id.clone(),
                    project_id: context.project_id.clone(),
                    origin_revision: Some(context.revision),
                    ..Binding::default()
                },
            )
            .unwrap();
        log.report(
            &id,
            &context.host_id,
            State::Running,
            None,
            Some(TASK),
            None,
        )
        .unwrap();
        log.report(
            &id,
            &context.host_id,
            State::Succeeded,
            Some(Receipt {
                executor: context.host_id.clone(),
                reference: TASK.into(),
                verified: true,
            }),
            Some(TASK),
            Some((AgentTaskState::Completed, AgentValidation::Passed)),
        )
        .unwrap();
        log.retain_for_plan(&id).unwrap();
        let args_digest = log.get(&id).unwrap().args_digest.clone();
        let expected_goal_digest = format!("sha256:{:x}", Sha256::digest(b"synthetic draft"));
        log.require_legacy_prepared_goals(&[LegacyPreparedGoal {
            operation_id: id.clone(),
            context,
            args_digest,
            expected_goal_digest: expected_goal_digest.clone(),
        }])
        .unwrap();
        let (mut candidates, _) = log.inspection_candidates(|_| true);
        let candidate = candidates
            .pop()
            .expect("earlier terminal handoff must be inspected");
        let mut draft = created_proof();
        draft.saved_goal_digest = Some(expected_goal_digest.clone());
        assert!(apply(&mut log, &candidate, Some(draft), true).is_none());
        assert!(apply(&mut log, &candidate, None, true).is_none());
        assert!(!log.prepared_goal_satisfied(&id));
        let mut proof = created_proof();
        proof.saved_goal_digest = Some(expected_goal_digest);
        proof.status = Some(AgentTaskState::Completed);
        proof.validation = Some(AgentValidation::Passed);
        let (_, fact, state) = apply(&mut log, &candidate, Some(proof), true).unwrap();
        assert_eq!(fact, TaskStatus::Succeeded);
        assert_eq!(state, State::Succeeded);
        assert!(log.prepared_goal_satisfied(&id));
    }

    #[test]
    fn authenticated_workspace_receipt_keeps_exact_operation_and_shell_attempt() {
        let evidence = workspace_probe_reply(
            json!({
                "schema_version":1, "origin_operation_id":"$operation",
                "validation_operation_id":"11111111-1111-4111-8111-111111111111",
                "run_id":"validation-22222222-2222-4222-8222-222222222222",
                "validation_attempt":1, "started_at_ms":10, "completed_at_ms":15,
                "duration_ms":5, "exit_code":0
            }),
            false,
        )
        .unwrap();
        let receipt = evidence.shell_validation.unwrap();
        assert!(receipt.origin_operation_id.starts_with("op-"));
        assert_eq!(receipt.validation_attempt, 1);
        assert_eq!(receipt.exit_code, 0);
        assert_eq!(evidence.status, Some(AgentTaskState::ReadyForReview));
    }

    #[test]
    fn typed_query_binds_findings_and_malformed_extras_keep_generic_failure() {
        use crate::shell_validation::FindingKind;

        let mut receipt = crate::shell_validation::tests::receipt("$operation");
        receipt.exit_code = 7;
        receipt.validation_attempt = 3;
        let shell = serde_json::to_value(receipt).unwrap();
        let finding = json!({
            "schema_version":1, "origin_operation_id":"$operation",
            "validation_operation_id":shell["validation_operation_id"],
            "run_id":shell["run_id"], "validation_attempt":3,
            "kind":"compilation_failed", "count":2,
        });
        let evidence =
            workspace_probe_reply_fields(shell.clone(), Some(finding.clone()), false).unwrap();
        assert!(evidence.has_failed_shell_validation());
        assert_eq!(
            evidence.validation_finding().unwrap().kind,
            FindingKind::CompilationFailed
        );
        for invalid in [
            json!("unexpected raw text"),
            json!({"kind":"unknown"}),
            json!({"schema_version":1, "origin_operation_id":"$operation",
                   "validation_operation_id":shell["validation_operation_id"],
                   "run_id":shell["run_id"], "validation_attempt":2,
                   "kind":"test_failed", "count":2}),
            json!({"schema_version":1, "origin_operation_id":"$operation",
                   "validation_operation_id":shell["validation_operation_id"],
                   "run_id":shell["run_id"], "validation_attempt":3,
                   "kind":"test_failed", "count":2, "raw_path":"/unreviewed"}),
        ] {
            let evidence =
                workspace_probe_reply_fields(shell.clone(), Some(invalid), false).unwrap();
            assert!(evidence.has_failed_shell_validation());
            assert!(evidence.shell_validation.is_some());
            assert!(evidence.validation_finding().is_none());
        }
    }

    #[test]
    fn malformed_or_unbound_shell_provenance_fails_closed() {
        let wrong_origin = json!({
            "schema_version":1, "origin_operation_id":"another-operation",
            "validation_operation_id":"11111111-1111-4111-8111-111111111111",
            "run_id":"validation-22222222-2222-4222-8222-222222222222",
            "validation_attempt":1, "started_at_ms":10, "completed_at_ms":15,
            "duration_ms":5, "exit_code":0
        });
        assert!(workspace_probe_reply(wrong_origin.clone(), false).is_none());
        let mut raw_command = wrong_origin;
        raw_command["command"] = "unexpected executable content".into();
        assert!(workspace_probe_reply(raw_command, false).is_none());
    }

    #[test]
    fn created_evidence_restores_the_draft_on_either_side_of_the_receipt() {
        for created_before_loss in [false, true] {
            let (mut log, candidate) = lost_draft(created_before_loss);
            let (binding, fact, state) =
                apply(&mut log, &candidate, Some(created_proof()), false).unwrap();
            assert_eq!(binding.created.as_deref(), Some(TASK));
            assert_eq!(binding.reports, candidate.binding.reports + 1);
            assert_eq!(fact, TaskStatus::Unknown);
            assert_eq!(state, State::Running);
            let operation = log.get(&candidate.operation_id).unwrap();
            assert_eq!(operation.state, State::Running);
            assert!(operation.receipt.is_none(), "a draft is not a success");

            let replay = log.recovery_candidates(|_| false).remove(0);
            assert!(apply(&mut log, &replay, Some(created_proof()), false).is_none());
            assert_eq!(log.binding(&candidate.operation_id), Some(&binding));
        }
    }

    #[test]
    fn stale_workspace_probe_cannot_override_a_new_host_report() {
        let (mut log, candidate) = lost_draft(true);
        let binding = log
            .report(
                &candidate.operation_id,
                "fixture-origin",
                State::Running,
                None,
                Some(TASK),
                None,
            )
            .unwrap()
            .unwrap();
        assert!(apply(&mut log, &candidate, Some(created_proof()), false).is_none());
        assert_eq!(log.binding(&candidate.operation_id), Some(&binding));
        assert!(log.get(&candidate.operation_id).unwrap().receipt.is_none());
    }

    #[test]
    fn unavailable_workspace_or_replaced_task_does_not_restore_a_draft() {
        let (mut log, candidate) = lost_draft(true);
        assert!(apply(&mut log, &candidate, None, false).is_none());
        let mut other = created_proof();
        other.task_id = "22222222-2222-2222-2222-222222222222".into();
        assert!(apply(&mut log, &candidate, Some(other), false).is_none());
        assert_eq!(
            log.get(&candidate.operation_id).unwrap().state,
            State::Unknown
        );
        assert_eq!(
            log.binding(&candidate.operation_id),
            Some(&candidate.binding)
        );
    }
}
