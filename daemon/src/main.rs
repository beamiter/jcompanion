//! Single-threaded authority. Durable state is committed BEFORE any revoke/grant is enqueued.
mod agent_progress;
mod cognition_turns;
mod conversation_context;
mod credentials;
mod dialogue;
mod dialogue_events;
mod dialogue_store;
mod doctor;
mod evaluation_feedback;
mod goal_store;
mod handoff_recovery;
mod host_admission;
mod memory_gateway;
mod memory_operator;
mod operation_log;
mod plan_operator;
mod plan_report;
mod plan_runtime;
mod plan_selection;
mod plan_transfer;
mod proactivity_policy;
mod project_dependencies;
mod provider_check;
mod provider_controls;
mod providers;
mod repair_application;
mod repair_history;
mod shell_validation;
mod socket_poll;
mod storage;
mod task_authority;
mod task_facts;
mod terminal_exit_notices;
mod terminal_losses;
mod terminal_process;
mod usage_ledger;
mod usage_report;
mod validation_history;
mod validation_notices;
mod voice_text;
mod wayland_owner;
mod workspace_context;
mod x11_loss;
use companion_client::Framed;
use companion_cognition::{
    budget::Lane,
    decision::{MemoryKindHint, MemoryScopeHint, Mode, ProposalKind},
    goals::{self, Goal, GoalBook, NewGoal},
    tools::{self as tool, ToolCall, ToolResult},
    trigger::{Conditions, Limiter, Proactivity, Trigger, Wake},
    validate::{self, RuntimeView},
    world::{
        task_evidence_id, task_ref, Evidence, Observed, Scope, TaskEvent, ValidationHistoryOutcome,
        World,
    },
};
use companion_core::{
    behavior::{Facts, FocusPolicy, Motion, Scheduler, Work},
    Effect, Phase, State,
};
use companion_protocol::*;
use evaluation_feedback::{Event as FeedbackEvent, Feedback};
use std::{
    collections::{HashMap, HashSet},
    env, fs, io,
    os::unix::{
        fs::PermissionsExt,
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    time::{Duration, Instant},
};
use storage::{random_id, Store};
const MAX_PEERS: usize = 32;
// Applies only to connections that have never registered a role.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

struct Peer {
    withdrawing: bool,
    admission: host_admission::Admission,
    desktop: Option<String>,
    operator: Option<String>,
    scoped_report_cursor: Option<plan_report::ScopedReportCursor>,
    prepared_report_retention: Option<PreparedReportApproval>,
    prepared_report_release: Option<PreparedReportApproval>,
    desktop_authorized: bool,
    native_owner: Option<x11_loss::Owner>,
    terminal_process: Option<terminal_process::ProcessProbe>,
    work_pose_supported: bool,
    local_calm_idle: bool,
    native_x11_loss: bool,
    native_xid: Option<u32>,
    owner_diagnostics: x11_loss::DiagnosticPeer,
    wayland_owner_location: bool,
    delivery_failed: bool,
    last_activity: u64,
    context: Option<ContextRef>,
    memory_management_metadata: bool,
    memory_confidence: bool,
    memory_index: bool,
    memory_search: bool,
    memory_stats: bool,
    memory_preview: bool,
    memory_preview_explain: bool,
    memory_expiring: bool,
    memory_set_expiry: bool,
    memory_duplicates: bool,
    memory_rename: bool,
    memory_set_kind: bool,
    workspace_context_supported: bool,
    plan_repair_supported: bool,
    plan_repair_evidence_supported: bool,
    plan_node_preparation_supported: bool,
    plan_prepared_goal_evidence_supported: bool,
    retained_plan_reports_supported: bool,
    plan_report_procedure_supported: bool,
    plan_report_retention_supported: bool,
    plan_report_release_supported: bool,
    plan_recovery_supported: bool,
    plan_report_recovery_supported: bool,
    workspace_context: Option<workspace_context::Upload>,
    memory_scopes: Vec<MemoryScope>,
    memory_grant_until: Option<Instant>,
    selection: Option<(SelectionEvidence, bool, Instant)>,
    conversations: conversation_context::Conversations,
    conversation_context: bool,
    conversation_sources: bool,
    dialogue_progress: bool,
    provider_controls: bool,
    proactivity_controls: bool,
    project_notices: bool,
    terminal_host_notices: bool,
    plan_validation_notices: bool,
    conversation_transfer: bool,
    transferred_dialogue_history: bool,
    compositor: bool,
    focused: bool,
    geometry_revision: u64,
    tasks: task_facts::TaskFacts,
    eva: Option<String>,
    voice_clocked_since: Option<u64>,
    voice_dialogue: bool,
    /// Negotiated `DialogueHistoryV1`; only such hosts receive history replies.
    history: bool,
    /// Host negotiated `VoiceTextV1`.
    voice_text_host: bool,
    /// Host negotiated `CognitionNoticeV1`; only such hosts receive notices.
    notices: bool,
    /// Host negotiated `CognitionProposalV1`: proposals, goals, watch requests.
    proposals: bool,
    /// Explicit watches and cancellations can carry their originating pane and request ID.
    goal_receipts: bool,
    /// Host negotiated `CognitionDelegationV1`: it can open its own task composer.
    delegation: bool,
    /// Metadata from an authorized handoff's live native stream.
    agent_progress: Option<agent_progress::Monitor>,
    /// Eva negotiated dialogue version 3 (request-bound voice text).
    voice_text: bool,
    /// Retention state last pushed to this Eva connection.
    voice_retention: Option<bool>,
    socket: socket_poll::Interest,
    io: Framed,
    host: Option<Host>,
    seq: u64,
    events: HashSet<String>,
    window: Instant,
    count: u32,
    geometry: bool,
    input: bool,
    selecting: bool,
}
fn cancel_plan_selections(
    plan_id: &str,
    selections: &mut plan_selection::Registry,
    proposals: &mut HashMap<String, PendingProposal>,
) {
    for proposal in selections.retire_plan(plan_id) {
        proposals.remove(&proposal);
    }
}

fn isolate_delivery(failed: &mut bool, result: io::Result<()>) {
    if result.is_err() {
        *failed = true;
    }
}

struct PreparedReportApproval {
    context: ContextRef,
    plan_id: String,
    digest: String,
}

fn report_release_context(
    peer: &Peer,
    host: &Host,
    context: &ContextRef,
) -> Result<(), &'static str> {
    if !peer.plan_report_release_supported {
        return Err("operator_plan_report_only");
    }
    retained_report_context(peer, host, context)
}

fn report_release_result(
    context: ContextRef,
    plan_id: String,
    action: PlanReportReleaseAction,
    status: &'static str,
) -> Reply {
    if status == "operator_plan_report_only" {
        return Reply::PlanResult {
            plan_id: Some(plan_id),
            status: status.into(),
        };
    }
    Reply::PlanReportReleaseResult {
        context,
        plan_id,
        action,
        status: status.into(),
    }
}

fn retained_report_context(
    peer: &Peer,
    host: &Host,
    context: &ContextRef,
) -> Result<(), &'static str> {
    if !peer.admission.admitted
        || peer.withdrawing
        || peer.context.as_ref() != Some(context)
        || context.host_id != host.id
    {
        return Err("stale_context");
    }
    Ok(())
}

fn dialogue_retained_archive<'a>(
    archive: &'a plan_report::Archive,
    peer: &Peer,
    context: &ContextRef,
) -> Option<&'a plan_report::Archive> {
    let host = peer.host.as_ref()?;
    (peer.retained_plan_reports_supported && retained_report_context(peer, host, context).is_ok())
        .then_some(archive)
}

fn plan_recovery_context(
    peer: &Peer,
    host: &Host,
    context: &ContextRef,
    state: &State,
) -> Result<(), &'static str> {
    if !peer.plan_recovery_supported {
        return Err("plan_recovery_not_negotiated");
    }
    if state.locked || (state.desktop_observed && !state.desktop_known) {
        return Err("desktop_locked_or_unknown");
    }
    retained_report_context(peer, host, context)
}

fn report_recovery_context(
    peer: &Peer,
    host: &Host,
    context: &ContextRef,
    state: &State,
) -> Result<(), &'static str> {
    if !peer.plan_report_recovery_supported {
        return Err("report_recovery_not_negotiated");
    }
    if state.locked || (state.desktop_observed && !state.desktop_known) {
        return Err("desktop_locked_or_unknown");
    }
    retained_report_context(peer, host, context)
}

fn report_retention_context(
    peer: &Peer,
    host: &Host,
    context: &ContextRef,
) -> Result<(), &'static str> {
    if !peer.plan_report_retention_supported {
        return Err("operator_plan_report_only");
    }
    retained_report_context(peer, host, context)
}

fn commit_report_retention(
    archive: &plan_report::Archive,
    plans: &mut plan_runtime::Store,
    operations: &mut operation_log::Log,
    plan_id: &str,
    context: &ContextRef,
    retention_digest: &str,
) -> Result<(), &'static str> {
    let preview = archive.prepare_report_retention(plans, operations, plan_id, context)?;
    if preview.retention_digest != retention_digest {
        return Err("plan_report_retention_digest_mismatch");
    }
    plans.retire_retaining_report(
        plan_id,
        context,
        &preview.retirement_digest,
        &preview.report_digest,
        operations,
    )
}

fn plan_report_action_result(
    context: ContextRef,
    plan_id: String,
    action: PlanReportAction,
    status: &'static str,
) -> Reply {
    if status == "operator_plan_report_only" {
        return Reply::PlanResult {
            plan_id: Some(plan_id),
            status: status.into(),
        };
    }
    Reply::PlanReportChangeResult {
        context,
        plan_id,
        action,
        status: status.into(),
    }
}

impl Peer {
    fn registered(&self) -> bool {
        self.host.is_some()
            || self.eva.is_some()
            || self.desktop.is_some()
            || self.operator.is_some()
    }

    fn transfer_participant(
        &self,
        peer: u64,
        dead: &[u64],
        authority: &task_authority::Authority,
    ) -> Option<plan_transfer::Participant> {
        let host = self.host.as_ref()?;
        let context = self.context.as_ref()?;
        (self.admission.admitted
            && !self.withdrawing
            && !self.delivery_failed
            && self.proposals
            && self.delegation
            && !dead.contains(&peer)
            && conversation_task_visible(authority, host, context))
        .then(|| plan_transfer::Participant {
            peer,
            host: host.clone(),
            context: context.clone(),
        })
    }

    fn memory_sources(&self, now: Instant) -> &[MemoryScope] {
        if self.memory_grant_until.is_none_or(|until| until <= now) {
            &[]
        } else {
            &self.memory_scopes
        }
    }

    fn clear_memory_grant(&mut self) -> bool {
        self.memory_scopes.clear();
        self.memory_grant_until.take().is_some()
    }

    fn clear_conversation_sources(&mut self, now: Instant) -> io::Result<()> {
        if !self.conversation_sources {
            return Ok(());
        }
        if let Some(status) = self
            .context
            .as_ref()
            .and_then(|context| self.conversations.status(context, None, now))
        {
            self.queue(&status)?;
        }
        Ok(())
    }

    // Uniform call sites retain Result for storage/encoding workflow; wire failure is
    // recorded for connection-local teardown, never escalated to authority failure.
    fn queue<T: serde::Serialize>(&mut self, reply: &T) -> io::Result<()> {
        if !self.delivery_failed {
            let result = self.io.queue(reply);
            isolate_delivery(&mut self.delivery_failed, result);
        }
        Ok(())
    }
}

fn voice_text_peer(peers: &HashMap<u64, Peer>) -> Option<(u64, &str)> {
    peers
        .iter()
        .find(|(_, p)| p.voice_text)
        .and_then(|(&id, p)| Some((id, p.eva.as_deref()?)))
}

fn withdraw_voice_review(
    pending: &mut Option<voice_text::Pending>,
    status: &str,
) -> Option<(u64, Reply)> {
    let pending =
        pending.take_if(|request| matches!(request.kind, voice_text::Kind::Review { .. }))?;
    Some((
        pending.host,
        Reply::VoiceText {
            request_id: pending.host_request,
            status: status.into(),
        },
    ))
}

const MEMORY_GRANT_TTL: Duration = Duration::from_secs(30 * 60);

fn active_dialogue_for(
    peer: u64,
    provider: &providers::Service,
    owners: &HashMap<String, (u64, ContextRef)>,
) -> Option<String> {
    let turn = provider.active_turn()?;
    owners
        .get(turn)
        .filter(|(owner, _)| *owner == peer)
        .map(|_| turn.to_owned())
}

fn cancel_context_turn(
    provider: &mut providers::Service,
    cognition: &mut cognition_turns::Turns,
    turn: Option<String>,
) {
    if let Some(turn) = turn {
        let _ = provider.cancel(&turn);
        cognition.forget(&turn);
    }
}
fn conversation_task_visible(
    authority: &task_authority::Authority,
    host: &Host,
    context: &ContextRef,
) -> bool {
    context.task_id.as_ref().is_none_or(|task| {
        authority.project_for(host, task).as_ref().ok() == Some(&context.project_id)
    })
}

fn conversation_transfer_reply(
    peer: &mut Peer,
    context: ContextRef,
    status: &'static str,
    code: Option<String>,
) -> io::Result<()> {
    peer.queue(&Reply::ConversationTransfer {
        context,
        status: status.into(),
        code,
    })
}

fn import_conversation(
    peers: &mut HashMap<u64, Peer>,
    transfers: &mut conversation_context::Transfers,
    authority: &task_authority::Authority,
    id: u64,
    context: ContextRef,
    code: &str,
) -> io::Result<()> {
    let now = Instant::now();
    let allowed = peers.get(&id).and_then(|destination| {
        let host = destination.host.as_ref()?;
        let transfer = transfers.get(code, now)?;
        if destination.withdrawing
            || !destination.conversation_transfer
            || !destination.admission.admitted
            || destination.context.as_ref() != Some(&context)
            || !transfer.matches_destination(host, &context)
            || !conversation_task_visible(authority, host, &context)
            || !conversation_task_visible(authority, &transfer.host, &transfer.context)
            || peers.get(&transfer.source).is_some_and(|source| {
                source.host.as_ref() != Some(&transfer.host)
                    || (!source.withdrawing
                        && (!source.admission.admitted
                            || source.context.as_ref() != Some(&transfer.context)))
            })
        {
            return None;
        }
        Some(if transfer.source == id {
            Err("transfer_already_here")
        } else if !destination.conversations.can_receive(&context) {
            Err("transfer_destination_has_history")
        } else {
            Ok(())
        })
    });
    let Some(status) = allowed else {
        return if let Some(destination) = peers.get_mut(&id) {
            conversation_transfer_reply(destination, context, "transfer_unavailable", None)
        } else {
            Ok(())
        };
    };
    if let Err(status) = status {
        let destination = peers.get_mut(&id).expect("validated destination");
        return conversation_transfer_reply(destination, context, status, None);
    }

    let transfer = transfers.take(code, now).expect("validated code");
    if let Some(source) = peers.get_mut(&transfer.source) {
        source.conversations.move_out(&transfer.conversation);
        source.selection = None;
        source.workspace_context = None;
        source.clear_memory_grant();
        if !source.withdrawing {
            conversation_transfer_reply(source, transfer.context, "moved", None)?;
        }
    }
    let destination = peers.get_mut(&id).expect("validated destination");
    destination.selection = None;
    destination.workspace_context = None;
    destination.clear_memory_grant();
    destination
        .conversations
        .import(context.clone(), transfer.conversation);
    conversation_transfer_reply(destination, context.clone(), "imported", None)?;
    if let Some(state) = destination.conversations.status(&context, None, now) {
        destination.queue(&state)?;
    }
    Ok(())
}

fn peer_session(s: &UnixStream, session: &str) -> io::Result<(PathBuf, libc::pid_t)> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut n = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut _,
            &mut n,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if cred.uid != unsafe { libc::geteuid() } {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "wrong_uid"));
    }
    Ok((graphical_process(cred.pid, session)?, cred.pid))
}
fn graphical_process(pid: libc::pid_t, session: &str) -> io::Result<PathBuf> {
    let bytes = fs::read(format!("/proc/{pid}/environ"))?;
    let entries: Vec<_> = bytes.split(|b| *b == 0).collect();
    let expected = format!("XDG_SESSION_ID={session}");
    if !entries.contains(&expected.as_bytes())
        || entries
            .iter()
            .any(|e| e.starts_with(b"SSH_CONNECTION=") || e.starts_with(b"SSH_TTY="))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "graphical_session_mismatch_or_ssh",
        ));
    }
    fs::read_link(format!("/proc/{pid}/exe"))
}
fn trusted_session_launcher(desktop: Option<&std::path::Path>, session: &str) -> bool {
    env::var("EVA_COMPANION_REBIND_RETIRED_SESSION").as_deref() == Ok("1")
        && desktop.is_some_and(|desktop| {
            graphical_process(unsafe { libc::getppid() }, session)
                .is_ok_and(|parent| parent == desktop)
        })
}
fn commit(
    store: &Store,
    state: &mut State,
    change: (State, Vec<Effect>),
    peers: &mut HashMap<u64, Peer>,
    native_loss: &mut x11_loss::Authority,
) -> io::Result<()> {
    let change = native_loss.attach(change)?;
    let previous = state.x11_loss_binding.clone();
    store.commit(&change.0)?;
    *state = change.0;
    native_loss.committed(previous.as_ref(), state, &change.1, peers)?;
    native_loss.refresh_owner_diagnostics(state, peers, Instant::now())?;
    for e in change.1 {
        for p in peers
            .values_mut()
            .filter(|p| p.host.as_ref().is_some_and(|h| h.id == e.host))
        {
            p.queue(&e.reply)?;
        }
    }
    Ok(())
}
fn work_owner<'a>(s: &'a State, peer: &Peer) -> Option<&'a Token> {
    let host = peer.host.as_ref()?;
    s.possible_body.as_ref().filter(|token| {
        peer.work_pose_supported
            && peer.admission.admitted
            && !peer.withdrawing
            && !s.revoke_intent
            && !s.locked
            && s.mode != Presence::Hidden
            && (!s.desktop_observed || s.desktop_known)
            && matches!(s.phase, Phase::Granted | Phase::Active)
            && token.host_id == host.id
            && token.incarnation == host.incarnation
            && token.surface_id == host.surface_id
    })
}

fn task_pose<'a>(
    s: &'a State,
    peer: &'a Peer,
    source: Option<Work>,
) -> Option<(&'a Token, &'a ContextRef, TaskStatus)> {
    let token = work_owner(s, peer)?;
    let context = peer.context.as_ref()?;
    let status = match source? {
        Work::Running => TaskStatus::Running,
        Work::NeedsReview => TaskStatus::NeedsReview,
        Work::Failed => TaskStatus::Failed,
        Work::Succeeded => TaskStatus::Succeeded,
        Work::Unknown => return None,
    };
    Some((token, context, status))
}

fn snapshot(s: &State, pose: &str, hint: Option<&(Token, WorkPose)>, peer: &Peer) -> Reply {
    // A resync may arrive between a pane switch and the next scheduler
    // tick. Never replay the previous observation to a different surface.
    let work_pose = hint.and_then(|(token, hint)| {
        (work_owner(s, peer) == Some(token)
            && !peer.input
            && !peer.selecting
            && peer.context.as_ref() == Some(&hint.context)
            && peer
                .tasks
                .current(peer.context.as_ref())
                .is_some_and(|(_, fact)| fact.status == hint.status)
            && hint.status.matches_pose(pose))
        .then(|| hint.clone())
    });
    Reply::Snapshot {
        work_pose,
        revision: s.revision,
        token: s.possible_body.clone().filter(|_| !s.revoke_intent),
        pose: pose.into(),
        mode: s.mode,
        recovery_blocked: s.phase == Phase::RecoveryBlocked,
    }
}
fn retire_legacy_body(mut arguments: impl Iterator<Item = std::ffi::OsString>) -> io::Result<()> {
    let usage = || {
        io::Error::other("usage: jcompaniond --retire-legacy-body PRIVATE_PROFILE_DIRECTORY OLD_SESSION OLD_BODY_BOOT_ID OLD_BODY_EPOCH --confirm-old-body-gone")
    };
    let dir = arguments.next().map(PathBuf::from).ok_or_else(usage)?;
    let mut values = arguments.map(|value| value.into_string().map_err(|_| usage()));
    let session = values.next().ok_or_else(usage)??;
    let boot = values.next().ok_or_else(usage)??;
    let epoch = values
        .next()
        .ok_or_else(usage)??
        .parse()
        .map_err(|_| usage())?;
    if values.next().transpose()?.as_deref() != Some("--confirm-old-body-gone")
        || values.next().is_some()
    {
        return Err(usage());
    }
    // Store::open can create a profile, which this offline command cannot use.
    fs::symlink_metadata(&dir)?;
    let store = Store::open(&dir)?;
    let saved = store
        .load()?
        .ok_or_else(|| io::Error::other("no residence journal"))?;
    let retired = saved
        .retire_legacy_body(&session, &boot, epoch)
        .map_err(io::Error::other)?;
    store.commit(&retired)
}

fn main() {
    let mut arguments = env::args_os().skip(1);
    let first = arguments.next();
    let result = match first.as_deref().and_then(|argument| argument.to_str()) {
        Some("--help" | "-h") => {
            println!("{HELP}");
            Ok(())
        }
        Some("--doctor") => doctor::run(arguments),
        Some("--usage") => usage_report::run(arguments),
        Some("--provider-check") => provider_check::run(arguments),
        Some("--plan-review") => plan_operator::run(false, arguments),
        Some("--plan-retire") => plan_operator::run(true, arguments),
        Some("--plan-report") => plan_operator::run_report(true, arguments),
        Some("--plan-report-read") => plan_operator::run_report(false, arguments),
        Some("--plan-report-list") => plan_operator::run_report_catalog(arguments),
        Some("--plan-report-release") => plan_operator::run_report_release(arguments),
        Some("--memory-add") => memory_operator::add(arguments),
        Some("--memory-edit") => memory_operator::edit(arguments),
        Some("--memory-delete") => memory_operator::delete(arguments),
        Some("--memory-confidence") => memory_operator::run(arguments),
        Some("--memory-scopes") => memory_operator::scopes(arguments),
        Some("--memory-stats") => memory_operator::stats(arguments),
        Some("--memory-preview") => memory_operator::preview(arguments),
        Some("--memory-expiring") => memory_operator::expiring(arguments),
        Some("--memory-set-expiry") => memory_operator::set_expiry(arguments),
        Some("--memory-rename") => memory_operator::rename(arguments),
        Some("--memory-set-kind") => memory_operator::set_kind(arguments),
        Some("--memory-duplicates") => {
            memory_operator::read(memory_operator::ReadMode::Duplicates, arguments)
        }
        Some("--memory-list") => memory_operator::read(memory_operator::ReadMode::List, arguments),
        Some("--memory-search") => {
            memory_operator::read(memory_operator::ReadMode::Search, arguments)
        }
        Some("--memory-show") => memory_operator::read(memory_operator::ReadMode::Show, arguments),
        Some("--retire-legacy-body") => retire_legacy_body(arguments),
        Some(flag) if flag.starts_with('-') => Err(io::Error::other(HELP)),
        _ => start(first, arguments),
    };
    if let Err(e) = result {
        eprintln!("jcompaniond fail-closed: {e}");
        std::process::exit(1)
    }
}
const HELP: &str = "Usage: jcompaniond PRIVATE_PROFILE_DIRECTORY [--compositor-only]
       jcompaniond --doctor PRIVATE_PROFILE_DIRECTORY [--zh] [--probe]
       jcompaniond --usage PRIVATE_PROFILE_DIRECTORY [--zh]
       jcompaniond --plan-review PLAN_ID --context FILE [--summary] [--state STATE | --trace NODE_ID] [--zh] [--socket PATH]
       jcompaniond --provider-check PRIVATE_PROFILE_DIRECTORY [--role fast|work|deep]
       jcompaniond --memory-add --scope global|project:ID|task:ID [write options]
       jcompaniond --memory-edit ID --revision N --scope global|project:ID|task:ID [write options]
       jcompaniond --memory-rename ID --revision N --scope global|project:ID|task:ID [--socket PATH]
       jcompaniond --memory-set-kind ID --revision N --scope global|project:ID|task:ID
                    --kind KIND [--socket PATH]
       jcompaniond --memory-delete ID --revision N --scope global|project:ID|task:ID [--socket PATH]
       jcompaniond --memory-scopes [--after global|project:ID|task:ID] [--zh] [--socket PATH]
       jcompaniond --memory-stats --scope global|project:ID|task:ID [--zh] [--socket PATH]
       jcompaniond --memory-preview --scope global|project:ID|task:ID [--explain] [--zh] [--socket PATH]
       jcompaniond --memory-expiring --scope global|project:ID|task:ID
                    [--days 1..365 | --after CURSOR] [--kind KIND] [--limit 1..20] [--zh] [--socket PATH]
       jcompaniond --memory-set-expiry ID --revision N --scope global|project:ID|task:ID
                    --expires-in 45s|30m|2h|7d|never [--socket PATH]
       jcompaniond --memory-duplicates ID --revision N --scope global|project:ID|task:ID
                    [--limit 1..20] [--before-id ID] [--zh] [--socket PATH]
       jcompaniond --memory-list --scope global|project:ID|task:ID
                    [--status active|expired] [--kind KIND]
                    [--limit 1..20] [--before-id ID] [--zh] [--socket PATH]
       jcompaniond --memory-show ID --scope global|project:ID|task:ID
                    [--revision N] [--socket PATH]
       jcompaniond --memory-search --scope global|project:ID|task:ID
                    [--status active|expired] [--kind KIND] [--no-excerpt]
                    [--limit 1..20] [--before-id ID] [--zh] [--socket PATH]

--doctor prints redacted JSON by default. Add --zh for a Chinese summary.
Add --probe to verify a running local coordinator against its checkpoint.
--usage reads local text spending and reservations without settling requests or contacting a provider.
--plan-review --summary omits task text. --state or --zh also selects the summary.
--trace NODE_ID shows unresolved dependency paths and blocked dependents, without starting any tasks.
States: ready, blocked, in_flight, completed, failed, cancelled, unknown.
--provider-check also checks credentials. Live requests require explicit opt-in.
--memory-add reads a new key and value from stdin for review.
--memory-edit replaces the reviewed value, preserving its key, kind and expiry by default.
--memory-rename reads the new key from stdin and changes only the reviewed key.
The body, expiry, provenance and confidence are preserved. Existing keys are never overwritten.
--memory-set-kind changes only the reviewed category. Kinds match the write options.
It preserves the original text, evidence, expiry and confidence.
--memory-delete removes one reviewed revision after a separate confirmation code.
Write options: [--socket PATH] [--multiline] [--expires-in 45s|30m|2h|7d|never]
               [--kind note|preference|project_knowledge|experience|procedure]
End multiline input with a single dot. Double a leading dot to keep it.
--memory-scopes lists names you can pass to --scope without reading entries.
Add --zh to scopes, list, search or expiring for Chinese results and paging hints.
Chinese list and search require a coordinator that supports metadata pages.
--memory-stats counts active, expired and next-seven-day expirations by kind.
It returns no keys or values. Add --zh for a Chinese summary.
--memory-preview reads one question from stdin after scope confirmation.
It shows up to four ranked candidates before the model context budget is applied.
Add --explain to see term and phrase counts and the v1/v2 memory byte budgets.
No bodies, model calls or new retrieval grants. Add --zh for a Chinese summary.
--memory-expiring lists upcoming expirations, nearest first (default 7 days).
Reuse next_after with the same scope and kind, omitting --days.
--memory-set-expiry changes only the deadline after a metadata review.
Durations start at review time. Use never to remove a deadline.
--memory-duplicates lists other keys with identical bodies in one scope, including expired entries.
It returns metadata only. No entries are changed or merged.
--memory-list prints keys and metadata without values. Kinds match the write options.
--memory-show asks before printing one full value. Use --revision to reject edits.
--memory-search reads a literal query from stdin and prints matching excerpts.
Use --no-excerpt to keep value text out of the reply and the terminal.
Project and task scopes require confirmation. List and search include expired entries by default.

Operator commands (run without arguments for usage):
  --plan-retire, --plan-report, --plan-report-read,
  --plan-report-list, --plan-report-release, --memory-confidence
For offline --retire-legacy-body instructions see docs/recovery.md.";

fn local_session() -> io::Result<String> {
    let session = env::var("XDG_SESSION_ID").map_err(|_| {
        io::Error::other("XDG_SESSION_ID required; SSH and unbound sessions unsupported")
    })?;
    if !identifier(&session)
        || env::var_os("SSH_CONNECTION").is_some()
        || env::var_os("SSH_TTY").is_some()
    {
        return Err(io::Error::other("invalid/local graphical session required"));
    }
    Ok(session)
}

#[derive(serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SocketSource {
    Override,
    Runtime,
    Profile,
}

fn socket_path(dir: &std::path::Path) -> (PathBuf, SocketSource) {
    if let Some(path) = env::var_os("EVA_COMPANION_SOCKET") {
        (path.into(), SocketSource::Override)
    } else if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        (
            PathBuf::from(runtime).join("jcompanion/eva.sock"),
            SocketSource::Runtime,
        )
    } else {
        (dir.join("companion.sock"), SocketSource::Profile)
    }
}

fn desktop_executable() -> io::Result<Option<PathBuf>> {
    env::var_os("EVA_COMPANION_DESKTOP_EXE")
        .map(|path| {
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err(io::Error::other("desktop executable must be absolute"));
            }
            fs::canonicalize(path)
        })
        .transpose()
}

