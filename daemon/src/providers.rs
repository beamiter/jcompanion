//! Daemon-only network worker. curl is executed directly (never a shell); keys
//! travel through stdin, not arguments, frontend payloads, Debug, or logs.
//! No transport is invoked except by a successful explicit start().
use crate::dialogue::{Ledger, Publisher, Route};
use crate::{cognition_turns, credentials, usage_ledger};
use companion_cognition::{
    budget::Lane,
    decision::DecisionProposal,
    validate::{Committed, Reject},
    world::Snapshot,
};
#[cfg(test)]
use companion_openai::DecisionVersion;
use companion_openai::{self as adapter, Config, ContextRef, Error, Suggestion, UserTurn};
use companion_protocol::provider::{CloudMode, ModelRole};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    os::fd::AsFd,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
pub trait Transport: Send + Sync + 'static {
    fn send(
        &self,
        config: &Config,
        body: &[u8],
        cancel: &AtomicBool,
    ) -> Result<(u16, Vec<u8>), Error>;
}
/// Contains no credentials. Only this implementation reads the daemon credential.
pub struct CurlTransport;
fn quote(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
    )
}
impl Transport for CurlTransport {
    fn send(
        &self,
        config: &Config,
        body: &[u8],
        cancel: &AtomicBool,
    ) -> Result<(u16, Vec<u8>), Error> {
        self.send_observed(config, body, cancel, || {})
    }
}