fn start(
    first: Option<std::ffi::OsString>,
    mut arguments: impl Iterator<Item = std::ffi::OsString>,
) -> io::Result<()> {
    let dir = first
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other(HELP))?;
    let compositor_only = match arguments.next() {
        None => false,
        Some(flag) if flag == "--compositor-only" && arguments.next().is_none() => true,
        _ => return Err(io::Error::other(HELP)),
    };
    let session = local_session()?;
    let desktop_exe = desktop_executable()?;
    let mut native_loss = x11_loss::Authority::new(
        desktop_exe.is_some() && env::var("EVA_COMPANION_X11_LOSS").as_deref() == Ok("1"),
    );
    let store = Store::open(&dir)?;
    let mut state = match store.load()? {
        Some(mut saved) => {
            let boot = storage::daemon_boot_id(&saved.companion_id)?;
            let same_session = saved.session_id == session;
            if !same_session && !trusted_session_launcher(desktop_exe.as_deref(), &session) {
                return Err(io::Error::other(
                    "profile bound to another session; trusted desktop migration required",
                ));
            }
            if desktop_exe.is_some() {
                saved = saved
                    .retire_previous_kernel_body(&boot)
                    .map_err(io::Error::other)?;
            }
            if same_session {
                saved.recover(boot)
            } else {
                saved
                    .rebind_retired_session(session.clone(), boot)
                    .map_err(io::Error::other)?
            }
        }
        None => {
            let companion_id = random_id()?;
            let boot = storage::daemon_boot_id(&companion_id)?;
            State::new(companion_id, boot, session.clone())
        }
    };
    if env::var("EVA_COMPANION_REQUIRE_COMPOSITOR").as_deref() == Ok("1") {
        state.require_compositor = true;
    }
    if compositor_only || env::var("EVA_COMPANION_COMPOSITOR_ONLY").as_deref() == Ok("1") {
        state.compositor_only = true;
    }
    let (socket, source) = socket_path(&dir);
    let parent = socket
        .parent()
        .ok_or_else(|| io::Error::other("socket parent required"))?;
    let _runtime_lock = if source == SocketSource::Runtime
        && parent.canonicalize().ok() != dir.canonicalize().ok()
    {
        Some(Store::open(parent)?)
    } else {
        None
    };
    // Explicit overrides must already have a private application directory.
    storage::check_private_dir(parent)?;
    std::os::unix::net::SocketAddr::from_pathname(&socket)?;
    storage::check_socket_namespace(&dir, &socket)?;
    let _socket_lock = storage::prepare_socket(&socket)?;
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    store.commit(&state)?;
    let mut peers = HashMap::<u64, Peer>::new();
    let mut next_id = 0u64;
    let start = Instant::now();
    let mut focus = FocusPolicy::default();
    let mut scheduler = Scheduler::new(1);
    let mut last_tick = 0;
    let mut pose = "idle".to_owned();
    let mut work_pose: Option<(Token, WorkPose)> = None;
    let debug_voice = env::var("EVA_COMPANION_DEBUG_VOICE").as_deref() == Ok("1");
    let mut memories = memory_gateway::Gateway::open(&dir.join("memory.sqlite"));
    let mut task_authority = task_authority::Authority::open(&dir);
    let (mut provider, provider_diagnostic) = load_provider(&dir);
    provider.ledger = dialogue::Ledger::open(&dir, &state.companion_id, &state.boot_id)
        .unwrap_or_else(|_| {
            eprintln!("EVA dialogue history unavailable; new provider turns are disabled");
            dialogue::Ledger::unavailable()
        });
    provider.budget = usage_ledger::Book::open(&dir);
    let mut cloud = provider_controls::Controls::open(&dir, &mut provider);
    let mut provider_probe: Option<provider_controls::PendingProbe> = None;
    let mut provider_view_dirty = false;
    if provider.budget.failed() {
        eprintln!("EVA usage ledger unavailable; priced provider turns are disabled");
    }
    let mut world = World::default();
    let mut cognition = cognition_turns::Turns::default();
    let mut conversation_transfers = conversation_context::Transfers::default();
    // Proactive cognition (provider `proactivity: "companion"` only).
    let mut limiter = Limiter::default();
    let mut proactivity = proactivity_policy::Policy::default();
    let mut proactivity_dirty = false;
    let mut proactive_revoked = Vec::new();
    let mut validation_notices = validation_notices::Notices::default();
    let mut project_dependency_worker = None::<project_dependencies::Worker>;
    let mut project_dependency_notice = project_dependencies::NoticeState::default();
    let mut terminal_exit_notices = terminal_exit_notices::Monitor::default();
    let mut wakes = std::collections::VecDeque::<Wakeup>::new();
    let mut background_turns = HashMap::<String, BackgroundTurn>::new();
    let mut delivered = HashMap::<String, Delivered>::new();
    let mut goal_deliveries = HashMap::<String, (u64, ContextRef)>::new();
    let mut feedback = Feedback::start(&dir);
    let mut background_seq = 0u64;
    let mut notice_seq = 0u64;
    // User-approved goals survive restarts; proposals are session-only.
    let mut goals = goal_store::Store::open(&dir);
    if goals.book().is_none() {
        eprintln!("EVA goals unavailable; watching tasks is disabled");
    }
    let mut goals_dirty = true;
    let mut proposals = HashMap::<String, PendingProposal>::new();
    let mut proposal_seq = 0u64;
    let mut operations = operation_log::Log::open(&dir);
    let mut plans = plan_runtime::Store::open(&dir);
    let plan_reports = plan_report::Archive::new(&dir);
    if let Err(reason) = plans.retain_existing_operations(&mut operations) {
        eprintln!("EVA plan evidence retention unavailable: {reason}");
    } else {
        match plans.recover_legacy_prepared_goals(&mut operations) {
            Ok(recognized) if recognized > 0 => {
                eprintln!(
                    "EVA is verifying saved goals for {recognized} earlier prepared plan tasks"
                );
            }
            Ok(_) => {}
            Err(reason) => eprintln!("EVA earlier prepared goal recovery unavailable: {reason}"),
        }
    }
    let _ = goals.update(|book| {
        handoff_recovery::reconcile_terminal_goals(book, &operations, unix_millis())
    });
    let mut plan_selections = plan_selection::Registry::default();
    let mut plan_transfers = plan_transfer::Transfers::default();
    let mut recovery_worker = handoff_recovery::Worker::new();
    // Session-only labels for handoff notices; the ledger keeps no content.
    let mut handoff_titles = HashMap::<String, String>::new();
    if operations.failed() {
        eprintln!("EVA operation ledger unavailable; tool calls are refused");
    }
    let mut history_failure_reported = provider.ledger.journal_failed();
    let mut turn_owners = HashMap::<String, (u64, ContextRef)>::new();
    let mut history_withheld = false;
    let mut voice_pending: Option<voice_text::Pending> = None;
    let mut voice_ids = 0u64;
    let mut listener_interest = socket_poll::Interest::new(&listener);
    let mut ready_sockets = Vec::new();
    // A single read can contain both a lock and an unlock. Apply each
    // transition before accepting another frame, even if the final desktop
    // state is unchanged. Keep these borrows local to each call so the rest
    // of the event loop can use the same peers, workers and pending reviews.
    macro_rules! sync_desktop_access {
        () => {{
            let withheld = state.locked || (state.desktop_observed && !state.desktop_known);
            if withheld && !history_withheld {
                memories.desktop_withheld();
                if let Some((host, reply)) =
                    withdraw_voice_review(&mut voice_pending, "desktop_locked_or_unknown")
                {
                    if let Some(peer) = peers.get_mut(&host) {
                        peer.queue(&reply)?;
                    }
                }
                for peer in peers.values_mut() {
                    peer.workspace_context = None;
                }
                plan_transfers.clear();
                if let Some(probe) = &provider_probe {
                    probe.cancel(None);
                }
                conversation_transfers.clear();
                for p in peers.values_mut().filter(|p| p.history) {
                    p.queue(&Reply::DialogueHistoryWithdrawn {
                        reason: "desktop_locked_or_unknown".into(),
                    })?;
                }
                for p in peers.values_mut().filter(|p| p.notices) {
                    p.queue(&Reply::CognitionNoticeWithdrawn {
                        reason: "desktop_locked_or_unknown".into(),
                    })?;
                }
                delivered.clear();
                wakes.clear();
                for (turn, _) in background_turns.drain() {
                    cancel_context_turn(&mut provider, &mut cognition, Some(turn));
                }
                for (_, pp) in proposals.drain() {
                    if let ProposalAction::Remember { review_id, .. } = pp.action {
                        memories.cancel_candidate(pp.peer, review_id);
                    }
                }
            }
            proactivity_dirty |= history_withheld != withheld;
            history_withheld = withheld;
            // Eva may hold recent spoken text only while memory accepts writes
            // and the desktop is unlocked and known; otherwise it keeps nothing.
            // Only the negotiated voice peer needs this live SQLite setting.
            for p in peers.values_mut().filter(|p| p.voice_text) {
                let retention = !withheld && !memories.paused();
                if p.voice_retention != Some(retention) {
                    p.queue(&companion_voice::text::Push::Retention { enabled: retention })?;
                    p.voice_retention = Some(retention);
                }
            }
        }};
    }
    loop {
        plan_selections.prune(&proposals);
        // Also covers startup, observer loss and changes to memory pause.
        sync_desktop_access!();
        if voice_pending
            .as_ref()
            .is_some_and(|v| Instant::now() >= v.deadline)
        {
            let v = voice_pending.take().expect("checked pending relay");
            if let Some(p) = peers.get_mut(&v.host) {
                p.queue(&Reply::VoiceText {
                    request_id: v.host_request,
                    status: "voice_text_timeout".into(),
                })?;
            }
        }
        // Limit accept work per turn. A still-readable listener wakes poll
        // immediately, after existing peers and due timers get their turn.
        for _ in 0..MAX_PEERS {
            if !listener_interest.readable(&ready_sockets) {
                break;
            }
            match listener.accept() {
                Ok((s, _)) => {
                    if peers.len() >= MAX_PEERS {
                        continue;
                    }
                    let (executable, pid) = match peer_session(&s, &session) {
                        Ok(peer) => peer,
                        Err(_) => continue,
                    };
                    next_id += 1;
                    peers.insert(
                        next_id,
                        Peer {
                            withdrawing: false,
                            admission: host_admission::Admission::default(),
                            desktop: None,
                            operator: None,
                            scoped_report_cursor: None,
                            prepared_report_retention: None,
                            prepared_report_release: None,
                            desktop_authorized: desktop_exe.as_ref() == Some(&executable),
                            native_owner: desktop_exe
                                .is_some()
                                .then(|| x11_loss::Owner::observe(pid))
                                .flatten(),
                            terminal_process: terminal_process::ProcessProbe::capture(
                                s.as_raw_fd(),
                                pid,
                                &executable,
                            ),
                            work_pose_supported: false,
                            local_calm_idle: false,
                            native_x11_loss: false,
                            native_xid: None,
                            owner_diagnostics: Default::default(),
                            wayland_owner_location: false,
                            delivery_failed: false,
                            last_activity: start.elapsed().as_millis() as u64,
                            context: None,
                            memory_management_metadata: false,
                            memory_confidence: false,
                            memory_index: false,
                            memory_search: false,
                            memory_stats: false,
                            memory_preview: false,
                            memory_preview_explain: false,
                            memory_expiring: false,
                            memory_set_expiry: false,
                            memory_duplicates: false,
                            memory_rename: false,
                            memory_set_kind: false,
                            workspace_context_supported: false,
                            plan_repair_supported: false,
                            plan_repair_evidence_supported: false,
                            plan_node_preparation_supported: false,
                            plan_prepared_goal_evidence_supported: false,
                            retained_plan_reports_supported: false,
                            plan_report_procedure_supported: false,
                            plan_report_retention_supported: false,
                            plan_report_release_supported: false,
                            plan_recovery_supported: false,
                            plan_report_recovery_supported: false,
                            workspace_context: None,
                            memory_scopes: vec![],
                            memory_grant_until: None,
                            selection: None,
                            conversations: conversation_context::Conversations::default(),
                            conversation_context: false,
                            conversation_sources: false,
                            dialogue_progress: false,
                            provider_controls: false,
                            proactivity_controls: false,
                            project_notices: false,
                            terminal_host_notices: false,
                            plan_validation_notices: false,
                            conversation_transfer: false,
                            transferred_dialogue_history: false,
                            compositor: false,
                            focused: false,
                            geometry_revision: 0,
                            tasks: task_facts::TaskFacts::default(),
                            eva: None,
                            voice_clocked_since: None,
                            voice_dialogue: false,
                            history: false,
                            voice_text_host: false,
                            notices: false,
                            proposals: false,
                            goal_receipts: false,
                            delegation: false,
                            agent_progress: None,
                            voice_text: false,
                            voice_retention: None,
                            socket: socket_poll::Interest::new(&s),
                            io: Framed::new(s)?,
                            host: None,
                            seq: 0,
                            events: HashSet::new(),
                            window: Instant::now(),
                            count: 0,
                            geometry: false,
                            input: false,
                            selecting: false,
                        },
                    );
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        let mut incoming = vec![];
        let mut dead = vec![];
        for (&id, p) in peers.iter_mut() {
            workspace_context::expire_pending_reviews(
                &mut p.selection,
                &mut p.workspace_context,
                Instant::now(),
            );
            if p.delivery_failed {
                dead.push(id);
                continue;
            }
            if p.io.flush().is_err() {
                dead.push(id);
                continue;
            }
            // Until the first complete request, the rate window still
            // starts at accept. Partial headers and payloads do not reset it.
            // Drain a queued hello first if the daemon itself was delayed.
            let expired = !p.registered() && p.window.elapsed() >= HELLO_TIMEOUT;
            if !p.socket.readable(&ready_sockets) && !expired {
                continue;
            }
            match p.io.read() {
                Ok(frames) if expired && frames.is_empty() => dead.push(id),
                Ok(frames) => {
                    for b in frames {
                        incoming.push((id, b))
                    }
                }
                Err(_) => dead.push(id),
            }
        }
        let mut voice_answers = Vec::new();
        let mut voice_pushes = Vec::new();
        let mut voice_replies = Vec::new();
        let mut incoming_transfers = Vec::new();
        let mut owner_locates = Vec::new();
        let mut owner_locations = Vec::new();
        let mut transferred_pushes = Vec::new();
        let mut report_releases = Vec::new();
        for (id, bytes) in incoming {
            let Some(peer) = peers.get_mut(&id) else {
                continue;
            };
            if dead.contains(&id) || peer.delivery_failed {
                continue;
            }
            if peer.window.elapsed() >= Duration::from_secs(1) {
                peer.window = Instant::now();
                peer.count = 0;
            }
            peer.count += 1;
            if peer.count > 200 {
                dead.push(id);
                continue;
            }
            // Only an initial handshake or the bound Eva role can carry
            // voice extensions. Ordinary host frames need one strict parse.
            let result = if !peer.registered() || peer.eva.is_some() {
                companion_voice::decode(&bytes)
            } else {
                companion_protocol::decode(&bytes).map(|envelope| (envelope, None))
            };
            let mut rejection = None;
            match result {
                Err(e) => {
                    if peer.registered() {
                        peer.queue(&Reply::OperationError {
                            operation: "invalid_request".into(),
                            reason: e,
                        })?;
                    } else {
                        rejection = Some(e)
                    }
                }
                Ok((e, extension)) => {
                    let connected_recovery_owners = matches!(
                        &e.body,
                        Request::PlanRecoveryClaim { .. } | Request::PlanReportRecoveryClaim { .. }
                    )
                    .then(|| {
                        peers
                            .values()
                            .filter_map(|peer| peer.host.as_ref().map(|host| host.id.clone()))
                            .collect::<HashSet<_>>()
                    });
                    let p = peers.get_mut(&id).unwrap();
                    if e.session_id != session
                        || e.source_seq <= p.seq
                        || p.events.contains(&e.event_id)
                        || p.events.len() >= 4096
                    {
                        rejection = Some("session_or_replay_reconnect_required".into())
                    } else if matches!(e.body, Request::OperatorHello) {
                        if p.registered() || !e.boot_id.is_empty() {
                            rejection = Some("duplicate_hello".into());
                        } else {
                            p.seq = e.source_seq;
                            p.events.insert(e.event_id);
                            p.operator = Some(e.source_id);
                            p.queue(&Reply::OperatorAccepted {
                                boot_id: state.boot_id.clone(),
                                session_id: session.clone(),
                            })?;
                        }
                    } else if matches!(e.body, Request::DesktopHello) {
                        if p.registered()
                            || !p.desktop_authorized
                            || !e.boot_id.is_empty()
                            || peers.values().any(|p| p.desktop.is_some())
                        {
                            rejection = Some("desktop_role_not_authorized_or_busy".into());
                        } else {
                            let p = peers.get_mut(&id).unwrap();
                            p.seq = e.source_seq;
                            p.events.insert(e.event_id);
                            p.desktop = Some(e.source_id);
                            p.queue(&Reply::Accepted {
                                boot_id: state.boot_id.clone(),
                                companion_id: state.companion_id.clone(),
                                session_id: session.clone(),
                            })?;
                            native_loss.wayland.observe_desktop(id, p);
                            native_loss.offer_desktop_handshake(p)?;
                            voice_replies.extend(withdraw_voice_review(
                                &mut voice_pending,
                                "desktop_locked_or_unknown",
                            ));
                            let change = state.desktop_status(state.locked, false);
                            commit(&store, &mut state, change, &mut peers, &mut native_loss)?;
                            sync_desktop_access!();
                        }
                    } else if matches!(e.body, Request::EvaHello) {
                        let dialogue_version = match extension.as_ref() {
                            Some(companion_voice::Extension::HelloDialogue(version)) => {
                                Some(*version)
                            }
                            _ => None,
                        };
                        let dialogue = dialogue_version.is_some();
                        let clocked = dialogue
                            || matches!(extension, Some(companion_voice::Extension::Hello));
                        let clock = companion_voice::boottime_ns();
                        if p.registered()
                            || (clocked && clock.is_none())
                            || !e.boot_id.is_empty()
                            || peers.values().any(|p| p.eva.is_some())
                        {
                            rejection = Some("audio_owner_already_bound".into())
                        } else {
                            let p = peers.get_mut(&id).unwrap();
                            p.seq = e.source_seq;
                            p.events.insert(e.event_id);
                            p.eva = Some(e.source_id);
                            if clocked {
                                p.voice_clocked_since = clock;
                                p.voice_dialogue = dialogue;
                                p.voice_text =
                                    dialogue_version == Some(companion_voice::text::VERSION);
                                let accepted = companion_voice::Accepted::new(
                                    state.boot_id.clone(),
                                    state.companion_id.clone(),
                                    session.clone(),
                                );
                                p.queue(&match dialogue_version {
                                    Some(version) => accepted.with_dialogue_version(version),
                                    None => accepted,
                                })?;
                            } else {
                                p.queue(&Reply::Accepted {
                                    boot_id: state.boot_id.clone(),
                                    companion_id: state.companion_id.clone(),
                                    session_id: session.clone(),
                                })?;
                            }
                        }
                    } else if let Request::Hello { host }
                    | Request::CompositorHello { host }
                    | Request::HelloWithFeatures { host, .. } = &e.body
                    {
                        let compositor = matches!(e.body, Request::CompositorHello { .. });
                        if p.registered() || !e.boot_id.is_empty() {
                            rejection = Some("duplicate_hello".into())
                        } else if compositor
                            && (!p.desktop_authorized
                                || !state.compositor_only
                                || peers.values().any(|p| p.compositor))
                        {
                            rejection = Some("compositor_mode_or_owner_conflict".into());
                        } else if peers.iter().any(|(other, p)| {
                            *other != id && p.host.as_ref().is_some_and(|h| h.id == host.id)
                        }) {
                            rejection = Some("host_already_connected".into())
                        } else {
                            let p = peers.get_mut(&id).unwrap();
                            p.seq = e.source_seq;
                            p.events.insert(e.event_id);
                            p.host = Some(host.clone());
                            p.compositor = compositor;
                            for displayed in terminal_exit_notices.reconnected(&host.id) {
                                revoke_local_notice(
                                    Some((displayed.peer, displayed.notice_id)),
                                    &mut delivered,
                                    &mut proactive_revoked,
                                );
                            }
                            if let Request::HelloWithFeatures { features, .. } = &e.body {
                                // decode() admits only supported ordered sets;
                                // accept exactly what this host requested.
                                p.work_pose_supported = features.contains(&HostFeature::WorkPoseV1);
                                p.local_calm_idle =
                                    features.contains(&HostFeature::LocalCalmIdleV1);
                                p.history = features.contains(&HostFeature::DialogueHistoryV1);
                                p.conversation_context =
                                    features.contains(&HostFeature::ConversationContextV1);
                                p.conversation_sources =
                                    features.contains(&HostFeature::ConversationSourcesV1);
                                if features.contains(&HostFeature::ConversationCompactionV1) {
                                    p.conversations.enable_compaction();
                                }
                                p.memory_management_metadata =
                                    features.contains(&HostFeature::MemoryManagementMetadataV1);
                                p.memory_confidence =
                                    features.contains(&HostFeature::MemoryConfidenceV1);
                                p.memory_index = features.contains(&HostFeature::MemoryIndexV1);
                                p.memory_search = features.contains(&HostFeature::MemorySearchV1);
                                p.memory_stats = features.contains(&HostFeature::MemoryStatsV1);
                                p.memory_preview = features.contains(&HostFeature::MemoryPreviewV1);
                                p.memory_preview_explain =
                                    features.contains(&HostFeature::MemoryPreviewExplainV1);
                                p.memory_expiring =
                                    features.contains(&HostFeature::MemoryExpiringV1);
                                p.memory_set_expiry =
                                    features.contains(&HostFeature::MemorySetExpiryV1);
                                p.memory_duplicates =
                                    features.contains(&HostFeature::MemoryDuplicatesV1);
                                p.memory_rename = features.contains(&HostFeature::MemoryRenameV1);
                                p.memory_set_kind =
                                    features.contains(&HostFeature::MemorySetKindV1);
                                p.workspace_context_supported =
                                    features.contains(&HostFeature::WorkspaceContextV1);
                                p.plan_repair_supported =
                                    features.contains(&HostFeature::PlanRepairV1);
                                p.plan_repair_evidence_supported =
                                    features.contains(&HostFeature::PlanRepairEvidenceV1);
                                p.plan_node_preparation_supported =
                                    features.contains(&HostFeature::PlanNodePreparationV1);
                                p.plan_prepared_goal_evidence_supported =
                                    features.contains(&HostFeature::PlanPreparedGoalEvidenceV1);
                                p.retained_plan_reports_supported =
                                    features.contains(&HostFeature::RetainedPlanReportsV1);
                                p.plan_report_procedure_supported =
                                    features.contains(&HostFeature::PlanReportProcedureV1);
                                p.plan_report_retention_supported =
                                    features.contains(&HostFeature::PlanReportRetentionV1);
                                p.plan_report_release_supported =
                                    features.contains(&HostFeature::PlanReportReleaseV1);
                                p.plan_recovery_supported =
                                    features.contains(&HostFeature::PlanRecoveryV1);
                                p.plan_report_recovery_supported =
                                    features.contains(&HostFeature::PlanReportRecoveryV1);
                                p.dialogue_progress =
                                    features.contains(&HostFeature::DialogueProgressV1);
                                p.provider_controls =
                                    features.contains(&HostFeature::ProviderControlsV1);
                                p.conversation_transfer =
                                    features.contains(&HostFeature::ConversationTransferV1);
                                p.transferred_dialogue_history =
                                    features.contains(&HostFeature::TransferredDialogueHistoryV1);
                                p.voice_text_host = features.contains(&HostFeature::VoiceTextV1);
                                p.notices = features.contains(&HostFeature::CognitionNoticeV1);
                                p.proposals = features.contains(&HostFeature::CognitionProposalV1);
                                p.goal_receipts = features.contains(&HostFeature::GoalReceiptsV1);
                                p.proactivity_controls =
                                    features.contains(&HostFeature::ProactivityControlsV1);
                                p.project_notices =
                                    features.contains(&HostFeature::ProjectNoticesV1);
                                p.terminal_host_notices =
                                    features.contains(&HostFeature::TerminalHostNoticesV1);
                                p.plan_validation_notices =
                                    features.contains(&HostFeature::PlanValidationNoticesV1);
                                if !p.terminal_host_notices {
                                    p.terminal_process = None;
                                }
                                p.delegation =
                                    features.contains(&HostFeature::CognitionDelegationV1);
                                if features.contains(&HostFeature::AgentTaskProgressV1) {
                                    p.agent_progress = Some(agent_progress::Monitor::default());
                                }
                                p.owner_diagnostics.negotiated =
                                    features.contains(&HostFeature::OwnerDiagnosticsV1);
                                p.native_x11_loss = native_loss.enabled
                                    && p.native_owner.is_some()
                                    && features.contains(&HostFeature::X11LossV1);
                                p.wayland_owner_location = p.native_owner.is_some()
                                    && features.contains(&HostFeature::WaylandOwnerLocationV1);
                                let features = features
                                    .iter()
                                    .copied()
                                    .filter(|feature| match feature {
                                        HostFeature::X11LossV1 => p.native_x11_loss,
                                        HostFeature::WaylandOwnerLocationV1 => {
                                            p.wayland_owner_location
                                        }
                                        _ => true,
                                    })
                                    .collect();
                                let nonce = random_id()?;
                                p.admission.negotiate(nonce.clone());
                                p.queue(&Reply::HostAccepted {
                                    boot_id: state.boot_id.clone(),
                                    companion_id: state.companion_id.clone(),
                                    session_id: session.clone(),
                                    features,
                                    connection_nonce: nonce,
                                })?;
                            } else {
                                p.terminal_process = None;
                                p.queue(&Reply::Accepted {
                                    boot_id: state.boot_id.clone(),
                                    companion_id: state.companion_id.clone(),
                                    session_id: session.clone(),
                                })?;
                            }
                            p.queue(&snapshot(&state, &pose, work_pose.as_ref(), p))?;
                            p.queue(&Reply::Appearance {
                                skin: if state.night {
                                    "night".into()
                                } else {
                                    state.skin.clone()
                                },
                                motion: state.motion.clone(),
                            })?;
                            if p.provider_controls {
                                p.queue(&cloud.view(&provider))?;
                            }
                            if let Some(reason) = &provider_diagnostic {
                                p.queue(&Reply::OperationError {
                                    operation: "provider_configuration".into(),
                                    reason: reason.clone(),
                                })?;
                            }
                            p.queue(&Reply::ProfileName {
                                name: state.name.clone(),
                            })?;
                            p.queue(&Reply::Comfort {
                                quiet: state.quiet,
                                night: state.night,
                            })?;
                            for t in state.retired_tokens.iter().filter(|t| {
                                t.host_id == host.id
                                    && t.incarnation == host.incarnation
                                    && t.surface_id == host.surface_id
                            }) {
                                p.queue(&Reply::RetirementAccepted { token: t.clone() })?;
                            }
                            if let Some(r) = state.reconciliation(host) {
                                p.queue(&r)?
                            }
                        }
                    } else if let Some(source) = &p.operator {
                        if *source != e.source_id || e.boot_id != state.boot_id {
                            rejection = Some("operator_binding".into());
                        } else {
                            p.seq = e.source_seq;
                            p.events.insert(e.event_id);
                            match e.body {
                                Request::PlanReportReleasePreview { context, plan_id } => {
                                    let reply =
                                        match plans.review_report_release(&plan_id, &context) {
                                            Ok(review) => Reply::PlanReportReleaseReview {
                                                context,
                                                plan_id,
                                                report_digest: review.report_digest,
                                                release_digest: review.release_digest,
                                            },
                                            Err(status) => Reply::PlanResult {
                                                plan_id: Some(plan_id),
                                                status: status.into(),
                                            },
                                        };
                                    p.queue(&reply)?;
                                }
                                Request::PlanReportRelease {
                                    context,
                                    plan_id,
                                    release_digest,
                                } => {
                                    let result = if state.locked
                                        || (state.desktop_observed && !state.desktop_known)
                                    {
                                        Err("desktop_locked_or_unknown")
                                    } else {
                                        plans.release_retained_report(
                                            &plan_id,
                                            &context,
                                            &release_digest,
                                        )
                                    };
                                    let status = match result {
                                        Ok(report_digest) => {
                                            report_releases.push((
                                                context,
                                                plan_id.clone(),
                                                report_digest,
                                            ));
                                            "plan_report_access_released"
                                        }
                                        Err(status) => status,
                                    };
                                    p.queue(&Reply::PlanResult {
                                        plan_id: Some(plan_id),
                                        status: status.into(),
                                    })?;
                                }
                                Request::PlanRead { context, plan_id }
                                | Request::PlanReview { context, plan_id } => {
                                    match plans.view(&plan_id, &context, &operations) {
                                        Ok((plan_json, mut nodes)) => {
                                            let evidence_digest =
                                                Some(plan_runtime::evidence_digest(
                                                    &plan_id,
                                                    &context,
                                                    &plan_json,
                                                    &nodes,
                                                    plans
                                                        .control_revision(&plan_id, &context)
                                                        .expect("validated plan control"),
                                                ));
                                            nodes.iter_mut().for_each(|node| node.proof = None);
                                            let retirement_digest = plans
                                                .retirement_digest(&plan_id, &context, &operations)
                                                .ok();
                                            p.queue(&Reply::PlanView {
                                                plan_id,
                                                context,
                                                plan_json,
                                                nodes,
                                                evidence_digest,
                                                retirement_digest,
                                            })?;
                                        }
                                        Err(error) => p.queue(&Reply::PlanResult {
                                            plan_id: Some(plan_id),
                                            status: error.into(),
                                        })?,
                                    }
                                }
                                Request::PlanProofRead {
                                    context,
                                    plan_id,
                                    digest,
                                    offset,
                                } => {
                                    match plans.proof_page(
                                        &plan_id,
                                        &context,
                                        &digest,
                                        offset,
                                        &operations,
                                    ) {
                                        Ok((nodes, next_offset)) => {
                                            p.queue(&Reply::PlanProofPage {
                                                plan_id,
                                                context,
                                                digest,
                                                offset,
                                                nodes,
                                                prepared_goal_checks: None,
                                                next_offset,
                                            })?
                                        }
                                        Err(error) => p.queue(&Reply::PlanResult {
                                            plan_id: Some(plan_id),
                                            status: error.into(),
                                        })?,
                                    }
                                }
                                Request::PlanRetire {
                                    context,
                                    plan_id,
                                    digest,
                                } => {
                                    let result = if state.locked
                                        || (state.desktop_observed && !state.desktop_known)
                                    {
                                        Err("desktop_locked_or_unknown")
                                    } else {
                                        plans.retire(&plan_id, &context, &digest, &mut operations)
                                    };
                                    if result.is_ok() {
                                        plan_transfers.invalidate_plan(&plan_id);
                                        cancel_plan_selections(
                                            &plan_id,
                                            &mut plan_selections,
                                            &mut proposals,
                                        );
                                    }
                                    p.queue(&Reply::PlanResult {
                                        plan_id: Some(plan_id),
                                        status: result
                                            .map(|_| "plan_retired")
                                            .unwrap_or_else(|error| error)
                                            .into(),
                                    })?;
                                }
                                Request::PlanReportSeal {
                                    context,
                                    plan_id,
                                    evidence_digest,
                                } => {
                                    let result = if state.locked
                                        || (state.desktop_observed && !state.desktop_known)
                                    {
                                        Err("desktop_locked_or_unknown")
                                    } else {
                                        plan_reports.seal(
                                            &plans,
                                            &operations,
                                            &plan_id,
                                            &context,
                                            &evidence_digest,
                                        )
                                    };
                                    p.queue(&Reply::PlanResult {
                                        plan_id: Some(plan_id),
                                        status: result
                                            .map(|_| "plan_report_sealed")
                                            .unwrap_or_else(|error| error)
                                            .into(),
                                    })?;
                                }
                                Request::PlanReportRetentionPreview { context, plan_id } => {
                                    let reply = match plan_reports.prepare_report_retention(
                                        &plans,
                                        &operations,
                                        &plan_id,
                                        &context,
                                    ) {
                                        Ok(preview) => Reply::PlanReportRetentionReview {
                                            plan_id,
                                            context,
                                            retirement_digest: preview.retirement_digest,
                                            report_digest: preview.report_digest,
                                            retention_digest: preview.retention_digest,
                                        },
                                        Err(status) => Reply::PlanResult {
                                            plan_id: Some(plan_id),
                                            status: status.into(),
                                        },
                                    };
                                    p.queue(&reply)?;
                                }
                                Request::PlanRetireRetainingReport {
                                    context,
                                    plan_id,
                                    retention_digest,
                                } => {
                                    let result = (|| {
                                        if state.locked
                                            || (state.desktop_observed && !state.desktop_known)
                                        {
                                            return Err("desktop_locked_or_unknown");
                                        }
                                        commit_report_retention(
                                            &plan_reports,
                                            &mut plans,
                                            &mut operations,
                                            &plan_id,
                                            &context,
                                            &retention_digest,
                                        )
                                    })();
                                    if result.is_ok() {
                                        plan_transfers.invalidate_plan(&plan_id);
                                        cancel_plan_selections(
                                            &plan_id,
                                            &mut plan_selections,
                                            &mut proposals,
                                        );
                                    }
                                    p.queue(&Reply::PlanResult {
                                        plan_id: Some(plan_id),
                                        status: result
                                            .map(|_| "plan_retired_report_retained")
                                            .unwrap_or_else(|error| error)
                                            .into(),
                                    })?;
                                }
                                Request::PlanReportRead {
                                    context,
                                    plan_id,
                                    offset,
                                    report_digest,
                                } => {
                                    let reply = plan_reports
                                        .read_page_with_access(
                                            plan_id.clone(),
                                            context,
                                            offset,
                                            report_digest.as_deref(),
                                            &plans,
                                            &mut p.scoped_report_cursor,
                                        )
                                        .unwrap_or_else(|status| Reply::PlanResult {
                                            plan_id: Some(plan_id),
                                            status: status.into(),
                                        });
                                    p.queue(&reply)?;
                                }
                                Request::PlanReportCatalog {
                                    context,
                                    offset,
                                    catalog_digest,
                                } => {
                                    let reply = plan_reports
                                        .retained_catalog_page(
                                            &plans,
                                            context,
                                            offset,
                                            catalog_digest.as_deref(),
                                        )
                                        .unwrap_or_else(|status| Reply::PlanResult {
                                            plan_id: None,
                                            status: status.into(),
                                        });
                                    p.queue(&reply)?;
                                }
                                _ => p.queue(&Reply::OperationError {
                                    operation: "operator".into(),
                                    reason: "operator_plan_review_only".into(),
                                })?,
                            }
                        }
                    } else if let Some(source) = &p.desktop {
                        if *source != e.source_id || e.boot_id != state.boot_id {
                            rejection = Some("desktop_binding".into())
                        } else {
                            p.seq = e.source_seq;
                            p.events.insert(e.event_id);
                            match e.body {
                                Request::SessionLock { locked } => {
                                    if locked {
                                        voice_replies.extend(withdraw_voice_review(
                                            &mut voice_pending,
                                            "desktop_locked_or_unknown",
                                        ));
                                        conversation_transfers.clear();
                                        if let Some(turn) =
                                            provider.active_turn().map(str::to_owned)
                                        {
                                            let _ = provider.cancel(&turn);
                                        }
                                        cognition.cancel_all();
                                        for p in peers.values_mut() {
                                            p.selection = None;
                                            p.workspace_context = None;
                                            p.conversations.revoke();
                                            p.clear_memory_grant();
                                        }
                                    }
                                    let change = state.desktop_status(locked, true);
                                    commit(
                                        &store,
                                        &mut state,
                                        change,
                                        &mut peers,
                                        &mut native_loss,
                                    )?;
                                    sync_desktop_access!();
                                }
                                Request::Resume => {
                                    let now = start.elapsed().as_millis() as u64;
                                    scheduler.resume(now);
                                    focus.resume(now);
                                    for p in peers.values_mut() {
                                        p.last_activity = now;
                                        p.selection = None;
                                        p.workspace_context = None;
                                        let had_grant = p.conversations.has_selection_grant();
                                        cancel_context_turn(
                                            &mut provider,
                                            &mut cognition,
                                            p.conversations.revoke(),
                                        );
                                        if had_grant {
                                            p.clear_conversation_sources(Instant::now())?;
                                        }
                                    }
                                }
                                Request::X11LossObserver {
                                    observer_generation,
                                } => {
                                    native_loss.register_observer(
                                        id,
                                        observer_generation,
                                        p,
                                        &state,
                                    )?;
                                }
                                Request::X11LossEnrollment { challenge, binding } => {
                                    native_loss.enrollment(id, &challenge, binding, &state, p)?;
                                }
                                Request::X11PreviousOwnerLocated {
                                    request_id,
                                    binding_id,
                                    location,
                                } => {
                                    if owner_locations.len() < 8 {
                                        owner_locations.push((
                                            x11_loss::LocateBackend::X11,
                                            id,
                                            request_id,
                                            binding_id,
                                            location,
                                        ));
                                    }
                                }
                                Request::WaylandOwnerBound { challenge } => {
                                    native_loss.wayland.bound(id, &challenge, &state);
                                }
                                Request::WaylandPreviousOwnerLocated {
                                    request_id,
                                    binding_id,
                                    location,
                                } => {
                                    if owner_locations.len() < 8 {
                                        owner_locations.push((
                                            x11_loss::LocateBackend::Wayland,
                                            id,
                                            request_id,
                                            binding_id,
                                            location,
                                        ));
                                    }
                                }
                                Request::X11LossConfirmation { receipt } => {
                                    if native_loss.authorized_confirmation(id, &receipt, &peers) {
                                        if let Ok(change) = state.retire_x11_loss(&receipt) {
                                            let granted = change.1.iter().any(|effect| {
                                                matches!(effect.reply, Reply::Grant { .. })
                                            });
                                            let had_current_binding =
                                                state.x11_loss_binding.as_ref()
                                                    == Some(&receipt.binding);
                                            commit(
                                                &store,
                                                &mut state,
                                                change,
                                                &mut peers,
                                                &mut native_loss,
                                            )?;
                                            if !had_current_binding {
                                                if let Some(peer) = peers.get_mut(&id) {
                                                    peer.queue(&Reply::X11LossDisarm {
                                                        binding_id: receipt.binding.binding_id,
                                                    })?;
                                                }
                                            }
                                            if granted {
                                                let now = start.elapsed().as_millis() as u64;
                                                focus.granted(now);
                                                scheduler.transfer_started(now);
                                            }
                                        }
                                    }
                                }
                                _ => rejection = Some("desktop_observer_role_only".into()),
                            }
                        }
                    } else if let Some(source) = &p.eva {
                        if *source != e.source_id || e.boot_id != state.boot_id {
                            rejection = Some("audio_binding".into())
                        } else {
                            p.seq = e.source_seq;
                            p.events.insert(e.event_id);
                            if let Some(
                                answer @ (companion_voice::Extension::TextOffer(_)
                                | companion_voice::Extension::TextUnavailable { .. }
                                | companion_voice::Extension::TextForgotten { .. }),
                            ) = extension.as_ref()
                            {
                                let request = match answer {
                                    companion_voice::Extension::TextOffer(offer) => {
                                        offer.request_id
                                    }
                                    companion_voice::Extension::TextUnavailable {
                                        request_id,
                                        ..
                                    }
                                    | companion_voice::Extension::TextForgotten {
                                        request_id,
                                        ..
                                    } => *request_id,
                                    _ => unreachable!("matched text answers"),
                                };
                                if !p.voice_text
                                    || voice_pending
                                        .as_ref()
                                        .is_none_or(|v| v.eva != id || v.id != request)
                                {
                                    p.queue(&Reply::OperationError {
                                        operation: "voice_text".into(),
                                        reason: "voice_text_not_requested".into(),
                                    })?;
                                } else {
                                    voice_answers.push((request, answer.clone()));
                                }
                                continue;
                            }
                            match e.body {
                                Request::VoiceContext {
                                    session_id: voice_session,
                                    include_global_memory,
                                } => {
                                    let owned = !state.locked
                                        && (!state.desktop_observed || state.desktop_known)
                                        && unix_millis() > 0
                                        && state.voice_lease.as_ref()
                                            == Some(&VoiceLease {
                                                source_id: source.clone(),
                                                session_id: voice_session.clone(),
                                            });
                                    if owned && provider.ledger.voice_capacity() {
                                        let (entries, status) = if include_global_memory {
                                            match memories.voice_global(unix_millis()) {
                                                Ok(entries) => (
                                                    entries,
                                                    "explicit_confirmed_global_latest4".into(),
                                                ),
                                                Err(error) => (vec![], error),
                                            }
                                        } else {
                                            (vec![], "not_requested".into())
                                        };
                                        p.queue(&Reply::VoiceContext {
                                            session_id: voice_session,
                                            companion_id: state.companion_id.clone(),
                                            profile_revision: state.profile_revision,
                                            name: state.name.clone(),
                                            global_memory: entries,
                                            memory_status: status,
                                        })?;
                                    } else {
                                        p.queue(&Reply::OperationError {
                                            operation: "voice_context".into(),
                                            reason: if owned {
                                                "voice_ledger_capacity"
                                            } else {
                                                "voice_lease_not_owned"
                                            }
                                            .into(),
                                        })?;
                                    }
                                }
                                Request::VoiceAcquire {
                                    session_id: voice_session,
                                } => {
                                    let desired = VoiceLease {
                                        source_id: source.clone(),
                                        session_id: voice_session.clone(),
                                    };
                                    let granted = !state.locked
                                        && (!state.desktop_observed || state.desktop_known)
                                        && provider.active_turn().is_none()
                                        && (state.voice_lease.as_ref() == Some(&desired)
                                            || (state.voice_lease.is_none()
                                                && provider.ledger.voice_capacity()));
                                    if granted && state.voice_lease.is_none() {
                                        let mut n = state.clone();
                                        n.voice_lease = Some(desired);
                                        n.revision += 1;
                                        store.commit(&n)?;
                                        state = n;
                                    }
                                    p.queue(&Reply::VoicePermit {
                                        session_id: voice_session,
                                        granted,
                                    })?;
                                }
                                Request::VoiceRelease {
                                    session_id: voice_session,
                                } => {
                                    if state.voice_lease.as_ref()
                                        == Some(&VoiceLease {
                                            source_id: source.clone(),
                                            session_id: voice_session.clone(),
                                        })
                                    {
                                        let mut n = state.clone();
                                        n.voice_lease = None;
                                        n.revision += 1;
                                        store.commit(&n)?;
                                        state = n;
                                        trace_voice(
                                            debug_voice,
                                            provider.ledger.release_voice(&VoiceLease {
                                                source_id: source.clone(),
                                                session_id: voice_session.clone(),
                                            }),
                                        );
                                        p.queue(&Reply::VoiceReleased {
                                            session_id: voice_session.clone(),
                                        })?;
                                    } else if state.voice_lease.is_none() {
                                        p.queue(&Reply::VoiceReleased {
                                            session_id: voice_session.clone(),
                                        })?;
                                    } else {
                                        p.queue(&Reply::OperationError {
                                            operation: "voice_release".into(),
                                            reason: "voice_lease_not_owned".into(),
                                        })?;
                                    }
                                }
                                Request::Audio {
                                    turn_id,
                                    state: status,
                                    generated_samples,
                                    played_samples,
                                    interrupted,
                                } => {
                                    if let Some(companion_voice::Extension::Dialogue(record)) =
                                        extension.as_ref()
                                    {
                                        let now = companion_voice::boottime_ns();
                                        let result = if !p.voice_dialogue
                                            || p.voice_clocked_since
                                                .is_none_or(|since| record.observed_at_ns < since)
                                        {
                                            Err("voice_dialogue_not_negotiated_or_old_connection")
                                        } else if let Some(now) = now {
                                            provider.ledger.voice_event(source, record, now)
                                        } else {
                                            Err("voice_clock_unavailable")
                                        };
                                        if let Err(reason) = result {
                                            p.queue(&Reply::OperationError {
                                                operation: "voice_dialogue".into(),
                                                reason: reason.into(),
                                            })?;
                                        }
                                        continue;
                                    }
                                    let Some(owner) = state
                                        .voice_lease
                                        .as_ref()
                                        .filter(|owner| owner.source_id == *source)
                                    else {
                                        p.queue(&Reply::OperationError {
                                            operation: "audio".into(),
                                            reason: "voice_permit_required".into(),
                                        })?;
                                        continue;
                                    };
                                    let Some(companion_voice::Extension::Audio(clock)) = extension
                                    else {
                                        p.queue(&Reply::OperationError {
                                            operation: "audio".into(),
                                            reason: "timestamped_audio_required".into(),
                                        })?;
                                        continue;
                                    };
                                    let Some(received_at_ns) = companion_voice::boottime_ns()
                                    else {
                                        p.queue(&Reply::OperationError {
                                            operation: "audio".into(),
                                            reason: "voice_clock_unavailable".into(),
                                        })?;
                                        continue;
                                    };
                                    if p.voice_clocked_since
                                        .is_none_or(|since| clock.observed_at_ns < since)
                                    {
                                        p.queue(&Reply::OperationError {
                                            operation: "audio".into(),
                                            reason: "audio_clock_not_negotiated_or_old_connection"
                                                .into(),
                                        })?;
                                        continue;
                                    }
                                    if let Err(error) =
                                        provider.ledger.observe_voice(dialogue::VoiceObservation {
                                            companion_id: &state.companion_id,
                                            owner,
                                            turn_id: &turn_id,
                                            state: status,
                                            generated_samples,
                                            played_samples,
                                            interrupted,
                                            observed_at_ns: clock.observed_at_ns,
                                            received_at_ns,
                                        })
                                    {
                                        p.queue(&Reply::OperationError {
                                            operation: "audio".into(),
                                            reason: error.into(),
                                        })?;
                                    } else {
                                        trace_voice(
                                            debug_voice,
                                            provider.ledger.voice_record_for(owner, &turn_id),
                                        );
                                    }
                                }
                                _ => rejection = Some("audio_role_only".into()),
                            }
                        }
                    } else if p.host.as_ref().is_none_or(|h| h.id != e.source_id)
                        || e.boot_id != state.boot_id
                    {
                        rejection = Some("not_bound_or_stale_boot".into())
                    } else {
                        p.seq = e.source_seq;
                        p.events.insert(e.event_id);
                        let h = p.host.clone().unwrap();
                        let mut body = e.body;
                        if let Request::HostMetadata {
                            connection_nonce,
                            admission_epoch,
                            metadata,
                        } = body
                        {
                            if !p
                                .admission
                                .metadata_matches(&connection_nonce, admission_epoch)
                            {
                                p.queue(&Reply::OperationError {
                                    operation: "host_metadata".into(),
                                    reason: "stale_host_admission".into(),
                                })?;
                                continue;
                            }
                            body = metadata.into_request();
                        } else if p.admission.modern()
                            && matches!(
                                body,
                                Request::Focus { .. }
                                    | Request::Geometry { .. }
                                    | Request::Input { .. }
                                    | Request::ContextObserved { .. }
                            )
                        {
                            p.queue(&Reply::OperationError {
                                operation: "host_metadata".into(),
                                reason: "host_metadata_scope_required".into(),
                            })?;
                            continue;
                        }
                        if p.admission.modern()
                            && !p.admission.admitted
                            && !matches!(
                                body,
                                Request::ActivateHost { .. }
                                    | Request::WithdrawIntent { .. }
                                    | Request::ResumeWithdrawal { .. }
                                    | Request::Retired { .. }
                                    | Request::X11LossClaim { .. }
                                    | Request::Resync
                            )
                        {
                            p.queue(&Reply::OperationError {
                                operation: "host_admission".into(),
                                reason: "host_not_admitted".into(),
                            })?;
                            continue;
                        }
                        let mut approved_workspace = None;
                        if matches!(
                            body,
                            Request::WorkspaceContextBegin { .. }
                                | Request::WorkspaceContextChunk { .. }
                                | Request::WorkspaceContextReview { .. }
                                | Request::WorkspaceContextCancel { .. }
                                | Request::DialogueStartWorkspace { .. }
                        ) {
                            let request_context = match &body {
                                Request::WorkspaceContextBegin { context, .. }
                                | Request::WorkspaceContextChunk { context, .. }
                                | Request::WorkspaceContextReview { context, .. }
                                | Request::WorkspaceContextCancel { context, .. }
                                | Request::DialogueStartWorkspace { context, .. } => context,
                                _ => unreachable!(),
                            };
                            if !p.workspace_context_supported
                                || p.context.as_ref() != Some(request_context)
                                || request_context.project_id.is_none()
                                || state.locked
                                || (state.desktop_observed && !state.desktop_known)
                            {
                                p.workspace_context = None;
                                p.queue(&Reply::OperationError {
                                    operation: "workspace_context".into(),
                                    reason: "workspace_context_not_negotiated_or_stale".into(),
                                })?;
                                continue;
                            }
                            match body {
                                Request::WorkspaceContextBegin {
                                    context,
                                    packet_id,
                                    conversation,
                                    revision,
                                    bytes,
                                    digest,
                                } => {
                                    p.workspace_context = Some(workspace_context::Upload::begin(
                                        context,
                                        packet_id,
                                        conversation,
                                        revision,
                                        bytes,
                                        digest,
                                    ));
                                    p.queue(&p.workspace_context.as_ref().unwrap().progress())?;
                                    continue;
                                }
                                Request::WorkspaceContextChunk {
                                    context,
                                    packet_id,
                                    index,
                                    text,
                                } => {
                                    let result = p
                                        .workspace_context
                                        .as_mut()
                                        .ok_or("workspace_context_missing")
                                        .and_then(|u| u.chunk(&context, &packet_id, index, &text));
                                    match result {
                                        Ok(()) => p.queue(
                                            &p.workspace_context.as_ref().unwrap().progress(),
                                        )?,
                                        Err(reason) => {
                                            p.workspace_context = None;
                                            p.queue(&Reply::OperationError {
                                                operation: "workspace_context".into(),
                                                reason: reason.into(),
                                            })?;
                                        }
                                    }
                                    continue;
                                }
                                Request::WorkspaceContextReview { context, packet_id } => {
                                    let result = p
                                        .workspace_context
                                        .as_mut()
                                        .ok_or("workspace_context_missing")
                                        .and_then(|u| u.review(&context, &packet_id));
                                    match result {
                                        Ok(reply) => p.queue(&reply)?,
                                        Err(reason) => {
                                            p.workspace_context = None;
                                            p.queue(&Reply::OperationError {
                                                operation: "workspace_context".into(),
                                                reason: reason.into(),
                                            })?;
                                        }
                                    }
                                    continue;
                                }
                                Request::WorkspaceContextCancel { context, packet_id } => {
                                    if p.workspace_context.as_ref().is_some_and(|upload| {
                                        upload.belongs_to(&context, &packet_id)
                                    }) {
                                        p.workspace_context = None;
                                        p.queue(&Reply::Ack)?;
                                    } else {
                                        p.queue(&Reply::OperationError {
                                            operation: "workspace_context".into(),
                                            reason: "workspace_context_missing".into(),
                                        })?;
                                    }
                                    continue;
                                }
                                Request::DialogueStartWorkspace {
                                    turn_id,
                                    context,
                                    text,
                                    packet_id,
                                    review_id,
                                    digest,
                                } => {
                                    // Match the packet before consuming its one-use review.
                                    let upload = p
                                        .workspace_context
                                        .take_if(|upload| upload.belongs_to(&context, &packet_id));
                                    let result = match upload {
                                        Some(upload) => upload
                                            .consume(&context, &packet_id, &review_id, &digest),
                                        None if p.workspace_context.is_some() => {
                                            Err("workspace_context_stale_review")
                                        }
                                        None => Err("workspace_context_missing"),
                                    };
                                    match result {
                                        Ok(evidence) => approved_workspace = Some(evidence),
                                        Err(reason) => {
                                            p.queue(&Reply::Dialogue {
                                                turn_id,
                                                context,
                                                status: reason.into(),
                                                reply: None,
                                            })?;
                                            continue;
                                        }
                                    }
                                    body = Request::DialogueStart {
                                        turn_id,
                                        context,
                                        text,
                                        approved_selection: None,
                                    };
                                }
                                _ => unreachable!(),
                            }
                        }
                        let mut dialogue_role = provider::ModelRole::Work;
                        if let Request::DialogueStartRouted {
                            turn_id,
                            context,
                            text,
                            approved_selection,
                            role,
                        } = body
                        {
                            if !p.provider_controls {
                                p.queue(&Reply::Dialogue {
                                    turn_id,
                                    context,
                                    status: "provider_RoleUnavailable".into(),
                                    reply: None,
                                })?;
                                continue;
                            }
                            dialogue_role = role;
                            body = Request::DialogueStart {
                                turn_id,
                                context,
                                text,
                                approved_selection,
                            };
                        }
                        if matches!(
                            body,
                            Request::ProviderInspect { .. }
                                | Request::ProviderSetMode { .. }
                                | Request::ProviderCheck { .. }
                        ) && !p.provider_controls
                        {
                            p.queue(&Reply::OperationError {
                                operation: "provider_controls".into(),
                                reason: "provider_controls_not_negotiated".into(),
                            })?;
                            continue;
                        }
                        if (unix_millis() == 0
                            || state.locked
                            || (state.desktop_observed && !state.desktop_known))
                            && matches!(
                                body,
                                Request::ProviderCheck { .. }
                                    | Request::ProviderSetMode {
                                        mode: provider::CloudMode::OnDemand
                                            | provider::CloudMode::Limited
                                    }
                                    | Request::ContextAccessRequested { .. }
                                    | Request::ContextAccessGranted { .. }
                                    | Request::ConversationSelectionGrant { .. }
                                    | Request::ConversationTransferExport { .. }
                                    | Request::ConversationTransferImport { .. }
                                    | Request::ConversationControl {
                                        action: ConversationAction::Inspect
                                            | ConversationAction::New
                                            | ConversationAction::Resume,
                                        ..
                                    }
                                    | Request::MemoryScopeReviewRequested { .. }
                                    | Request::MemoryScopeApprove { .. }
                                    | Request::TaskScopes { .. }
                                    | Request::MemoryScopes { .. }
                                    | Request::TaskSharePropose { .. }
                                    | Request::TaskShareApprove { .. }
                                    | Request::MemoryList { .. }
                                    | Request::MemoryIndex { .. }
                                    | Request::MemorySearch { .. }
                                    | Request::MemoryStats { .. }
                                    | Request::MemoryPreview { .. }
                                    | Request::MemoryPreviewExplain { .. }
                                    | Request::MemoryExpiring { .. }
                                    | Request::MemoryExpiryPropose { .. }
                                    | Request::MemoryDuplicates { .. }
                                    | Request::MemoryRenamePropose { .. }
                                    | Request::MemoryKindPropose { .. }
                                    | Request::MemoryUse { .. }
                                    | Request::MemoryPropose { .. }
                                    | Request::MemoryProposeTyped { .. }
                                    | Request::MemoryApprove { .. }
                                    | Request::DialogueStart { .. }
                            )
                        {
                            if let Request::DialogueStart {
                                turn_id, context, ..
                            } = body
                            {
                                p.queue(&Reply::Dialogue {
                                    turn_id,
                                    context,
                                    status: "desktop_locked_or_unknown".into(),
                                    reply: None,
                                })?;
                            } else {
                                p.queue(&Reply::OperationError {
                                    operation: "privacy".into(),
                                    reason: "desktop_locked_or_unknown".into(),
                                })?;
                            }
                            continue;
                        }
                        if matches!(
                            body,
                            Request::DialogueStart { .. }
                                | Request::ContextAccessRequested { .. }
                                | Request::MemoryUse { .. }
                        ) {
                            if let Some(context) = &p.context {
                                if let Some(task) = &context.task_id {
                                    if let Err(reason) =
                                        task_authority.bind(&h, task, context.project_id.as_deref())
                                    {
                                        p.queue(&Reply::OperationError {
                                            operation: "task_context".into(),
                                            reason,
                                        })?;
                                        continue;
                                    }
                                }
                            }
                        }
                        let now = start.elapsed().as_millis() as u64;
                        let mut typed_plan_approval = None;
                        let mut prepared_plan_proposal = None;
                        if let Request::PlanApproveSelected {
                            context,
                            selection_id,
                        } = &body
                        {
                            let result = if !p.proposals || !p.delegation {
                                Err("delegation_not_negotiated")
                            } else if p.context.as_ref() != Some(context) || context.host_id != h.id
                            {
                                Err("stale_context")
                            } else if state.locked
                                || (state.desktop_observed && !state.desktop_known)
                            {
                                Err("desktop_locked_or_unknown")
                            } else {
                                plan_selections.approved_selection(
                                    id,
                                    context,
                                    selection_id,
                                    &proposals,
                                    &plans,
                                    &operations,
                                )
                            };
                            match result {
                                Ok((selection, prepared)) => {
                                    prepared_plan_proposal = prepared;
                                    typed_plan_approval =
                                        Some((selection_id.clone(), selection.clone()));
                                    body = Request::CognitionProposalApprove {
                                        proposal_id: selection.proposal_id,
                                        context: selection.context,
                                        digest: selection.digest,
                                    };
                                }
                                Err(status) => {
                                    p.queue(&Reply::PlanApprovalResult {
                                        context: context.clone(),
                                        selection_id: selection_id.clone(),
                                        proposal_id: None,
                                        status: status.into(),
                                    })?;
                                    continue;
                                }
                            }
                        }
                        // Check the original pane before any goal lookup or state change.
                        // A watch can be visible from several panes in the same project.
                        let goal_receipt = match &body {
                            Request::WatchTaskReviewed {
                                request_id,
                                context,
                            }
                            | Request::GoalCancelReviewed {
                                request_id,
                                context,
                                ..
                            } => {
                                if !p.goal_receipts {
                                    p.queue(&Reply::OperationError {
                                        operation: "goal_action".into(),
                                        reason: "goal_receipts_not_negotiated".into(),
                                    })?;
                                    continue;
                                }
                                if p.context.as_ref() != Some(context) || context.host_id != h.id {
                                    p.queue(&Reply::GoalActionResult {
                                        request_id: request_id.clone(),
                                        context: context.clone(),
                                        status: "stale_context".into(),
                                    })?;
                                    continue;
                                }
                                Some((request_id.clone(), context.clone()))
                            }
                            _ => None,
                        };
                        let detailed_plan_review = matches!(body, Request::PlanReview { .. });
                        let reviewed_repair_digest = match &body {
                            Request::PlanRepairProposeReviewed { repair_digest, .. } => {
                                Some(repair_digest.clone())
                            }
                            _ => None,
                        };
                        let change = match body {
                            Request::ProactivityControl { context, action } => {
                                if !p.proactivity_controls {
                                    p.queue(&Reply::OperationError {
                                        operation: "proactivity".into(),
                                        reason: "proactivity_controls_not_negotiated".into(),
                                    })?;
                                } else {
                                    let now = proactivity_now(start);
                                    proactivity_dirty |= proactivity.expire(now);
                                    let task =
                                        proactivity_task(&context, &h, &world, &task_authority);
                                    let (status, changed) = if p.context.as_ref() != Some(&context)
                                    {
                                        (ProactivityStatus::StaleContext, false)
                                    } else if state.locked
                                        || (state.desktop_observed && !state.desktop_known)
                                    {
                                        (ProactivityStatus::DesktopUnusable, false)
                                    } else {
                                        proactivity.change(action, task, now)
                                    };
                                    if changed
                                        && matches!(
                                            action,
                                            ProactivityAction::FocusTwoHours
                                                | ProactivityAction::PauseTask
                                        )
                                    {
                                        // Apply restrictive requests before processing later IPC, even
                                        // if an explicit resume is already queued on this connection.
                                        wakes.retain(|wake| {
                                            !proactivity.suppresses(&wake.event.task_id, now)
                                        });
                                        background_turns.retain(|turn, background| {
                                            if proactivity.suppresses(&background.task_id, now) {
                                                cancel_context_turn(
                                                    &mut provider,
                                                    &mut cognition,
                                                    Some(turn.clone()),
                                                );
                                                false
                                            } else {
                                                true
                                            }
                                        });
                                        delivered.retain(|notice, delivery| {
                                            if delivery.proactive_task.as_deref().is_some_and(
                                                |task| proactivity.suppresses(task, now),
                                            ) {
                                                proactive_revoked
                                                    .push((delivery.peer, notice.clone()));
                                                false
                                            } else {
                                                true
                                            }
                                        });
                                    }
                                    proactivity_dirty |= changed;
                                    let view = if matches!(
                                        status,
                                        ProactivityStatus::DesktopUnusable
                                            | ProactivityStatus::StaleContext
                                    ) {
                                        proactivity_policy::Policy::default()
                                            .view(None, now, status)
                                    } else {
                                        proactivity.view(task, now, status)
                                    };
                                    p.queue(&Reply::ProactivityState { context, view })?;
                                }
                                None
                            }
                            Request::ContextObserved { context } => {
                                if context.host_id != h.id
                                    || p.context.as_ref().is_some_and(|old| {
                                        old.pane_id == context.pane_id
                                            && context.revision < old.revision
                                    })
                                {
                                    p.queue(&Reply::OperationError {
                                        operation: "context".into(),
                                        reason: "stale_context".into(),
                                    })?;
                                } else if p.context.as_ref() != Some(&context) {
                                    if let Some(task) = &context.task_id {
                                        if let Err(reason) = task_authority.bind(
                                            &h,
                                            task,
                                            context.project_id.as_deref(),
                                        ) {
                                            p.queue(&Reply::OperationError {
                                                operation: "task_context".into(),
                                                reason,
                                            })?;
                                            continue;
                                        }
                                    }
                                    memories.invalidate(id);
                                    task_authority.invalidate(id);
                                    conversation_transfers.invalidate_context(id, &context);
                                    if p.context.is_some() {
                                        let n = state.cancel_recall(&h.id);
                                        if n.revision != state.revision {
                                            store.commit(&n)?;
                                            state = n;
                                        }
                                    }

                                    p.scoped_report_cursor = None;
                                    p.prepared_report_retention = None;
                                    p.prepared_report_release = None;
                                    p.selection = None;
                                    p.workspace_context = None;
                                    let memory_turn = if p.clear_memory_grant() {
                                        active_dialogue_for(id, &provider, &turn_owners)
                                    } else {
                                        None
                                    };
                                    let turn = p
                                        .conversations
                                        .invalidate_if(Some(&context), Instant::now())
                                        .or(memory_turn);
                                    cancel_context_turn(&mut provider, &mut cognition, turn);
                                    if p.proposals {
                                        p.queue(&Reply::Goals {
                                            context: context.clone(),
                                            goals: goals
                                                .book()
                                                .map(|b| goal_views(b, &context))
                                                .unwrap_or_default(),
                                        })?;
                                    }
                                    if p.proactivity_controls {
                                        proactivity_dirty = true;
                                    }
                                    plan_selections.context_changed(id, Some(&context));
                                    plan_transfers.context_changed(id, Some(&context));
                                    p.context = Some(context);
                                    p.last_activity = now;
                                    if state
                                        .possible_body
                                        .as_ref()
                                        .is_some_and(|t| t.host_id == h.id)
                                    {
                                        scheduler.content_entered_view(now);
                                    }
                                }
                                None
                            }
                            Request::ContextAccessRequested {
                                context,
                                text,
                                source_event_id,
                                captured_at_ms,
                            } => {
                                if p.context.as_ref() != Some(&context)
                                    || captured_at_ms > unix_millis().saturating_add(5000)
                                    || unix_millis().saturating_sub(captured_at_ms) > 300000
                                {
                                    p.queue(&Reply::OperationError {
                                        operation: "context_review".into(),
                                        reason: "stale_context_or_capture".into(),
                                    })?;
                                } else {
                                    conversation_transfers.invalidate(id);
                                    let had_grant = p.conversations.has_selection_grant();
                                    cancel_context_turn(
                                        &mut provider,
                                        &mut cognition,
                                        p.conversations.revoke(),
                                    );
                                    if had_grant {
                                        p.clear_conversation_sources(Instant::now())?;
                                    }
                                    let evidence = SelectionEvidence {
                                        context,
                                        text,
                                        source_event_id,
                                        captured_at_ms,
                                        consent_id: random_id()?,
                                    };
                                    p.selection = Some((evidence.clone(), false, Instant::now()));
                                    p.queue(&Reply::ContextAccessReview { evidence })?;
                                }
                                None
                            }
                            Request::ContextAccessGranted {
                                context,
                                consent_id,
                            } => {
                                if p.context.as_ref() == Some(&context)
                                    && p.selection.as_ref().is_some_and(|(e, _, t)| {
                                        e.context == context
                                            && e.consent_id == consent_id
                                            && t.elapsed() < Duration::from_secs(60)
                                    })
                                {
                                    conversation_transfers.invalidate(id);
                                    cancel_context_turn(
                                        &mut provider,
                                        &mut cognition,
                                        p.conversations.revoke(),
                                    );
                                    p.selection.as_mut().unwrap().1 = true;
                                    p.queue(&Reply::Ack)?;
                                } else {
                                    p.queue(&Reply::OperationError {
                                        operation: "context_approve".into(),
                                        reason: "stale_selection_review".into(),
                                    })?;
                                }
                                None
                            }
                            Request::ConversationControl { context, action } => {
                                if !p.conversation_context || p.context.as_ref() != Some(&context) {
                                    p.queue(&Reply::OperationError {
                                        operation: "conversation_context".into(),
                                        reason: "conversation_not_negotiated_or_stale".into(),
                                    })?;
                                } else {
                                    if action != ConversationAction::Inspect {
                                        conversation_transfers.invalidate(id);
                                    }
                                    let turn = p.conversations.control(&context, action)?;
                                    if matches!(
                                        action,
                                        ConversationAction::New
                                            | ConversationAction::Clear
                                            | ConversationAction::Pause
                                            | ConversationAction::RevokeSelection
                                    ) {
                                        p.selection = None;
                                        p.workspace_context = None;
                                    }
                                    if matches!(
                                        action,
                                        ConversationAction::New | ConversationAction::Clear
                                    ) {
                                        p.clear_memory_grant();
                                    }
                                    cancel_context_turn(&mut provider, &mut cognition, turn);
                                    if let Some(status) =
                                        p.conversations.status(&context, None, Instant::now())
                                    {
                                        p.queue(&status)?;
                                    }
                                }
                                None
                            }
                            Request::ConversationSelectionGrant {
                                context,
                                consent_id,
                            } => {
                                let evidence = p.selection.as_ref().filter(|(e, _, t)| {
                                    e.context == context
                                        && e.consent_id == consent_id
                                        && t.elapsed() < Duration::from_secs(60)
                                });
                                if !p.conversation_context
                                    || p.context.as_ref() != Some(&context)
                                    || evidence.is_none()
                                {
                                    p.queue(&Reply::OperationError {
                                        operation: "conversation_selection".into(),
                                        reason: "conversation_not_negotiated_or_stale_review"
                                            .into(),
                                    })?;
                                } else if let Some((evidence, approved, _)) = p.selection.as_mut() {
                                    conversation_transfers.invalidate(id);
                                    let now = Instant::now();
                                    cancel_context_turn(
                                        &mut provider,
                                        &mut cognition,
                                        p.conversations.revoke(),
                                    );
                                    p.conversations.grant(evidence.clone(), now)?;
                                    *approved = true;
                                    // Existing hosts expect Ack after explicit selection approval.
                                    p.queue(&Reply::Ack)?;
                                    if let Some(status) =
                                        p.conversations.status(&context, None, now)
                                    {
                                        p.queue(&status)?;
                                    }
                                }
                                None
                            }
                            request @ (Request::ConversationTransferExport { .. }
                            | Request::ConversationTransferImport { .. }
                            | Request::ConversationTransferRevoke { .. }) => {
                                if !p.conversation_transfer {
                                    p.queue(&Reply::OperationError {
                                        operation: "conversation_transfer".into(),
                                        reason: "transfer_not_negotiated".into(),
                                    })?;
                                    continue;
                                }
                                match request {
                                    Request::ConversationTransferExport { context } => {
                                        let now = Instant::now();
                                        let code = if p.context.as_ref() != Some(&context)
                                            || p.withdrawing
                                            || !conversation_task_visible(
                                                &task_authority,
                                                &h,
                                                &context,
                                            ) {
                                            Err("transfer_unavailable")
                                        } else {
                                            p.conversations
                                                .export(&context, &provider.ledger, now)
                                                .and_then(|conversation| {
                                                    conversation_transfers.issue(
                                                        id,
                                                        h.clone(),
                                                        context.clone(),
                                                        conversation,
                                                        now,
                                                    )
                                                })
                                        };
                                        let (status, code) = match code {
                                            Ok(code) => ("exported", Some(code)),
                                            Err(status) => (status, None),
                                        };
                                        conversation_transfer_reply(p, context, status, code)?;
                                    }
                                    Request::ConversationTransferImport { context, code } => {
                                        if incoming_transfers.len() < 32 {
                                            incoming_transfers.push((id, context, code));
                                        } else {
                                            conversation_transfer_reply(
                                                p,
                                                context,
                                                "transfer_busy",
                                                None,
                                            )?;
                                        }
                                    }
                                    Request::ConversationTransferRevoke { context } => {
                                        let status = if p.context.as_ref() == Some(&context) {
                                            conversation_transfers.revoke(&h, &context);
                                            "revoked"
                                        } else {
                                            "transfer_unavailable"
                                        };
                                        conversation_transfer_reply(p, context, status, None)?;
                                    }
                                    _ => unreachable!("transfer requests only"),
                                }
                                None
                            }
                            Request::MemoryUse { context, scopes } => {
                                if p.context.as_ref() == Some(&context)
                                    && memory_gateway::Gateway::scopes_allowed(&context, &scopes)
                                {
                                    conversation_transfers.invalidate(id);
                                    let now = Instant::now();
                                    if p.memory_scopes != scopes
                                        || p.memory_grant_until.is_some_and(|until| until <= now)
                                    {
                                        let turn = active_dialogue_for(id, &provider, &turn_owners);
                                        cancel_context_turn(&mut provider, &mut cognition, turn);
                                    }
                                    p.memory_grant_until =
                                        (!scopes.is_empty()).then_some(now + MEMORY_GRANT_TTL);
                                    p.memory_scopes = scopes;
                                    p.queue(&Reply::MemoryResult {
                                        review_id: None,
                                        status: "retrieval_scopes_updated".into(),
                                    })?;
                                } else {
                                    p.queue(&Reply::MemoryResult {
                                        review_id: None,
                                        status: "scope_or_context_denied".into(),
                                    })?;
                                }
                                None
                            }
                            Request::MemoryKindPropose { .. } if !p.memory_set_kind => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_kind_propose".into(),
                                    reason: "memory_set_kind_not_negotiated".into(),
                                })?;
                                None
                            }
                            Request::MemoryRenamePropose { .. } if !p.memory_rename => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_rename_propose".into(),
                                    reason: "memory_rename_not_negotiated".into(),
                                })?;
                                None
                            }
                            Request::MemoryDuplicates { .. } if !p.memory_duplicates => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_duplicates".into(),
                                    reason: "memory_duplicates_not_negotiated".into(),
                                })?;
                                None
                            }
                            Request::MemoryExpiryPropose { .. } if !p.memory_set_expiry => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_expiry_propose".into(),
                                    reason: "memory_set_expiry_not_negotiated".into(),
                                })?;
                                None
                            }
                            Request::MemoryExpiring { .. } if !p.memory_expiring => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_expiring".into(),
                                    reason: "memory_expiring_not_negotiated".into(),
                                })?;
                                None
                            }
                            Request::MemoryStats { .. } if !p.memory_stats => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_stats".into(),
                                    reason: "memory_stats_not_negotiated".into(),
                                })?;
                                None
                            }
                            Request::MemoryPreview { .. } if !p.memory_preview => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_preview".into(),
                                    reason: "memory_preview_not_negotiated".into(),
                                })?;
                                None
                            }
                            Request::MemoryPreviewExplain { .. } if !p.memory_preview_explain => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_preview_explain".into(),
                                    reason: "memory_preview_explain_not_negotiated".into(),
                                })?;
                                None
                            }
                            Request::MemorySearch { .. } if !p.memory_search => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_search".into(),
                                    reason: "memory_search_not_negotiated".into(),
                                })?;
                                None
                            }
                            Request::MemoryIndex { .. } if !p.memory_index => {
                                p.queue(&Reply::OperationError {
                                    operation: "memory_index".into(),
                                    reason: "memory_index_not_negotiated".into(),
                                })?;
                                None
                            }
                            request @ (Request::MemoryScopes { .. }
                            | Request::MemoryScopeReviewRequested { .. }
                            | Request::MemoryScopeApprove { .. }
                            | Request::MemoryList { .. }
                            | Request::MemoryIndex { .. }
                            | Request::MemorySearch { .. }
                            | Request::MemoryStats { .. }
                            | Request::MemoryPreview { .. }
                            | Request::MemoryPreviewExplain { .. }
                            | Request::MemoryExpiring { .. }
                            | Request::MemoryExpiryPropose { .. }
                            | Request::MemoryDuplicates { .. }
                            | Request::MemoryRenamePropose { .. }
                            | Request::MemoryKindPropose { .. }
                            | Request::MemoryPropose { .. }
                            | Request::MemoryProposeTyped { .. }
                            | Request::MemoryApprove { .. }
                            | Request::MemoryCancel { .. }
                            | Request::MemoryPause { .. }) => {
                                if matches!(request, Request::MemoryPause { .. }) {
                                    cognition.policy_changed();
                                }
                                let reply = memories.handle_for_host(
                                    id,
                                    p.context.as_ref(),
                                    &request,
                                    unix_millis(),
                                    p.memory_management_metadata,
                                    p.memory_confidence,
                                );
                                if matches!(request, Request::MemoryPause { paused: true })
                                    && reply.is_ok()
                                {
                                    voice_replies.extend(withdraw_voice_review(
                                        &mut voice_pending,
                                        "memory_paused",
                                    ));
                                }
                                let reply = reply.unwrap_or_else(|error| Reply::MemoryResult {
                                    review_id: None,
                                    status: error,
                                });
                                p.queue(&reply)?;
                                None
                            }
                            Request::VoiceTextReview {
                                request_id,
                                context,
                                scope,
                            } => {
                                let refused = if !p.voice_text_host {
                                    Some("voice_text_not_negotiated")
                                } else if p.context.as_ref() != Some(&context) {
                                    Some("stale_context")
                                } else if unix_millis() == 0
                                    || state.locked
                                    || (state.desktop_observed && !state.desktop_known)
                                {
                                    Some("desktop_locked_or_unknown")
                                } else if memories.paused() {
                                    Some("memory_paused")
                                } else if !memory_gateway::Gateway::scopes_allowed(
                                    &context,
                                    std::slice::from_ref(&scope),
                                ) {
                                    Some("memory_scope_denied")
                                } else if voice_pending.is_some() {
                                    Some("voice_text_busy")
                                } else {
                                    None
                                };
                                let status = match (refused, voice_text_peer(&peers)) {
                                    (Some(reason), _) => reason,
                                    (None, None) => "voice_text_eva_unavailable",
                                    (None, Some((eva, source))) => {
                                        match provider.ledger.latest_voice_reply(source) {
                                            None => "voice_text_no_reply",
                                            Some((voice_session_id, turn_id, digests)) => {
                                                voice_ids += 1;
                                                voice_pushes.push((
                                                    eva,
                                                    voice_ids,
                                                    companion_voice::text::Push::Request {
                                                        request_id: voice_ids,
                                                        voice_session_id: voice_session_id.clone(),
                                                        turn_id: turn_id.clone(),
                                                    },
                                                ));
                                                voice_pending = Some(voice_text::Pending {
                                                    id: voice_ids,
                                                    host: id,
                                                    host_request: request_id,
                                                    context,
                                                    eva,
                                                    kind: voice_text::Kind::Review {
                                                        scope,
                                                        voice_session_id,
                                                        turn_id,
                                                        digests,
                                                    },
                                                    deadline: Instant::now() + voice_text::DEADLINE,
                                                });
                                                "voice_text_requested"
                                            }
                                        }
                                    }
                                };
                                peers.get_mut(&id).unwrap().queue(&Reply::VoiceText {
                                    request_id,
                                    status: status.into(),
                                })?;
                                None
                            }
                            Request::VoiceTextForget {
                                request_id,
                                context,
                            } => {
                                // Forgetting reveals nothing, so a lock does not block it.
                                let status = if !p.voice_text_host {
                                    "voice_text_not_negotiated"
                                } else if p.context.as_ref() != Some(&context) {
                                    "stale_context"
                                } else if voice_pending.is_some() {
                                    "voice_text_busy"
                                } else if let Some((eva, _)) = voice_text_peer(&peers) {
                                    voice_ids += 1;
                                    voice_pushes.push((
                                        eva,
                                        voice_ids,
                                        companion_voice::text::Push::Forget {
                                            request_id: voice_ids,
                                        },
                                    ));
                                    voice_pending = Some(voice_text::Pending {
                                        id: voice_ids,
                                        host: id,
                                        host_request: request_id,
                                        context,
                                        eva,
                                        kind: voice_text::Kind::Forget,
                                        deadline: Instant::now() + voice_text::DEADLINE,
                                    });
                                    "voice_text_requested"
                                } else {
                                    "voice_text_eva_unavailable"
                                };
                                peers.get_mut(&id).unwrap().queue(&Reply::VoiceText {
                                    request_id,
                                    status: status.into(),
                                })?;
                                None
                            }
                            Request::DialogueHistory {
                                request_id,
                                context,
                                scope,
                                before,
                            } => {
                                let page = if !p.history {
                                    Err("history_not_negotiated")
                                } else if p.context.as_ref() != Some(&context) {
                                    Err("stale_context")
                                } else if unix_millis() == 0
                                    || state.locked
                                    || (state.desktop_observed && !state.desktop_known)
                                {
                                    Err("desktop_locked_or_unknown")
                                } else if matches!(
                                    scope,
                                    history::Scope::Task | history::Scope::Project
                                ) && context.task_id.as_ref().is_some_and(|task| {
                                    task_authority
                                        .bind(&h, task, context.project_id.as_deref())
                                        .is_err()
                                }) {
                                    Err("scope_unavailable")
                                } else if !p.transferred_dialogue_history {
                                    provider.ledger.history(&context, scope, before.as_deref())
                                } else {
                                    p.conversations.history(
                                        &provider.ledger,
                                        &context,
                                        scope,
                                        before.as_deref(),
                                        Instant::now(),
                                    )
                                };
                                let (status, entries, next_before) = match page {
                                    Ok((entries, next)) => ("ok", entries, next),
                                    Err(status) => (status, vec![], None),
                                };
                                if p.history {
                                    p.queue(&Reply::DialogueHistory {
                                        request_id,
                                        context,
                                        scope,
                                        status: status.into(),
                                        entries,
                                        next_before,
                                    })?;
                                } else {
                                    p.queue(&Reply::OperationError {
                                        operation: "dialogue_history".into(),
                                        reason: status.into(),
                                    })?;
                                }
                                None
                            }
                            Request::ProviderInspect {} => {
                                p.queue(&cloud.view(&provider))?;
                                None
                            }
                            Request::ProviderSetMode { mode } => {
                                let previous = provider.mode();
                                if let Err(reason) = cloud.set_mode(&mut provider, mode) {
                                    p.queue(&Reply::OperationError {
                                        operation: "provider_mode".into(),
                                        reason: reason.into(),
                                    })?;
                                }
                                if provider.mode() < previous {
                                    wakes.clear();
                                    if provider.mode() == provider::CloudMode::Local {
                                        cognition.cancel_dialogue();
                                        if let Some(probe) = &provider_probe {
                                            probe.cancel(None);
                                        }
                                    }
                                }
                                provider_view_dirty = true;
                                None
                            }
                            Request::ProviderCheck { role, live } => {
                                let started = if provider_probe.is_some()
                                    || live && state.voice_lease.is_some()
                                {
                                    Err(companion_openai::Error::Busy)
                                } else {
                                    cloud.start_probe(&mut provider, id, role, live)
                                };
                                let reply = match started {
                                    Ok(probe) => {
                                        provider_probe = Some(probe);
                                        provider_view_dirty = true;
                                        provider_controls::connection_reply(
                                            role,
                                            provider::ConnectionPhase::Checking,
                                            "checking".into(),
                                            None,
                                            false,
                                        )
                                    }
                                    Err(error) => provider_controls::connection_reply(
                                        role,
                                        provider::ConnectionPhase::Finished,
                                        format!("provider_{error}"),
                                        None,
                                        false,
                                    ),
                                };
                                p.queue(&reply)?;
                                None
                            }
                            Request::WorkspaceContextBegin { .. }
                            | Request::WorkspaceContextChunk { .. }
                            | Request::WorkspaceContextReview { .. }
                            | Request::WorkspaceContextCancel { .. }
                            | Request::DialogueStartWorkspace { .. } => {
                                unreachable!("workspace context normalized after host admission")
                            }
                            Request::DialogueStartRouted { .. } => {
                                unreachable!("normalized after host admission")
                            }
                            Request::DialogueStart {
                                turn_id,
                                context,
                                text,
                                approved_selection,
                            } => {
                                let consent_ok =
                                    approved_selection.as_ref().is_none_or(|selection| {
                                        p.selection.as_ref().is_some_and(|(e, approved, t)| {
                                            *approved
                                                && e == selection
                                                && t.elapsed() < Duration::from_secs(60)
                                        })
                                    });
                                let role = provider.role(dialogue_role);
                                let error = if let Err(error) = &role {
                                    Some(format!("provider_{error}"))
                                } else if provider_probe
                                    .as_ref()
                                    .is_some_and(|probe| probe.has_reservation())
                                {
                                    Some("provider_Busy".into())
                                } else if p.context.as_ref() != Some(&context) {
                                    Some("stale_context".into())
                                } else if !consent_ok {
                                    Some("selection_review_required".into())
                                } else if state.voice_lease.is_some() {
                                    Some("eva_voice_route_active_or_recovery_blocked".into())
                                } else if turn_owners.contains_key(&turn_id)
                                    || turn_owners.len() >= 1024
                                {
                                    Some("duplicate_turn_or_session_limit".into())
                                } else {
                                    None
                                };
                                if let Some(error) = error {
                                    p.queue(&Reply::Dialogue {
                                        turn_id,
                                        context,
                                        status: error,
                                        reply: None,
                                    })?;
                                } else {
                                    let retrieval_now = Instant::now();
                                    let profile = role.expect("checked route");
                                    let decision_v2 = profile.enabled
                                        && profile.decision
                                            == companion_openai::DecisionVersion::V2;
                                    let memory = memories
                                        .recall_for_question(
                                            &context,
                                            p.memory_sources(retrieval_now),
                                            &text,
                                            unix_millis(),
                                        )
                                        .and_then(|memory| {
                                            if decision_v2 {
                                                memory.into_items().map(|items| (Vec::new(), items))
                                            } else {
                                                memory
                                                    .into_prompt()
                                                    .map(|prompt| (prompt, Vec::new()))
                                            }
                                        });
                                    match memory {
                                        Err(error) => p.queue(&Reply::Dialogue {
                                            turn_id,
                                            context,
                                            status: error,
                                            reply: None,
                                        })?,
                                        Ok((memory, items)) => {
                                            if approved_selection.is_some() {
                                                p.selection = None;
                                                p.workspace_context = None;
                                            }
                                            let mut turn = companion_openai::UserTurn {
                                                turn_id: turn_id.clone(),
                                                context: context.clone(),
                                                text,
                                                approved_selection,
                                                approved_workspace,
                                            };
                                            let mut prepared = if p.conversation_context {
                                                Some(p.conversations.prepare(
                                                    &mut turn,
                                                    &provider.ledger,
                                                    Instant::now(),
                                                )?)
                                            } else {
                                                None
                                            };
                                            if !memory.is_empty()
                                                || !items.is_empty()
                                                || turn.approved_workspace.is_some()
                                            {
                                                if let Some(prepared) = prepared.as_mut() {
                                                    prepared.withhold();
                                                }
                                            }
                                            let mut empty_history =
                                                companion_openai::DialogueHistory::default();
                                            let publisher = Some(dialogue::Publisher {
                                                source_id: e.source_id.clone(),
                                                host_incarnation: h.incarnation,
                                            });
                                            let started = if decision_v2 {
                                                // Decision v2: a scoped snapshot of
                                                // verified facts, consented memory and
                                                // the reviewed selection; the envelope
                                                // is fixed before the request leaves.
                                                let snapshot = world
                                                    .snapshot(Scope::of(&context))
                                                    .with_memories(&items)
                                                    .and_then(|s| match &turn.approved_selection {
                                                        Some(sel) => s.with_selection(
                                                            &sel.source_event_id,
                                                            &sel.text,
                                                        ),
                                                        None => Ok(s),
                                                    })
                                                    .and_then(|s| match &turn.approved_workspace {
                                                        Some(evidence) => {
                                                            s.with_workspace(&evidence.packet)
                                                        }
                                                        None => Ok(s),
                                                    });
                                                match snapshot {
                                                    Err(_) => {
                                                        Err(companion_openai::Error::TooLarge)
                                                    }
                                                    Ok(snapshot) => {
                                                        cognition.begin(
                                                            Lane::User,
                                                            &turn_id,
                                                            &context,
                                                            &profile.model,
                                                            now,
                                                            providers::Service::turn_timeout_ms(
                                                                &profile,
                                                            ),
                                                            &snapshot,
                                                            companion_openai::requested_play_action(
                                                                &turn,
                                                            ),
                                                        );
                                                        let r = provider
                                                            .start_decision_with_context(
                                                                profile,
                                                                turn.clone(),
                                                                &state.name,
                                                                &snapshot,
                                                                publisher.clone(),
                                                                prepared
                                                                    .as_mut()
                                                                    .map(|p| &mut p.history)
                                                                    .unwrap_or(&mut empty_history),
                                                            );
                                                        if r.is_err() {
                                                            cognition.forget(&turn_id);
                                                        }
                                                        r
                                                    }
                                                }
                                            } else {
                                                let targets =
                                                    context.task_id.iter().cloned().collect();
                                                provider.start_owned_with_context(
                                                    profile,
                                                    turn.clone(),
                                                    &state.name,
                                                    &memory,
                                                    targets,
                                                    publisher.clone(),
                                                    prepared
                                                        .as_mut()
                                                        .map(|p| &mut p.history)
                                                        .unwrap_or(&mut empty_history),
                                                )
                                            };
                                            match started {
                                                Ok(()) => {
                                                    feedback.accepted_input(
                                                        id,
                                                        &context,
                                                        &turn.text,
                                                        Instant::now(),
                                                    );
                                                    conversation_transfers.invalidate(id);
                                                    turn_owners.insert(
                                                        turn_id.clone(),
                                                        (id, context.clone()),
                                                    );
                                                    if let Some(prepared) = prepared {
                                                        if let Some(status) =
                                                            p.conversations.status(
                                                                &context,
                                                                Some((
                                                                    &turn_id,
                                                                    &prepared.history,
                                                                    p.conversation_sources,
                                                                )),
                                                                Instant::now(),
                                                            )
                                                        {
                                                            p.queue(&status)?;
                                                        }
                                                        p.conversations.started(prepared);
                                                    }
                                                    p.queue(&Reply::Dialogue {
                                                        turn_id: turn_id.clone(),
                                                        context: context.clone(),
                                                        status: "generating".into(),
                                                        reply: None,
                                                    })?;
                                                    if p.dialogue_progress {
                                                        p.queue(&Reply::DialogueProgress {
                                                            turn_id,
                                                            context,
                                                            phase: companion_protocol::DialoguePhase::WaitingProvider,
                                                        })?;
                                                    }
                                                }
                                                Err(companion_openai::Error::Disabled) => {
                                                    let offline = provider
                                                        .ledger
                                                        .begin_input(
                                                            &turn,
                                                            dialogue::Route::Offline,
                                                            publisher,
                                                        )
                                                        .and_then(|_| {
                                                            provider.ledger.finish_output(&turn_id, "我在这里。当前是离线陪伴模式：可以换形象、跟随、安静陪伴和管理经过确认的本地记忆；云端文字模型未启用或配置不可用。我不会读取终端内容或执行命令。")
                                                        });
                                                    if offline.is_ok() {
                                                        feedback.accepted_input(
                                                            id,
                                                            &context,
                                                            &turn.text,
                                                            Instant::now(),
                                                        );
                                                        turn_owners.insert(
                                                            turn_id.clone(),
                                                            (id, context.clone()),
                                                        );
                                                    }
                                                    let (status, reply) = match offline {
                                                        Ok(()) => ("offline".into(), Some("我在这里。当前是离线陪伴模式：可以换形象、跟随、安静陪伴和管理经过确认的本地记忆；云端文字模型未启用或配置不可用。我不会读取终端内容或执行命令。".into())),
                                                        Err(error) => (format!("dialogue_{error}"), None),
                                                    };
                                                    p.queue(&Reply::Dialogue {
                                                        turn_id,
                                                        context,
                                                        status,
                                                        reply,
                                                    })?;
                                                }
                                                Err(error) => p.queue(&Reply::Dialogue {
                                                    turn_id,
                                                    context,
                                                    status: format!("provider_{error}"),
                                                    reply: None,
                                                })?,
                                            }
                                        }
                                    }
                                }
                                None
                            }
                            Request::DialogueCancel { turn_id } => {
                                if turn_owners
                                    .get(&turn_id)
                                    .is_some_and(|(owner, _)| *owner == id)
                                {
                                    if let Err(error) = provider.cancel(&turn_id) {
                                        p.queue(&Reply::OperationError {
                                            operation: "dialogue_cancel".into(),
                                            reason: error.to_string(),
                                        })?;
                                    } else {
                                        cognition.cancel_dialogue();
                                    }
                                } else {
                                    p.queue(&Reply::OperationError {
                                        operation: "dialogue_cancel".into(),
                                        reason: "turn_not_owned".into(),
                                    })?;
                                }
                                None
                            }
                            Request::DialogueDisplayed { turn_id } => {
                                if let Some((owner, context)) = turn_owners.get(&turn_id) {
                                    if *owner == id {
                                        let _ = provider.displayed(&turn_id, context);
                                    }
                                }
                                None
                            }
                            Request::ActivateHost { connection_nonce } => {
                                let was_admitted = p.admission.admitted;
                                match p.admission.activate(&connection_nonce, &h, &state) {
                                    Ok(reply) => {
                                        if !was_admitted {
                                            p.geometry = false;
                                            p.focused = false;
                                            focus.clear(&h.id);
                                        }
                                        p.queue(&reply)?;
                                    }
                                    Err(reason) => p.queue(&Reply::OperationError {
                                        operation: "host_activate".into(),
                                        reason,
                                    })?,
                                }
                                None
                            }
                            Request::WithdrawIntent {
                                connection_nonce,
                                intent,
                                previous_token,
                            } => {
                                match p.admission.withdraw(
                                    &connection_nonce,
                                    intent,
                                    previous_token,
                                    &h,
                                    &state,
                                ) {
                                    Err(reason) => {
                                        p.queue(&Reply::OperationError {
                                            operation: "withdrawal".into(),
                                            reason,
                                        })?;
                                        None
                                    }
                                    Ok(false) => {
                                        if let Some(reply) = p.admission.ready(&h, &state) {
                                            p.queue(&reply)?;
                                        }
                                        None
                                    }
                                    Ok(true) => {
                                        p.withdrawing = true;
                                        p.geometry = false;
                                        p.focused = false;
                                        focus.clear(&h.id);
                                        plan_selections.context_changed(id, None);
                                        plan_transfers.context_changed(id, None);
                                        p.context = None;
                                        p.scoped_report_cursor = None;
                                        p.prepared_report_retention = None;
                                        p.prepared_report_release = None;
                                        p.selection = None;
                                        p.workspace_context = None;
                                        if p.clear_memory_grant() {
                                            let turn =
                                                active_dialogue_for(id, &provider, &turn_owners);
                                            cancel_context_turn(
                                                &mut provider,
                                                &mut cognition,
                                                turn,
                                            );
                                        }
                                        memories.invalidate(id);
                                        task_authority.invalidate(id);
                                        Some(state.cancel_recall(&h.id).withdraw(&h).map(
                                            |(n, mut effects)| {
                                                // A previous exact token may have left the bounded cache.
                                                // Reconcile it through a fresh host clearance; the durable
                                                // monotonic retirement record can only re-ack old epochs.
                                                if effects.is_empty() {
                                                    if let Some(token) =
                                                        p.admission.withdrawal_token()
                                                    {
                                                        effects.push(Effect {
                                                            host: h.id.clone(),
                                                            reply: Reply::Revoke {
                                                                token: token.clone(),
                                                            },
                                                        });
                                                    }
                                                }
                                                if let Some(reply) = p.admission.ready(&h, &n) {
                                                    effects.push(Effect {
                                                        host: h.id.clone(),
                                                        reply,
                                                    });
                                                }
                                                (n, effects)
                                            },
                                        ))
                                    }
                                }
                            }
                            Request::ResumeWithdrawal {
                                connection_nonce,
                                intent,
                            } => {
                                match p.admission.resume(&connection_nonce, intent, &h, &state) {
                                    Err(reason) => p.queue(&Reply::OperationError {
                                        operation: "withdrawal_resume".into(),
                                        reason,
                                    })?,
                                    Ok((reply, changed)) => {
                                        if changed {
                                            p.withdrawing = false;
                                            p.geometry = false;
                                            p.focused = false;
                                            p.input = false;
                                            p.selecting = false;
                                            focus.clear(&h.id);
                                            plan_selections.context_changed(id, None);
                                            plan_transfers.context_changed(id, None);
                                            p.context = None;
                                            p.scoped_report_cursor = None;
                                            p.prepared_report_retention = None;
                                            p.prepared_report_release = None;
                                            p.selection = None;
                                            p.workspace_context = None;
                                            p.clear_memory_grant();
                                            memories.invalidate(id);
                                            task_authority.invalidate(id);
                                        }
                                        p.queue(&reply)?;
                                    }
                                }
                                None
                            }
                            Request::Withdraw => {
                                if p.admission.modern() {
                                    p.queue(&Reply::OperationError {
                                        operation: "withdrawal".into(),
                                        reason: "intent_withdrawal_required".into(),
                                    })?;
                                    continue;
                                }
                                p.withdrawing = true;
                                p.geometry = false;
                                p.focused = false;
                                focus.clear(&h.id);
                                if p.clear_memory_grant() {
                                    let turn = active_dialogue_for(id, &provider, &turn_owners);
                                    cancel_context_turn(&mut provider, &mut cognition, turn);
                                }
                                Some(state.withdraw(&h).map(|(n, mut effects)| {
                                    if n.possible_body.as_ref().is_none_or(|t| {
                                        t.host_id != h.id || t.incarnation != h.incarnation
                                    }) {
                                        effects.push(Effect {
                                            host: h.id.clone(),
                                            reply: Reply::WithdrawalAccepted {
                                                host_id: h.id.clone(),
                                                incarnation: h.incarnation,
                                            },
                                        });
                                    }
                                    (n, effects)
                                }))
                            }
                            Request::TaskScopes { after } => {
                                p.queue(&task_authority.scopes(after.as_deref()).unwrap_or_else(
                                    |reason| Reply::OperationError {
                                        operation: "task_scopes".into(),
                                        reason,
                                    },
                                ))?;
                                None
                            }
                            Request::TaskSharePropose {
                                task_id,
                                target_host_id,
                            } => {
                                let p = &peers[&id];
                                let result = peers
                                    .values()
                                    .filter_map(|peer| peer.host.as_ref())
                                    .find(|h| h.id == target_host_id)
                                    .ok_or_else(|| "target_host_not_live".to_owned())
                                    .and_then(|target| {
                                        task_authority.propose(
                                            id,
                                            p.context.as_ref(),
                                            &h,
                                            task_id,
                                            target,
                                        )
                                    });
                                peers.get_mut(&id).unwrap().queue(&result.unwrap_or_else(
                                    |reason| Reply::OperationError {
                                        operation: "task_share".into(),
                                        reason,
                                    },
                                ))?;
                                None
                            }
                            Request::TaskShareApprove { review_id, digest } => {
                                let live = peers
                                    .values()
                                    .filter_map(|peer| peer.host.as_ref())
                                    .map(|h| (h.id.clone(), h.incarnation))
                                    .collect::<Vec<_>>();
                                let p = peers.get_mut(&id).unwrap();
                                p.queue(
                                    &task_authority
                                        .approve(id, p.context.as_ref(), &review_id, &digest, &live)
                                        .unwrap_or_else(|reason| Reply::OperationError {
                                            operation: "task_share".into(),
                                            reason,
                                        }),
                                )?;
                                None
                            }
                            Request::X11LossClaim { window_xid } => {
                                if p.native_x11_loss
                                    && p.native_xid.is_none_or(|first| first == window_xid)
                                {
                                    p.native_xid = Some(window_xid);
                                } else {
                                    p.queue(&Reply::OperationError {
                                        operation: "x11_loss".into(),
                                        reason: "native_x11_loss_claim_not_negotiated_or_changed"
                                            .into(),
                                    })?;
                                }
                                None
                            }
                            Request::Prepared { epoch } => {
                                if !p.geometry {
                                    Some(Err("safe_geometry_required".into()))
                                } else if native_loss.defer_prepared(
                                    id,
                                    epoch,
                                    &state,
                                    Instant::now(),
                                ) {
                                    None
                                } else {
                                    Some(state.prepared(&h, epoch))
                                }
                            }
                            Request::Retired {
                                token,
                                presentation_serial,
                            } => {
                                let transition = state
                                    .retired(&h, &token, presentation_serial)
                                    .or_else(|error| {
                                        if p.admission.modern()
                                            && presentation_serial > 0
                                            && state.retirement_record_covers(&h, &token)
                                        {
                                            Ok((state.clone(), vec![]))
                                        } else {
                                            Err(error)
                                        }
                                    });
                                Some(transition.map(|(n, mut effects)| {
                                    effects.push(Effect {
                                        host: h.id.clone(),
                                        reply: Reply::RetirementAccepted { token },
                                    });
                                    if p.admission.modern() {
                                        if let Some(reply) = p.admission.ready(&h, &n) {
                                            effects.push(Effect {
                                                host: h.id.clone(),
                                                reply,
                                            });
                                        }
                                    } else if p.withdrawing
                                        && n.possible_body.as_ref().is_none_or(|t| {
                                            t.host_id != h.id || t.incarnation != h.incarnation
                                        })
                                    {
                                        effects.push(Effect {
                                            host: h.id.clone(),
                                            reply: Reply::WithdrawalAccepted {
                                                host_id: h.id.clone(),
                                                incarnation: h.incarnation,
                                            },
                                        });
                                    }
                                    (n, effects)
                                }))
                            }
                            Request::Presented { token } => Some(state.presented(&h, &token)),
                            Request::Recall => Some(if state.compositor_only != p.compositor {
                                Err("host_is_anchor_only_in_current_mode".into())
                            } else if p.withdrawing {
                                Err("host_withdrawing".into())
                            } else if !p.admission.admitted {
                                Err("host_not_admitted".into())
                            } else {
                                Ok(state.recall(h))
                            }),
                            Request::Presence { mode } => Some(Ok(state.presence(mode))),
                            Request::Focus { focused } => {
                                if focused && !p.focused {
                                    p.last_activity = now;
                                }
                                p.focused = focused;
                                if focused {
                                    focus.observe(h.id, now)
                                } else {
                                    focus.clear(&h.id)
                                }
                                None
                            }
                            Request::Geometry {
                                revision,
                                viewport,
                                candidates,
                                exclusions,
                            } => {
                                if revision <= p.geometry_revision {
                                    p.queue(&Reply::OperationError {
                                        operation: "geometry".into(),
                                        reason: "stale_geometry".into(),
                                    })?;
                                } else {
                                    let was_safe = p.geometry;
                                    p.geometry_revision = revision;
                                    p.geometry = !matches!(
                                        companion_core::geometry::choose(
                                            viewport,
                                            &candidates,
                                            &exclusions,
                                            (56.0, 32.0),
                                            (16.0, 16.0)
                                        ),
                                        companion_core::geometry::Placement::Hidden
                                    );
                                    if !was_safe
                                        && p.geometry
                                        && state.phase == Phase::Preparing
                                        && state.target.as_ref() == Some(&h)
                                    {
                                        // Metadata may invalidate the candidate between Prepare
                                        // and Prepared. Replay the already committed preparation
                                        // once safe geometry returns; Prepared still checks the
                                        // exact target/epoch and current geometry before revoking.
                                        p.queue(&Reply::Prepare { epoch: state.epoch })?;
                                    }
                                }
                                None
                            }
                            Request::SessionLock { .. } => {
                                p.queue(&Reply::OperationError {
                                    operation: "desktop".into(),
                                    reason: "desktop_observer_required".into(),
                                })?;
                                None
                            }
                            Request::Resume => {
                                p.queue(&Reply::OperationError {
                                    operation: "desktop".into(),
                                    reason: "desktop_observer_required".into(),
                                })?;
                                None
                            }
                            Request::ProfileName { name } => {
                                let mut n = state.clone();
                                n.name = name.clone();
                                n.profile_revision += 1;
                                n.revision += 1;
                                let effects = peers
                                    .values()
                                    .filter_map(|p| p.host.as_ref())
                                    .map(|h| Effect {
                                        host: h.id.clone(),
                                        reply: Reply::ProfileName { name: name.clone() },
                                    })
                                    .collect();
                                Some(Ok((n, effects)))
                            }
                            Request::Comfort { quiet, night } => {
                                cognition.policy_changed();
                                let mut n = state.clone();
                                n.quiet = quiet;
                                n.night = night;
                                n.profile_revision += 1;
                                n.revision += 1;
                                let effective = if night {
                                    "night".into()
                                } else {
                                    n.skin.clone()
                                };
                                let effects = peers
                                    .values()
                                    .filter_map(|p| p.host.as_ref())
                                    .flat_map(|h| {
                                        [
                                            Effect {
                                                host: h.id.clone(),
                                                reply: Reply::Comfort { quiet, night },
                                            },
                                            Effect {
                                                host: h.id.clone(),
                                                reply: Reply::Appearance {
                                                    skin: effective.clone(),
                                                    motion: n.motion.clone(),
                                                },
                                            },
                                        ]
                                    })
                                    .collect();
                                Some(Ok((n, effects)))
                            }
                            Request::Appearance { skin, motion } => {
                                let mut n = state.clone();
                                n.skin = skin.clone();
                                n.night = false;
                                n.motion = motion.clone();
                                n.profile_revision += 1;
                                n.revision += 1;
                                // Choosing a skin exits the temporary night overlay.
                                // Existing windows need the same Comfort state as a
                                // newly registered window. Keep Quiet independent.
                                let mut effects = Vec::new();
                                for h in peers.values().filter_map(|p| p.host.as_ref()) {
                                    if state.night {
                                        effects.push(Effect {
                                            host: h.id.clone(),
                                            reply: Reply::Comfort {
                                                quiet: n.quiet,
                                                night: false,
                                            },
                                        });
                                    }
                                    effects.push(Effect {
                                        host: h.id.clone(),
                                        reply: Reply::Appearance {
                                            skin: skin.clone(),
                                            motion: motion.clone(),
                                        },
                                    });
                                }
                                Some(Ok((n, effects)))
                            }
                            Request::TaskObservation {
                                task_id,
                                context_revision,
                                status,
                            } => {
                                let project = p
                                    .context
                                    .as_ref()
                                    .filter(|c| c.task_id.as_ref() == Some(&task_id))
                                    .and_then(|c| c.project_id.as_deref());
                                if operations.get(&task_id).is_some() {
                                    p.queue(&Reply::OperationError {
                                        operation: "task_observation".into(),
                                        reason: "handoff_requires_bound_receipt".into(),
                                    })?;
                                    continue;
                                } else if let Err(reason) =
                                    task_authority.bind(&h, &task_id, project)
                                {
                                    p.queue(&Reply::OperationError {
                                        operation: "task_observation".into(),
                                        reason,
                                    })?;
                                    continue;
                                }
                                let registered_project =
                                    match task_authority.project_for(&h, &task_id) {
                                        Ok(project) => project,
                                        Err(reason) => {
                                            p.queue(&Reply::OperationError {
                                                operation: "task_observation".into(),
                                                reason,
                                            })?;
                                            continue;
                                        }
                                    };

                                match p.tasks.observe(task_id.clone(), context_revision, status) {
                                    Err(reason) => p.queue(&Reply::OperationError {
                                        operation: "task".into(),
                                        reason: reason.into(),
                                    })?,
                                    Ok(true) => {
                                        p.last_activity = now;
                                        let event = TaskEvent {
                                            task_id: task_id.clone(),
                                            host_id: h.id.clone(),
                                            project_id: registered_project.clone(),
                                            revision: context_revision,
                                            status,
                                            observed_at_ms: unix_millis(),
                                        };
                                        let observed = world.observe(event.clone());
                                        if p.proactivity_controls && observed == Observed::New {
                                            proactivity_dirty = true;
                                        }
                                        let fulfilled = if observed == Observed::New {
                                            goals.update(|b| b.observe(&event)).unwrap_or_default()
                                        } else {
                                            vec![]
                                        };
                                        if !fulfilled.is_empty() {
                                            goals_dirty = true;
                                        }
                                        let trigger = match status {
                                            TaskStatus::Failed => Some(Trigger::TaskFailed),
                                            TaskStatus::NeedsReview => {
                                                Some(Trigger::TaskNeedsReview)
                                            }
                                            TaskStatus::Succeeded => Some(Trigger::TaskSucceeded),
                                            TaskStatus::Running | TaskStatus::Unknown => None,
                                        };
                                        // A fulfilled goal already tells the user locally.
                                        if let Some(trigger) = trigger.filter(|_| {
                                            observed == Observed::New
                                                && fulfilled.is_empty()
                                                && provider.proactivity() != Proactivity::Quiet
                                                && !proactivity
                                                    .suppresses(&task_id, proactivity_now(start))
                                        }) {
                                            if wakes.len() >= 8 {
                                                wakes.pop_front();
                                            }
                                            wakes.push_back(Wakeup {
                                                cause: format!(
                                                    "{}:{}",
                                                    task_ref(&task_id),
                                                    companion_cognition::world::status_str(status)
                                                ),
                                                trigger,
                                                event,
                                                due: now,
                                                first_seen: now,
                                            });
                                        }
                                        if let Err(error) = provider.ledger.record_task_result(
                                            &h,
                                            &task_id,
                                            registered_project.as_deref(),
                                            context_revision,
                                            status,
                                        ) {
                                            p.queue(&Reply::OperationError {
                                                operation: "task_history".into(),
                                                reason: error.to_string(),
                                            })?;
                                        }
                                    }
                                    Ok(false) => {}
                                }
                                None
                            }
                            Request::CognitionProposalApprove {
                                proposal_id,
                                context,
                                digest,
                            } => {
                                let mut approved_repair_origin = None;
                                let prepared_goal_required = prepared_plan_proposal.is_some();
                                let pending = prepared_plan_proposal
                                    .take()
                                    .or_else(|| proposals.get(&proposal_id).cloned());
                                let plan_binding = typed_plan_approval
                                    .as_ref()
                                    .map(|(_, selection)| Ok(Some(selection.clone())))
                                    .unwrap_or_else(|| {
                                        if pending.as_ref().is_some_and(|proposal| {
                                            matches!(
                                                proposal.action,
                                                ProposalAction::Handoff { repair: None, .. }
                                            )
                                        }) {
                                            plan_selections.generic_selection(
                                                id,
                                                &proposal_id,
                                                &context,
                                                &digest,
                                                &plans,
                                                &operations,
                                            )
                                        } else {
                                            Ok(None)
                                        }
                                    });
                                let status = if !p.proposals {
                                    "proposal_not_negotiated".to_owned()
                                } else if state.locked
                                    || (state.desktop_observed && !state.desktop_known)
                                {
                                    "desktop_locked_or_unknown".to_owned()
                                } else if !pending.as_ref().is_some_and(|pp| {
                                    pp.peer == id
                                        && pp.context == context
                                        && pp.digest == digest
                                        && p.context.as_ref() == Some(&context)
                                }) {
                                    "proposal_stale".to_owned()
                                } else if pending.as_ref().is_some_and(|proposal| {
                                    let ProposalAction::Handoff {
                                        repair: Some(stamp),
                                        ..
                                    } = &proposal.action
                                    else {
                                        return false;
                                    };
                                    approved_repair_origin = plans.repair_origin_if_current(
                                        stamp,
                                        &context,
                                        &operations,
                                    );
                                    approved_repair_origin.is_none()
                                }) {
                                    proposals.remove(&proposal_id);
                                    "plan_repair_stale".to_owned()
                                } else if let Err(error) = &plan_binding {
                                    (*error).to_owned()
                                } else {
                                    let pp = pending.expect("checked");
                                    if !matches!(&pp.action, ProposalAction::Handoff { .. }) {
                                        proposals.remove(&proposal_id);
                                    }
                                    feedback
                                        .record(FeedbackEvent::SuggestionAccepted, Instant::now());
                                    match pp.action {
                                        ProposalAction::Watch {
                                            task_id,
                                            project_id,
                                            notify_on,
                                            ttl_ms,
                                            decision_id,
                                        } => {
                                            let baseline = goals::baseline_for(
                                                world
                                                    .latest(&task_id)
                                                    .map(|e| (e.revision, e.status)),
                                            );
                                            match goals.create(NewGoal {
                                                task_id: &task_id,
                                                project_id: project_id.as_deref(),
                                                baseline_revision: baseline,
                                                notify_on,
                                                now_ms: unix_millis(),
                                                ttl_ms,
                                                origin: goals::Origin::ApprovedSuggestion {
                                                    decision_id,
                                                },
                                            }) {
                                                Ok(_) => {
                                                    goals_dirty = true;
                                                    "goal_active".to_owned()
                                                }
                                                Err(e) => e,
                                            }
                                        }
                                        ProposalAction::Handoff {
                                            title,
                                            goal,
                                            decision_id,
                                            ..
                                        } => {
                                            if !p.delegation {
                                                "delegation_not_negotiated".to_owned()
                                            } else {
                                                let binding = operation_log::Binding {
                                                    host_id: h.id.clone(),
                                                    project_id: context.project_id.clone(),
                                                    origin_revision: Some(context.revision),
                                                    prepared_goal_required,
                                                    ..Default::default()
                                                };
                                                let dispatched = match approved_repair_origin {
                                                    Some(origin) => operations
                                                        .dispatch_repair(
                                                            &goal,
                                                            binding,
                                                            &context,
                                                            origin,
                                                            unix_millis(),
                                                        )
                                                        .map(|operation| (operation, goal)),
                                                    None => plans.dispatch_handoff(
                                                        plan_binding
                                                            .clone()
                                                            .expect("validated plan binding"),
                                                        &context,
                                                        (&proposal_id, &digest),
                                                        &goal,
                                                        binding,
                                                        &mut operations,
                                                    ),
                                                };
                                                match dispatched {
                                                    Err(reason) => reason.to_owned(),
                                                    Ok((op, goal)) => {
                                                        proposals.remove(&proposal_id);
                                                        plan_selections.consume(id, &proposal_id);
                                                        feedback.expect_validation(&op);
                                                        // The created task is reported under the
                                                        // operation id; watch it for the user.
                                                        let _ = goals.create(NewGoal {
                                                            task_id: &op,
                                                            project_id: context
                                                                .project_id
                                                                .as_deref(),
                                                            baseline_revision: 0,
                                                            notify_on: vec![
                                                                TaskStatus::NeedsReview,
                                                                TaskStatus::Failed,
                                                                TaskStatus::Succeeded,
                                                            ],
                                                            now_ms: unix_millis(),
                                                            ttl_ms: goals::MAX_TTL_MS,
                                                            origin:
                                                                goals::Origin::ApprovedSuggestion {
                                                                    decision_id,
                                                                },
                                                        });
                                                        goals_dirty = true;
                                                        if handoff_titles.len() >= 64 {
                                                            handoff_titles.clear();
                                                        }
                                                        handoff_titles
                                                            .insert(op.clone(), title.clone());
                                                        p.queue(&Reply::AgentHandoff {
                                                            handoff: AgentHandoff {
                                                                operation_id: op,
                                                                context: context.clone(),
                                                                title,
                                                                goal,
                                                            },
                                                        })?;
                                                        "handoff_sent".to_owned()
                                                    }
                                                }
                                            }
                                        }
                                        ProposalAction::Remember {
                                            review_id,
                                            store_digest,
                                            procedure_source,
                                        } => {
                                            if procedure_source.as_ref().is_some_and(|source| {
                                                retained_report_context(p, &h, &context).is_err()
                                                    || !p.plan_report_procedure_supported
                                                    || plan_reports
                                                        .verify_procedure_source(
                                                            &plans,
                                                            &context,
                                                            &source.plan_id,
                                                            &source.report_digest,
                                                            source.grant,
                                                        )
                                                        .is_err()
                                            }) {
                                                memories.cancel_candidate(id, review_id);
                                                "plan_report_procedure_stale".to_owned()
                                            } else {
                                                match memories.approve_candidate(
                                                    id,
                                                    &context,
                                                    review_id,
                                                    &store_digest,
                                                    unix_millis(),
                                                ) {
                                                    Ok(()) => "remembered".to_owned(),
                                                    Err(e) => e,
                                                }
                                            }
                                        }
                                    }
                                };
                                if let Some((selection_id, _)) = typed_plan_approval.take() {
                                    p.queue(&Reply::PlanApprovalResult {
                                        context,
                                        selection_id,
                                        proposal_id: Some(proposal_id),
                                        status,
                                    })?;
                                } else {
                                    p.queue(&Reply::CognitionProposalResult {
                                        proposal_id: Some(proposal_id),
                                        status,
                                    })?;
                                }
                                None
                            }
                            Request::CognitionProposalDecline { proposal_id } => {
                                let status = if !p.proposals {
                                    "proposal_not_negotiated"
                                } else if let Some(pp) = proposals
                                    .get(&proposal_id)
                                    .is_some_and(|pp| pp.peer == id)
                                    .then(|| proposals.remove(&proposal_id))
                                    .flatten()
                                {
                                    feedback
                                        .record(FeedbackEvent::SuggestionDeclined, Instant::now());
                                    plan_selections.consume(id, &proposal_id);
                                    if let ProposalAction::Remember { review_id, .. } = pp.action {
                                        memories.cancel_candidate(id, review_id);
                                    }
                                    "declined"
                                } else {
                                    "proposal_stale"
                                };
                                p.queue(&Reply::CognitionProposalResult {
                                    proposal_id: Some(proposal_id),
                                    status: status.into(),
                                })?;
                                None
                            }
                            Request::WatchTask { context }
                            | Request::WatchTaskReviewed { context, .. } => {
                                let status = if !p.proposals {
                                    "proposal_not_negotiated".to_owned()
                                } else if state.locked
                                    || (state.desktop_observed && !state.desktop_known)
                                {
                                    "desktop_locked_or_unknown".to_owned()
                                } else if p.context.as_ref() != Some(&context) {
                                    "stale_context".to_owned()
                                } else if let Some(task_id) = context.task_id.as_deref() {
                                    match task_authority
                                        .bind(&h, task_id, context.project_id.as_deref())
                                        .and_then(|_| task_authority.project_for(&h, task_id))
                                    {
                                        Err(reason) => reason,
                                        Ok(project) => {
                                            let baseline = goals::baseline_for(
                                                world
                                                    .latest(task_id)
                                                    .map(|e| (e.revision, e.status)),
                                            );
                                            match goals.create(NewGoal {
                                                task_id,
                                                project_id: project.as_deref(),
                                                baseline_revision: baseline,
                                                notify_on: goals::default_notify_on(),
                                                now_ms: unix_millis(),
                                                ttl_ms: goals::DEFAULT_TTL_MS,
                                                origin: goals::Origin::Explicit,
                                            }) {
                                                Ok(_) => {
                                                    goals_dirty = true;
                                                    "goal_active".to_owned()
                                                }
                                                Err(e) => e,
                                            }
                                        }
                                    }
                                } else {
                                    "no_current_task".to_owned()
                                };
                                p.queue(&goal_action_reply(goal_receipt, status))?;
                                None
                            }
                            Request::GoalCancel { goal_id }
                            | Request::GoalCancelReviewed { goal_id, .. } => {
                                let visible = p.context.as_ref().is_some_and(|c| {
                                    goals
                                        .book()
                                        .and_then(|b| b.get(&goal_id))
                                        .is_some_and(|g| goal_visible(g, c))
                                });
                                let status = if !p.proposals {
                                    "proposal_not_negotiated".to_owned()
                                } else if !visible {
                                    "goal_not_visible".to_owned()
                                } else {
                                    match goals.update(|b| b.cancel(&goal_id)) {
                                        Ok(true) => {
                                            goals_dirty = true;
                                            "goal_cancelled".to_owned()
                                        }
                                        Ok(false) => "goal_not_active".to_owned(),
                                        Err(e) => e.to_owned(),
                                    }
                                };
                                p.queue(&goal_action_reply(goal_receipt, status))?;
                                None
                            }
                            Request::GoalList { context } => {
                                if !p.proposals || p.context.as_ref() != Some(&context) {
                                    p.queue(&Reply::CognitionProposalResult {
                                        proposal_id: None,
                                        status: if p.proposals {
                                            "stale_context"
                                        } else {
                                            "proposal_not_negotiated"
                                        }
                                        .into(),
                                    })?;
                                } else {
                                    p.queue(&Reply::Goals {
                                        goals: goals
                                            .book()
                                            .map(|b| goal_views(b, &context))
                                            .unwrap_or_default(),
                                        context,
                                    })?;
                                }
                                None
                            }
                            Request::PlanCreate { context, plan_json } => {
                                let result = if !p.proposals || !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if p.context.as_ref() != Some(&context)
                                    || context.host_id != h.id
                                {
                                    Err("stale_context")
                                } else if state.locked
                                    || (state.desktop_observed && !state.desktop_known)
                                {
                                    Err("desktop_locked_or_unknown")
                                } else {
                                    plans.create(&context, &plan_json)
                                };
                                p.queue(&Reply::PlanResult {
                                    plan_id: result.as_ref().ok().cloned(),
                                    status: result
                                        .map(|_| "plan_saved")
                                        .unwrap_or_else(|error| error)
                                        .into(),
                                })?;
                                None
                            }
                            Request::PlanCatalog { context } => {
                                let result = if !p.proposals || !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if p.context.as_ref() != Some(&context)
                                    || context.host_id != h.id
                                {
                                    Err("stale_context")
                                } else {
                                    plans.catalog(&context, &operations)
                                };
                                match result {
                                    Ok(plans) => p.queue(&Reply::PlanCatalog { context, plans })?,
                                    Err(status) => p.queue(&Reply::PlanCatalogResult {
                                        context,
                                        status: status.into(),
                                    })?,
                                }
                                None
                            }
                            Request::PlanRead { context, plan_id }
                            | Request::PlanReview { context, plan_id } => {
                                let result = if !p.proposals || !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if p.context.as_ref() != Some(&context)
                                    || context.host_id != h.id
                                {
                                    Err("stale_context")
                                } else {
                                    plans.view(&plan_id, &context, &operations)
                                };
                                match result {
                                    Ok((plan_json, mut nodes)) => {
                                        let evidence_digest = detailed_plan_review.then(|| {
                                            plan_runtime::evidence_digest(
                                                &plan_id,
                                                &context,
                                                &plan_json,
                                                &nodes,
                                                plans
                                                    .control_revision(&plan_id, &context)
                                                    .expect("validated plan control"),
                                            )
                                        });
                                        nodes.iter_mut().for_each(|node| node.proof = None);
                                        let retirement_digest = plans
                                            .retirement_digest(&plan_id, &context, &operations)
                                            .ok();
                                        p.queue(&Reply::PlanView {
                                            plan_id,
                                            context,
                                            plan_json,
                                            nodes,
                                            evidence_digest,
                                            retirement_digest,
                                        })?;
                                    }
                                    Err(error) => p.queue(&Reply::PlanResult {
                                        plan_id: Some(plan_id),
                                        status: error.into(),
                                    })?,
                                }
                                None
                            }
                            Request::PlanReportSeal {
                                context,
                                plan_id,
                                evidence_digest,
                            } => {
                                let status = report_retention_context(p, &h, &context)
                                    .and_then(|()| {
                                        if state.locked
                                            || (state.desktop_observed && !state.desktop_known)
                                        {
                                            return Err("desktop_locked_or_unknown");
                                        }
                                        plan_reports.seal(
                                            &plans,
                                            &operations,
                                            &plan_id,
                                            &context,
                                            &evidence_digest,
                                        )
                                    })
                                    .map(|()| "plan_report_sealed")
                                    .unwrap_or_else(|error| error);
                                p.queue(&plan_report_action_result(
                                    context,
                                    plan_id,
                                    PlanReportAction::Seal,
                                    status,
                                ))?;
                                None
                            }
                            Request::PlanReportRetentionPreview { context, plan_id } => {
                                let result =
                                    report_retention_context(p, &h, &context).and_then(|()| {
                                        p.prepared_report_retention = None;
                                        plan_reports.prepare_report_retention(
                                            &plans,
                                            &operations,
                                            &plan_id,
                                            &context,
                                        )
                                    });
                                let reply = match result {
                                    Ok(preview) => {
                                        p.prepared_report_retention =
                                            Some(PreparedReportApproval {
                                                context: context.clone(),
                                                plan_id: plan_id.clone(),
                                                digest: preview.retention_digest.clone(),
                                            });
                                        Reply::PlanReportRetentionReview {
                                            plan_id,
                                            context,
                                            retirement_digest: preview.retirement_digest,
                                            report_digest: preview.report_digest,
                                            retention_digest: preview.retention_digest,
                                        }
                                    }
                                    Err(status) => plan_report_action_result(
                                        context,
                                        plan_id,
                                        PlanReportAction::PreviewRetention,
                                        status,
                                    ),
                                };
                                p.queue(&reply)?;
                                None
                            }
                            Request::PlanRetireRetainingReport {
                                context,
                                plan_id,
                                retention_digest,
                            } => {
                                let result =
                                    report_retention_context(p, &h, &context).and_then(|()| {
                                        if state.locked
                                            || (state.desktop_observed && !state.desktop_known)
                                        {
                                            return Err("desktop_locked_or_unknown");
                                        }
                                        if p.prepared_report_retention
                                            .take_if(|prepared| {
                                                prepared.plan_id == plan_id
                                                    && prepared.context == context
                                                    && prepared.digest == retention_digest
                                            })
                                            .is_none()
                                        {
                                            return Err("plan_report_retention_not_prepared");
                                        }
                                        commit_report_retention(
                                            &plan_reports,
                                            &mut plans,
                                            &mut operations,
                                            &plan_id,
                                            &context,
                                            &retention_digest,
                                        )
                                    });
                                if result.is_ok() {
                                    plan_transfers.invalidate_plan(&plan_id);
                                    cancel_plan_selections(
                                        &plan_id,
                                        &mut plan_selections,
                                        &mut proposals,
                                    );
                                }
                                let status = result
                                    .map(|()| "plan_retired_report_retained")
                                    .unwrap_or_else(|error| error);
                                p.queue(&plan_report_action_result(
                                    context,
                                    plan_id,
                                    PlanReportAction::RetireRetaining,
                                    status,
                                ))?;
                                None
                            }
                            Request::PlanReportCatalog {
                                context,
                                offset,
                                catalog_digest,
                            } => {
                                let reply = if !p.retained_plan_reports_supported {
                                    Reply::PlanResult {
                                        plan_id: None,
                                        status: "operator_plan_report_only".into(),
                                    }
                                } else {
                                    let result =
                                        retained_report_context(p, &h, &context).and_then(|()| {
                                            plan_reports.retained_catalog_page(
                                                &plans,
                                                context.clone(),
                                                offset,
                                                catalog_digest.as_deref(),
                                            )
                                        });
                                    result.unwrap_or_else(|status| Reply::PlanReportResult {
                                        context,
                                        plan_id: None,
                                        offset,
                                        status: status.into(),
                                    })
                                };
                                p.queue(&reply)?;
                                None
                            }
                            Request::PlanReportProcedureReview {
                                context,
                                plan_id,
                                report_digest,
                            } => {
                                let result = (|| {
                                    if !p.plan_report_procedure_supported {
                                        return Err("plan_report_procedure_not_negotiated".into());
                                    }
                                    retained_report_context(p, &h, &context)?;
                                    if state.locked
                                        || (state.desktop_observed && !state.desktop_known)
                                    {
                                        return Err("desktop_locked_or_unknown".into());
                                    }
                                    if proposals.len() >= 32 {
                                        return Err("proposal_limit".into());
                                    }
                                    let draft = plan_reports.retained_procedure(
                                        &plans,
                                        &context,
                                        &plan_id,
                                        &report_digest,
                                    )?;
                                    let source = RetainedProcedureSource {
                                        plan_id: plan_id.clone(),
                                        report_digest,
                                        grant: draft.grant,
                                    };
                                    report_procedure_proposal(
                                        id,
                                        &context,
                                        draft.text,
                                        source,
                                        &mut memories,
                                        &mut proposal_seq,
                                    )
                                })();
                                let status = match result {
                                    Ok((proposal, pending)) => {
                                        let proposal_id = proposal.proposal_id.clone();
                                        p.queue(&Reply::CognitionProposal { proposal })?;
                                        proposals.insert(proposal_id, pending);
                                        "plan_report_procedure_reviewed".into()
                                    }
                                    Err(status) => status,
                                };
                                p.queue(&Reply::PlanResult {
                                    plan_id: Some(plan_id),
                                    status,
                                })?;
                                None
                            }
                            Request::PlanReportReleasePreview { context, plan_id } => {
                                let result =
                                    report_release_context(p, &h, &context).and_then(|()| {
                                        p.prepared_report_release = None;
                                        plans.review_report_release(&plan_id, &context)
                                    });
                                let reply = match result {
                                    Ok(review) => {
                                        p.prepared_report_release = Some(PreparedReportApproval {
                                            context: context.clone(),
                                            plan_id: plan_id.clone(),
                                            digest: review.release_digest.clone(),
                                        });
                                        Reply::PlanReportReleaseReview {
                                            context,
                                            plan_id,
                                            report_digest: review.report_digest,
                                            release_digest: review.release_digest,
                                        }
                                    }
                                    Err(status) => report_release_result(
                                        context,
                                        plan_id,
                                        PlanReportReleaseAction::Preview,
                                        status,
                                    ),
                                };
                                p.queue(&reply)?;
                                None
                            }
                            Request::PlanReportRelease {
                                context,
                                plan_id,
                                release_digest,
                            } => {
                                let result =
                                    report_release_context(p, &h, &context).and_then(|()| {
                                        if state.locked
                                            || (state.desktop_observed && !state.desktop_known)
                                        {
                                            return Err("desktop_locked_or_unknown");
                                        }
                                        if p.prepared_report_release
                                            .take_if(|prepared| {
                                                prepared.context == context
                                                    && prepared.plan_id == plan_id
                                                    && prepared.digest == release_digest
                                            })
                                            .is_none()
                                        {
                                            return Err("plan_report_release_not_prepared");
                                        }
                                        plans.release_retained_report(
                                            &plan_id,
                                            &context,
                                            &release_digest,
                                        )
                                    });
                                let status = match result {
                                    Ok(report_digest) => {
                                        report_releases.push((
                                            context.clone(),
                                            plan_id.clone(),
                                            report_digest,
                                        ));
                                        "plan_report_access_released"
                                    }
                                    Err(status) => status,
                                };
                                p.queue(&report_release_result(
                                    context,
                                    plan_id,
                                    PlanReportReleaseAction::Release,
                                    status,
                                ))?;
                                None
                            }
                            Request::PlanReportRead {
                                context,
                                plan_id,
                                offset,
                                report_digest,
                            } => {
                                let reply = if !p.retained_plan_reports_supported {
                                    Reply::PlanResult {
                                        plan_id: Some(plan_id),
                                        status: "operator_plan_report_only".into(),
                                    }
                                } else {
                                    let result =
                                        retained_report_context(p, &h, &context).and_then(|()| {
                                            plan_reports.read_retained_page(
                                                plan_id.clone(),
                                                context.clone(),
                                                offset,
                                                report_digest.as_deref(),
                                                &plans,
                                                &mut p.scoped_report_cursor,
                                            )
                                        });
                                    result.unwrap_or_else(|status| Reply::PlanReportResult {
                                        context,
                                        plan_id: Some(plan_id),
                                        offset,
                                        status: status.into(),
                                    })
                                };
                                p.queue(&reply)?;
                                None
                            }
                            Request::PlanRepairPropose {
                                context,
                                plan_id,
                                node_id,
                                evidence_digest,
                            }
                            | Request::PlanRepairProposeReviewed {
                                context,
                                plan_id,
                                node_id,
                                evidence_digest,
                                ..
                            } => {
                                let result = (|| {
                                    if !p.proposals || !p.delegation {
                                        return Err("delegation_not_negotiated");
                                    }
                                    if !p.plan_repair_supported {
                                        return Err("plan_repair_not_negotiated");
                                    }
                                    match (
                                        p.plan_repair_evidence_supported,
                                        &reviewed_repair_digest,
                                    ) {
                                        (true, None) => {
                                            return Err("plan_repair_evidence_required");
                                        }
                                        (false, Some(_)) => {
                                            return Err("plan_repair_evidence_not_negotiated");
                                        }
                                        _ => {}
                                    }
                                    if p.context.as_ref() != Some(&context)
                                        || context.host_id != h.id
                                    {
                                        return Err("stale_context");
                                    }
                                    if state.locked
                                        || (state.desktop_observed && !state.desktop_known)
                                    {
                                        return Err("desktop_locked_or_unknown");
                                    }
                                    if proposals.len() >= 32 {
                                        return Err("proposal_limit");
                                    }
                                    let preview = plans
                                        .repair_preview(&plan_id, &node_id, &context, &operations)
                                        .map_err(|error| {
                                            if reviewed_repair_digest.is_some()
                                                && error == "plan_repair_unavailable"
                                            {
                                                "plan_repair_stale"
                                            } else {
                                                error
                                            }
                                        })?;
                                    if preview.plan_digest != evidence_digest {
                                        return Err("plan_evidence_stale");
                                    }
                                    if reviewed_repair_digest
                                        .as_deref()
                                        .is_some_and(|digest| digest != preview.stamp.digest())
                                    {
                                        return Err("plan_repair_stale");
                                    }
                                    repair_proposal(id, &context, preview)
                                })();
                                let status = match result {
                                    Ok((proposal, pending)) => {
                                        let proposal_id = proposal.proposal_id.clone();
                                        p.queue(&Reply::CognitionProposal { proposal })?;
                                        proposals.insert(proposal_id, pending);
                                        "plan_repair_proposed"
                                    }
                                    Err(error) => error,
                                };
                                p.queue(&Reply::PlanResult {
                                    plan_id: Some(plan_id),
                                    status: status.into(),
                                })?;
                                None
                            }
                            Request::PlanProofRead {
                                context,
                                plan_id,
                                digest,
                                offset,
                            } => {
                                let result = if !p.proposals || !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if p.context.as_ref() != Some(&context)
                                    || context.host_id != h.id
                                {
                                    Err("stale_context")
                                } else {
                                    plans.proof_page(
                                        &plan_id,
                                        &context,
                                        &digest,
                                        offset,
                                        &operations,
                                    )
                                };
                                match result {
                                    Ok((nodes, next_offset)) => {
                                        let prepared_goal_checks =
                                            p.plan_prepared_goal_evidence_supported.then(|| {
                                                plan_runtime::Store::prepared_goal_checks(
                                                    &nodes,
                                                    &operations,
                                                )
                                            });
                                        p.queue(&Reply::PlanProofPage {
                                            plan_id,
                                            context,
                                            digest,
                                            offset,
                                            nodes,
                                            prepared_goal_checks,
                                            next_offset,
                                        })?
                                    }
                                    Err(error) => p.queue(&Reply::PlanResult {
                                        plan_id: Some(plan_id),
                                        status: error.into(),
                                    })?,
                                }
                                None
                            }
                            Request::PlanRepairProofRead {
                                context,
                                plan_id,
                                digest,
                                offset,
                                repair_snapshot,
                            } => {
                                let result = if !p.proposals || !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if !p.plan_repair_evidence_supported {
                                    Err("plan_repair_evidence_not_negotiated")
                                } else if p.context.as_ref() != Some(&context)
                                    || context.host_id != h.id
                                {
                                    Err("stale_context")
                                } else if state.locked
                                    || (state.desktop_observed && !state.desktop_known)
                                {
                                    Err("desktop_locked_or_unknown")
                                } else {
                                    plans.repair_proof_page(
                                        &plan_id,
                                        &context,
                                        &digest,
                                        offset,
                                        repair_snapshot.as_deref(),
                                        &operations,
                                    )
                                };
                                match result {
                                    Ok(page) => {
                                        let prepared_goal_checks =
                                            p.plan_prepared_goal_evidence_supported.then(|| {
                                                plan_runtime::Store::prepared_goal_checks(
                                                    &page.nodes,
                                                    &operations,
                                                )
                                            });
                                        p.queue(&Reply::PlanRepairProofPage {
                                            plan_id,
                                            context,
                                            digest,
                                            offset,
                                            nodes: page.nodes,
                                            next_offset: page.next_offset,
                                            repair_snapshot: page.repair_snapshot,
                                            repair_failures: page.repair_failures,
                                            prepared_goal_checks,
                                        })?;
                                    }
                                    Err(error) => p.queue(&Reply::PlanResult {
                                        plan_id: Some(plan_id),
                                        status: error.into(),
                                    })?,
                                }
                                None
                            }
                            Request::PlanRetire {
                                context,
                                plan_id,
                                digest,
                            } => {
                                let result = if !p.proposals || !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if p.context.as_ref() != Some(&context)
                                    || context.host_id != h.id
                                {
                                    Err("stale_context")
                                } else if state.locked
                                    || (state.desktop_observed && !state.desktop_known)
                                {
                                    Err("desktop_locked_or_unknown")
                                } else {
                                    plans.retire(&plan_id, &context, &digest, &mut operations)
                                };
                                if result.is_ok() {
                                    plan_transfers.invalidate_plan(&plan_id);
                                    cancel_plan_selections(
                                        &plan_id,
                                        &mut plan_selections,
                                        &mut proposals,
                                    );
                                }
                                p.queue(&Reply::PlanResult {
                                    plan_id: Some(plan_id),
                                    status: result
                                        .map(|_| "plan_retired")
                                        .unwrap_or_else(|error| error)
                                        .into(),
                                })?;
                                None
                            }
                            Request::PlanReportRecoveryExport {
                                request_id,
                                context,
                                plan_id,
                                report_digest,
                                catalog_digest,
                            } => {
                                let result = report_recovery_context(p, &h, &context, &state)
                                    .and_then(|()| {
                                        plans.export_report_recovery_code(
                                            &plan_id,
                                            &context,
                                            &report_digest,
                                            &catalog_digest,
                                        )
                                    });
                                let reply = match result {
                                    Ok(code) => {
                                        p.prepared_report_release = None;
                                        Reply::PlanReportRecoveryOffer {
                                            request_id,
                                            context,
                                            plan_id,
                                            report_digest,
                                            code,
                                        }
                                    }
                                    Err(status) => Reply::PlanReportRecoveryResult {
                                        request_id,
                                        context,
                                        plan_id: Some(plan_id),
                                        action: PlanReportRecoveryAction::Export,
                                        status: status.into(),
                                    },
                                };
                                p.queue(&reply)?;
                                None
                            }
                            Request::PlanReportRecoveryCancel {
                                request_id,
                                context,
                                plan_id,
                                report_digest,
                                catalog_digest,
                            } => {
                                let result = report_recovery_context(p, &h, &context, &state)
                                    .and_then(|()| {
                                        plans.cancel_report_recovery_code(
                                            &plan_id,
                                            &context,
                                            &report_digest,
                                            &catalog_digest,
                                        )
                                    });
                                if result.is_ok() {
                                    p.prepared_report_release = None;
                                }
                                p.queue(&Reply::PlanReportRecoveryResult {
                                    request_id,
                                    context,
                                    plan_id: Some(plan_id),
                                    action: PlanReportRecoveryAction::Cancel,
                                    status: result
                                        .map(|()| "report_recovery_cancelled")
                                        .unwrap_or_else(|error| error)
                                        .into(),
                                })?;
                                None
                            }
                            Request::PlanReportRecoveryClaim {
                                request_id,
                                context,
                                code,
                            } => {
                                let result = report_recovery_context(p, &h, &context, &state)
                                    .and_then(|()| {
                                        plans.claim_report_recovery_code(&context, &code, |owner| {
                                            connected_recovery_owners
                                                .as_ref()
                                                .is_none_or(|hosts| hosts.contains(owner))
                                        })
                                    });
                                let (plan_id, status) = match result {
                                    Ok(plan_id) => (Some(plan_id), "report_access_recovered"),
                                    Err(status) => (None, status),
                                };
                                p.queue(&Reply::PlanReportRecoveryResult {
                                    request_id,
                                    context,
                                    plan_id,
                                    action: PlanReportRecoveryAction::Claim,
                                    status: status.into(),
                                })?;
                                None
                            }
                            Request::PlanRecoveryExport {
                                context,
                                plan_id,
                                evidence_digest,
                                request_id,
                            } => {
                                let result = plan_recovery_context(p, &h, &context, &state)
                                    .and_then(|()| {
                                        plans.export_recovery_code(
                                            &plan_id,
                                            &context,
                                            &evidence_digest,
                                            &operations,
                                        )
                                    });
                                let reply = match result {
                                    Ok(code) => Reply::PlanRecoveryOffer {
                                        context,
                                        plan_id,
                                        code,
                                        request_id,
                                    },
                                    Err(status) => Reply::PlanRecoveryResult {
                                        context,
                                        plan_id: Some(plan_id),
                                        action: PlanRecoveryAction::Export,
                                        request_id,
                                        status: status.into(),
                                    },
                                };
                                p.queue(&reply)?;
                                None
                            }
                            Request::PlanRecoveryCancel {
                                context,
                                plan_id,
                                evidence_digest,
                                request_id,
                            } => {
                                let result = plan_recovery_context(p, &h, &context, &state)
                                    .and_then(|()| {
                                        plans.cancel_recovery_code(
                                            &plan_id,
                                            &context,
                                            &evidence_digest,
                                            &operations,
                                        )
                                    });
                                p.queue(&Reply::PlanRecoveryResult {
                                    context,
                                    plan_id: Some(plan_id),
                                    action: PlanRecoveryAction::Cancel,
                                    request_id,
                                    status: result
                                        .map(|()| "plan_recovery_cancelled")
                                        .unwrap_or_else(|error| error)
                                        .into(),
                                })?;
                                None
                            }
                            Request::PlanRecoveryClaim {
                                context,
                                code,
                                request_id,
                            } => {
                                let result = plan_recovery_context(p, &h, &context, &state)
                                    .and_then(|()| {
                                        plans.claim_recovery_code(
                                            &context,
                                            &code,
                                            |owner| {
                                                connected_recovery_owners
                                                    .as_ref()
                                                    .is_none_or(|hosts| hosts.contains(owner))
                                            },
                                            &operations,
                                        )
                                    });
                                let (plan_id, status) = match result {
                                    Ok(plan_id) => {
                                        plan_transfers.invalidate_plan(&plan_id);
                                        plan_selections.transferred(&plan_id);
                                        (Some(plan_id), "plan_recovered")
                                    }
                                    Err(status) => (None, status),
                                };
                                p.queue(&Reply::PlanRecoveryResult {
                                    context,
                                    plan_id,
                                    action: PlanRecoveryAction::Claim,
                                    request_id,
                                    status: status.into(),
                                })?;
                                None
                            }
                            Request::PlanTransferExport {
                                context,
                                plan_id,
                                evidence_digest,
                                receiver,
                            } => {
                                let p = &peers[&id];
                                let result = (|| {
                                    if !p.proposals || !p.delegation {
                                        return Err("delegation_not_negotiated");
                                    }
                                    if p.context.as_ref() != Some(&context)
                                        || context.host_id != h.id
                                    {
                                        return Err("stale_context");
                                    }
                                    if state.locked
                                        || (state.desktop_observed && !state.desktop_known)
                                    {
                                        return Err("desktop_locked_or_unknown");
                                    }
                                    let source = p
                                        .transfer_participant(id, &dead, &task_authority)
                                        .ok_or("plan_transfer_source_unavailable")?;
                                    let receiver_peer = peers
                                        .iter()
                                        .find(|(_, peer)| peer.context.as_ref() == Some(&receiver))
                                        .and_then(|(&key, peer)| {
                                            peer.transfer_participant(key, &dead, &task_authority)
                                        })
                                        .ok_or("plan_transfer_receiver_unavailable")?;
                                    if context.project_id.is_none()
                                        || context.project_id != receiver.project_id
                                    {
                                        return Err("plan_transfer_project_mismatch");
                                    }
                                    let revision = plans.control_revision(&plan_id, &context)?;
                                    let (graph, nodes) =
                                        plans.view(&plan_id, &context, &operations)?;
                                    if plan_runtime::evidence_digest(
                                        &plan_id, &context, &graph, &nodes, revision,
                                    ) != evidence_digest
                                    {
                                        return Err("plan_evidence_stale");
                                    }
                                    plan_transfers.issue(
                                        source,
                                        receiver_peer,
                                        plan_id.clone(),
                                        evidence_digest,
                                        revision,
                                        Instant::now(),
                                    )
                                })();
                                peers
                                    .get_mut(&id)
                                    .unwrap()
                                    .queue(&Reply::PlanTransferOffer {
                                        context,
                                        plan_id,
                                        receiver,
                                        code: result.as_ref().ok().cloned(),
                                        expires_in_ms: if result.is_ok() {
                                            plan_transfer::LIFETIME_MS
                                        } else {
                                            0
                                        },
                                        status: result
                                            .map(|_| "plan_transfer_offered")
                                            .unwrap_or_else(|error| error)
                                            .into(),
                                    })?;
                                None
                            }
                            Request::PlanTransferClaim { context, code } => {
                                let mut claimed = None;
                                let p = &peers[&id];
                                let result = (|| {
                                    if !p.proposals || !p.delegation {
                                        return Err("delegation_not_negotiated");
                                    }
                                    if p.context.as_ref() != Some(&context)
                                        || context.host_id != h.id
                                    {
                                        return Err("stale_context");
                                    }
                                    if state.locked
                                        || (state.desktop_observed && !state.desktop_known)
                                    {
                                        return Err("desktop_locked_or_unknown");
                                    }
                                    let offer = plan_transfers
                                        .get(&code, Instant::now())
                                        .cloned()
                                        .ok_or("plan_transfer_unavailable")?;
                                    let actual_receiver = p
                                        .transfer_participant(id, &dead, &task_authority)
                                        .ok_or("plan_transfer_receiver_unavailable")?;
                                    if actual_receiver != offer.receiver {
                                        return Err("plan_transfer_receiver_mismatch");
                                    }
                                    if peers
                                        .get(&offer.source.peer)
                                        .and_then(|peer| {
                                            peer.transfer_participant(
                                                offer.source.peer,
                                                &dead,
                                                &task_authority,
                                            )
                                        })
                                        .as_ref()
                                        != Some(&offer.source)
                                    {
                                        return Err("plan_transfer_source_unavailable");
                                    }
                                    plans.transfer_control(
                                        &offer.plan_id,
                                        &offer.source.context,
                                        &context,
                                        offer.control_revision,
                                        &offer.evidence_digest,
                                        &operations,
                                    )?;
                                    plan_transfers.consume(&code);
                                    plan_selections.transferred(&offer.plan_id);
                                    transferred_pushes.push((
                                        offer.source.peer,
                                        Reply::PlanControlTransferred {
                                            context: offer.source.context,
                                            plan_id: offer.plan_id.clone(),
                                            receiver: context.clone(),
                                        },
                                    ));
                                    claimed = Some(offer.plan_id);
                                    Ok(())
                                })();
                                peers
                                    .get_mut(&id)
                                    .unwrap()
                                    .queue(&Reply::PlanTransferResult {
                                        context,
                                        code,
                                        plan_id: claimed,
                                        status: result
                                            .map(|_| "plan_transfer_claimed")
                                            .unwrap_or_else(|error| error)
                                            .into(),
                                    })?;
                                None
                            }
                            Request::PlanSelectReviewed { .. } => {
                                let authorized = if !p.proposals || !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if let Request::PlanSelectReviewed { context, .. } = &body {
                                    if p.context.as_ref() != Some(context)
                                        || context.host_id != h.id
                                    {
                                        Err("stale_context")
                                    } else if state.locked
                                        || (state.desktop_observed && !state.desktop_known)
                                    {
                                        Err("desktop_locked_or_unknown")
                                    } else {
                                        Ok(())
                                    }
                                } else {
                                    unreachable!()
                                };
                                let reply = plan_selections.select_reviewed(
                                    id,
                                    &body,
                                    authorized,
                                    &proposals,
                                    &plans,
                                    &operations,
                                );
                                p.queue(&reply)?;
                                None
                            }
                            Request::PlanPrepareNode { ref context, .. } => {
                                let authorized = if !p.proposals || !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if !p.plan_node_preparation_supported {
                                    Err("plan_node_preparation_not_negotiated")
                                } else if p.context.as_ref() != Some(context)
                                    || context.host_id != h.id
                                {
                                    Err("stale_context")
                                } else if state.locked
                                    || (state.desktop_observed && !state.desktop_known)
                                {
                                    Err("desktop_locked_or_unknown")
                                } else {
                                    Ok(())
                                };
                                let reply = plan_selections.prepare_node(
                                    id,
                                    &body,
                                    authorized,
                                    &plans,
                                    &operations,
                                );
                                p.queue(&reply)?;
                                None
                            }
                            Request::PlanApproveSelected { .. } => {
                                unreachable!("typed approval normalized before dispatch")
                            }
                            Request::PlanSelect {
                                context,
                                plan_id,
                                node_id,
                                proposal_id,
                                digest,
                            } => {
                                let selection = plan_runtime::Selection {
                                    plan_id: plan_id.clone(),
                                    node_id,
                                    context: context.clone(),
                                    proposal_id: proposal_id.clone(),
                                    digest: digest.clone(),
                                };
                                let result = if !p.proposals || !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if p.context.as_ref() != Some(&context)
                                    || context.host_id != h.id
                                {
                                    Err("stale_context")
                                } else if state.locked
                                    || (state.desktop_observed && !state.desktop_known)
                                {
                                    Err("desktop_locked_or_unknown")
                                } else if !proposals.get(&proposal_id).is_some_and(|proposal| {
                                    proposal.peer == id
                                        && proposal.context == context
                                        && proposal.digest == digest
                                        && matches!(
                                            proposal.action,
                                            ProposalAction::Handoff { repair: None, .. }
                                        )
                                }) {
                                    Err("proposal_stale")
                                } else {
                                    plans.select(&selection, &operations)
                                };
                                let status = match result {
                                    Ok(()) => match plan_selections.select_legacy(id, selection) {
                                        Ok(()) => "plan_node_selected",
                                        Err(error) => error,
                                    },
                                    Err(error) => error,
                                };
                                p.queue(&Reply::PlanResult {
                                    plan_id: Some(plan_id),
                                    status: status.into(),
                                })?;
                                None
                            }
                            Request::AgentHandoffReceipt {
                                operation_id,
                                outcome,
                            } => {
                                use companion_cognition::operation::{Receipt, State as Op};
                                let (to, created, receipt) = match &outcome {
                                    HandoffOutcome::ComposerOpened => (Op::Dispatched, None, None),
                                    HandoffOutcome::ComposerClosed => (Op::Cancelled, None, None),
                                    HandoffOutcome::Unavailable { reason } => (
                                        Op::Failed,
                                        None,
                                        Some(Receipt {
                                            executor: h.id.clone(),
                                            reference: reason.clone(),
                                            verified: false,
                                        }),
                                    ),
                                    HandoffOutcome::TaskCreated { agent_task_id } => {
                                        (Op::Running, Some(agent_task_id.as_str()), None)
                                    }
                                };
                                let result = if !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if matches!(outcome, HandoffOutcome::ComposerOpened)
                                    && operations.get(&operation_id).is_some_and(|o| {
                                        o.state != companion_cognition::operation::State::Dispatched
                                    })
                                {
                                    // Opening is informational once anything later happened.
                                    Ok(None)
                                } else {
                                    operations.report(
                                        &operation_id,
                                        &h.id,
                                        to,
                                        receipt,
                                        created,
                                        None,
                                    )
                                };
                                match result {
                                    Err(reason) => p.queue(&Reply::OperationError {
                                        operation: "agent_handoff".into(),
                                        reason: reason.into(),
                                    })?,
                                    Ok(Some(binding)) => {
                                        if matches!(to, Op::Cancelled | Op::Failed) {
                                            if let Ok(true) = goals.update(|b| {
                                                let id = b
                                                    .active()
                                                    .find(|g| g.task_id == operation_id)
                                                    .map(|g| g.goal_id.clone());
                                                id.is_some_and(|id| b.cancel(&id))
                                            }) {
                                                goals_dirty = true;
                                            }
                                        }
                                        if to == Op::Running {
                                            world.observe(TaskEvent {
                                                task_id: operation_id.clone(),
                                                host_id: h.id.clone(),
                                                project_id: binding.project_id.clone(),
                                                revision: binding.reports,
                                                status: TaskStatus::Unknown,
                                                observed_at_ms: unix_millis(),
                                            });
                                        }
                                    }
                                    Ok(None) => {}
                                }
                                None
                            }
                            Request::AgentTaskStatus {
                                operation_id,
                                agent_task_id,
                                state: task_state,
                                validation,
                            } => {
                                use companion_cognition::operation::{Receipt, State as Op};
                                // The host's own lifecycle, mapped to a world fact and
                                // the operation. "Completed" is verified success only
                                // when the task's validation passed.
                                let (fact, op) = handoff_recovery::classify(task_state, validation);
                                let receipt =
                                    matches!(op, Op::Succeeded | Op::Failed).then(|| Receipt {
                                        executor: h.id.clone(),
                                        reference: agent_task_id.clone(),
                                        verified: validation == AgentValidation::Passed,
                                    });
                                let prepared_success =
                                    operations.binding(&operation_id).filter(|binding| {
                                        op == Op::Succeeded && binding.prepared_goal_required
                                    });
                                let result = if !p.delegation {
                                    Err("delegation_not_negotiated")
                                } else if let Some(binding) = prepared_success {
                                    // Workspace supplies the approved goal and terminal state
                                    // in the same authoritative snapshot for a prepared node.
                                    if binding.host_id != h.id {
                                        Err("handoff_unknown_operation")
                                    } else if binding.created.is_none() {
                                        Err("handoff_task_not_created")
                                    } else if binding.created.as_deref()
                                        != Some(agent_task_id.as_str())
                                    {
                                        Err("handoff_task_mismatch")
                                    } else {
                                        Ok(None)
                                    }
                                } else if task_state == AgentTaskState::Archived {
                                    if operations.binding(&operation_id).is_some_and(|binding| {
                                        binding.host_id == h.id
                                            && binding.created.as_deref() == Some(&agent_task_id)
                                    }) {
                                        revoke_validation_notice(
                                            validation_notices.clear(&operation_id),
                                            &mut delivered,
                                            &mut proactive_revoked,
                                        );
                                    }
                                    Ok(None)
                                } else {
                                    operations.report(
                                        &operation_id,
                                        &h.id,
                                        op,
                                        receipt,
                                        Some(&agent_task_id),
                                        Some((task_state, validation)),
                                    )
                                };
                                match result {
                                    Err(reason) => p.queue(&Reply::OperationError {
                                        operation: "agent_task_status".into(),
                                        reason: reason.into(),
                                    })?,
                                    Ok(Some(binding)) => {
                                        if matches!(
                                            validation,
                                            AgentValidation::NotRun
                                                | AgentValidation::Running
                                                | AgentValidation::Passed
                                                | AgentValidation::Cancelled
                                        ) {
                                            revoke_validation_notice(
                                                validation_notices.clear(&operation_id),
                                                &mut delivered,
                                                &mut proactive_revoked,
                                            );
                                        }
                                        if validation != AgentValidation::Running || !op.terminal()
                                        {
                                            feedback.validation(
                                                &operation_id,
                                                validation,
                                                Instant::now(),
                                            );
                                        }
                                        if let Some(status) = fact {
                                            let event = TaskEvent {
                                                task_id: operation_id.clone(),
                                                host_id: h.id.clone(),
                                                project_id: binding.project_id.clone(),
                                                revision: binding.reports,
                                                status,
                                                observed_at_ms: unix_millis(),
                                            };
                                            if world.observe(event.clone()) == Observed::New {
                                                if let Ok(done) =
                                                    goals.update(|b| b.observe(&event))
                                                {
                                                    goals_dirty |= !done.is_empty();
                                                }
                                            }
                                        }
                                        if op == Op::Cancelled {
                                            if let Ok(true) = goals.update(|b| {
                                                let id = b
                                                    .active()
                                                    .find(|g| g.task_id == operation_id)
                                                    .map(|g| g.goal_id.clone());
                                                id.is_some_and(|id| b.cancel(&id))
                                            }) {
                                                goals_dirty = true;
                                            }
                                        }
                                        if let Some(title) = handoff_titles.get_mut(&operation_id) {
                                            if validation == AgentValidation::Passed
                                                && !title.ends_with("（验证通过）")
                                            {
                                                title.push_str("（验证通过）");
                                            }
                                        }
                                    }
                                    Ok(None) => {}
                                }
                                None
                            }
                            Request::AgentTaskProgress {
                                operation_id,
                                agent_task_id,
                                runtime_id,
                                epoch,
                                sequence,
                            } => {
                                let result = p
                                    .agent_progress
                                    .as_mut()
                                    .ok_or("agent_task_progress_not_negotiated")
                                    .and_then(|monitor| {
                                        let binding = operations
                                            .active_agent_progress(
                                                &operation_id,
                                                &h.id,
                                                &agent_task_id,
                                            )
                                            .ok_or("agent_task_progress_unbound")?;
                                        monitor.observe(
                                            &operation_id,
                                            &agent_progress::Sample {
                                                revision: binding.reports,
                                                runtime_id,
                                                epoch,
                                                sequence,
                                            },
                                            now,
                                        )
                                    });
                                match result {
                                    Ok(Some(notice_id)) => {
                                        delivered.remove(&notice_id);
                                        proactive_revoked.push((id, notice_id));
                                    }
                                    Ok(None) => {}
                                    Err(reason) => p.queue(&Reply::OperationError {
                                        operation: "agent_task_progress".into(),
                                        reason: reason.into(),
                                    })?,
                                }
                                None
                            }
                            Request::CognitionNoticeDisplayed { notice_id } => {
                                if !p.notices {
                                    p.queue(&Reply::OperationError {
                                        operation: "notice".into(),
                                        reason: "notice_not_negotiated".into(),
                                    })?;
                                } else if let Some(d) =
                                    delivered.get_mut(&notice_id).filter(|d| d.peer == id)
                                {
                                    d.displayed = true;
                                    if let Some(goal_id) = d.cause.strip_prefix("goal:") {
                                        let _ = goals.update(|book| book.mark_delivered(goal_id));
                                        goal_deliveries.remove(&notice_id);
                                    }
                                }
                                None
                            }
                            Request::CognitionNoticeDismissed { notice_id } => {
                                if !p.notices {
                                    p.queue(&Reply::OperationError {
                                        operation: "notice".into(),
                                        reason: "notice_not_negotiated".into(),
                                    })?;
                                } else if delivered.get(&notice_id).is_some_and(|d| d.peer == id) {
                                    if let Some(d) = delivered.remove(&notice_id) {
                                        if let Some(goal_id) = d.cause.strip_prefix("goal:") {
                                            let _ =
                                                goals.update(|book| book.mark_delivered(goal_id));
                                            goal_deliveries.remove(&notice_id);
                                        }
                                        feedback.record(
                                            FeedbackEvent::ReminderDismissed,
                                            Instant::now(),
                                        );
                                        limiter.dismissed(&d.cause, now);
                                    }
                                }
                                None
                            }
                            Request::Input { active, selecting } => {
                                if active
                                    || selecting
                                    || p.input != active
                                    || p.selecting != selecting
                                {
                                    p.last_activity = now;
                                }
                                p.input = active;
                                p.selecting = selecting;
                                None
                            }
                            Request::Resync => {
                                p.queue(&snapshot(&state, &pose, work_pose.as_ref(), p))?;
                                None
                            }
                            Request::Hello { .. }
                            | Request::CompositorHello { .. }
                            | Request::HelloWithFeatures { .. }
                            | Request::HostMetadata { .. } => {
                                unreachable!()
                            }
                            Request::X11LossObserver { .. }
                            | Request::X11LossEnrollment { .. }
                            | Request::X11LossConfirmation { .. }
                            | Request::X11PreviousOwnerLocated { .. }
                            | Request::WaylandOwnerBound { .. }
                            | Request::WaylandPreviousOwnerLocated { .. } => {
                                p.queue(&Reply::OperationError {
                                    operation: "x11_loss".into(),
                                    reason: "desktop_observer_required".into(),
                                })?;
                                None
                            }
                            Request::LocatePreviousOwner { revision } => {
                                if !p.owner_diagnostics.negotiated {
                                    p.queue(&Reply::OperationError {
                                        operation: "owner_diagnostics".into(),
                                        reason: "owner_diagnostics_not_negotiated".into(),
                                    })?;
                                } else if owner_locates.len() < 16 {
                                    owner_locates.push((id, revision));
                                }
                                None
                            }
                            Request::DesktopHello
                            | Request::OperatorHello
                            | Request::EvaHello
                            | Request::Audio { .. }
                            | Request::VoiceAcquire { .. }
                            | Request::VoiceRelease { .. }
                            | Request::VoiceContext { .. } => {
                                p.queue(&Reply::OperationError {
                                    operation: "audio".into(),
                                    reason: "audio_role_required".into(),
                                })?;
                                None
                            }
                        };
                        if let Some(c) = change {
                            match c {
                                Ok(c) => {
                                    let grants =
                                        c.1.iter().any(|e| matches!(e.reply, Reply::Grant { .. }));
                                    commit(&store, &mut state, c, &mut peers, &mut native_loss)?;
                                    if grants {
                                        focus.granted(now);
                                        scheduler.transfer_started(now)
                                    }
                                }
                                Err(e) => {
                                    if let Some(p) = peers.get_mut(&id) {
                                        p.queue(&Reply::OperationError {
                                            operation: "residence".into(),
                                            reason: e,
                                        })?;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(reason) = rejection {
                if let Some(p) = peers.get_mut(&id) {
                    p.queue(&Reply::Rejected { reason })?;
                    let _ = p.io.flush();
                    p.delivery_failed = true;
                }
            }
        }
        if peers
            .iter()
            .any(|(id, peer)| peer.desktop.is_some() && (peer.delivery_failed || dead.contains(id)))
        {
            voice_replies.extend(withdraw_voice_review(
                &mut voice_pending,
                "desktop_locked_or_unknown",
            ));
        }
        for (host, reply) in voice_replies {
            if let Some(peer) = peers.get_mut(&host).filter(|_| !dead.contains(&host)) {
                peer.queue(&reply)?;
            }
        }
        for (eva, request, push) in voice_pushes {
            if voice_pending
                .as_ref()
                .is_none_or(|pending| pending.id != request)
            {
                continue;
            }
            if let Some(p) = peers.get_mut(&eva) {
                p.queue(&push)?;
            }
        }
        for (request, answer) in voice_answers {
            let Some(pending) = voice_pending.take_if(|pending| pending.id == request) else {
                continue;
            };
            let status = match (answer, pending.kind) {
                (
                    companion_voice::Extension::TextOffer(offer),
                    voice_text::Kind::Review {
                        scope,
                        voice_session_id,
                        turn_id,
                        digests,
                    },
                ) => {
                    if peers.get(&pending.host).and_then(|p| p.context.as_ref())
                        != Some(&pending.context)
                    {
                        "stale_context".to_owned()
                    } else if state.locked || (state.desktop_observed && !state.desktop_known) {
                        "desktop_locked_or_unknown".into()
                    } else {
                        match voice_text::proposal(
                            &offer,
                            scope,
                            &voice_session_id,
                            &turn_id,
                            &digests,
                        ) {
                            Err(reason) => reason.into(),
                            Ok(change) => match memories.handle(
                                pending.host,
                                Some(&pending.context),
                                &Request::MemoryPropose {
                                    context: pending.context.clone(),
                                    change,
                                },
                                unix_millis(),
                            ) {
                                Ok(review) => {
                                    if let Some(p) = peers.get_mut(&pending.host) {
                                        p.queue(&review)?;
                                    }
                                    "voice_text_review_ready".into()
                                }
                                Err(reason) => reason,
                            },
                        }
                    }
                }
                (companion_voice::Extension::TextUnavailable { reason, .. }, _) => match reason {
                    companion_voice::text::Unavailable::NotRetained => "voice_text_not_retained",
                    companion_voice::text::Unavailable::RetentionPaused => {
                        "voice_text_retention_paused"
                    }
                }
                .into(),
                (companion_voice::Extension::TextForgotten { .. }, voice_text::Kind::Forget) => {
                    "voice_text_forgotten".into()
                }
                _ => "voice_text_unexpected_answer".into(),
            };
            if let Some(p) = peers.get_mut(&pending.host) {
                p.queue(&Reply::VoiceText {
                    request_id: pending.host_request,
                    status,
                })?;
            }
        }
        for (source, reply) in transferred_pushes {
            if let Some(peer) = peers.get_mut(&source).filter(|_| !dead.contains(&source)) {
                peer.queue(&reply)?;
            }
        }
        dead.extend(
            peers
                .iter()
                .filter(|(_, p)| p.delivery_failed)
                .map(|(id, _)| *id),
        );
        if let Some(pending) = voice_pending.take() {
            if dead.contains(&pending.eva) || dead.contains(&pending.host) {
                if let Some(p) = peers
                    .get_mut(&pending.host)
                    .filter(|_| !dead.contains(&pending.host))
                {
                    p.queue(&Reply::VoiceText {
                        request_id: pending.host_request,
                        status: "voice_text_eva_unavailable".into(),
                    })?;
                }
            } else {
                voice_pending = Some(pending);
            }
        }
        for &id in &dead {
            if let Some(probe) = &provider_probe {
                probe.cancel(Some(id));
            }
            plan_selections.drop_peer(id);
            plan_transfers.invalidate_peer(id);
            if let Some(mut p) = peers.remove(&id) {
                native_loss.disconnected(id);
                proposals.retain(|_, pp| pp.peer != id);
                memories.invalidate(id);
                task_authority.invalidate(id);
                if p.desktop.is_some() {
                    let change = state.desktop_status(state.locked, false);
                    commit(&store, &mut state, change, &mut peers, &mut native_loss)?;
                }
                if let Some(turn) = provider.active_turn().map(str::to_owned) {
                    if turn_owners
                        .get(&turn)
                        .is_some_and(|(owner, _)| *owner == id)
                    {
                        let _ = provider.cancel(&turn);
                    }
                }
                if let Some(source) = p.eva {
                    trace_voice(debug_voice, provider.ledger.disconnect_voice(&source));
                }
                if let Some(h) = p.host {
                    if p.terminal_host_notices && p.admission.admitted && !p.withdrawing {
                        if let (Some(context), Some(probe)) =
                            (p.context.take(), p.terminal_process.take())
                        {
                            if let Some(displayed) = terminal_exit_notices.disconnected(
                                id,
                                h.clone(),
                                context,
                                probe,
                                start.elapsed().as_millis() as u64,
                            ) {
                                revoke_local_notice(
                                    Some((displayed.peer, displayed.notice_id)),
                                    &mut delivered,
                                    &mut proactive_revoked,
                                );
                            }
                        }
                    }
                    if !peers
                        .values()
                        .any(|peer| peer.host.as_ref().is_some_and(|host| host.id == h.id))
                    {
                        focus.clear(&h.id);
                        for (operation_id, binding) in operations.host_disconnected(&h.id) {
                            world.observe(TaskEvent {
                                task_id: operation_id,
                                host_id: h.id.clone(),
                                project_id: binding.project_id,
                                revision: binding.reports,
                                status: TaskStatus::Unknown,
                                observed_at_ms: unix_millis(),
                            });
                        }
                    }
                    let s = state.disconnected(&h.id);
                    commit(
                        &store,
                        &mut state,
                        (s, vec![]),
                        &mut peers,
                        &mut native_loss,
                    )?;
                }
            }
        }
        for (scope, plan_id, report_digest) in report_releases {
            for peer in peers.values_mut().filter(|peer| {
                peer.plan_report_release_supported && peer.admission.admitted && !peer.withdrawing
            }) {
                let Some(context) = peer
                    .context
                    .as_ref()
                    .filter(|context| plan_runtime::same_scope(context, &scope))
                    .cloned()
                else {
                    continue;
                };
                let result = peer.queue(&Reply::RetainedPlanReportReleased {
                    context,
                    plan_id: plan_id.clone(),
                    report_digest: report_digest.clone(),
                });
                isolate_delivery(&mut peer.delivery_failed, result);
            }
        }
        if state.locked || (state.desktop_observed && !state.desktop_known) {
            conversation_transfers.clear();
        }
        for (id, context, code) in incoming_transfers {
            if !dead.contains(&id) {
                import_conversation(
                    &mut peers,
                    &mut conversation_transfers,
                    &task_authority,
                    id,
                    context,
                    &code,
                )?;
            }
        }
        if let Some(worker) = &mut recovery_worker {
            let active = |host_id: &str| {
                peers
                    .values()
                    .any(|peer| peer.host.as_ref().is_some_and(|host| host.id == host_id))
            };
            if let Some((candidate, evidence)) = worker.poll() {
                let proof = evidence.as_ref();
                let has_failure =
                    proof.is_some_and(handoff_recovery::Evidence::has_failed_shell_validation);
                if operations.inspection_current(&candidate) && proof.is_some() && !has_failure {
                    revoke_validation_notice(
                        validation_notices.clear(&candidate.operation_id),
                        &mut delivered,
                        &mut proactive_revoked,
                    );
                }
                if let Some((receipt, finding)) =
                    handoff_recovery::retain_shell_validation(&mut operations, &candidate, proof)
                        .filter(|_| has_failure)
                {
                    revoke_validation_notice(
                        validation_notices.record(
                            receipt.clone(),
                            finding,
                            start.elapsed().as_millis() as u64,
                        ),
                        &mut delivered,
                        &mut proactive_revoked,
                    );
                }
                let executor_active = active(&candidate.binding.host_id);
                if !executor_active || candidate.binding.prepared_goal_required {
                    let verification = evidence
                        .as_ref()
                        .filter(|proof| {
                            proof.status.is_some_and(|state| {
                                !matches!(state, AgentTaskState::Created | AgentTaskState::Archived)
                            })
                        })
                        .and_then(|proof| proof.validation);
                    if let Some((binding, status, operation_state)) = handoff_recovery::apply(
                        &mut operations,
                        &candidate,
                        evidence,
                        executor_active,
                    ) {
                        if let Some(validation) = verification.filter(|validation| {
                            (!candidate.binding.prepared_goal_required
                                || operation_state
                                    != companion_cognition::operation::State::Unknown)
                                && (*validation != AgentValidation::Running
                                    || !operation_state.terminal())
                        }) {
                            feedback.validation(
                                &candidate.operation_id,
                                validation,
                                Instant::now(),
                            );
                        }
                        let event = TaskEvent {
                            task_id: candidate.operation_id.clone(),
                            host_id: binding.host_id,
                            project_id: binding.project_id,
                            revision: binding.reports,
                            status,
                            observed_at_ms: unix_millis(),
                        };
                        if world.observe(event.clone()) == Observed::New {
                            if let Ok(done) = goals.update(|book| book.observe(&event)) {
                                goals_dirty |= !done.is_empty();
                            }
                        }
                        if operation_state == companion_cognition::operation::State::Cancelled {
                            if let Ok(true) = goals.update(|book| {
                                let id = book
                                    .active()
                                    .find(|goal| goal.task_id == candidate.operation_id)
                                    .map(|goal| goal.goal_id.clone());
                                id.is_some_and(|id| book.cancel(&id))
                            }) {
                                goals_dirty = true;
                            }
                        }
                    }
                }
            }
            worker.refresh(|| operations.inspection_candidates(active));
        }
        for (peer_id, notice_id) in proactive_revoked.drain(..) {
            if let Some(peer) = peers
                .get_mut(&peer_id)
                .filter(|peer| peer.proactivity_controls)
            {
                peer.queue(&Reply::CognitionNoticeRevoked { notice_id })?;
            }
        }
        let mut completions = Vec::new();
        {
            // Decision v2 is checked against its envelope and the state at
            // arrival before the ledger records or any card shows it.
            let now_ms = start.elapsed().as_millis() as u64;
            let desktop_usable =
                !(state.locked || (state.desktop_observed && !state.desktop_known));
            if !desktop_usable {
                let turn = provider.active_turn().map(str::to_owned);
                cancel_context_turn(&mut provider, &mut cognition, turn);
                for (turn, _) in background_turns.drain() {
                    cancel_context_turn(&mut provider, &mut cognition, Some(turn));
                }
            }
            let now = Instant::now();
            for (&id, p) in &mut peers {
                if p.memory_grant_until
                    .is_some_and(|until| !desktop_usable || until <= now)
                {
                    p.clear_memory_grant();
                    let turn = active_dialogue_for(id, &provider, &turn_owners);
                    cancel_context_turn(&mut provider, &mut cognition, turn);
                }
                let context = if desktop_usable {
                    p.context.as_ref()
                } else {
                    None
                };
                let had_grant = p.conversations.has_selection_grant();
                cancel_context_turn(
                    &mut provider,
                    &mut cognition,
                    p.conversations.invalidate_if(context, now),
                );
                if desktop_usable && had_grant && !p.conversations.has_selection_grant() {
                    p.clear_conversation_sources(now)?;
                }
            }
            let body_host = state.possible_body.as_ref().map(|t| t.host_id.as_str());
            let mut check = |turn_id: &str, d: &companion_openai::DecisionProposal| {
                let env = cognition.take(turn_id).ok_or(validate::Reject::Expired)?;
                let background = background_turns.get(turn_id);
                let origin = match background {
                    Some(b) => peers.get(&b.peer),
                    None => turn_owners
                        .get(turn_id)
                        .and_then(|(owner, _)| peers.get(owner)),
                };
                let lane = if background.is_some() {
                    Lane::Background
                } else {
                    Lane::User
                };
                let view = RuntimeView {
                    now_ms,
                    goal_generation: cognition.generation_for(lane),
                    policy_revision: cognition.policy_revision,
                    context: origin.and_then(|p| p.context.as_ref()),
                    world: &world,
                    body_available: desktop_usable
                        && origin
                            .and_then(|p| p.host.as_ref())
                            .is_some_and(|h| Some(h.id.as_str()) == body_host),
                };
                if !scoped_evidence_current(
                    &env,
                    view.context.filter(|_| desktop_usable),
                    &plans,
                    &operations,
                    origin.and_then(|peer| {
                        dialogue_retained_archive(&plan_reports, peer, &env.context)
                    }),
                ) {
                    return Err(validate::Reject::StaleEvidence);
                }
                validate::commit(&env, d, &view)
            };
            while let Some(c) = provider.poll(&mut check) {
                completions.push(c);
            }
        }
        if !completions.is_empty() {
            provider_view_dirty = true;
        }
        for completion in completions {
            // Between tool rounds: run the one local tool, record it, answer.
            if let Ok(providers::Outcome::ToolCall(call)) = &completion.result {
                let origin = turn_owners
                    .get(&completion.turn_id)
                    .and_then(|(owner, original)| {
                        peers.get_mut(owner).filter(|p| {
                            !state.locked
                                && (!state.desktop_observed || state.desktop_known)
                                && p.context.as_ref() == Some(original)
                        })
                    });
                let (Some(origin), Some(env)) = (
                    origin,
                    cognition.envelope_mut(&completion.turn_id, start.elapsed().as_millis() as u64),
                ) else {
                    // Do not send another provider request carrying stale input.
                    cancel_context_turn(&mut provider, &mut cognition, Some(completion.turn_id));
                    continue;
                };
                let retained_archive =
                    dialogue_retained_archive(&plan_reports, origin, &env.context);
                if !scoped_evidence_current(
                    env,
                    origin.context.as_ref(),
                    &plans,
                    &operations,
                    retained_archive,
                ) {
                    cancel_context_turn(&mut provider, &mut cognition, Some(completion.turn_id));
                    continue;
                }
                if call.name == tool::Tool::SearchMemory.name()
                    || call.name == tool::Tool::GetPlanProgress.name()
                    || call.name == tool::Tool::GetProjectValidationHistory.name()
                    || call.name == tool::Tool::GetRetainedPlanReport.name()
                {
                    origin.conversations.withhold(&completion.turn_id);
                }
                if origin.dialogue_progress {
                    if let Ok(parsed) = tool::parse_call(&call.name, &call.arguments) {
                        origin.queue(&Reply::DialogueProgress {
                            turn_id: completion.turn_id.clone(),
                            context: completion.context.clone(),
                            phase: companion_protocol::DialoguePhase::UsingTool {
                                name: parsed.tool().name().into(),
                            },
                        })?;
                    }
                }
                let (result, label) = run_tool(
                    call,
                    env,
                    origin.memory_sources(Instant::now()),
                    ToolState {
                        world: &world,
                        goals: goals.book(),
                        memories: &memories,
                        plans: &plans,
                        retained_archive,
                        operations: &mut operations,
                    },
                );
                if let Err(error) =
                    provider.submit_tool_output(&completion.turn_id, &result.text(), label)
                {
                    cognition.forget(&completion.turn_id);
                    if let Some((owner, original)) = turn_owners.get(&completion.turn_id) {
                        if let Some(p) = peers.get_mut(owner) {
                            p.conversations.finished(&completion.turn_id);
                            p.queue(&Reply::Dialogue {
                                turn_id: completion.turn_id.clone(),
                                context: original.clone(),
                                status: format!("provider_{error}"),
                                reply: None,
                            })?;
                        }
                    }
                } else if origin.dialogue_progress {
                    origin.queue(&Reply::DialogueProgress {
                        turn_id: completion.turn_id,
                        context: completion.context,
                        phase: companion_protocol::DialoguePhase::WaitingProvider,
                    })?;
                }
                continue;
            }
            cognition.forget(&completion.turn_id);
            if completion.lane == Lane::Background {
                let Some(bg) = background_turns.remove(&completion.turn_id) else {
                    continue;
                };
                let desktop_usable =
                    !(state.locked || (state.desktop_observed && !state.desktop_known));
                // Rejected decisions, provider faults and silence show nothing.
                let Ok(providers::Outcome::Decision(c)) = completion.result else {
                    continue;
                };
                if !desktop_usable || proactivity.suppresses(&bg.task_id, proactivity_now(start)) {
                    continue;
                }
                if let Some(plan) = c.behavior.as_ref().filter(|plan| plan.action.is_none()) {
                    scheduler.direct(plan.directed.clone());
                }
                // A notice must cite the very fact that started its turn.
                if c.mode == Mode::Silence
                    || c.for_previous_context
                    || !c.evidence_refs.contains(&bg.evidence_id)
                {
                    continue;
                }
                if let Some(p) = peers
                    .get_mut(&bg.peer)
                    .filter(|p| p.notices && p.context.as_ref() == Some(&bg.context))
                {
                    notice_seq += 1;
                    let notice = Notice {
                        notice_id: format!("notice-{notice_seq}"),
                        context: bg.context.clone(),
                        task_ref: bg.task_ref.clone(),
                        mode: c.mode.as_str().into(),
                        text: c.utterance.trim().into(),
                        explanation: c.explanation.trim().into(),
                        evidence_refs: c.evidence_refs.clone(),
                        offer: c.offer.as_ref().map(cognition_turns::offer_text),
                    };
                    if valid_notice(&notice) {
                        if delivered.len() >= 64 {
                            delivered.clear();
                        }
                        delivered.insert(
                            notice.notice_id.clone(),
                            Delivered {
                                peer: bg.peer,
                                cause: bg.cause.clone(),
                                displayed: false,
                                proactive_task: Some(bg.task_id),
                            },
                        );
                        p.queue(&Reply::CognitionNotice { notice })?;
                    }
                }
                continue;
            }
            if let Some((owner, original)) = turn_owners.get(&completion.turn_id) {
                if original != &completion.context {
                    continue;
                }
                if let Some(p) = peers.get_mut(owner) {
                    p.conversations.finished(&completion.turn_id);
                    let (status, reply) = if state.locked
                        || (state.desktop_observed && !state.desktop_known)
                    {
                        ("withheld_while_locked_or_unknown".into(), None)
                    } else {
                        match completion.result {
                            Ok(providers::Outcome::Decision(c)) => {
                                if let Some(plan) = &c.behavior {
                                    if let Some(action) = plan.action {
                                        // A playful reply only animates its current visible native body.
                                        let owns_body = state.phase == Phase::Active
                                            && !state.revoke_intent
                                            && state.possible_body.as_ref().is_some_and(|token| {
                                                p.host.as_ref().is_some_and(|host| {
                                                    token.host_id == host.id
                                                        && token.incarnation == host.incarnation
                                                })
                                            });
                                        if owns_body && !p.selecting {
                                            let now = start.elapsed().as_millis() as u64;
                                            if p.input {
                                                scheduler.play_action_after_input(action, now);
                                            } else {
                                                scheduler.play_action(action, now);
                                            }
                                        }
                                    } else {
                                        scheduler.direct(plan.directed.clone());
                                    }
                                }
                                if p.proposals && !c.for_previous_context {
                                    for proposal in decision_proposals(
                                        *owner,
                                        original,
                                        &c,
                                        &world,
                                        &mut memories,
                                        &mut proposal_seq,
                                        p.delegation,
                                    ) {
                                        if proposals.len() >= 32 {
                                            break;
                                        }
                                        p.queue(&Reply::CognitionProposal {
                                            proposal: proposal.0,
                                        })?;
                                        proposals.insert(proposal.1, proposal.2);
                                    }
                                }
                                (
                                    if c.for_previous_context {
                                        "generated_for_previous_context".to_owned()
                                    } else {
                                        "generated".to_owned()
                                    },
                                    Some(cognition_turns::render_with_tools(
                                        &c,
                                        &completion.tool_trace,
                                    )),
                                )
                            }
                            Ok(providers::Outcome::Rejected(r)) => {
                                (format!("decision_rejected_{}", r.as_str()), None)
                            }
                            Ok(providers::Outcome::ToolCall(_)) => unreachable!("handled above"),
                            Ok(providers::Outcome::Suggestion(suggestion)) => {
                                let mut text = suggestion.reply;
                                if let Some(proposal) = suggestion.memory_proposal {
                                    text.push_str("\n\n待审阅的记忆建议（尚未保存）：");
                                    text.push_str(&proposal);
                                }
                                (
                                    if p.context.as_ref() == Some(original) {
                                        "generated".to_owned()
                                    } else {
                                        "generated_for_previous_context".to_owned()
                                    },
                                    Some(text),
                                )
                            }
                            Err(error) => (format!("provider_{error}"), None),
                        }
                    };
                    p.queue(&Reply::Dialogue {
                        turn_id: completion.turn_id,
                        context: completion.context,
                        status,
                        reply,
                    })?;
                }
            }
        }
        if provider.ledger.journal_failed() && !history_failure_reported {
            history_failure_reported = true;
            eprintln!("EVA dialogue history write failed; new provider turns are disabled");
        }
        let now = start.elapsed().as_millis() as u64;
        if let Some(host) = native_loss.deferred_ready(&state, &peers, Instant::now()) {
            if let Ok(change) = state.prepared(&host, state.epoch) {
                let granted = change
                    .1
                    .iter()
                    .any(|effect| matches!(effect.reply, Reply::Grant { .. }));
                commit(&store, &mut state, change, &mut peers, &mut native_loss)?;
                if granted {
                    focus.granted(now);
                    scheduler.transfer_started(now);
                }
            }
        }
        if let Some(wanted) = state.pending_recall.as_ref() {
            if peers.values().any(|p| {
                p.geometry
                    && p.admission.admitted
                    && !p.withdrawing
                    && p.compositor == state.compositor_only
                    && p.host.as_ref() == Some(wanted)
            }) {
                if let Ok(change) = state.drive_recall(wanted) {
                    commit(&store, &mut state, change, &mut peers, &mut native_loss)?;
                }
            }
        }
        // Stay Here pins an existing body. Once it has retired, allow a
        // focused host to place it again without changing the user's mode.
        let place_from_focus = state.mode == Presence::FollowMe
            || (state.mode == Presence::StayHere && state.possible_body.is_none());
        if place_from_focus && state.pending_recall.is_none() {
            if let Some(id) = focus.eligible(now) {
                if let Some(h) = peers
                    .values()
                    .find(|p| {
                        !p.withdrawing
                            && p.admission.admitted
                            && p.compositor == state.compositor_only
                            && p.geometry
                            && p.focused
                            && p.host.as_ref().is_some_and(|h| h.id == id)
                    })
                    .and_then(|p| p.host.as_ref())
                {
                    if let Ok(Some(change)) = state.request_if_changed(h) {
                        commit(&store, &mut state, change, &mut peers, &mut native_loss)?;
                    }
                }
            }
        }
        // Goals: expire, push changes to hosts that can show them, and deliver
        // fulfilment notices to the body's host (the user asked to be told,
        // whatever project that host is in now). Nothing here calls a model.
        if now.saturating_sub(last_tick) >= 100 {
            goals_dirty |= goals.expire_due(unix_millis()).unwrap_or(false);
        }
        let desktop_usable = !(state.locked || (state.desktop_observed && !state.desktop_known));
        // A queued watch notice is still pending until its host confirms
        // display. A context or body change can otherwise clear it unseen.
        goal_deliveries.retain(|notice_id, (peer_id, context)| {
            let current = desktop_usable
                && delivered.contains_key(notice_id)
                && state.possible_body.as_ref().is_some_and(|token| {
                    peers.get(peer_id).is_some_and(|peer| {
                        peer.notices
                            && peer.admission.admitted
                            && !peer.withdrawing
                            && !peer.delivery_failed
                            && peer.context.as_ref() == Some(context)
                            && peer.host.as_ref().is_some_and(|host| {
                                token.host_id == host.id && token.incarnation == host.incarnation
                            })
                    })
                });
            if !current {
                delivered.remove(notice_id);
            }
            current
        });
        if desktop_usable {
            let mut waiting = goals
                .book()
                .into_iter()
                .flat_map(GoalBook::undelivered)
                .peekable();
            if waiting.peek().is_some() {
                let body = state.possible_body.as_ref().map(|t| &t.host_id);
                if let Some((peer_id, p)) = peers.iter_mut().find(|(_, p)| {
                    p.notices
                        && p.admission.admitted
                        && !p.withdrawing
                        && !p.delivery_failed
                        && p.context.is_some()
                        && p.host.as_ref().map(|h| &h.id) == body
                }) {
                    for g in waiting {
                        let notice_id = format!("notice-{}", g.goal_id);
                        if goal_deliveries.contains_key(&notice_id) {
                            continue;
                        }
                        let Some(notice) = goal_notice(
                            g,
                            notice_id,
                            p.context.as_ref().expect("checked"),
                            handoff_titles.get(&g.task_id).map(String::as_str),
                        ) else {
                            continue;
                        };
                        if delivered.len() >= 64 {
                            delivered.clear();
                        }
                        goal_deliveries
                            .insert(notice.notice_id.clone(), (*peer_id, notice.context.clone()));
                        delivered.insert(
                            notice.notice_id.clone(),
                            Delivered {
                                peer: *peer_id,
                                cause: format!("goal:{}", g.goal_id),
                                displayed: false,
                                proactive_task: None,
                            },
                        );
                        p.queue(&Reply::CognitionNotice { notice })?;
                    }
                }
            }
        }
        if goals_dirty {
            goals_dirty = false;
            for p in peers.values_mut().filter(|p| p.proposals) {
                if let Some(context) = p.context.clone() {
                    p.queue(&Reply::Goals {
                        goals: goals
                            .book()
                            .map(|b| goal_views(b, &context))
                            .unwrap_or_default(),
                        context,
                    })?;
                }
            }
        }
        if !wakes.is_empty() {
            // Hard filters first (trigger::Limiter); the value score only ranks.
            let desktop_usable =
                !(state.locked || (state.desktop_observed && !state.desktop_known));
            let body = state.possible_body.as_ref().and_then(|t| {
                peers
                    .iter()
                    .find(|(_, p)| p.host.as_ref().is_some_and(|h| h.id == t.host_id))
                    .map(|(id, p)| (*id, p))
            });
            let mut keep = std::collections::VecDeque::new();
            while let Some(mut w) = wakes.pop_front() {
                if now < w.due {
                    keep.push_back(w);
                    continue;
                }
                let e = &w.event;
                if now.saturating_sub(w.first_seen) > WAKE_PATIENCE_MS
                    || !world.is_current(&e.task_id, e.revision, e.status)
                    || proactivity.suppresses(&e.task_id, proactivity_now(start))
                {
                    continue;
                }
                let Some((body_peer, context)) =
                    body.and_then(|(id, p)| p.context.clone().map(|c| (id, c)))
                else {
                    continue;
                };
                let conditions = Conditions {
                    now_ms: now,
                    proactivity: provider.proactivity(),
                    desktop_usable,
                    voice_active: state.voice_lease.is_some(),
                    inflight: provider.active_turn().is_some()
                        || provider.background_turn().is_some()
                        || provider_probe
                            .as_ref()
                            .is_some_and(|probe| probe.has_reservation()),
                    budget: provider.budget_state(),
                    last_input_ms: body.filter(|(_, p)| p.input || p.selecting).map(|_| now),
                    focus_mode: state.quiet,
                    // Only spend a turn when the body's host can show the
                    // notice and its context may see this task.
                    relevant: body.is_some_and(|(_, p)| p.notices) && Scope::of(&context).sees(e),
                };
                match limiter.evaluate(w.trigger, &w.cause, Observed::New, &conditions) {
                    Wake::Skip(_) => {}
                    Wake::Defer { until_ms } => {
                        w.due = until_ms;
                        keep.push_back(w);
                    }
                    Wake::Cognize { .. } => {
                        // Conversation memory access does not apply to proactive prompts.
                        let snapshot = world.snapshot(Scope::of(&context));
                        let event = companion_openai::EventTrigger {
                            trigger: trigger_name(w.trigger).into(),
                            task_ref: task_ref(&e.task_id),
                            evidence_id: task_evidence_id(&e.task_id, e.revision, e.status),
                        };
                        background_seq += 1;
                        let turn_id = format!("bg-{background_seq}");
                        let profile = provider.background_profile();
                        cognition.begin(
                            Lane::Background,
                            &turn_id,
                            &context,
                            &profile.model,
                            now,
                            profile.timeout_ms,
                            &snapshot,
                            None,
                        );
                        match provider.start_background(
                            &turn_id,
                            &context,
                            &state.name,
                            &event,
                            &snapshot,
                        ) {
                            Ok(()) => {
                                provider_view_dirty = true;
                                limiter.dispatched(&w.cause, now);
                                background_turns.insert(
                                    turn_id,
                                    BackgroundTurn {
                                        peer: body_peer,
                                        context,
                                        cause: w.cause.clone(),
                                        task_id: e.task_id.clone(),
                                        task_ref: event.task_ref,
                                        evidence_id: event.evidence_id,
                                    },
                                );
                            }
                            Err(_) => cognition.forget(&turn_id),
                        }
                    }
                }
            }
            wakes = keep;
        }
        if now.saturating_sub(last_tick) >= 100 {
            last_tick = now;
            let (revoked, exit_notices) = terminal_exit_notices.tick(
                &peers,
                terminal_exit_notices::View {
                    now_ms: now,
                    proactivity: provider.proactivity(),
                    desktop_usable,
                    focus_mode: state.quiet,
                    voice_active: state.voice_lease.is_some(),
                    inflight: provider.active_turn().is_some()
                        || provider.background_turn().is_some(),
                },
                &mut limiter,
                &mut notice_seq,
            );
            for displayed in revoked {
                revoke_local_notice(
                    Some((displayed.peer, displayed.notice_id)),
                    &mut delivered,
                    &mut proactive_revoked,
                );
            }
            for delivery in exit_notices {
                if let Some(peer) = peers.get_mut(&delivery.peer) {
                    if delivered.len() >= 64 {
                        delivered.clear();
                    }
                    delivered.insert(
                        delivery.notice.notice_id.clone(),
                        Delivered {
                            peer: delivery.peer,
                            cause: delivery.cause,
                            displayed: false,
                            proactive_task: None,
                        },
                    );
                    peer.queue(&Reply::CognitionNotice {
                        notice: delivery.notice,
                    })?;
                }
            }
            let policy_now = proactivity_now(start);
            let proactive_body = state
                .possible_body
                .as_ref()
                .filter(|_| {
                    desktop_usable
                        && !state.quiet
                        && state.phase == Phase::Active
                        && provider.proactivity() != Proactivity::Quiet
                })
                .and_then(|body| {
                    peers.iter().find(|(_, peer)| {
                        peer.admission.admitted
                            && !peer.withdrawing
                            && !peer.delivery_failed
                            && peer.proactivity_controls
                            && peer.notices
                            && peer.host.as_ref().is_some_and(|host| {
                                host.id == body.host_id && host.incarnation == body.incarnation
                            })
                    })
                })
                .map(|(&id, _)| id);
            let project_ticket = proactive_body.and_then(|peer_id| {
                let peer = peers.get(&peer_id).filter(|peer| peer.project_notices)?;
                let context = peer.context.as_ref().filter(|context| {
                    context
                        .project_id
                        .as_deref()
                        .is_some_and(project_dependencies::valid_project_id)
                })?;
                Some(project_dependencies::Ticket {
                    peer: peer_id,
                    context: context.clone(),
                })
            });
            if project_dependency_notice.ticket != project_ticket {
                revoke_local_notice(
                    project_dependency_notice.select(project_ticket.clone()),
                    &mut delivered,
                    &mut proactive_revoked,
                );
                if let Some(worker) = project_dependency_worker.as_mut() {
                    worker.invalidate();
                } else if project_ticket.is_some() {
                    project_dependency_worker = project_dependencies::Worker::new();
                }
            }
            if let Some(worker) = project_dependency_worker.as_mut() {
                if let Some(ticket) = project_ticket.clone() {
                    worker.refresh(ticket);
                }
                if let Some((ticket, report)) = worker.poll() {
                    revoke_local_notice(
                        project_dependency_notice.record(&ticket, report, now),
                        &mut delivered,
                        &mut proactive_revoked,
                    );
                }
            }
            revoke_local_notice(
                project_dependency_notice.expire(now),
                &mut delivered,
                &mut proactive_revoked,
            );
            if let (Some(ticket), Some(report)) =
                (project_ticket, project_dependency_notice.pending())
            {
                if let Some(peer) = peers.get_mut(&ticket.peer) {
                    let cause = format!(
                        "project:{}:dependencies:{}",
                        report.project_id, report.revision
                    );
                    let conditions = Conditions {
                        now_ms: now,
                        proactivity: provider.proactivity(),
                        desktop_usable,
                        voice_active: state.voice_lease.is_some(),
                        inflight: provider.active_turn().is_some()
                            || provider.background_turn().is_some(),
                        budget: companion_cognition::budget::State::Normal,
                        last_input_ms: (peer.input || peer.selecting).then_some(now),
                        focus_mode: state.quiet,
                        relevant: true,
                    };
                    if matches!(
                        limiter.evaluate(
                            Trigger::ProjectDependencyConflict,
                            &cause,
                            Observed::New,
                            &conditions
                        ),
                        Wake::Cognize { .. }
                    ) {
                        let conflicts = report
                            .repositories
                            .iter()
                            .filter(|repo| repo.state == project_dependencies::State::Conflict)
                            .collect::<Vec<_>>();
                        let repositories = conflicts
                            .iter()
                            .take(3)
                            .map(|repo| repo.repository.as_str())
                            .collect::<Vec<_>>()
                            .join("、");
                        notice_seq += 1;
                        let notice = Notice {
                            notice_id: format!("notice-{notice_seq}"),
                            context: ticket.context,
                            task_ref: format!("project:{}", report.project_id),
                            mode: "report_status".into(),
                            text: format!(
                                "这个项目有 {} 个仓库的依赖契约不一致，包括 {}。",
                                conflicts.len(),
                                repositories
                            ),
                            explanation: "Workspace 检查了已登记仓库的生产声明、锁文件和项目要求。"
                                .into(),
                            evidence_refs: vec![format!("evt:dependency:{}", report.revision)],
                            offer: None,
                        };
                        if valid_notice(&notice) {
                            limiter.dispatched(&cause, now);
                            project_dependency_notice.displayed = Some(notice.notice_id.clone());
                            if delivered.len() >= 64 {
                                delivered.clear();
                            }
                            delivered.insert(
                                notice.notice_id.clone(),
                                Delivered {
                                    peer: ticket.peer,
                                    cause,
                                    displayed: false,
                                    proactive_task: None,
                                },
                            );
                            peer.queue(&Reply::CognitionNotice { notice })?;
                        }
                    }
                }
            }
            let mut retired_notices = Vec::new();
            let mut plan_validation_access = None;
            for (operation, entry) in validation_notices.entries_mut() {
                let binding = operations.binding(operation).filter(|binding| {
                    !operations.failed()
                        && binding.shell_validation.as_ref() == Some(&entry.receipt)
                        && operations.get(operation).is_some_and(|op| {
                            use companion_cognition::operation::State;
                            matches!(op.state, State::Running | State::Unknown)
                        })
                });
                let Some(binding) = binding else {
                    retired_notices.push(operation.to_owned());
                    continue;
                };
                let recipient = proactive_body
                    .filter(|_| {
                        !proactivity.suppresses(operation, policy_now)
                            && binding
                                .created
                                .as_deref()
                                .is_none_or(|task| !proactivity.suppresses(task, policy_now))
                    })
                    .and_then(|id| {
                        let body = state.possible_body.as_ref()?;
                        let peer = peers.get_mut(&id)?;
                        let context = peer.context.clone()?;
                        if context.host_id != body.host_id {
                            return None;
                        }
                        let audience = if body.host_id == binding.host_id
                            && operation_context_matches(&context, operation, binding)
                        {
                            validation_notices::Audience::Origin
                        } else if peer.plan_validation_notices {
                            let grant = plan_validation_access
                                .get_or_insert_with(|| {
                                    plans
                                        .validation_history_access(&context, &operations, None)
                                        .unwrap_or_default()
                                })
                                .get(operation)?
                                .clone();
                            validation_notices::Audience::Plan(grant)
                        } else {
                            return None;
                        };
                        Some((id, peer, context, audience, body))
                    });
                if let Some(shown) = &entry.displayed {
                    if recipient
                        .as_ref()
                        .is_some_and(|(id, _, context, audience, body)| {
                            *id == shown.peer
                                && context == &shown.context
                                && audience == &shown.audience
                                && *body == &shown.body
                        })
                    {
                        continue;
                    }
                    revoke_validation_notice(
                        entry.displayed.take(),
                        &mut delivered,
                        &mut proactive_revoked,
                    );
                }
                if !entry.pending(now) {
                    retired_notices.push(operation.to_owned());
                    continue;
                }
                let Some((peer_id, peer, context, audience, body)) = recipient else {
                    continue;
                };
                if !entry.can_display(now, &audience, &context) {
                    continue;
                }
                let attempt = entry.receipt.validation_attempt;
                let mut cause = format!("{}:validation_failed:{attempt}", task_ref(operation));
                let (evidence_kind, explanation) = match &audience {
                    validation_notices::Audience::Origin => (
                        "validation",
                        "Workspace 已核对这次 jsh 验证的完成回执与验证进程。可以在任务面板查看结果。",
                    ),
                    validation_notices::Audience::Plan(grant) => {
                        use std::fmt::Write as _;
                        let _ = write!(cause, ":plan:{}:{}", grant.plan_id, grant.control_revision);
                        (
                            "plan-validation",
                            "这是当前窗格接手的计划中的一次验证。Workspace 已核对 jsh 完成回执。",
                        )
                    }
                };
                let conditions = Conditions {
                    now_ms: now,
                    proactivity: provider.proactivity(),
                    desktop_usable,
                    voice_active: state.voice_lease.is_some(),
                    inflight: provider.active_turn().is_some()
                        || provider.background_turn().is_some(),
                    budget: companion_cognition::budget::State::Normal,
                    last_input_ms: (peer.input || peer.selecting).then_some(now),
                    focus_mode: state.quiet,
                    relevant: true,
                };
                if !matches!(
                    limiter.evaluate(
                        Trigger::ValidationFailed,
                        &cause,
                        Observed::New,
                        &conditions
                    ),
                    Wake::Cognize { .. }
                ) {
                    continue;
                }
                notice_seq += 1;
                let notice = Notice {
                    notice_id: format!("notice-{notice_seq}"),
                    context: context.clone(),
                    task_ref: task_ref(operation),
                    mode: "report_status".into(),
                    text: entry.notice_text(),
                    explanation: explanation.into(),
                    evidence_refs: vec![format!(
                        "evt:{evidence_kind}:{}:{}",
                        operation, entry.receipt.validation_operation_id
                    )],
                    offer: None,
                };
                if valid_notice(&notice) {
                    limiter.dispatched(&cause, now);
                    entry.mark_displayed(validation_notices::Displayed {
                        peer: peer_id,
                        notice_id: notice.notice_id.clone(),
                        context,
                        audience,
                        body: body.clone(),
                    });
                    if delivered.len() >= 64 {
                        delivered.clear();
                    }
                    delivered.insert(
                        notice.notice_id.clone(),
                        Delivered {
                            peer: peer_id,
                            cause,
                            displayed: false,
                            proactive_task: Some(operation.to_owned()),
                        },
                    );
                    peer.queue(&Reply::CognitionNotice { notice })?;
                }
            }
            for operation in retired_notices {
                revoke_validation_notice(
                    validation_notices.clear(&operation),
                    &mut delivered,
                    &mut proactive_revoked,
                );
            }
            for (&peer_id, p) in &mut peers {
                let (Some(host), Some(monitor)) = (p.host.as_ref(), p.agent_progress.as_mut())
                else {
                    continue;
                };
                let can_notify = desktop_usable
                    && !state.quiet
                    && provider.proactivity() != Proactivity::Quiet
                    && p.admission.admitted
                    && !p.withdrawing
                    && !p.delivery_failed
                    && state.phase == Phase::Active
                    && state.possible_body.as_ref().is_some_and(|body| {
                        body.host_id == host.id && body.incarnation == host.incarnation
                    });
                let mut expired = Vec::new();
                let mut notices = Vec::new();
                for (operation, entry) in monitor.entries_mut() {
                    let binding = operations
                        .binding(operation)
                        .and_then(|binding| binding.created.as_deref())
                        .and_then(|task| {
                            operations.active_agent_progress(operation, &host.id, task)
                        })
                        .filter(|binding| binding.reports == entry.sample.revision)
                        .filter(|_| {
                            world.is_current(operation, entry.sample.revision, TaskStatus::Running)
                        });
                    let Some(binding) = binding.filter(|_| entry.fresh(now)) else {
                        expired.push(operation.to_owned());
                        continue;
                    };
                    let context = p.context.as_ref().filter(|context| {
                        can_notify
                            && operation_context_matches(context, operation, binding)
                            && !proactivity.suppresses(operation, proactivity_now(start))
                    });
                    let Some(context) = context else {
                        if let Some(notice_id) = entry.withdraw() {
                            delivered.remove(&notice_id);
                            proactive_revoked.push((peer_id, notice_id));
                        }
                        continue;
                    };
                    if !entry.ready(now) {
                        continue;
                    }
                    let cause = format!("{}:progress_idle", task_ref(operation));
                    let conditions = Conditions {
                        now_ms: now,
                        proactivity: provider.proactivity(),
                        desktop_usable,
                        voice_active: state.voice_lease.is_some(),
                        inflight: provider.active_turn().is_some()
                            || provider.background_turn().is_some(),
                        // This observation is rendered locally.
                        budget: companion_cognition::budget::State::Normal,
                        last_input_ms: (p.input || p.selecting).then_some(now),
                        focus_mode: state.quiet,
                        relevant: true,
                    };
                    if !matches!(
                        limiter.evaluate(
                            Trigger::AgentProgressIdle,
                            &cause,
                            Observed::New,
                            &conditions
                        ),
                        Wake::Cognize { .. }
                    ) {
                        continue;
                    }
                    notice_seq += 1;
                    let notice = Notice {
                        notice_id: format!("notice-{notice_seq}"),
                        context: context.clone(),
                        task_ref: task_ref(operation),
                        mode: "report_status".into(),
                        text: format!(
                            "已连续 {} 分钟没有观察到这个 Agent 任务的新进展，任务仍报告为运行中。",
                            agent_progress::INACTIVITY_MS / 60_000,
                        ),
                        explanation:
                            "来源是该任务通过校验的原生运行时事件。你可以打开任务面板查看。".into(),
                        evidence_refs: vec![task_evidence_id(
                            operation,
                            binding.reports,
                            TaskStatus::Running,
                        )],
                        offer: None,
                    };
                    if valid_notice(&notice) {
                        limiter.dispatched(&cause, now);
                        entry.show(notice.notice_id.clone());
                        if delivered.len() >= 64 {
                            delivered.clear();
                        }
                        delivered.insert(
                            notice.notice_id.clone(),
                            Delivered {
                                peer: peer_id,
                                cause,
                                displayed: false,
                                proactive_task: Some(operation.to_owned()),
                            },
                        );
                        notices.push(notice);
                    }
                }
                for operation in expired {
                    if let Some(notice_id) = monitor.clear(&operation) {
                        delivered.remove(&notice_id);
                        proactive_revoked.push((peer_id, notice_id));
                    }
                }
                for notice in notices {
                    p.queue(&Reply::CognitionNotice { notice })?;
                }
            }
            let (listening, playing) = companion_voice::boottime_ns()
                .map(|now| provider.ledger.voice_facts(now))
                .unwrap_or((false, false));
            let owner = state.possible_body.as_ref().and_then(|t| {
                peers
                    .values()
                    .find(|p| p.host.as_ref().is_some_and(|h| h.id == t.host_id))
            });
            let milestone_subject = owner.and_then(|peer| {
                let context = peer.context.as_ref()?;
                let (task, fact) = peer.tasks.current(Some(context))?;
                (peer.notices && fact.status == TaskStatus::Succeeded)
                    .then(|| (context.clone(), task.to_owned(), fact.revision))
            });
            let facts = Facts {
                local_calm_idle: owner.is_some_and(|peer| peer.local_calm_idle),
                quiet: state.quiet,
                idle_since: owner.map(|p| p.last_activity).unwrap_or(now),
                work_event: owner.and_then(|p| {
                    p.tasks.current(p.context.as_ref()).map(|(id, fact)| {
                        let rev = fact.revision;
                        format!(
                            "{}:{id}:{rev}",
                            p.host.as_ref().map(|h| h.id.as_str()).unwrap_or("")
                        )
                    })
                }),
                locked: state.locked,
                work: owner
                    .and_then(|p| p.tasks.current(p.context.as_ref()))
                    .map(|(_, fact)| match fact.status {
                        TaskStatus::Running => Work::Running,
                        TaskStatus::NeedsReview => Work::NeedsReview,
                        TaskStatus::Succeeded => Work::Succeeded,
                        TaskStatus::Failed => Work::Failed,
                        TaskStatus::Unknown => Work::Unknown,
                    })
                    .unwrap_or(Work::Unknown),
                listening,
                playing,
                hidden: state.mode == Presence::Hidden
                    || (state.desktop_observed && !state.desktop_known),
                input: owner.is_some_and(|p| p.input),
                selecting: owner.is_some_and(|p| p.selecting),
                ..Facts::default()
            };
            let (selected, source) = scheduler.tick_with_work(
                now,
                &facts,
                match state.motion.as_str() {
                    "full" => Motion::Full,
                    "static" => Motion::Static,
                    _ => Motion::Calm,
                },
            );
            let next = selected.map(|p| p.as_str()).unwrap_or("hidden");
            let next_work = owner.and_then(|peer| task_pose(&state, peer, source));
            // Compare by reference at the 100 ms scheduler cadence. Only
            // retain a new token and context when the visible binding changes.
            let work_changed = next_work
                != work_pose
                    .as_ref()
                    .map(|(token, hint)| (token, &hint.context, hint.status));
            if work_changed {
                work_pose = next_work.map(|(token, context, status)| {
                    (
                        token.clone(),
                        WorkPose {
                            context: context.clone(),
                            status,
                        },
                    )
                });
            }
            if let Some((context, task, revision)) =
                milestone_subject.filter(|(_, task, revision)| {
                    !facts.quiet
                        && !facts.hidden
                        && !facts.locked
                        && !facts.input
                        && !facts.selecting
                        && world.is_current(task, *revision, TaskStatus::Succeeded)
                })
            {
                if let Some(milestone) = facts
                    .work_event
                    .as_deref()
                    .and_then(|identity| scheduler.take_milestone_for(identity))
                {
                    notice_seq += 1;
                    let notice = Notice {
                        notice_id: format!("milestone-{notice_seq}"),
                        context: context.clone(),
                        task_ref: task_ref(&task),
                        mode: "report_status".into(),
                        text: milestone.text().into(),
                        explanation: format!(
                            "来自本轮 {} 个不同成功回执；切换窗口和重复回复不会增加次数。",
                            scheduler.success_count()
                        ),
                        evidence_refs: vec![task_evidence_id(
                            &task,
                            revision,
                            TaskStatus::Succeeded,
                        )],
                        offer: None,
                    };
                    if valid_notice(&notice) {
                        if let Some(peer) = peers.values_mut().find(|peer| {
                            peer.host
                                .as_ref()
                                .is_some_and(|host| host.id == context.host_id)
                        }) {
                            peer.queue(&Reply::CognitionNotice { notice })?;
                        }
                    }
                }
            }
            let pose_changed = pose != next;
            // Running and waiting for review share LookAt. Publish a new
            // owner snapshot for that transition even when the pose is held.
            if pose_changed || work_changed {
                pose = next.into();
                for p in peers.values_mut() {
                    if p.host.is_some() && (pose_changed || work_owner(&state, p).is_some()) {
                        p.queue(&snapshot(&state, &pose, work_pose.as_ref(), p))?
                    }
                }
            }
        }
        if let Some((owner, reply)) = cloud.poll_probe(&mut provider, &mut provider_probe) {
            provider_view_dirty = true;
            if let Some(peer) = peers.get_mut(&owner).filter(|p| p.provider_controls) {
                peer.queue(&reply)?;
            }
        }
        if std::mem::take(&mut provider_view_dirty) {
            let view = cloud.view(&provider);
            for peer in peers
                .values_mut()
                .filter(|p| p.provider_controls && p.admission.admitted)
            {
                peer.queue(&view)?;
            }
        }
        let policy_now = proactivity_now(start);
        proactivity_dirty |= proactivity.expire(policy_now);
        if std::mem::take(&mut proactivity_dirty) {
            let usable = !(state.locked || (state.desktop_observed && !state.desktop_known));
            for peer in peers
                .values_mut()
                .filter(|p| p.proactivity_controls && p.admission.admitted && !p.withdrawing)
            {
                let Some((context, host)) = peer.context.clone().zip(peer.host.as_ref()) else {
                    continue;
                };
                let view = if usable {
                    proactivity.view(
                        proactivity_task(&context, host, &world, &task_authority),
                        policy_now,
                        ProactivityStatus::Ready,
                    )
                } else {
                    proactivity_policy::Policy::default().view(
                        None,
                        policy_now,
                        ProactivityStatus::DesktopUnusable,
                    )
                };
                peer.queue(&Reply::ProactivityState { context, view })?;
            }
        }
        let owner_now = Instant::now();
        feedback.flush_due(owner_now);
        native_loss.refresh_owner_diagnostics(&state, &mut peers, owner_now)?;
        for (backend, id, request_id, binding_id, location) in owner_locations {
            native_loss.previous_owner_located(
                backend,
                id,
                &request_id,
                &binding_id,
                location,
                &mut peers,
                owner_now,
            )?;
        }
        for (id, revision) in owner_locates {
            native_loss.locate_previous_owner(id, revision, &state, &mut peers, owner_now)?;
        }
        let after_work = start.elapsed().as_millis() as u64;
        let mut next = last_tick.saturating_add(100);
        if let Some(deadline) = proactivity.deadline() {
            next = next.min(after_work.saturating_add(deadline.saturating_sub(policy_now)));
        }
        if let Some(wake) = wakes.iter().map(|wake| wake.due).min() {
            next = next.min(wake);
        }
        let worker_active = provider.active_turn().is_some()
            || provider.background_turn().is_some()
            || provider_probe.is_some();
        ready_sockets.clear();
        listener_interest.watch(&mut ready_sockets, false);
        for peer in peers.values_mut() {
            peer.socket
                .watch(&mut ready_sockets, peer.io.pending() != 0);
        }
        let timeout = socket_poll::timeout_ms(
            next.saturating_sub(after_work),
            worker_active,
            voice_pending
                .as_ref()
                .map(|pending| pending.deadline.saturating_duration_since(Instant::now())),
        );
        let ready = unsafe {
            libc::poll(
                ready_sockets.as_mut_ptr(),
                ready_sockets.len() as libc::nfds_t,
                timeout,
            )
        };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
            ready_sockets.clear();
        }
    }
}

/// A proposal waiting for the user's exact approval on its origin connection.
#[derive(Clone)]
struct PendingProposal {
    peer: u64,
    context: ContextRef,
    digest: String,
    action: ProposalAction,
}
#[derive(Clone)]
struct RetainedProcedureSource {
    plan_id: String,
    report_digest: String,
    grant: (u64, u64),
}

#[derive(Clone)]
enum ProposalAction {
    Watch {
        task_id: String,
        project_id: Option<String>,
        notify_on: Vec<TaskStatus>,
        ttl_ms: u64,
        decision_id: String,
    },
    /// The memory store's own review for the exact entry; approval commits it.
    Remember {
        review_id: u64,
        store_digest: String,
        procedure_source: Option<RetainedProcedureSource>,
    },
    /// Open the host's task composer prefilled; approval also watches the task.
    Handoff {
        title: String,
        goal: String,
        decision_id: String,
        repair: Option<plan_runtime::RepairStamp>,
    },
}
/// Title and goal for a handoff, from the model's offer and visible reasoning.
/// The user edits both in the task composer before anything is created.
fn handoff_text(
    offer: &companion_cognition::decision::Proposal,
    c: &validate::Committed,
) -> (String, String) {
    let first = offer.summary.lines().next().unwrap_or("").trim();
    let mut title: String = first.chars().take(80).collect();
    if title.is_empty() {
        title = "Eva 建议的任务".into();
    }
    let mut goal = format!(
        "{}\n\nEva 的说明：{}",
        offer.summary.trim(),
        c.utterance.trim()
    );
    if !c.evidence_refs.is_empty() {
        goal.push_str("\n依据：");
        goal.push_str(&c.evidence_refs.join(", "));
    }
    goal.push_str(
        "\n\n这是 Eva 根据任务状态回执提出的建议，没有附带终端输出。请在创建前确认目标与验证方式。",
    );
    if goal.len() > MAX_HANDOFF_GOAL {
        let mut cut = MAX_HANDOFF_GOAL;
        while !goal.is_char_boundary(cut) {
            cut -= 1;
        }
        goal.truncate(cut);
    }
    (title, goal)
}
fn proposal_digest(id: &str, context: &ContextRef, change: &ProposalChange) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(id, context, change)).unwrap_or_default())
    )
}