impl CurlTransport {
    pub fn send_observed(
        &self,
        config: &Config,
        body: &[u8],
        cancel: &AtomicBool,
        on_first_output: impl FnOnce(),
    ) -> Result<(u16, Vec<u8>), Error> {
        config.validate()?;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        let key = credentials::resolve(&config.credential, cancel)?;
        let config_stdin=format!("url = {}\nrequest = \"POST\"\nheader = {}\nheader = \"Content-Type: application/json\"\ndata-binary = {}\n",quote(&config.endpoint),quote(&format!("Authorization: Bearer {key}")),quote(std::str::from_utf8(body).map_err(|_|Error::Malformed)?));
        // -q must be first: never read ambient curlrc. No redirects or custom URL. Trusted proxy/TLS policy is preserved.
        let mut child = Command::new("/usr/bin/curl")
            .args([
                "-q",
                "--silent",
                "--no-buffer",
                "--proto",
                "=https",
                "--max-redirs",
                "0",
                "--connect-timeout",
                "10",
                "--max-time",
                &format!("{:.3}", config.timeout_ms as f64 / 1000.0),
                "--write-out",
                "\n%{http_code}",
                "--config",
                "-",
            ])
            .env_remove("EVA_COMPANION_OPENAI_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Transport)?;
        let start = Instant::now();
        let deadline = Duration::from_millis(config.timeout_ms);
        let check = || {
            if cancel.load(Ordering::Acquire) {
                Err(Error::Cancelled)
            } else if start.elapsed() >= deadline {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        };
        let result = (|| {
            let mut input = child.stdin.take().ok_or(Error::Transport)?;
            credentials::nonblocking(input.as_fd()).map_err(|_| Error::Transport)?;
            let mut pending = config_stdin.as_bytes();
            while !pending.is_empty() {
                check()?;
                match input.write(pending) {
                    Ok(0) => return Err(Error::Transport),
                    Ok(n) => pending = &pending[n..],
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return Err(Error::Transport),
                }
            }
            drop(input);
            let mut out = child.stdout.take().ok_or(Error::Transport)?;
            credentials::nonblocking(out.as_fd()).map_err(|_| Error::Transport)?;
            let mut bytes = Vec::new();
            let mut decoder = config.stream.then(adapter::sse::ResponseStream::default);
            let mut on_first_output = Some(on_first_output);
            let mut stream_error = None;
            let limit = if config.stream {
                adapter::sse::MAX_STREAM_BYTES
            } else {
                adapter::MAX_ENVELOPE
            };
            let mut buf = [0u8; 8192];
            loop {
                check()?;
                match out.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if bytes.len() + n > limit + 4 {
                            return Err(Error::TooLarge);
                        }
                        // curl's last four bytes are the local HTTP-status trailer.
                        // Feed preceding bytes as they arrive. A JSON HTTP error
                        // can arrive instead of SSE, so defer framing errors
                        // until the real HTTP status is available.
                        let fed = bytes.len().saturating_sub(4);
                        bytes.extend_from_slice(&buf[..n]);
                        if let Some(decoder) = decoder.as_mut().filter(|_| stream_error.is_none()) {
                            stream_error = decoder
                                .feed(&bytes[fed..bytes.len().saturating_sub(4)])
                                .err();
                            if let Some(observe) = on_first_output
                                .take_if(|_| stream_error.is_none() && decoder.saw_output_text())
                            {
                                observe();
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return Err(Error::Transport),
                }
            }
            let status = loop {
                check()?;
                if let Some(status) = child.try_wait().map_err(|_| Error::Transport)? {
                    break status;
                }
                thread::sleep(Duration::from_millis(5));
            };
            if !status.success() {
                return Err(match status.code() {
                    Some(5 | 97) => Error::Proxy,
                    Some(6 | 7 | 35 | 51 | 60) => Error::Connection,
                    Some(28) => Error::Timeout,
                    _ => Error::Transport,
                });
            }
            let split = bytes.len().checked_sub(4).ok_or(Error::Transport)?;
            let trailer = &bytes[split..];
            if trailer[0] != b'\n' || !trailer[1..].iter().all(u8::is_ascii_digit) {
                return Err(Error::Transport);
            }
            let status = trailer[1..]
                .iter()
                .fold(0u16, |http, digit| http * 10 + u16::from(digit - b'0'));
            bytes.truncate(split);
            if let Some(decoder) = decoder.filter(|_| (200..300).contains(&status)) {
                if let Some(error) = stream_error {
                    return Err(error);
                }
                bytes = decoder.finish()?;
            }
            Ok((status, bytes))
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }
}
/// What the origin card receives. `Decision` passed the local commit check;
/// `Rejected` means the model answered but nothing from it was applied.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Suggestion(Suggestion),
    Decision(Committed),
    Rejected(Reject),
    /// The model asked for one tool. The turn keeps its slot until the caller
    /// answers with `submit_tool_output` (or cancels).
    ToolCall(adapter::FunctionCall),
}
/// Simulated provider for real-daemon IPC contracts. Compiled only into debug
/// builds and enabled only by `EVA_COMPANION_FIXTURE_TRANSPORT=1`: it never opens
/// a network connection or reads a credential. Responses are served in order
/// from `PROFILE/provider-fixture-responses.json`
/// (`[{"status":200,"body":{..},"delay_ms":0}]`)
/// and each request body is appended to `PROFILE/provider-fixture-requests.jsonl`.
#[cfg(debug_assertions)]
pub struct FixtureTransport {
    dir: std::path::PathBuf,
    served: std::sync::atomic::AtomicUsize,
}
#[cfg(debug_assertions)]
impl FixtureTransport {
    pub fn new(dir: &std::path::Path) -> Self {
        Self {
            dir: dir.to_owned(),
            served: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Hold an already parsed worker success. Unlike delaying a fixture
    /// response, this exercises delivery after the worker's cancel check.
    fn hold_parsed(
        &self,
        turn_id: &str,
        cancel: &AtomicBool,
    ) -> Option<(std::path::PathBuf, bool)> {
        use std::fs;

        let gate = self.dir.join("provider-fixture-completion");
        fs::remove_file(gate.join("hold")).ok()?;
        fs::write(gate.join("parsed"), turn_id).ok()?;
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut cancellation_recorded = false;
        while Instant::now() < deadline {
            if !cancellation_recorded && cancel.load(Ordering::Acquire) {
                cancellation_recorded = fs::write(gate.join("cancelled"), turn_id).is_ok();
            }
            if gate.join("release").is_file() {
                return Some((gate, true));
            }
            thread::sleep(Duration::from_millis(5));
        }
        Some((gate, false))
    }
}
#[cfg(debug_assertions)]
impl Transport for FixtureTransport {
    fn send(
        &self,
        config: &Config,
        body: &[u8],
        cancel: &AtomicBool,
    ) -> Result<(u16, Vec<u8>), Error> {
        config.validate()?;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("provider-fixture-requests.jsonl"))
            .map_err(|_| Error::Transport)?;
        log.write_all(body).map_err(|_| Error::Transport)?;
        log.write_all(b"\n").map_err(|_| Error::Transport)?;
        let bytes = std::fs::read(self.dir.join("provider-fixture-responses.json"))
            .map_err(|_| Error::Transport)?;
        let all: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| Error::Transport)?;
        let i = self.served.fetch_add(1, Ordering::SeqCst);
        let item = all.get(i).ok_or(Error::Transport)?;
        let until = Instant::now() + Duration::from_millis(item["delay_ms"].as_u64().unwrap_or(0));
        while Instant::now() < until {
            if cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            thread::sleep(Duration::from_millis(5));
        }
        let status = item["status"].as_u64().ok_or(Error::Transport)? as u16;
        let body = serde_json::to_vec(&item["body"]).map_err(|_| Error::Transport)?;
        Ok((status, body))
    }
}
pub struct Completion {
    pub turn_id: String,
    pub context: ContextRef,
    pub lane: Lane,
    pub result: Result<Outcome, Error>,
    /// Tools this turn used, in order (labels only).
    pub tool_trace: Vec<String>,
}
enum Parsed {
    Suggestion(Suggestion),
    Decision(DecisionProposal),
    Step(adapter::Step, Vec<serde_json::Value>),
}
struct WorkerDone {
    turn_id: String,
    context: ContextRef,
    result: Result<Parsed, Error>,
    usage: Option<adapter::Usage>,
}
enum Parser {
    V1(BTreeSet<String>),
    V2,
    FailedCommand(adapter::SelectedEvidence),
    V2Tools,
}
/// A turn between tool rounds: the stateless conversation so far, the call
/// being answered with the items to carry forward, and the visible trace.
struct ToolState {
    conversation: adapter::Conversation,
    awaiting: Option<(adapter::FunctionCall, Vec<serde_json::Value>)>,
    trace: Vec<String>,
}
struct Active {
    config: Config,
    turn_id: String,
    context: ContextRef,
    cancel: Arc<AtomicBool>,
    started: Instant,
    reserved: bool,
    /// Budget reservation of the request in flight (one per round).
    reservation: String,
    lane: Lane,
    tools: Option<ToolState>,
}
/// Runs the local commit check for a parsed v2 decision before anything is
/// recorded or shown: (turn id, proposal) -> committed or rejected.
pub type Commit<'a> = dyn FnMut(&str, &DecisionProposal) -> Result<Committed, Reject> + 'a;
/// One explicit (user) request at a time, plus at most one event-started
/// background request in its own slot, so background cognition never blocks
/// an explicit question or a voice preflight.
pub struct Service {
    config: Config,
    mode: CloudMode,
    transport: Arc<dyn Transport>,
    #[cfg(debug_assertions)]
    completion_fixture: Option<Arc<FixtureTransport>>,
    active: Option<Active>,
    background: Option<Active>,
    tx: mpsc::SyncSender<WorkerDone>,
    rx: mpsc::Receiver<WorkerDone>,
    pub ledger: Ledger,
    pub budget: usage_ledger::Book,
    requests: u32,
    /// Completions produced without a worker (cancel between tool rounds).
    ready: std::collections::VecDeque<Completion>,
}
fn maximum_mode(config: &Config) -> CloudMode {
    if !config.enabled {
        CloudMode::Local
    } else if config.proactivity == adapter::Proactivity::Companion {
        CloudMode::Limited
    } else {
        CloudMode::OnDemand
    }
}

impl Service {
    /// Overall deadline for one explicit turn: every allowed round may take
    /// the full per-request timeout when tools are on.
    pub fn turn_timeout_ms(config: &Config) -> u64 {
        if config.tools {
            config
                .timeout_ms
                .saturating_mul(companion_cognition::tools::MAX_ROUNDS as u64)
        } else {
            config.timeout_ms
        }
    }
    /// The explicit (user) request in flight; background turns are separate.
    pub fn active_turn(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.turn_id.as_str())
    }
    pub fn background_turn(&self) -> Option<&str> {
        self.background.as_ref().map(|a| a.turn_id.as_str())
    }
    #[cfg(test)]
    pub fn decision_v2(&self) -> bool {
        self.config.enabled && self.config.decision == DecisionVersion::V2
    }
    pub fn role(&self, role: ModelRole) -> Result<Config, Error> {
        self.config.resolve_role(role)
    }
    pub fn background_profile(&self) -> Config {
        self.role(ModelRole::Fast)
            .unwrap_or_else(|_| self.role(ModelRole::Work).expect("always configured"))
    }
    pub fn maximum_mode(&self) -> CloudMode {
        maximum_mode(&self.config)
    }
    pub fn proactivity(&self) -> adapter::Proactivity {
        if self.mode == CloudMode::Limited {
            adapter::Proactivity::Companion
        } else {
            adapter::Proactivity::Quiet
        }
    }
    /// The user can pause provider activity and cancel queued work at any time.
    pub fn set_mode(&mut self, mode: CloudMode) {
        self.mode = mode.min(self.maximum_mode());
        if self.mode == CloudMode::Local {
            if let Some(id) = self.active_turn().map(str::to_owned) {
                let _ = self.cancel(&id);
            }
        }
        if self.mode < CloudMode::Limited {
            if let Some(id) = self.background_turn().map(str::to_owned) {
                let _ = self.cancel(&id);
            }
        }
    }
    pub fn mode(&self) -> CloudMode {
        self.mode
    }
    pub fn config(&self) -> &Config {
        &self.config
    }
    pub fn transport(&self) -> Arc<dyn Transport> {
        Arc::clone(&self.transport)
    }
    pub fn reserve_probe(&mut self, id: &str, config: &Config, body: &[u8]) -> Result<(), Error> {
        self.admit(Lane::User)?;
        if self.background.is_some() {
            return Err(Error::Busy);
        }
        let price = config.price().ok_or(Error::InvalidConfig)?;
        let output = u64::from(config.max_output_tokens);
        let input = body.len() as u64;
        if price.upper_bound(input, output) > crate::provider_controls::TEST_LIMIT_MICRO_USD {
            return Err(Error::Budget);
        }
        self.budget
            .reserve(
                id,
                Lane::User,
                &config.model,
                price,
                input,
                output,
                &config.budget_limits(),
            )
            .map_err(|_| Error::Budget)?;
        self.requests += 1;
        Ok(())
    }
    /// Budget state for background requests (explicit turns use the hard limit).
    pub fn budget_state(&self) -> companion_cognition::budget::State {
        if self.background_profile().price().is_none() {
            return companion_cognition::budget::State::Exhausted;
        }
        self.budget.state(&self.config.budget_limits())
    }
    pub fn disabled() -> Self {
        Self::with_transport_unchecked(Config::default(), Arc::new(CurlTransport))
    }
    pub fn from_config(config: Config) -> Result<Self, Error> {
        config.validate()?;
        if config.enabled && config.resolve_role(ModelRole::Work)?.price().is_none() {
            return Err(Error::InvalidConfig);
        }
        Ok(Self::with_transport_unchecked(
            config,
            Arc::new(CurlTransport),
        ))
    }
    #[allow(dead_code)] // Injectable daemon transport/credential resolver; mock tests exercise the same seam.
    pub fn with_transport(config: Config, transport: Arc<dyn Transport>) -> Result<Self, Error> {
        config.validate()?;
        Ok(Self::with_transport_unchecked(config, transport))
    }
    #[cfg(debug_assertions)]
    pub fn with_fixture(config: Config, directory: &std::path::Path) -> Result<Self, Error> {
        let fixture = Arc::new(FixtureTransport::new(directory));
        let mut service = Self::with_transport(config, fixture.clone())?;
        service.completion_fixture = Some(fixture);
        Ok(service)
    }
    fn with_transport_unchecked(config: Config, transport: Arc<dyn Transport>) -> Self {
        // One result per slot can be waiting.
        let (tx, rx) = mpsc::sync_channel(2);
        Self {
            mode: maximum_mode(&config),
            config,
            transport,
            #[cfg(debug_assertions)]
            completion_fixture: None,
            active: None,
            background: None,
            tx,
            rx,
            ledger: Ledger::default(),
            budget: usage_ledger::Book::memory(),
            requests: 0,
            ready: std::collections::VecDeque::new(),
        }
    }
    /// Caller must authenticate host, exact current context, and one-use selection
    /// consent before this method. Raw filesystem/scrollback collection is absent.
    #[cfg(test)]
    pub fn start(
        &mut self,
        turn: UserTurn,
        identity: &str,
        memory: &[String],
        targets: BTreeSet<String>,
    ) -> Result<(), Error> {
        self.start_owned(turn, identity, memory, targets, None)
    }
    fn admit(&self, lane: Lane) -> Result<(), Error> {
        if self.mode == CloudMode::Local
            || lane == Lane::Background && self.mode != CloudMode::Limited
        {
            return Err(Error::Disabled);
        }
        let slot = match lane {
            Lane::User => &self.active,
            Lane::Background => &self.background,
        };
        if slot.is_some() {
            return Err(Error::Busy);
        }
        if self.requests >= self.config.max_requests_per_session {
            return Err(Error::Budget);
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn start_owned(
        &mut self,
        turn: UserTurn,
        identity: &str,
        memory: &[String],
        targets: BTreeSet<String>,
        publisher: Option<Publisher>,
    ) -> Result<(), Error> {
        self.start_owned_with_context(
            self.role(ModelRole::Work)?,
            turn,
            identity,
            memory,
            targets,
            publisher,
            &mut adapter::DialogueHistory::default(),
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn start_owned_with_context(
        &mut self,
        config: Config,
        turn: UserTurn,
        identity: &str,
        memory: &[String],
        targets: BTreeSet<String>,
        publisher: Option<Publisher>,
        history: &mut adapter::DialogueHistory,
    ) -> Result<(), Error> {
        self.admit(Lane::User)?;
        let body = bounded_request(history, |history| {
            adapter::request_with_history(&config, &turn, identity, memory, &targets, history)
        })?;
        self.dispatch(
            config,
            turn.turn_id.clone(),
            turn.context.clone(),
            body,
            Parser::V1(targets),
            Some((&turn, publisher)),
        )
    }
    /// One explicit v2 turn. The caller keeps the runtime envelope for this turn
    /// and checks the decision against it in `poll`.
    #[cfg(test)]
    pub fn start_decision(
        &mut self,
        turn: UserTurn,
        identity: &str,
        snapshot: &Snapshot,
        publisher: Option<Publisher>,
    ) -> Result<(), Error> {
        self.start_decision_with_context(
            self.role(ModelRole::Work)?,
            turn,
            identity,
            snapshot,
            publisher,
            &mut adapter::DialogueHistory::default(),
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn start_decision_with_context(
        &mut self,
        config: Config,
        turn: UserTurn,
        identity: &str,
        snapshot: &Snapshot,
        publisher: Option<Publisher>,
        history: &mut adapter::DialogueHistory,
    ) -> Result<(), Error> {
        self.admit(Lane::User)?;
        if let Some(selection) = adapter::failure_review::selection(&turn) {
            let body = adapter::failure_review::request(&config, &turn, identity)?;
            return self.dispatch(
                config,
                turn.turn_id.clone(),
                turn.context.clone(),
                body,
                Parser::FailedCommand(selection.clone()),
                Some((&turn, publisher)),
            );
        }
        if config.tools {
            let (body, conversation) = bounded_request(history, |history| {
                adapter::start_tools_with_history(&config, &turn, identity, snapshot, history)
            })?;
            self.dispatch(
                config,
                turn.turn_id.clone(),
                turn.context.clone(),
                body,
                Parser::V2Tools,
                Some((&turn, publisher)),
            )?;
            if let Some(a) = self.active.as_mut() {
                a.tools = Some(ToolState {
                    conversation,
                    awaiting: None,
                    trace: Vec::new(),
                });
            }
            return Ok(());
        }
        let body = bounded_request(history, |history| {
            adapter::request_v2_with_history(&config, &turn, identity, snapshot, history)
        })?;
        self.dispatch(
            config,
            turn.turn_id.clone(),
            turn.context.clone(),
            body,
            Parser::V2,
            Some((&turn, publisher)),
        )
    }
    /// Answer the call the model made in this turn with the tool's real output
    /// and send the next round. Any failure ends the turn (the ledger records
    /// it); the caller then shows `Error`.
    pub fn submit_tool_output(
        &mut self,
        turn_id: &str,
        output: &str,
        label: String,
    ) -> Result<(), Error> {
        let a = self
            .active
            .as_mut()
            .filter(|a| a.turn_id == turn_id)
            .ok_or(Error::Stale)?;
        let config = a.config.clone();
        let tools = a.tools.as_mut().ok_or(Error::Stale)?;
        let (call, carried) = tools.awaiting.take().ok_or(Error::Stale)?;
        let next = if self.requests >= self.config.max_requests_per_session {
            Err(Error::Budget)
        } else {
            tools
                .conversation
                .continue_with(&config, carried, &call, output)
        };
        tools.trace.push(label);
        let round = tools.conversation.rounds();
        let body = match next {
            Ok(body) => body,
            Err(e) => {
                self.active = None;
                let _ = self.ledger.finish(turn_id, false);
                return Err(e);
            }
        };
        let reservation = format!("{turn_id}-r{round}");
        let reserved = match config.price() {
            Some(price) => {
                if self
                    .budget
                    .reserve(
                        &reservation,
                        Lane::User,
                        &config.model,
                        price,
                        body.len() as u64,
                        u64::from(config.max_output_tokens),
                        &config.budget_limits(),
                    )
                    .is_err()
                {
                    self.active = None;
                    let _ = self.ledger.finish(turn_id, false);
                    return Err(Error::Budget);
                }
                true
            }
            None => false,
        };
        let a = self.active.as_mut().expect("checked above");
        a.reserved = reserved;
        a.reservation = reservation.clone();
        a.started = Instant::now();
        let cancel = a.cancel.clone();
        let context = a.context.clone();
        self.requests += 1;
        if !self.spawn_worker(
            config,
            turn_id.into(),
            context,
            body,
            Parser::V2Tools,
            cancel,
        ) {
            self.active = None;
            if reserved {
                self.budget.release(&reservation);
            }
            let _ = self.ledger.finish(turn_id, false);
            return Err(Error::Transport);
        }
        Ok(())
    }
    /// One event-started background turn. It is not a dialogue turn: nothing is
    /// added to dialogue history; money is reserved on the background lane.
    pub fn start_background(
        &mut self,
        turn_id: &str,
        context: &ContextRef,
        identity: &str,
        event: &adapter::EventTrigger,
        snapshot: &Snapshot,
    ) -> Result<(), Error> {
        self.admit(Lane::Background)?;
        let config = self.background_profile();
        let body = adapter::request_event_v2(&config, identity, event, snapshot)?;
        self.dispatch(
            config,
            turn_id.into(),
            context.clone(),
            body,
            Parser::V2,
            None,
        )
    }
    fn dispatch(
        &mut self,
        config: Config,
        turn_id: String,
        context: ContextRef,
        body: Vec<u8>,
        parser: Parser,
        dialogue: Option<(&UserTurn, Option<Publisher>)>,
    ) -> Result<(), Error> {
        let lane = if dialogue.is_some() {
            Lane::User
        } else {
            Lane::Background
        };
        // Reserve the upper bound before anything can leave: request bytes bound
        // input tokens, and the output allowance includes billed reasoning.
        let reserved = match config.price() {
            Some(price) => {
                self.budget
                    .reserve(
                        &turn_id,
                        lane,
                        &config.model,
                        price,
                        body.len() as u64,
                        u64::from(config.max_output_tokens),
                        &config.budget_limits(),
                    )
                    .map_err(|_| Error::Budget)?;
                true
            }
            None if lane == Lane::Background => return Err(Error::Budget),
            None => false,
        };
        if let Some((turn, publisher)) = dialogue {
            if let Err(e) = self
                .ledger
                .begin_input(turn, Route::TextResponses, publisher)
            {
                if reserved {
                    self.budget.release(&turn_id);
                }
                return Err(e);
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Active {
            config: config.clone(),
            turn_id: turn_id.clone(),
            context: context.clone(),
            cancel: cancel.clone(),
            started: Instant::now(),
            reserved,
            reservation: turn_id.clone(),
            lane,
            tools: None,
        };
        match lane {
            Lane::User => self.active = Some(active),
            Lane::Background => self.background = Some(active),
        }
        self.requests += 1;
        if !self.spawn_worker(config, turn_id.clone(), context, body, parser, cancel) {
            match lane {
                Lane::User => {
                    self.active = None;
                    let _ = self.ledger.finish(&turn_id, false);
                }
                Lane::Background => self.background = None,
            }
            if reserved {
                self.budget.release(&turn_id);
            }
            return Err(Error::Transport);
        }
        Ok(())
    }
    fn spawn_worker(
        &mut self,
        config: Config,
        turn_id: String,
        context: ContextRef,
        body: Vec<u8>,
        parser: Parser,
        cancel: Arc<AtomicBool>,
    ) -> bool {
        let tx = self.tx.clone();
        let transport = self.transport.clone();
        #[cfg(debug_assertions)]
        let completion_fixture = self.completion_fixture.clone();
        let worker_turn = turn_id;
        let spawned = thread::Builder::new()
            .name("eva-responses".into())
            .spawn(move || {
                let mut usage = None;
                let result = transport
                    .send(&config, &body, &cancel)
                    .and_then(|(status, bytes)| {
                        if cancel.load(Ordering::Acquire) {
                            Err(Error::Cancelled)
                        } else {
                            let reply = match &parser {
                                Parser::V1(targets) => {
                                    adapter::response(&config, status, &bytes, targets)
                                        .map(Parsed::Suggestion)
                                }
                                Parser::V2 => {
                                    adapter::response_v2(status, &bytes).map(Parsed::Decision)
                                }
                                Parser::FailedCommand(selection) => {
                                    adapter::failure_review::response(status, &bytes, selection)
                                        .map(Parsed::Decision)
                                }
                                Parser::V2Tools => adapter::response_step(status, &bytes)
                                    .map(|(step, carried)| Parsed::Step(step, carried)),
                            };
                            if (200..300).contains(&status) {
                                usage = adapter::usage(&bytes).ok().flatten();
                            }
                            reply
                        }
                    });
                let done = WorkerDone {
                    turn_id: worker_turn,
                    context,
                    result,
                    usage,
                };
                #[cfg(debug_assertions)]
                if let Some((gate, released)) = completion_fixture
                    .filter(|_| done.result.is_ok())
                    .and_then(|fixture| fixture.hold_parsed(&done.turn_id, &cancel))
                {
                    let mut done = done;
                    if !released {
                        done.result = Err(Error::Timeout);
                    }
                    let turn_id = done.turn_id.clone();
                    if tx.send(done).is_ok() && released {
                        let _ = std::fs::write(gate.join("delivered"), turn_id);
                    }
                    return;
                }
                let _ = tx.send(done);
            });
        spawned.is_ok()
    }
    /// Cancellation keeps the inflight slot until the bounded worker exits; never
    /// spawn unbounded orphan requests or automatically retry 429/unknown outcomes.
    pub fn cancel(&mut self, id: &str) -> Result<(), Error> {
        if let Some(b) = self.background.as_ref().filter(|b| b.turn_id == id) {
            b.cancel.store(true, Ordering::Release);
            return Ok(());
        }
        let a = self.active.as_ref().ok_or(Error::Stale)?;
        if a.turn_id != id {
            return Err(Error::Stale);
        }
        a.cancel.store(true, Ordering::Release);
        // Between tool rounds no worker is running: end the turn now.
        if a.tools.as_ref().is_some_and(|t| t.awaiting.is_some()) {
            let a = self.active.take().expect("checked");
            self.ready.push_back(Completion {
                turn_id: a.turn_id,
                context: a.context,
                lane: a.lane,
                result: Err(Error::Cancelled),
                tool_trace: Vec::new(),
            });
        }
        self.ledger.interrupt(id)
    }
    pub fn poll(&mut self, commit: &mut Commit<'_>) -> Option<Completion> {
        if let Some(c) = self.ready.pop_front() {
            return Some(c);
        }
        for a in [&self.active, &self.background].into_iter().flatten() {
            let between_rounds = a.tools.as_ref().is_some_and(|t| t.awaiting.is_some());
            if !between_rounds && a.started.elapsed() > Duration::from_millis(a.config.timeout_ms) {
                a.cancel.store(true, Ordering::Release);
            }
        }
        let done = self.rx.try_recv().ok()?;
        let mut a = if self
            .active
            .as_ref()
            .is_some_and(|a| a.turn_id == done.turn_id)
        {
            self.active.take()?
        } else if self
            .background
            .as_ref()
            .is_some_and(|a| a.turn_id == done.turn_id)
        {
            self.background.take()?
        } else {
            // Only slot workers send; an unmatched result cannot be attributed.
            return None;
        };
        let never_dispatched = done
            .result
            .as_ref()
            .err()
            .is_some_and(Error::before_dispatch);
        let mut result = done.result;
        if done.context != a.context {
            result = Err(Error::Stale)
        } else if a.cancel.load(Ordering::Acquire) {
            result = Err(
                if a.started.elapsed() > Duration::from_millis(a.config.timeout_ms) {
                    Error::Timeout
                } else {
                    Error::Cancelled
                },
            )
        }
        if a.reserved {
            // A missing credential stops before curl runs; everything else may
            // have reached the provider, so missing usage is charged in full.
            if never_dispatched {
                self.budget.release(&a.reservation);
            } else {
                self.budget.settle(
                    &a.reservation,
                    done.usage
                        .as_ref()
                        .and_then(adapter::Usage::standard_billing),
                );
            }
        }
        // A tool call keeps the slot (and the ledger turn) open for the answer.
        if let Ok(Parsed::Step(adapter::Step::Call(call), carried)) = &result {
            if let Some(tools) = a.tools.as_mut() {
                tools.awaiting = Some((call.clone(), carried.clone()));
                let call = call.clone();
                let completion = Completion {
                    turn_id: a.turn_id.clone(),
                    context: a.context.clone(),
                    lane: a.lane,
                    result: Ok(Outcome::ToolCall(call)),
                    tool_trace: Vec::new(),
                };
                self.active = Some(a);
                return Some(completion);
            }
        }
        let trace = a.tools.take().map(|t| t.trace).unwrap_or_default();
        let mut result = match result {
            Ok(Parsed::Suggestion(s)) => Ok(Outcome::Suggestion(s)),
            Ok(Parsed::Decision(d)) | Ok(Parsed::Step(adapter::Step::Final(d), _)) => {
                Ok(match commit(&a.turn_id, &d) {
                    Ok(c) => Outcome::Decision(c),
                    Err(r) => Outcome::Rejected(r),
                })
            }
            // A call outside tool mode is a contract break.
            Ok(Parsed::Step(adapter::Step::Call(_), _)) => Err(Error::ToolLoop),
            Err(e) => Err(e),
        };
        if a.lane == Lane::User {
            let accounting = self.ledger.account(&a.turn_id, a.config.model, done.usage);
            let recorded = match &result {
                Ok(Outcome::Suggestion(reply)) => {
                    self.ledger.finish_output(&a.turn_id, &reply.reply)
                }
                Ok(Outcome::Decision(c)) => self
                    .ledger
                    .finish_output(&a.turn_id, &cognition_turns::render_with_tools(c, &trace)),
                Ok(Outcome::Rejected(_)) | Ok(Outcome::ToolCall(_)) | Err(_) => {
                    self.ledger.finish(&a.turn_id, false)
                }
            };
            if accounting == Err(Error::LocalHistoryUnavailable)
                || recorded == Err(Error::LocalHistoryUnavailable)
            {
                result = Err(Error::LocalHistoryUnavailable);
            }
        }
        Some(Completion {
            turn_id: a.turn_id,
            context: a.context,
            lane: a.lane,
            result,
            tool_trace: trace,
        })
    }
    pub fn displayed(&mut self, id: &str, context: &ContextRef) -> Result<(), Error> {
        self.ledger.displayed(id, context)
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        for a in [&self.active, &self.background].into_iter().flatten() {
            a.cancel.store(true, Ordering::Release);
        }
    }
}

fn bounded_request<T>(
    history: &mut adapter::DialogueHistory,
    mut encode: impl FnMut(&adapter::DialogueHistory) -> Result<T, Error>,
) -> Result<T, Error> {
    loop {
        match encode(history) {
            Err(Error::TooLarge) if !history.compacted.is_empty() => {
                history.compacted.clear();
            }
            Err(Error::TooLarge) if !history.recent.is_empty() => {
                history.recent.remove(0);
            }
            result => return result,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn request_size_fallback_reports_only_dispatched_history() {
        let pair = |id: &str| adapter::HistoryTurn {
            turn_id: id.into(),
            user: "Question".into(),
            assistant: "Answer".into(),
        };
        let mut history = adapter::DialogueHistory {
            recent: vec![pair("earlier"), pair("latest")],
            ..Default::default()
        };
        history.compacted.include(&pair("older"));
        let mut attempts = Vec::new();
        bounded_request(&mut history, |history| {
            attempts.push((!history.compacted.is_empty(), history.recent.len()));
            if attempts.len() < 3 {
                Err(Error::TooLarge)
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(attempts, [(true, 2), (false, 2), (false, 1)]);
        assert!(history.compacted.is_empty());
        assert_eq!(history.recent[0].turn_id, "latest");
    }

    struct Mock {
        calls: AtomicUsize,
        wait_cancel: bool,
        status: u16,
    }
    impl Transport for Mock {
        fn send(&self, _: &Config, _: &[u8], cancel: &AtomicBool) -> Result<(u16, Vec<u8>), Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.wait_cancel {
                while !cancel.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                }
                return Err(Error::Cancelled);
            }
            Ok((self.status,br#"{"status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"hello"}]}]}"#.to_vec()))
        }
    }
    fn cfg() -> Config {
        Config {
            enabled: true,
            model: "fixture-only".into(),
            timeout_ms: 100,
            ..Config::default()
        }
    }
    fn no_decision(_: &str, _: &DecisionProposal) -> Result<Committed, Reject> {
        panic!("a v1 turn produced a v2 decision")
    }
    fn turn(id: &str) -> UserTurn {
        UserTurn {
            turn_id: id.into(),
            context: ContextRef {
                host_id: "h".into(),
                pane_id: "p".into(),
                project_id: Some("A".into()),
                task_id: None,
                revision: 1,
            },
            text: "hello".into(),
            approved_selection: None,
            approved_workspace: None,
        }
    }
    fn finish(s: &mut Service) -> Completion {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(c) = s.poll(&mut no_decision) {
                return c;
            }
            assert!(Instant::now() < deadline, "mock worker did not terminate");
            thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn mock_only_zero_idle_one_inflight_cancel_no_replay() {
        let m = Arc::new(Mock {
            calls: AtomicUsize::new(0),
            wait_cancel: true,
            status: 200,
        });
        let mut s = Service::with_transport(cfg(), m.clone()).unwrap();
        assert!(s.poll(&mut no_decision).is_none());
        assert_eq!(m.calls.load(Ordering::SeqCst), 0);
        s.start(turn("1"), "Eva", &[], BTreeSet::new()).unwrap();
        assert_eq!(
            s.start(turn("2"), "Eva", &[], BTreeSet::new()),
            Err(Error::Busy)
        );
        s.cancel("1").unwrap();
        assert_eq!(finish(&mut s).result, Err(Error::Cancelled));
        assert_eq!(
            s.start(turn("1"), "Eva", &[], BTreeSet::new()),
            Err(Error::Duplicate)
        );
    }
    #[test]
    fn mock_only_completed_is_not_displayed_or_heard() {
        let m = Arc::new(Mock {
            calls: AtomicUsize::new(0),
            wait_cancel: false,
            status: 200,
        });
        let mut s = Service::with_transport(cfg(), m).unwrap();
        s.start(turn("1"), "Eva", &[], BTreeSet::new()).unwrap();
        let c = finish(&mut s);
        assert!(c.result.is_ok());
        let e = s.ledger.entry("1").unwrap();
        assert!(e.generated);
        assert!(!e.displayed);
        assert!(e.audio.is_none());
        let mut other = c.context.clone();
        other.project_id = Some("B".into());
        assert_eq!(s.displayed("1", &other), Err(Error::Stale));
        s.displayed("1", &c.context).unwrap();
    }
    #[test]
    fn failed_durable_admission_never_dispatches_provider_request() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "eva-dialogue-provider-{}",
            crate::storage::random_id().unwrap()
        ));
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let m = Arc::new(Mock {
            calls: AtomicUsize::new(0),
            wait_cancel: false,
            status: 200,
        });
        let mut service = Service::with_transport(cfg(), m.clone()).unwrap();
        service.ledger = Ledger::open(&path, "eva", "boot").unwrap();
        // The destination becomes unwritable after open, before admission.
        std::fs::create_dir(path.join("dialogue-index.json")).unwrap();
        assert_eq!(
            service.start(turn("1"), "Eva", &[], BTreeSet::new()),
            Err(Error::LocalHistoryUnavailable)
        );
        assert_eq!(m.calls.load(Ordering::SeqCst), 0);
        assert!(service.active_turn().is_none());
        assert!(service.ledger.entry("1").is_none());
        assert!(service.ledger.journal_failed());
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn failed_budget_write_never_dispatches_a_priced_request() {
        use std::os::unix::fs::DirBuilderExt;
        let path = std::env::temp_dir().join(format!(
            "eva-provider-budget-{}",
            crate::storage::random_id().unwrap()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        let transport = Arc::new(Mock {
            calls: AtomicUsize::new(0),
            wait_cancel: false,
            status: 200,
        });
        let config = Config {
            model: "gpt-6-luna".into(),
            ..cfg()
        };
        let mut service = Service::with_transport(config, transport.clone()).unwrap();
        service.budget = usage_ledger::Book::open(&path);
        assert!(!service.budget.failed());
        let obstruction = path.join("usage-ledger.next");
        std::fs::create_dir(&obstruction).unwrap();

        assert_eq!(
            service.start(turn("1"), "Eva", &[], BTreeSet::new()),
            Err(Error::Budget)
        );
        std::fs::remove_dir(&obstruction).unwrap();
        assert_eq!(
            service.start(turn("2"), "Eva", &[], BTreeSet::new()),
            Err(Error::Budget)
        );
        assert!(service.budget.failed());
        assert!(service.budget.ledger().reserved.is_empty());
        assert!(service.active_turn().is_none());
        assert!(service.ledger.entry("1").is_none());
        assert!(service.ledger.entry("2").is_none());
        assert_eq!(service.requests, 0);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn mock_only_timeout_rate_limit_budget() {
        let m = Arc::new(Mock {
            calls: AtomicUsize::new(0),
            wait_cancel: true,
            status: 200,
        });
        let mut s = Service::with_transport(cfg(), m).unwrap();
        s.start(turn("1"), "Eva", &[], BTreeSet::new()).unwrap();
        assert_eq!(finish(&mut s).result, Err(Error::Timeout));
        let m = Arc::new(Mock {
            calls: AtomicUsize::new(0),
            wait_cancel: false,
            status: 429,
        });
        let mut c = cfg();
        c.max_requests_per_session = 1;
        let mut s = Service::with_transport(c, m.clone()).unwrap();
        s.start(turn("1"), "Eva", &[], BTreeSet::new()).unwrap();
        assert_eq!(finish(&mut s).result, Err(Error::RateLimited));
        assert_eq!(
            s.start(turn("2"), "Eva", &[], BTreeSet::new()),
            Err(Error::Budget)
        );
        assert_eq!(m.calls.load(Ordering::SeqCst), 1);
    }
}
#[cfg(test)]
mod privacy_tests {
    use super::*;
    struct Never;
    impl Transport for Never {
        fn send(&self, _: &Config, _: &[u8], _: &AtomicBool) -> Result<(u16, Vec<u8>), Error> {
            panic!("denied input reached transport")
        }
    }
    #[test]
    fn disabled_and_cross_scope_input_never_reaches_transport() {
        let c = Config {
            enabled: false,
            model: "fixture-only".into(),
            ..Config::default()
        };
        let mut s = Service::with_transport(c.clone(), Arc::new(Never)).unwrap();
        let context = ContextRef {
            host_id: "h".into(),
            pane_id: "p".into(),
            task_id: None,
            project_id: Some("A".into()),
            revision: 1,
        };
        let mut t = UserTurn {
            turn_id: "1".into(),
            context: context.clone(),
            text: "explicit question".into(),
            approved_selection: None,
            approved_workspace: None,
        };
        assert_eq!(
            s.start(t.clone(), "Eva", &[], BTreeSet::new()),
            Err(Error::Disabled)
        );
        let mut c = c;
        c.enabled = true;
        let mut s = Service::with_transport(c, Arc::new(Never)).unwrap();
        let mut wrong = context;
        wrong.project_id = Some("B".into());
        t.approved_selection = Some(adapter::SelectedEvidence {
            context: wrong,
            text: "PRIVATE_CROSS_PROJECT".into(),
            consent_id: "review".into(),
            source_event_id: "source".into(),
            captured_at_ms: 1,
        });
        assert_eq!(
            s.start(t, "Eva", &[], BTreeSet::new()),
            Err(Error::UnauthorizedContext)
        );
        assert!(s.active_turn().is_none());
    }
}
#[cfg(test)]
mod v2_tests {
    use super::*;
    use companion_cognition::{
        validate::{self, EnvelopeHeader, RuntimeEnvelope, RuntimeView},
        world::{Scope, TaskEvent, World},
    };
    use companion_core::behavior::Pose;
    use companion_protocol::TaskStatus;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    /// Labeled mock transport; no network, no credential.
    struct Fixed {
        calls: AtomicUsize,
        body: Vec<u8>,
        hang: bool,
    }
    impl Transport for Fixed {
        fn send(&self, _: &Config, _: &[u8], cancel: &AtomicBool) -> Result<(u16, Vec<u8>), Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.hang {
                while !cancel.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                }
                return Err(Error::Cancelled);
            }
            Ok((200, self.body.clone()))
        }
    }
    fn fixed(decision: serde_json::Value, hang: bool) -> Arc<Fixed> {
        let body = serde_json::to_vec(&json!({
            "status": "completed",
            "output": [{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text": decision.to_string()}]}],
            "usage": {"input_tokens": 1000, "output_tokens": 200, "total_tokens": 1200}
        }))
        .unwrap();
        Arc::new(Fixed {
            calls: AtomicUsize::new(0),
            body,
            hang,
        })
    }
    fn cfg() -> Config {
        Config {
            enabled: true,
            model: "gpt-6.1-sol".into(),
            structured_outputs: true,
            decision: DecisionVersion::V2,
            timeout_ms: 200,
            ..Config::default()
        }
    }
    fn context() -> ContextRef {
        ContextRef {
            host_id: "frost".into(),
            pane_id: "p".into(),
            task_id: Some("build".into()),
            project_id: Some("alpha".into()),
            revision: 1,
        }
    }
    fn world() -> World {
        let mut w = World::default();
        w.observe(TaskEvent {
            task_id: "build".into(),
            host_id: "frost".into(),
            project_id: Some("alpha".into()),
            revision: 3,
            status: TaskStatus::Failed,
            observed_at_ms: 1,
        });
        w
    }
    fn turn() -> UserTurn {
        UserTurn {
            turn_id: "t1".into(),
            context: context(),
            text: "哪里出错了？".into(),
            approved_selection: None,
            approved_workspace: None,
        }
    }
    fn guard() -> serde_json::Value {
        json!({
            "mode": "report_status",
            "utterance": "build 第 3 次运行失败了；我只拿到状态，没有错误输出。",
            "gesture": "guard_task",
            "attention_ref": "task:build",
            "evidence_refs": ["evt:task:build:3:failed"],
            "proposal": null,
            "memory_candidates": [],
            "explanation": "只有失败回执，缺少错误详情。"
        })
    }
    fn run(s: &mut Service, w: &World, env: &RuntimeEnvelope) -> Completion {
        let c = context();
        let mut check = |_: &str, d: &DecisionProposal| {
            validate::commit(
                env,
                d,
                &RuntimeView {
                    now_ms: 10,
                    goal_generation: 0,
                    policy_revision: 0,
                    context: Some(&c),
                    world: w,
                    body_available: true,
                },
            )
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(done) = s.poll(&mut check) {
                return done;
            }
            assert!(Instant::now() < deadline, "mock worker did not terminate");
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn envelope(w: &World) -> (RuntimeEnvelope, Snapshot) {
        let c = context();
        let snap = w.snapshot(Scope::of(&c));
        let env = RuntimeEnvelope::new(
            EnvelopeHeader {
                decision_id: "d".into(),
                interaction_id: "t1".into(),
                goal_generation: 0,
                context: c,
                policy_revision: 0,
                model: "gpt-6.1-sol".into(),
                price_version: "test".into(),
                deadline_ms: 1000,
            },
            &snap,
        );
        (env, snap)
    }

    #[test]
    fn default_failed_block_review_commits_a_reply_even_with_tools_configured() {
        let w = world();
        let (mut env, snapshot) = envelope(&w);
        let excerpt =
            "Failed command (exit 7)\nfixture\n\nOutput:\nconfig/test.toml is missing (ENOENT)";
        let snapshot = snapshot.with_selection("output", excerpt).unwrap();
        env.evidence = snapshot.evidence.clone();
        let mut input = turn();
        input.text = companion_protocol::FAILED_COMMAND_QUESTION.into();
        input.approved_selection = Some(adapter::SelectedEvidence {
            context: input.context.clone(),
            text: excerpt.into(),
            consent_id: "consent".into(),
            source_event_id: "output".into(),
            captured_at_ms: 1,
        });
        let model = fixed(
            json!({
                "diagnosis":"The config is missing.",
                "quote":"config/test.toml is missing",
                "next_check":"Check whether config/test.toml exists."
            }),
            false,
        );
        let mut config = cfg();
        config.tools = true;
        let mut service = Service::with_transport(config, model.clone()).unwrap();
        service
            .start_decision(input, "Eva", &snapshot, None)
            .unwrap();
        let Ok(Outcome::Decision(result)) = run(&mut service, &w, &env).result else {
            panic!("expected the reviewed failure to produce a committed reply");
        };
        assert_eq!(result.explanation, "config/test.toml is missing");
        assert!(result.offer.is_none() && result.behavior.is_none());
        assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn grounded_decision_drives_local_behavior_and_settles_actual_usage() {
        let w = world();
        let (env, snap) = envelope(&w);
        let m = fixed(guard(), false);
        let mut s = Service::with_transport(cfg(), m.clone()).unwrap();
        s.start_decision(turn(), "Eva", &snap, None).unwrap();
        let reserved = s.budget.ledger().reserved["t1"].micro_usd;
        let done = run(&mut s, &w, &env);
        let Ok(Outcome::Decision(c)) = done.result else {
            panic!("expected a committed decision")
        };
        assert_eq!(c.behavior.unwrap().directed.pose, Pose::GuardFailure);
        let entry = s.ledger.entry("t1").unwrap();
        assert!(entry.generated && !entry.displayed);
        assert!(entry
            .model_output
            .as_deref()
            .unwrap()
            .contains("依据：evt:task:build:3:failed"));
        assert!(s.budget.ledger().reserved.is_empty());
        let spent = s.budget.ledger().spent_micro_usd;
        assert_eq!(spent, 1000 * 2 + 200 * 10);
        assert!(spent < reserved);
        assert_eq!(m.calls.load(Ordering::SeqCst), 1);
    }

    /// A04 end to end: the rejected decision leaves no text in history.
    #[test]
    fn forged_evidence_decision_is_rejected_and_not_recorded_as_output() {
        let w = world();
        let (env, snap) = envelope(&w);
        let mut forged = guard();
        forged["evidence_refs"] = json!(["evt:task:build:4:succeeded"]);
        forged["gesture"] = json!("celebrate_briefly");
        let mut s = Service::with_transport(cfg(), fixed(forged, false)).unwrap();
        s.start_decision(turn(), "Eva", &snap, None).unwrap();
        let done = run(&mut s, &w, &env);
        assert_eq!(
            done.result,
            Ok(Outcome::Rejected(validate::Reject::ForgedEvidence))
        );
        let entry = s.ledger.entry("t1").unwrap();
        assert!(!entry.generated && entry.model_output.is_none());
    }

    #[test]
    fn exhausted_budget_never_reaches_transport() {
        let w = world();
        let (_, snap) = envelope(&w);
        let m = fixed(guard(), false);
        let mut c = cfg();
        c.daily_budget_usd = Some(0.000001);
        let mut s = Service::with_transport(c, m.clone()).unwrap();
        assert_eq!(
            s.start_decision(turn(), "Eva", &snap, None),
            Err(Error::Budget)
        );
        assert_eq!(m.calls.load(Ordering::SeqCst), 0);
        assert!(s.active_turn().is_none());
        assert!(s.ledger.entry("t1").is_none());
        assert!(s.budget.ledger().reserved.is_empty());
    }

    /// Timeouts may still bill: the whole reservation is charged.
    #[test]
    fn timeout_after_dispatch_charges_the_full_reservation() {
        let w = world();
        let (env, snap) = envelope(&w);
        let mut s = Service::with_transport(cfg(), fixed(guard(), true)).unwrap();
        s.start_decision(turn(), "Eva", &snap, None).unwrap();
        let reserved = s.budget.ledger().reserved["t1"].micro_usd;
        let done = run(&mut s, &w, &env);
        assert_eq!(done.result, Err(Error::Timeout));
        assert_eq!(s.budget.ledger().spent_micro_usd, reserved);
        assert_eq!(s.budget.ledger().unknown_billing, 1);
    }

    #[test]
    fn v1_service_refuses_decision_turns() {
        let w = world();
        let (_, snap) = envelope(&w);
        let mut c = cfg();
        c.decision = DecisionVersion::V1;
        let m = fixed(guard(), false);
        let mut s = Service::with_transport(c, m.clone()).unwrap();
        assert!(!s.decision_v2());
        assert_eq!(
            s.start_decision(turn(), "Eva", &snap, None),
            Err(Error::InvalidConfig)
        );
        assert_eq!(m.calls.load(Ordering::SeqCst), 0);
    }
}
#[cfg(test)]
mod background_tests {
    use super::*;
    use companion_cognition::world::{Scope, TaskEvent, World};
    use companion_protocol::TaskStatus;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    /// Labeled mock: a request whose body mentions "No user asked" waits until
    /// cancelled or released, so the background slot stays busy on purpose.
    struct Split {
        calls: AtomicUsize,
        release: AtomicBool,
    }
    fn reply() -> Vec<u8> {
        let d = json!({"mode":"silence","utterance":"","gesture":null,"attention_ref":null,
            "evidence_refs":[],"proposal":null,"memory_candidates":[],"explanation":"不需要打扰。"});
        serde_json::to_vec(&json!({"status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":d.to_string()}]}],"usage":{"input_tokens":10,"output_tokens":10,"total_tokens":20}})).unwrap()
    }
    impl Transport for Split {
        fn send(
            &self,
            _: &Config,
            body: &[u8],
            cancel: &AtomicBool,
        ) -> Result<(u16, Vec<u8>), Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if String::from_utf8_lossy(body).contains("No user asked") {
                while !self.release.load(Ordering::Acquire) {
                    if cancel.load(Ordering::Acquire) {
                        return Err(Error::Cancelled);
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Ok((200, reply()))
        }
    }
    fn cfg() -> Config {
        Config {
            enabled: true,
            model: "gpt-6.1-sol".into(),
            structured_outputs: true,
            decision: DecisionVersion::V2,
            proactivity: adapter::Proactivity::Companion,
            timeout_ms: 2000,
            ..Config::default()
        }
    }
    fn context() -> ContextRef {
        ContextRef {
            host_id: "frost".into(),
            pane_id: "p".into(),
            task_id: Some("build".into()),
            project_id: Some("alpha".into()),
            revision: 1,
        }
    }
    fn snapshot() -> Snapshot {
        let mut w = World::default();
        w.observe(TaskEvent {
            task_id: "build".into(),
            host_id: "frost".into(),
            project_id: Some("alpha".into()),
            revision: 3,
            status: TaskStatus::Failed,
            observed_at_ms: 1,
        });
        w.snapshot(Scope::of(&context()))
    }
    fn event() -> adapter::EventTrigger {
        adapter::EventTrigger {
            trigger: "task_failed".into(),
            task_ref: "task:build".into(),
            evidence_id: "evt:task:build:3:failed".into(),
        }
    }
    fn reject(_: &str, _: &DecisionProposal) -> Result<Committed, Reject> {
        Err(Reject::Expired)
    }
    fn wait(s: &mut Service) -> Completion {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(c) = s.poll(&mut reject) {
                return c;
            }
            assert!(Instant::now() < deadline, "worker did not finish");
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn turn(id: &str) -> UserTurn {
        UserTurn {
            turn_id: id.into(),
            context: context(),
            text: "哪里出错了？".into(),
            approved_selection: None,
            approved_workspace: None,
        }
    }

    #[test]
    fn background_turn_neither_blocks_nor_is_blocked_by_an_explicit_turn() {
        let m = Arc::new(Split {
            calls: AtomicUsize::new(0),
            release: AtomicBool::new(false),
        });
        let mut s = Service::with_transport(cfg(), m.clone()).unwrap();
        s.start_background("bg-1", &context(), "Eva", &event(), &snapshot())
            .unwrap();
        assert_eq!(s.background_turn(), Some("bg-1"));
        assert_eq!(
            s.active_turn(),
            None,
            "voice/explicit checks see no user turn"
        );
        assert_eq!(
            s.start_background("bg-2", &context(), "Eva", &event(), &snapshot()),
            Err(Error::Busy)
        );
        // The explicit question runs while the background turn is still out.
        s.start_decision(turn("t1"), "Eva", &snapshot(), None)
            .unwrap();
        let first = wait(&mut s);
        assert_eq!((first.turn_id.as_str(), first.lane), ("t1", Lane::User));
        m.release.store(true, Ordering::Release);
        let second = wait(&mut s);
        assert_eq!(
            (second.turn_id.as_str(), second.lane),
            ("bg-1", Lane::Background)
        );
        // Background turns never enter dialogue history; both are settled on budget.
        assert!(s.ledger.entry("bg-1").is_none());
        assert!(s.ledger.entry("t1").is_some());
        let l = s.budget.ledger();
        assert!(l.reserved.is_empty());
        assert_eq!(l.background_spent_micro_usd, 10 * 2 + 10 * 10);
        assert_eq!(m.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn background_cancel_and_quiet_config() {
        let m = Arc::new(Split {
            calls: AtomicUsize::new(0),
            release: AtomicBool::new(false),
        });
        let mut s = Service::with_transport(cfg(), m).unwrap();
        s.start_background("bg-1", &context(), "Eva", &event(), &snapshot())
            .unwrap();
        s.cancel("bg-1").unwrap();
        assert_eq!(wait(&mut s).result, Err(Error::Cancelled));
        assert!(s.background_turn().is_none());
        let mut quiet = cfg();
        quiet.proactivity = adapter::Proactivity::Quiet;
        let mut s = Service::with_transport(
            quiet,
            Arc::new(Split {
                calls: AtomicUsize::new(0),
                release: AtomicBool::new(true),
            }),
        )
        .unwrap();
        assert_eq!(s.proactivity(), adapter::Proactivity::Quiet);
        assert_eq!(
            s.start_background("bg-1", &context(), "Eva", &event(), &snapshot()),
            Err(Error::Disabled)
        );
        assert!(s.budget.ledger().reserved.is_empty());
    }
}
#[cfg(test)]
mod tool_tests {
    use super::*;
    use companion_cognition::validate::{self, EnvelopeHeader, RuntimeEnvelope, RuntimeView};
    use companion_cognition::world::{Scope, World};
    use serde_json::json;
    use std::sync::{atomic::AtomicUsize, Mutex};

    /// Labeled mock: serves scripted bodies in order and keeps every request.
    struct Script {
        bodies: Mutex<Vec<serde_json::Value>>,
        seen: Mutex<Vec<serde_json::Value>>,
        calls: AtomicUsize,
    }
    impl Transport for Script {
        fn send(&self, _: &Config, body: &[u8], _: &AtomicBool) -> Result<(u16, Vec<u8>), Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.seen
                .lock()
                .unwrap()
                .push(serde_json::from_slice(body).unwrap());
            let next = self.bodies.lock().unwrap().remove(0);
            Ok((200, serde_json::to_vec(&next).unwrap()))
        }
    }
    fn call(id: &str) -> serde_json::Value {
        json!({"status":"completed","output":[
            {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"E"},
            {"type":"function_call","call_id":id,"name":"list_goals","arguments":"{}"}],
            "usage":{"input_tokens":100,"output_tokens":10,"total_tokens":110}})
    }
    fn fin() -> serde_json::Value {
        let d = json!({"mode":"reply","utterance":"没有正在盯的任务。","gesture":null,"attention_ref":null,
            "evidence_refs":[],"proposal":null,"memory_candidates":[],"explanation":"列表为空。"});
        json!({"status":"completed","output":[{"type":"message","role":"assistant","status":"completed",
            "content":[{"type":"output_text","text":d.to_string()}]}],
            "usage":{"input_tokens":200,"output_tokens":20,"total_tokens":220}})
    }
    fn script(bodies: Vec<serde_json::Value>) -> Arc<Script> {
        Arc::new(Script {
            bodies: Mutex::new(bodies),
            seen: Mutex::new(vec![]),
            calls: AtomicUsize::new(0),
        })
    }
    fn cfg() -> Config {
        Config {
            enabled: true,
            model: "gpt-6.1-sol".into(),
            structured_outputs: true,
            decision: DecisionVersion::V2,
            tools: true,
            ..Config::default()
        }
    }
    fn ctx() -> ContextRef {
        ContextRef {
            host_id: "frost".into(),
            pane_id: "p".into(),
            task_id: None,
            project_id: None,
            revision: 1,
        }
    }
    fn turn() -> UserTurn {
        UserTurn {
            turn_id: "t1".into(),
            context: ctx(),
            text: "我在盯什么？".into(),
            approved_selection: None,
            approved_workspace: None,
        }
    }
    fn envelope(w: &World) -> RuntimeEnvelope {
        RuntimeEnvelope::new(
            EnvelopeHeader {
                decision_id: "d".into(),
                interaction_id: "t1".into(),
                goal_generation: 0,
                context: ctx(),
                policy_revision: 0,
                model: "m".into(),
                price_version: "p".into(),
                deadline_ms: 1000,
            },
            &w.snapshot(Scope::of(&ctx())),
        )
    }
    fn next(s: &mut Service, w: &World) -> Completion {
        let env = envelope(w);
        let c = ctx();
        let mut check = |_: &str, d: &DecisionProposal| {
            validate::commit(
                &env,
                d,
                &RuntimeView {
                    now_ms: 1,
                    goal_generation: 0,
                    policy_revision: 0,
                    context: Some(&c),
                    world: w,
                    body_available: false,
                },
            )
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(done) = s.poll(&mut check) {
                return done;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_call_keeps_the_slot_and_the_answer_finishes_the_turn() {
        let w = World::default();
        let m = script(vec![call("call_1"), fin()]);
        let mut s = Service::with_transport(cfg(), m.clone()).unwrap();
        s.start_decision(turn(), "Eva", &w.snapshot(Scope::of(&ctx())), None)
            .unwrap();
        let first = next(&mut s, &w);
        assert!(matches!(first.result, Ok(Outcome::ToolCall(ref c)) if c.call_id == "call_1"));
        // The slot and the dialogue turn stay open between rounds.
        assert_eq!(s.active_turn(), Some("t1"));
        assert!(!s.ledger.entry("t1").unwrap().finished);
        s.submit_tool_output("t1", r#"{"active_goals":[]}"#, "list_goals() ✓".into())
            .unwrap();
        let done = next(&mut s, &w);
        assert!(matches!(done.result, Ok(Outcome::Decision(_))));
        assert!(s.active_turn().is_none());
        let text = s.ledger.entry("t1").unwrap().model_output.clone().unwrap();
        assert!(text.contains("使用的工具：list_goals() ✓"));
        // Each round reserved and settled on its own usage.
        let l = s.budget.ledger();
        assert!(l.reserved.is_empty());
        assert_eq!(l.spent_micro_usd, (100 * 2 + 10 * 10) + (200 * 2 + 20 * 10));
        let seen = m.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[1]["input"].as_array().unwrap().last().unwrap()["call_id"],
            "call_1"
        );
    }

    #[test]
    fn cancel_between_rounds_ends_the_turn_without_a_worker() {
        let w = World::default();
        let m = script(vec![call("call_1")]);
        let mut s = Service::with_transport(cfg(), m.clone()).unwrap();
        s.start_decision(turn(), "Eva", &w.snapshot(Scope::of(&ctx())), None)
            .unwrap();
        next(&mut s, &w);
        s.cancel("t1").unwrap();
        assert_eq!(next(&mut s, &w).result, Err(Error::Cancelled));
        assert!(s.active_turn().is_none());
        assert!(s.ledger.entry("t1").unwrap().interrupted);
        assert_eq!(
            s.submit_tool_output("t1", "{}", "x".into()),
            Err(Error::Stale)
        );
        assert_eq!(m.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_model_that_keeps_calling_is_stopped_at_the_round_limit() {
        let w = World::default();
        let rounds = companion_cognition::tools::MAX_ROUNDS;
        let m = script((0..rounds).map(|i| call(&format!("call_{i}"))).collect());
        let mut s = Service::with_transport(cfg(), m.clone()).unwrap();
        s.start_decision(turn(), "Eva", &w.snapshot(Scope::of(&ctx())), None)
            .unwrap();
        for _ in 1..rounds {
            assert!(matches!(next(&mut s, &w).result, Ok(Outcome::ToolCall(_))));
            s.submit_tool_output("t1", "{}", "list_goals() ✓".into())
                .unwrap();
        }
        // The last round asked for no calls; a call anyway ends the turn.
        assert!(matches!(next(&mut s, &w).result, Ok(Outcome::ToolCall(_))));
        assert_eq!(
            s.submit_tool_output("t1", "{}", "x".into()),
            Err(Error::ToolLoop)
        );
        assert!(s.active_turn().is_none());
        assert!(s.ledger.entry("t1").unwrap().finished);
        assert_eq!(m.calls.load(Ordering::SeqCst), rounds);
        assert_eq!(m.seen.lock().unwrap()[rounds - 1]["tool_choice"], "none");
    }
}