fn next_proposal_id(seq: &mut u64) -> String {
    *seq += 1;
    format!("prop-{seq}")
}

fn report_procedure_proposal(
    peer: u64,
    context: &ContextRef,
    value: String,
    source: RetainedProcedureSource,
    memories: &mut memory_gateway::Gateway,
    seq: &mut u64,
) -> Result<(CognitionProposal, PendingProposal), String> {
    let project_id = context.project_id.clone().ok_or("memory_scope_denied")?;
    let scope = MemoryScope::Project(project_id);
    let key = format!("procedure-{}", source.report_digest);
    let source_event_id = format!("retained-plan-report:{}", source.report_digest);
    let source_refs = vec![source_event_id.clone()];
    let change = ProposalChange::Remember {
        scope: scope.clone(),
        key: key.clone(),
        value: value.clone(),
        memory_kind: "procedure".into(),
        supersedes: None,
        source_refs: source_refs.clone(),
    };
    let proposal_id = next_proposal_id(seq);
    let proposal = CognitionProposal {
        digest: proposal_digest(&proposal_id, context, &change),
        proposal_id,
        context: context.clone(),
        change,
        explanation: "Review a Procedure draft from the verified project plan report.".into(),
    };
    if !valid_proposal(&proposal) {
        return Err("memory_invalid_or_limit".into());
    }
    let (review_id, store_digest, _) = memories.propose_candidate(
        peer,
        context,
        &scope,
        &key,
        &value,
        &source_event_id,
        None,
        companion_memory::Provenance {
            origin: companion_memory::Origin::User,
            kind: companion_memory::Kind::Procedure,
            source_refs,
        },
    )?;
    let pending = PendingProposal {
        peer,
        context: context.clone(),
        digest: proposal.digest.clone(),
        action: ProposalAction::Remember {
            review_id,
            store_digest,
            procedure_source: Some(source),
        },
    };
    Ok((proposal, pending))
}

fn repair_proposal(
    peer: u64,
    context: &ContextRef,
    preview: plan_runtime::RepairPreview,
) -> Result<(CognitionProposal, PendingProposal), &'static str> {
    let id = crate::storage::random_id()
        .map(|id| format!("repair-{id}"))
        .map_err(|_| "plan_repair_unavailable")?;
    let title = "Repair failed plan verification".to_owned();
    let change = ProposalChange::AgentTask {
        title: title.clone(),
        goal: preview.goal.clone(),
    };
    let proposal = CognitionProposal {
        digest: proposal_digest(&id, context, &change),
        proposal_id: id.clone(),
        context: context.clone(),
        change,
        explanation:
            "Review the authenticated validation receipt before opening a new repair task.".into(),
    };
    if !valid_proposal(&proposal) {
        return Err("plan_repair_unavailable");
    }
    let pending = PendingProposal {
        peer,
        context: context.clone(),
        digest: proposal.digest.clone(),
        action: ProposalAction::Handoff {
            title,
            goal: preview.goal,
            decision_id: id,
            repair: Some(preview.stamp),
        },
    };
    Ok((proposal, pending))
}

/// Proposals from a committed explicit-dialogue decision: a `watch_task` offer
/// and each memory candidate. Nothing is created or saved until approval.
fn decision_proposals(
    peer: u64,
    context: &ContextRef,
    c: &validate::Committed,
    world: &World,
    memories: &mut memory_gateway::Gateway,
    seq: &mut u64,
    delegation: bool,
) -> Vec<(CognitionProposal, String, PendingProposal)> {
    let mut out = Vec::new();
    // An agent-task offer becomes an approvable handoff only for a host that can
    // open its own task composer; elsewhere it stays the labelled text it was.
    if let Some(offer) = c
        .offer
        .as_ref()
        .filter(|o| delegation && o.kind == ProposalKind::OfferAgentTask)
    {
        let (title, goal) = handoff_text(offer, c);
        let change = ProposalChange::AgentTask {
            title: title.clone(),
            goal: goal.clone(),
        };
        let id = next_proposal_id(seq);
        let proposal = CognitionProposal {
            digest: proposal_digest(&id, context, &change),
            proposal_id: id.clone(),
            context: context.clone(),
            change,
            explanation: c.explanation.trim().into(),
        };
        if valid_proposal(&proposal) {
            out.push((
                proposal.clone(),
                id,
                PendingProposal {
                    peer,
                    context: context.clone(),
                    digest: proposal.digest,
                    action: ProposalAction::Handoff {
                        title,
                        goal,
                        decision_id: c.decision_id.clone(),
                        repair: None,
                    },
                },
            ));
        }
    }
    if let Some(offer) = c
        .offer
        .as_ref()
        .filter(|o| o.kind == ProposalKind::WatchTask)
    {
        if let Some(task_id) = offer.target_ref.strip_prefix("task:") {
            let project_id = world
                .latest(task_id)
                .and_then(|e| e.project_id.clone())
                .or_else(|| {
                    (context.task_id.as_deref() == Some(task_id))
                        .then(|| context.project_id.clone())
                        .flatten()
                });
            let notify_on = goals::default_notify_on();
            let change = ProposalChange::WatchTask {
                task_ref: offer.target_ref.clone(),
                notify_on: notify_on.clone(),
                expires_at_ms: unix_millis().saturating_add(goals::DEFAULT_TTL_MS),
            };
            let id = next_proposal_id(seq);
            let proposal = CognitionProposal {
                digest: proposal_digest(&id, context, &change),
                proposal_id: id.clone(),
                context: context.clone(),
                change,
                explanation: c.explanation.trim().into(),
            };
            if valid_proposal(&proposal) {
                out.push((
                    proposal.clone(),
                    id,
                    PendingProposal {
                        peer,
                        context: context.clone(),
                        digest: proposal.digest,
                        action: ProposalAction::Watch {
                            task_id: task_id.into(),
                            project_id,
                            notify_on,
                            ttl_ms: goals::DEFAULT_TTL_MS,
                            decision_id: c.decision_id.clone(),
                        },
                    },
                ));
            }
        }
    }
    for m in &c.memory_candidates {
        let scope = match (&m.supersedes, m.candidate.scope) {
            (Some(t), _) => t.scope.clone(),
            (None, MemoryScopeHint::Global) => MemoryScope::Global,
            (None, MemoryScopeHint::Project) => match &context.project_id {
                Some(p) => MemoryScope::Project(p.clone()),
                None => continue,
            },
            (None, MemoryScopeHint::Task) => match &context.task_id {
                Some(t) => MemoryScope::Task(t.clone()),
                None => continue,
            },
        };
        let (kind, kind_name) = match m.candidate.kind {
            MemoryKindHint::Note => (companion_memory::Kind::Note, "note"),
            MemoryKindHint::Preference => (companion_memory::Kind::Preference, "preference"),
            MemoryKindHint::ProjectKnowledge => (
                companion_memory::Kind::ProjectKnowledge,
                "project_knowledge",
            ),
            MemoryKindHint::Experience => (companion_memory::Kind::Experience, "experience"),
            MemoryKindHint::Procedure => (companion_memory::Kind::Procedure, "procedure"),
        };
        let key = {
            use sha2::{Digest, Sha256};
            let h = format!("{:x}", Sha256::digest(m.candidate.content.as_bytes()));
            format!("eva-{}", &h[..12])
        };
        let value = m.candidate.content.trim().to_owned();
        let Ok((review_id, store_digest, key)) = memories.propose_candidate(
            peer,
            context,
            &scope,
            &key,
            &value,
            &c.decision_id,
            m.supersedes.as_ref().map(|t| (t.entry_id, t.revision)),
            companion_memory::Provenance {
                origin: companion_memory::Origin::EvaSuggestion,
                kind,
                source_refs: m.candidate.evidence_refs.clone(),
            },
        ) else {
            continue;
        };
        let change = ProposalChange::Remember {
            scope,
            key,
            value,
            memory_kind: kind_name.into(),
            supersedes: m.supersedes.as_ref().map(|t| t.entry_id),
            source_refs: m.candidate.evidence_refs.clone(),
        };
        let id = next_proposal_id(seq);
        let proposal = CognitionProposal {
            digest: proposal_digest(&id, context, &change),
            proposal_id: id.clone(),
            context: context.clone(),
            change,
            explanation: c.explanation.trim().into(),
        };
        if !valid_proposal(&proposal) {
            memories.cancel_candidate(peer, review_id);
            continue;
        }
        out.push((
            proposal.clone(),
            id,
            PendingProposal {
                peer,
                context: context.clone(),
                digest: proposal.digest,
                action: ProposalAction::Remember {
                    review_id,
                    store_digest,
                    procedure_source: None,
                },
            },
        ));
    }
    out
}

/// Use the request's wire format even if the peer supports both versions.
fn goal_action_reply(receipt: Option<(String, ContextRef)>, status: String) -> Reply {
    match receipt {
        Some((request_id, context)) => Reply::GoalActionResult {
            request_id,
            context,
            status,
        },
        None => Reply::CognitionProposalResult {
            proposal_id: None,
            status,
        },
    }
}

/// A goal is listed (and may be stopped) where its task is visible: the same
/// explicit project, or the exact current task.
fn goal_visible(g: &Goal, c: &ContextRef) -> bool {
    tool::book_visible(g, c)
}

fn scoped_evidence_current(
    env: &validate::RuntimeEnvelope,
    context: Option<&ContextRef>,
    plans: &plan_runtime::Store,
    log: &operation_log::Log,
    retained_archive: Option<&plan_report::Archive>,
) -> bool {
    let same_context = context == Some(&env.context);
    env.evidence.values().all(|fact| match fact {
        Evidence::PlanProgress { plan_id, digest } => {
            same_context
                && plans
                    .conversation_progress(&env.context, log, plan_id.as_deref())
                    .is_ok_and(|(_, current)| current == *digest)
        }
        Evidence::ProjectValidationHistory {
            outcome,
            plan_id,
            cursor,
            digest,
        } => {
            same_context
                && project_validation_history(
                    &env.context,
                    *outcome,
                    plan_id.as_deref(),
                    cursor.as_deref(),
                    plans,
                    log,
                )
                .is_ok_and(|(_, current)| current == *digest)
        }
        Evidence::RetainedPlanReport {
            plan_id,
            cursor,
            digest,
        } => {
            same_context
                && retained_archive.is_some_and(|archive| {
                    archive
                        .conversation_report(
                            plans,
                            &env.context,
                            plan_id.as_deref(),
                            cursor.as_deref(),
                        )
                        .is_ok_and(|(_, current)| current == *digest)
                })
        }
        _ => true,
    })
}

fn project_validation_history(
    context: &ContextRef,
    outcome: ValidationHistoryOutcome,
    plan_id: Option<&str>,
    cursor: Option<&str>,
    plans: &plan_runtime::Store,
    log: &operation_log::Log,
) -> Result<(serde_json::Value, String), &'static str> {
    let plan_access = plans
        .validation_history_access(context, log, plan_id)
        .map_err(|reason| {
            if cursor.is_some() && matches!(reason, "plan_not_visible" | "project_scope_required") {
                "validation_history_cursor_stale"
            } else {
                reason
            }
        })?;
    let selected_plan = plan_id
        .map(|id| {
            plans
                .control_revision(id, context)
                .map(|revision| (id, revision))
        })
        .transpose()?;
    log.project_validation_history(context, outcome, selected_plan, &plan_access, cursor)
}

fn scoped_tool_result(
    snapshot: Result<(serde_json::Value, String), &'static str>,
    prefix: &str,
    data_key: &str,
    evidence: impl FnOnce(String) -> Evidence,
) -> ToolResult {
    match snapshot {
        Ok((data, digest)) => {
            let id = format!("{prefix}:{digest}");
            let output = serde_json::json!({"evidence_id": id, (data_key): data});
            if output.to_string().len() > tool::MAX_OUTPUT {
                return ToolResult::refused("output_too_large");
            }
            ToolResult {
                output,
                evidence: std::collections::BTreeMap::from([(id, evidence(digest))]),
                ok: true,
            }
        }
        Err(reason) => ToolResult::refused(reason),
    }
}

struct ToolState<'a> {
    world: &'a World,
    goals: Option<&'a GoalBook>,
    memories: &'a memory_gateway::Gateway,
    plans: &'a plan_runtime::Store,
    retained_archive: Option<&'a plan_report::Archive>,
    operations: &'a mut operation_log::Log,
}

/// Run one model-requested tool against local state, inside the turn's scope.
/// Every call is written to the operation ledger as dispatched before it runs
/// and settled after; unknown names or malformed arguments run nothing.
fn run_tool(
    call: &companion_openai::FunctionCall,
    env: &mut validate::RuntimeEnvelope,
    scopes: &[MemoryScope],
    state: ToolState<'_>,
) -> (ToolResult, String) {
    let parsed = match tool::parse_call(&call.name, &call.arguments) {
        Ok(p) => p,
        Err(e) => {
            let reason = match e {
                tool::CallError::UnknownTool => "unknown_tool",
                tool::CallError::Malformed => "malformed_arguments",
            };
            return (ToolResult::refused(reason), format!("refused:{reason}"));
        }
    };
    let label = parsed.label();
    let op = match state
        .operations
        .dispatch(parsed.tool().name(), &call.arguments)
    {
        Ok(op) => op,
        Err(reason) => return (ToolResult::refused(reason), format!("{label} ✗")),
    };
    let context = env.context.clone();
    let mut result = match &parsed {
        ToolCall::GetTaskStatus { task_ref } => {
            tool::task_status(state.world, Scope::of(&context), &env.targets, task_ref)
        }
        ToolCall::ListGoals => tool::goals(state.goals, &context),
        ToolCall::GetPlanProgress { plan_id } => scoped_tool_result(
            state
                .plans
                .conversation_progress(&context, state.operations, plan_id.as_deref()),
            "plan-progress",
            "untrusted_plan_progress",
            |digest| Evidence::PlanProgress {
                plan_id: plan_id.clone(),
                digest,
            },
        ),
        ToolCall::GetProjectValidationHistory {
            outcome,
            plan_id,
            cursor,
        } => scoped_tool_result(
            project_validation_history(
                &context,
                *outcome,
                plan_id.as_deref(),
                cursor.as_deref(),
                state.plans,
                state.operations,
            ),
            "validation-history",
            "untrusted_project_validation_history",
            |digest| Evidence::ProjectValidationHistory {
                outcome: *outcome,
                plan_id: plan_id.clone(),
                cursor: cursor.clone(),
                digest,
            },
        ),
        ToolCall::GetRetainedPlanReport { plan_id, cursor } => scoped_tool_result(
            state
                .retained_archive
                .ok_or("plan_report_not_visible")
                .and_then(|archive| {
                    archive.conversation_report(
                        state.plans,
                        &context,
                        plan_id.as_deref(),
                        cursor.as_deref(),
                    )
                }),
            "retained-plan-report",
            "untrusted_retained_plan_report",
            |digest| Evidence::RetainedPlanReport {
                plan_id: plan_id.clone(),
                cursor: cursor.clone(),
                digest,
            },
        ),
        ToolCall::SearchMemory { query, scope } => {
            let scope = match scope {
                MemoryScopeHint::Global => Some(MemoryScope::Global),
                MemoryScopeHint::Project => context.project_id.clone().map(MemoryScope::Project),
                MemoryScopeHint::Task => context.task_id.clone().map(MemoryScope::Task),
            };
            match scope {
                // Only scopes the user already allowed for this pane's retrieval.
                Some(scope) if scopes.contains(&scope) => {
                    match state.memories.search_items(
                        &context,
                        std::slice::from_ref(&scope),
                        query,
                        unix_millis(),
                    ) {
                        Err(reason) => ToolResult::refused(&reason),
                        Ok(items) => {
                            let start = env.next_memory_index();
                            let mut evidence = std::collections::BTreeMap::new();
                            let listed: Vec<serde_json::Value> = items
                                .iter()
                                .enumerate()
                                .map(|(i, m)| {
                                    let id = format!("mem:{}", start + i);
                                    evidence.insert(
                                        id.clone(),
                                        companion_cognition::world::Evidence::Memory {
                                            entry_id: m.entry_id,
                                            revision: m.revision,
                                            scope: m.scope.clone(),
                                        },
                                    );
                                    m.model_view(&id)
                                })
                                .collect();
                            ToolResult {
                                output: serde_json::json!({"untrusted_memory": listed}),
                                evidence,
                                ok: true,
                            }
                        }
                    }
                }
                _ => ToolResult::refused("scope_not_consented"),
            }
        }
    };
    if result.ok && !env.add_evidence(std::mem::take(&mut result.evidence)) {
        result = ToolResult::refused("evidence_limit");
    }
    state.operations.settle(&op, result.ok, &call.call_id);
    let mark = if result.ok { "✓" } else { "✗" };
    (result, format!("{label} {mark}"))
}
fn goal_views(b: &GoalBook, c: &ContextRef) -> Vec<GoalView> {
    let mut v: Vec<GoalView> = b
        .active()
        .filter(|g| goal_visible(g, c))
        .map(|g| GoalView {
            goal_id: g.goal_id.clone(),
            task_ref: task_ref(&g.task_id),
            notify_on: g.notify_on.clone(),
            expires_at_ms: g.expires_at_ms,
            origin: match g.origin {
                goals::Origin::Explicit => "explicit",
                goals::Origin::ApprovedSuggestion { .. } => "approved_suggestion",
            }
            .into(),
        })
        .collect();
    v.reverse();
    v.truncate(MAX_GOALS_LISTED);
    v
}
/// The local, model-free notice for a fulfilled goal.
fn goal_notice(
    g: &Goal,
    notice_id: String,
    context: &ContextRef,
    handoff: Option<&str>,
) -> Option<Notice> {
    let o = g.outcome.as_ref()?;
    let what = match o.status {
        TaskStatus::Failed => "失败了",
        TaskStatus::Succeeded => "成功了",
        TaskStatus::NeedsReview => "需要你审阅",
        TaskStatus::Running | TaskStatus::Unknown => return None,
    };
    let (text, explanation) = if g.task_id.starts_with("op-") {
        (
            format!(
                "交给 Agent 的任务「{}」{what}。",
                handoff.unwrap_or("Eva 建议的任务")
            ),
            "这是你批准的 Agent 交接；状态来自终端的任务面板，接受或合并仍在那里由你决定。",
        )
    } else if g.task_id.starts_with("gtk-shell:")
        || g.task_id.starts_with("ember-")
        || g.task_id.starts_with("aether-")
        || (g.task_id.starts_with("frost-")
            && g.task_id.contains(":pane-")
            && g.task_id.contains(":task-"))
    {
        (
            format!("你让我盯着的终端命令{what}。"),
            if o.status == TaskStatus::Failed {
                "我收到来源终端的失败状态回执。回到来源终端，打开失败命令的 Eva 分析入口，确认输出后再继续排查。"
            } else {
                "我收到来源终端的命令状态回执，完成提醒已经送到你当前使用的窗口。"
            },
        )
    } else {
        (
            format!(
                "你让我盯着的 {} {what}（第 {} 次运行）。",
                task_ref(&g.task_id),
                o.revision
            ),
            "这是你批准的盯任务目标；我只看到任务状态回执，没有输出内容。",
        )
    };
    let notice = Notice {
        notice_id,
        context: context.clone(),
        task_ref: task_ref(&g.task_id),
        mode: "report_status".into(),
        text,
        explanation: explanation.into(),
        evidence_refs: vec![task_evidence_id(&g.task_id, o.revision, o.status)],
        offer: None,
    };
    valid_notice(&notice).then_some(notice)
}
/// A new task fact waiting for the proactive wake filter.
struct Wakeup {
    cause: String,
    trigger: Trigger,
    event: TaskEvent,
    due: u64,
    first_seen: u64,
}
/// A deferred fact older than this is no longer news.
const WAKE_PATIENCE_MS: u64 = 5 * 60 * 1000;
/// An event-started turn and where its notice may go.
struct BackgroundTurn {
    peer: u64,
    context: ContextRef,
    cause: String,
    task_id: String,
    task_ref: String,
    evidence_id: String,
}
struct Delivered {
    peer: u64,
    cause: String,
    displayed: bool,
    proactive_task: Option<String>,
}

fn revoke_validation_notice(
    displayed: Option<validation_notices::Displayed>,
    delivered: &mut HashMap<String, Delivered>,
    revoked: &mut Vec<(u64, String)>,
) {
    revoke_local_notice(
        displayed.map(|entry| (entry.peer, entry.notice_id)),
        delivered,
        revoked,
    );
}

fn revoke_local_notice(
    displayed: Option<(u64, String)>,
    delivered: &mut HashMap<String, Delivered>,
    revoked: &mut Vec<(u64, String)>,
) {
    if let Some((peer, notice_id)) = displayed {
        delivered.remove(&notice_id);
        revoked.push((peer, notice_id));
    }
}

fn operation_context_matches(
    context: &ContextRef,
    operation: &str,
    binding: &operation_log::Binding,
) -> bool {
    context.project_id == binding.project_id
        && (binding.project_id.is_some()
            || context.task_id.as_deref() == Some(operation)
            || (context.task_id.is_some() && context.task_id == binding.created))
}

fn proactivity_now(start: Instant) -> u64 {
    companion_voice::boottime_ns()
        .map(|ns| ns / 1_000_000)
        .unwrap_or_else(|| start.elapsed().as_millis() as u64)
}

fn proactivity_task<'a>(
    context: &'a ContextRef,
    host: &Host,
    world: &World,
    authority: &task_authority::Authority,
) -> Option<&'a str> {
    let task = context.task_id.as_deref()?;
    let project = authority.project_for(host, task).ok()?;
    let event = world.latest(task)?;
    (context.project_id == project && event.project_id == project).then_some(task)
}
fn trigger_name(t: Trigger) -> &'static str {
    match t {
        Trigger::TaskFailed => "task_failed",
        Trigger::AgentProgressIdle => "agent_progress_idle",
        Trigger::ValidationFailed => "validation_failed",
        Trigger::ProjectDependencyConflict => "project_dependency_conflict",
        Trigger::TerminalHostExit => "terminal_host_exit",
        Trigger::TaskNeedsReview => "task_needs_review",
        Trigger::TaskSucceeded => "task_succeeded",
        Trigger::TaskRunning => "task_running",
        Trigger::TaskUnknown => "task_unknown",
        Trigger::GoalExpired => "goal_expired",
    }
}
fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}
fn read_provider_config(dir: &std::path::Path) -> Result<companion_openai::Config, &'static str> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("provider.json"))
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "provider_absent"
            } else {
                "provider_config_read"
            }
        })?;
    let m = file.metadata().map_err(|_| "provider_metadata")?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err("provider_config_not_private");
    }
    let mut bytes = vec![];
    file.take(8193)
        .read_to_end(&mut bytes)
        .map_err(|_| "provider_read")?;
    if bytes.len() > 8192 {
        return Err("provider_config_limit");
    }
    companion_protocol::strict_json::parse(&bytes).map_err(|_| "provider_duplicate_or_json")?;
    serde_json::from_slice(&bytes).map_err(|_| "provider_schema")
}

fn load_provider(dir: &std::path::Path) -> (providers::Service, Option<String>) {
    let result = (|| -> Result<providers::Service, String> {
        let config = read_provider_config(dir)?;
        #[cfg(debug_assertions)]
        if env::var("EVA_COMPANION_FIXTURE_TRANSPORT").as_deref() == Ok("1") {
            eprintln!("EVA provider uses the SIMULATED fixture transport (debug build only)");
            return providers::Service::with_fixture(config, dir)
                .map_err(|_| "provider_invalid".into());
        }
        providers::Service::from_config(config).map_err(|_| "provider_invalid".into())
    })();
    match result {
        Ok(service) => (service, None),
        Err(reason) => (
            providers::Service::disabled(),
            if reason == "provider_absent" {
                None
            } else {
                Some(reason)
            },
        ),
    }
}
/// Explicit metadata-only diagnostics; never emits PCM, transcript, model input,
/// task data, credentials or desktop action permissions.
fn trace_voice(enabled: bool, record: Option<serde_json::Value>) {
    if enabled {
        if let Some(record) = record {
            eprintln!("EVA voice ledger {record}");
        }
    }
}
#[cfg(test)]
mod legacy_body_operator_tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn legacy_body_retirement_requires_confirmation_and_an_offline_profile() {
        let dir = env::temp_dir().join(format!("eva-retire-{}", random_id().unwrap()));
        let boot = "01".repeat(16);
        let session = "old-session";
        let arguments = || {
            [
                dir.as_os_str().to_owned(),
                session.into(),
                boot.as_str().into(),
                "1".into(),
                "--confirm-old-body-gone".into(),
            ]
            .into_iter()
        };
        assert_eq!(
            retire_legacy_body(arguments()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!dir.exists());

        let store = Store::open(&dir).unwrap();
        let host = Host {
            id: "old-host".into(),
            incarnation: 1,
            surface_id: "old-surface".into(),
            retirement: RetirementCapability::NativePresented,
        };
        let state = State::new("eva".into(), boot.clone(), session.into());
        let (state, _) = state.request(host.clone()).unwrap();
        let (state, _) = state.prepared(&host, 1).unwrap();
        let token = state.possible_body.clone().unwrap();
        store.commit(&state).unwrap();
        assert_eq!(
            retire_legacy_body(arguments()).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(store);

        let journal = dir.join("residence.json");
        let original = fs::read(&journal).unwrap();
        assert!(retire_legacy_body(arguments().take(4)).is_err());
        assert!(retire_legacy_body(arguments().chain([OsString::from("extra")])).is_err());
        assert_eq!(fs::read(&journal).unwrap(), original);
        retire_legacy_body(arguments()).unwrap();
        let retired = Store::open(&dir).unwrap().load().unwrap().unwrap();
        assert!(retired.possible_body.is_none());
        assert_eq!(retired.retired_tokens, vec![token]);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod peer_backpressure_tests {
    use super::*;
    #[test]
    fn one_hundred_twenty_nine_replies_isolate_only_slow_peer() {
        let mut slow_failed = false;
        let mut healthy_failed = false;
        let mut depth = 0;
        for _ in 0..129 {
            let result = if depth < 128 {
                depth += 1;
                Ok(())
            } else {
                Err(io::Error::new(io::ErrorKind::WouldBlock, "bounded queue"))
            };
            isolate_delivery(&mut slow_failed, result);
        }
        isolate_delivery(&mut healthy_failed, Ok(()));
        assert!(slow_failed);
        assert!(!healthy_failed);
        assert_eq!(depth, 128);
        let s = State::new("eva".into(), "boot".into(), "session".into());
        let h = Host {
            id: "slow".into(),
            incarnation: 1,
            surface_id: "surface".into(),
            retirement: RetirementCapability::NativePresented,
        };
        let (s, _) = s.request(h.clone()).unwrap();
        let (s, _) = s.prepared(&h, 1).unwrap();
        let n = s.disconnected("slow");
        assert_eq!(n.possible_body, s.possible_body);
        assert!(n.revoke_intent);
        assert_eq!(n.phase, Phase::RecoveryBlocked);
    }
}
