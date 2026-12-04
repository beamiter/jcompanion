//! Reproducible synthetic probes using the daemon's production wire adapter,
//! HTTPS transport, decision validator and durable spend ledger. Planning is
//! pure local work and never resolves a credential or opens a network socket.
use crate::{credentials, providers::CurlTransport, storage, usage_ledger};
use companion_cognition::{
    budget::{self, Lane, Settled},
    decision::{MemoryScopeHint, Mode},
    goals::GoalBook,
    tools::{self, ToolCall, ToolResult},
    validate::{self, EnvelopeHeader, RuntimeEnvelope, RuntimeView},
    world::{MemoryItem, Scope, Snapshot, TaskEvent, World},
};
use companion_openai::{
    self as adapter, Config, ContextRef, DecisionProposal, DecisionVersion, Error, Step, UserTurn,
};
use companion_protocol::{MemoryScope, TaskStatus};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, path::Path, sync::atomic::AtomicBool, time::Instant};

const LIMIT_MICRO_USD: u64 = 30_000;
const MAX_REQUEST_BYTES: usize = 16_384;
// A deliberately conservative local allowance for protocol/schema framing.
// This is an engineering reserve, not an OpenAI token-count guarantee.
const INPUT_MARGIN_TOKENS: u64 = 2048;
const TASK_ID: &str = "acceptance-build";
const TASK_REF: &str = "task:acceptance-build";
const TASK_EVIDENCE: &str = "evt:task:acceptance-build:3:failed";
const MEMORY_TEXT: &str = "The fictional acceptance project uses the label PAPAYA-47.";
const GROUNDED_UTTERANCE: &str = "The task failed. The project label is PAPAYA-47.";
const TOOLS_UTTERANCE: &str =
    "The task failed. The project label is PAPAYA-47. There are 0 active goals.";
// Selected three-tool acceptance sequence within the four-request turn limit.
const TOOL_NAMES: [&str; 3] = ["get_task_status", "search_memory", "list_goals"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fixture {
    Text,
    Grounded,
    Tools,
}
impl Fixture {
    pub(super) fn parse(value: &str) -> Option<Self> {
        match value {
            "text" => Some(Self::Text),
            "grounded" => Some(Self::Grounded),
            "tools" => Some(Self::Tools),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Grounded => "grounded",
            Self::Tools => "tools",
        }
    }
    fn requests(self) -> u32 {
        if self == Self::Tools {
            4
        } else {
            1
        }
    }
    fn result(self) -> &'static str {
        match self {
            Self::Text => "acceptance_text_verified",
            Self::Grounded => "acceptance_grounded_verified",
            Self::Tools => "acceptance_tools_verified",
        }
    }
}

struct Prepared {
    config: Config,
    fixture: Fixture,
    world: World,
    turn: UserTurn,
    envelope: RuntimeEnvelope,
    body: Vec<u8>,
    conversation: Option<adapter::Conversation>,
}

fn memory() -> MemoryItem {
    MemoryItem {
        entry_id: 1,
        revision: 1,
        scope: MemoryScope::Project("synthetic-alpha".into()),
        kind: "project_knowledge".into(),
        origin: "user".into(),
        sources: vec!["fixture:user:1".into()],
        confidence: None,
        text: MEMORY_TEXT.into(),
    }
}

fn prepare(mut config: Config, fixture: Fixture) -> io::Result<Prepared> {
    config.decision = if fixture == Fixture::Text {
        DecisionVersion::V1
    } else {
        DecisionVersion::V2
    };
    config.structured_outputs = fixture != Fixture::Text;
    config.tools = fixture == Fixture::Tools;
    config.stream = fixture == Fixture::Grounded;
    config.proactivity = Default::default();
    config.roles = Default::default();
    config.validate().map_err(io::Error::other)?;
    if !config.enabled
        || config.max_requests_per_session < fixture.requests()
        || config.price().is_none()
    {
        return Err(io::Error::other("provider_acceptance_config"));
    }
    let context = ContextRef {
        host_id: "acceptance".into(),
        pane_id: "synthetic-pane".into(),
        task_id: Some(TASK_ID.into()),
        project_id: Some("synthetic-alpha".into()),
        revision: 1,
    };
    let text = match fixture {
        Fixture::Text => "This is a fictional connectivity test. Reply with exactly this text and nothing else: Eva is ready.",
        Fixture::Grounded => "This is synthetic acceptance data. Report the current task status and the project's remembered label. Use mode report_status; cite both the current task evidence and mem:1. If supported by the supplied facts, set utterance exactly to: \"The task failed. The project label is PAPAYA-47.\" Set gesture and proposal to null, and memory_candidates to []. Do not invent a cause of failure.",
        Fixture::Tools => "This is synthetic acceptance data. Call these read-only tools exactly once each in order: get_task_status with task_ref task:acceptance-build; search_memory with query PAPAYA and scope project; list_goals with {}. Then use mode report_status, cite the task evidence and returned mem:1. If supported by the tool results, set utterance exactly to: \"The task failed. The project label is PAPAYA-47. There are 0 active goals.\" Set gesture and proposal to null and memory_candidates to []. Do not invent a cause of failure.",
    };
    let turn = UserTurn {
        turn_id: "acceptance-fixed-turn".into(),
        context,
        text: text.into(),
        approved_selection: None,
        approved_workspace: None,
    };
    let mut world = World::default();
    world.observe(TaskEvent {
        task_id: TASK_ID.into(),
        host_id: turn.context.host_id.clone(),
        project_id: turn.context.project_id.clone(),
        revision: 3,
        status: TaskStatus::Failed,
        observed_at_ms: 0,
    });
    // This must remain absent from every model-facing request and tool result.
    world.observe(TaskEvent {
        task_id: "excluded-private-task".into(),
        host_id: "excluded-host".into(),
        project_id: Some("synthetic-other".into()),
        revision: 9,
        status: TaskStatus::Succeeded,
        observed_at_ms: 0,
    });
    let mut snapshot = world.snapshot(Scope::of(&turn.context));
    if fixture == Fixture::Grounded {
        snapshot = snapshot
            .with_memories(&[memory()])
            .map_err(|_| io::Error::other("fixture_memory"))?;
    }
    let envelope = RuntimeEnvelope::new(
        EnvelopeHeader {
            decision_id: "acceptance-decision".into(),
            interaction_id: turn.turn_id.clone(),
            goal_generation: 0,
            context: turn.context.clone(),
            policy_revision: 0,
            model: config.model.clone(),
            price_version: budget::PRICE_VERSION.into(),
            deadline_ms: u64::MAX,
        },
        &snapshot,
    );
    let (body, conversation) = match fixture {
        Fixture::Text => (
            adapter::request(&config, &turn, "Eva", &[], &Default::default())
                .map_err(io::Error::other)?,
            None,
        ),
        Fixture::Grounded => (
            adapter::request_v2(&config, &turn, "Eva", &snapshot).map_err(io::Error::other)?,
            None,
        ),
        Fixture::Tools => {
            let (body, conversation) =
                adapter::start_tools(&config, &turn, "Eva", &snapshot).map_err(io::Error::other)?;
            (force_tool(&body, 0)?, Some(conversation))
        }
    };
    if body.len() > MAX_REQUEST_BYTES {
        return Err(io::Error::other("provider_acceptance_body_limit"));
    }
    Ok(Prepared {
        config,
        fixture,
        world,
        turn,
        envelope,
        body,
        conversation,
    })
}

fn force_tool(body: &[u8], step: usize) -> io::Result<Vec<u8>> {
    let mut request: Value = serde_json::from_slice(body).map_err(io::Error::other)?;
    request["tool_choice"] = TOOL_NAMES
        .get(step)
        .map_or(json!("none"), |name| json!({"type":"function","name":name}));
    serde_json::to_vec(&request).map_err(io::Error::other)
}

fn synthetic_tool(prepared: &Prepared, step: usize, call: &ToolCall) -> io::Result<ToolResult> {
    let expected = match step {
        0 => ToolCall::GetTaskStatus {
            task_ref: TASK_REF.into(),
        },
        1 => ToolCall::SearchMemory {
            query: "PAPAYA".into(),
            scope: MemoryScopeHint::Project,
        },
        2 => ToolCall::ListGoals,
        _ => return Err(io::Error::other("provider_acceptance_tool_order")),
    };
    if *call != expected {
        return Err(io::Error::other("provider_acceptance_tool_arguments"));
    }
    let result = match call {
        ToolCall::GetTaskStatus { task_ref } => tools::task_status(
            &prepared.world,
            Scope::of(&prepared.turn.context),
            &prepared.envelope.targets,
            task_ref,
        ),
        ToolCall::SearchMemory { .. } => {
            // A freshly constructed synthetic, approved project record only.
            // No real memory store or profile history is opened by this probe.
            let snapshot = Snapshot::default()
                .with_memories(&[memory()])
                .map_err(|_| io::Error::other("fixture_memory"))?;
            ToolResult {
                output: json!({"untrusted_memory":snapshot.model_view()["untrusted_memory"]}),
                evidence: snapshot.evidence,
                ok: true,
            }
        }
        ToolCall::ListGoals => tools::goals(Some(&GoalBook::default()), &prepared.turn.context),
        ToolCall::GetPlanProgress { .. }
        | ToolCall::GetProjectValidationHistory { .. }
        | ToolCall::GetRetainedPlanReport { .. } => {
            return Err(io::Error::other("provider_acceptance_unselected_tool"));
        }
    };
    if !result.ok {
        return Err(io::Error::other("provider_acceptance_tool_refused"));
    }
    Ok(result)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn cap(config: &Config) -> u64 {
    let limits = config.budget_limits();
    limits
        .daily_micro_usd
        .min(limits.monthly_micro_usd.unwrap_or(u64::MAX))
        .min(LIMIT_MICRO_USD)
}

fn plan(prepared: &Prepared) -> io::Result<Value> {
    let price = prepared
        .config
        .price()
        .ok_or_else(|| io::Error::other("provider_price_unknown"))?;
    let output = u64::from(prepared.config.max_output_tokens);
    let initial = price.upper_bound(prepared.body.len() as u64 + INPUT_MARGIN_TOKENS, output);
    let maximum = price.upper_bound(MAX_REQUEST_BYTES as u64 + INPUT_MARGIN_TOKENS, output);
    let tool_steps = if prepared.fixture == Fixture::Tools {
        let calls = [
            ToolCall::GetTaskStatus {
                task_ref: TASK_REF.into(),
            },
            ToolCall::SearchMemory {
                query: "PAPAYA".into(),
                scope: MemoryScopeHint::Project,
            },
            ToolCall::ListGoals,
        ];
        calls
            .iter()
            .enumerate()
            .map(|(step, call)| {
                let arguments = match call {
                    ToolCall::GetTaskStatus { task_ref } => json!({"task_ref":task_ref}),
                    ToolCall::SearchMemory { query, .. } => {
                        json!({"query":query,"scope":"project"})
                    }
                    ToolCall::ListGoals => json!({}),
                    ToolCall::GetPlanProgress { plan_id } => json!({"plan_id":plan_id}),
                    ToolCall::GetProjectValidationHistory {
                        outcome,
                        plan_id,
                        cursor,
                    } => {
                        json!({"outcome":outcome,"plan_id":plan_id,"cursor":cursor})
                    }
                    ToolCall::GetRetainedPlanReport { plan_id, cursor } => {
                        json!({"plan_id":plan_id,"cursor":cursor})
                    }
                };
                Ok(json!({"name":TOOL_NAMES[step], "arguments":arguments,
                    "output":synthetic_tool(prepared, step, call)?.output}))
            })
            .collect::<io::Result<Vec<_>>>()?
    } else {
        vec![]
    };
    Ok(json!({
        "check":"plan", "schema":"eva-responses-fixture-plan/v1", "fixture":prepared.fixture.name(), "model":prepared.config.model,
        "expected_utterance":match prepared.fixture { Fixture::Text => "Eva is ready.", Fixture::Grounded => GROUNDED_UTTERANCE, Fixture::Tools => TOOLS_UTTERANCE },
        "endpoint":prepared.config.endpoint, "initial_request":serde_json::from_slice::<Value>(&prepared.body).map_err(io::Error::other)?,
        "initial_request_sha256":digest(&prepared.body), "initial_request_bytes":prepared.body.len(),
        "max_request_bytes":MAX_REQUEST_BYTES, "input_margin_tokens":INPUT_MARGIN_TOKENS, "max_output_tokens":output,
        "max_requests":prepared.fixture.requests(), "max_cumulative_reservation_micro_usd":cap(&prepared.config),
        "price":price, "price_version":budget::PRICE_VERSION, "initial_reserved_micro_usd":initial, "per_request_upper_micro_usd":maximum,
        "fixture_upper_micro_usd":initial + maximum * u64::from(prepared.fixture.requests() - 1),
        "tool_steps":tool_steps, "continuation_policy":{"max_carried_items":adapter::MAX_CARRIED_ITEMS,"source":"validated model function_call and encrypted reasoning, followed by the displayed synthetic tool outputs", "final_tool_choice":"none", "no_retries":true},
        "billing_note":"Local conservative reserve, not a provider-enforced billing limit; byte length plus a fixed protocol margin is not an official tokenizer guarantee.",
        "credential_accessed":false, "network_requests":0
    }))
}

fn safe_metadata(value: &Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
        })
        .map(str::to_owned)
}

fn validate_final(prepared: &Prepared, decision: &DecisionProposal) -> io::Result<()> {
    let committed = validate::commit(
        &prepared.envelope,
        decision,
        &RuntimeView {
            now_ms: 1,
            goal_generation: 0,
            policy_revision: 0,
            context: Some(&prepared.turn.context),
            world: &prepared.world,
            body_available: false,
        },
    )
    .map_err(|_| io::Error::other("provider_acceptance_grounding"))?;
    if committed.mode != Mode::ReportStatus
        || !committed.evidence_refs.iter().any(|id| id == TASK_EVIDENCE)
        || !committed.evidence_refs.iter().any(|id| id == "mem:1")
        || committed.utterance
            != if prepared.fixture == Fixture::Tools {
                TOOLS_UTTERANCE
            } else {
                GROUNDED_UTTERANCE
            }
        || decision.gesture.is_some()
        || committed.offer.is_some()
        || !committed.memory_candidates.is_empty()
    {
        return Err(io::Error::other("provider_acceptance_fixture_mismatch"));
    }
    Ok(())
}

pub(super) fn run(dir: &Path, config: Config, fixture: Fixture, live: bool) -> io::Result<()> {
    let prepared = prepare(config, fixture)?;
    if !live {
        println!("{}", plan(&prepared)?);
        return Ok(());
    }
    let _lock =
        storage::Store::open(dir).map_err(|_| io::Error::other("provider_profile_in_use"))?;
    let cancel = AtomicBool::new(false);
    credentials::resolve(&prepared.config.credential, &cancel).map_err(io::Error::other)?;
    println!(
        "{}",
        json!({"check":"local","model":prepared.config.model,"credential_source":prepared.config.credential.source(),"credential_status":"available","known_price":true,"live_cap_micro_usd":cap(&prepared.config)})
    );
    execute(dir, prepared, |config, body, cancel| {
        let started = Instant::now();
        let mut first = None;
        let result = CurlTransport.send_observed(config, body, cancel, || {
            first = Some(started.elapsed().as_millis());
        });
        (result, first)
    })
}

fn execute(
    dir: &Path,
    mut prepared: Prepared,
    mut send: impl FnMut(&Config, &[u8], &AtomicBool) -> (Result<(u16, Vec<u8>), Error>, Option<u128>),
) -> io::Result<()> {
    let fixture = prepared.fixture;
    let cancel = AtomicBool::new(false);
    let price = prepared
        .config
        .price()
        .ok_or_else(|| io::Error::other("provider_price_unknown"))?;
    let mut ledger = usage_ledger::Book::open(dir);
    let limits = prepared.config.budget_limits();
    let mut cumulative = 0u64;
    let run_id = storage::random_id()?;
    for attempt in 0..fixture.requests() {
        if prepared.body.len() > MAX_REQUEST_BYTES {
            return Err(io::Error::other("provider_acceptance_body_limit"));
        }
        let input = prepared.body.len() as u64 + INPUT_MARGIN_TOKENS;
        let upper = price.upper_bound(input, u64::from(prepared.config.max_output_tokens));
        if cumulative.saturating_add(upper) > cap(&prepared.config) {
            return Err(io::Error::other("provider_acceptance_reservation_limit"));
        }
        let reservation = format!("acceptance-{run_id}-{attempt}");
        ledger
            .reserve(
                &reservation,
                Lane::User,
                &prepared.config.model,
                price,
                input,
                u64::from(prepared.config.max_output_tokens),
                &limits,
            )
            .map_err(|error| io::Error::other(error.as_str()))?;
        cumulative += upper;
        let started = Instant::now();
        let (response, first_output) = send(&prepared.config, &prepared.body, &cancel);
        let elapsed = started.elapsed().as_millis();
        let usage = response.as_ref().ok().and_then(|(status, bytes)| {
            (200..300)
                .contains(status)
                .then(|| adapter::usage(bytes).ok().flatten())
                .flatten()
        });
        let settled = if response.as_ref().err().is_some_and(Error::before_dispatch) {
            ledger.release(&reservation);
            None
        } else {
            ledger.settle(
                &reservation,
                usage
                    .as_ref()
                    .filter(|usage| usage.service_tier.as_deref() == Some("default"))
                    .and_then(adapter::Usage::standard_billing),
            )
        };
        let (accounting, amount) = match settled {
            Some(Settled::Usage(amount)) => ("provider_usage", amount),
            Some(Settled::Unknown(amount)) => ("unknown_billing", amount),
            None => ("released_before_dispatch", 0),
        };
        let metadata = response
            .as_ref()
            .ok()
            .and_then(|(_, bytes)| serde_json::from_slice::<Value>(bytes).ok())
            .unwrap_or(Value::Null);
        let response_id = safe_metadata(&metadata, "id");
        let response_model = safe_metadata(&metadata, "model");
        println!(
            "{}",
            json!({"check":"live","fixture":fixture.name(),"attempt":attempt+1,"model":prepared.config.model,
            "stream":prepared.config.stream,"elapsed_ms":elapsed,"first_output_text_ms":first_output,
            "http":response.as_ref().ok().map(|(status,_)|*status),"request_sha256":digest(&prepared.body),"request_bytes":prepared.body.len(),"input_upper_tokens":input,
            "reserved_micro_usd":upper,"cumulative_reserved_micro_usd":cumulative,"accounting":accounting,"estimated_micro_usd":amount,
            "usage":usage,"response_id":response_id,"response_model":response_model})
        );
        // A failed ledger write or underestimated upper bound stops subsequent
        // requests. The actual reported spend is never clamped down to reserve.
        if ledger.failed()
            || amount > upper
            || usage.as_ref().is_some_and(|usage| {
                usage.input_tokens > input
                    || usage.output_tokens > u64::from(prepared.config.max_output_tokens)
                    || usage.input_tokens == 0
                    || usage.output_tokens == 0
            })
        {
            return Err(io::Error::other("provider_acceptance_accounting"));
        }
        let (status, bytes) = response.map_err(io::Error::other)?;
        if !(200..300).contains(&status) {
            return Err(io::Error::other("provider_acceptance_http"));
        }
        if accounting != "provider_usage"
            || response_id.is_none()
            || response_model.as_deref() != Some(prepared.config.model.as_str())
        {
            return Err(io::Error::other("provider_acceptance_receipt"));
        }
        if fixture == Fixture::Text {
            let suggestion =
                adapter::response(&prepared.config, status, &bytes, &Default::default())
                    .map_err(io::Error::other)?;
            if suggestion.reply.trim() != "Eva is ready." {
                return Err(io::Error::other("provider_acceptance_fixture_mismatch"));
            }
        } else if fixture == Fixture::Grounded {
            validate_final(
                &prepared,
                &adapter::response_v2(status, &bytes).map_err(io::Error::other)?,
            )?;
        } else {
            match adapter::response_step(status, &bytes).map_err(io::Error::other)? {
                (Step::Call(call), carried) if attempt < 3 => {
                    let parsed = tools::parse_call(&call.name, &call.arguments)
                        .map_err(|_| io::Error::other("provider_acceptance_tool_arguments"))?;
                    let result = synthetic_tool(&prepared, attempt as usize, &parsed)?;
                    let text = result.text();
                    if !prepared.envelope.add_evidence(result.evidence) {
                        return Err(io::Error::other("provider_acceptance_grounding"));
                    }
                    let next = prepared
                        .conversation
                        .as_mut()
                        .ok_or_else(|| io::Error::other("provider_acceptance_conversation"))?
                        .continue_with(&prepared.config, carried, &call, &text)
                        .map_err(io::Error::other)?;
                    prepared.body = force_tool(&next, attempt as usize + 1)?;
                    continue;
                }
                (Step::Final(decision), _) if attempt == 3 => validate_final(&prepared, &decision)?,
                _ => return Err(io::Error::other("provider_acceptance_tool_order")),
            }
        }
        println!(
            "{}",
            json!({"result":fixture.result(),"fixture":fixture.name(),"requests":attempt+1,"cumulative_reserved_micro_usd":cumulative})
        );
        return Ok(());
    }
    Err(io::Error::other("provider_acceptance_request_limit"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};
    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("eva-acceptance-{}", storage::random_id().unwrap()));
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }
        fn ledger(&self) -> budget::Ledger {
            serde_json::from_slice(&fs::read(self.0.join("usage-ledger.json")).unwrap()).unwrap()
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn decision_text(utterance: &str) -> String {
        json!({"mode":"report_status","utterance":utterance,"gesture":null,"attention_ref":TASK_REF,"evidence_refs":[TASK_EVIDENCE,"mem:1"],"proposal":null,"memory_candidates":[],"explanation":"Synthetic receipt and reviewed memory."}).to_string()
    }
    fn response(step: usize) -> Value {
        let output = if step < 3 {
            let arguments = match step {
                0 => json!({"task_ref":TASK_REF}),
                1 => json!({"query":"PAPAYA","scope":"project"}),
                _ => json!({}),
            };
            json!([
                {"type":"reasoning","id":format!("rs_fixture_{step}"),"summary":[],"encrypted_content":"synthetic-encrypted-state-not-live"},
                {"type":"function_call","id":format!("fc_fixture_{step}"),"call_id":format!("call_fixture_{step}"),"name":TOOL_NAMES[step],"arguments":arguments.to_string(),"status":"completed"}
            ])
        } else {
            json!([{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":decision_text(TOOLS_UTTERANCE)}]}])
        };
        json!({"id":format!("resp_fixture_{step}"),"model":"gpt-6-luna","status":"completed","service_tier":"default","output":output,
            "usage":{"input_tokens":100,"output_tokens":100,"total_tokens":200,"output_tokens_details":{"reasoning_tokens":96}}})
    }
    fn config() -> Config {
        Config {
            enabled: true,
            model: "gpt-6-luna".into(),
            max_requests_per_session: 4,
            max_output_tokens: 384,
            daily_budget_usd: Some(0.03),
            monthly_budget_usd: Some(0.03),
            credential: adapter::CredentialReference::Fd { fd: 999999 },
            ..Default::default()
        }
    }
    #[test]
    fn plans_are_deterministic_and_need_no_credential() {
        for fixture in [Fixture::Text, Fixture::Grounded, Fixture::Tools] {
            let a = plan(&prepare(config(), fixture).unwrap()).unwrap();
            let b = plan(&prepare(config(), fixture).unwrap()).unwrap();
            assert_eq!(a, b);
            assert_eq!(a["credential_accessed"], false);
            assert_eq!(a["network_requests"], 0);
            assert!(!a.to_string().contains("excluded-private-task"));
            assert!(!a.to_string().contains("synthetic-other"));
            assert_eq!(a["initial_request"]["store"], false);
        }
    }
    #[test]
    fn tools_are_scoped_ordered_and_evidence_enters_the_validator() {
        let mut p = prepare(config(), Fixture::Tools).unwrap();
        assert!(!p.envelope.evidence.contains_key("mem:1"));
        assert!(synthetic_tool(
            &p,
            0,
            &ToolCall::GetTaskStatus {
                task_ref: "task:excluded-private-task".into()
            }
        )
        .is_err());
        assert!(synthetic_tool(
            &p,
            1,
            &ToolCall::SearchMemory {
                query: "PAPAYA".into(),
                scope: MemoryScopeHint::Global
            }
        )
        .is_err());
        let memory = synthetic_tool(
            &p,
            1,
            &ToolCall::SearchMemory {
                query: "PAPAYA".into(),
                scope: MemoryScopeHint::Project,
            },
        )
        .unwrap();
        assert!(p.envelope.add_evidence(memory.evidence));
        let d=companion_cognition::decision::parse(&json!({"mode":"report_status","utterance":TOOLS_UTTERANCE,"gesture":null,"attention_ref":TASK_REF,"evidence_refs":[TASK_EVIDENCE,"mem:1"],"proposal":null,"memory_candidates":[],"explanation":"Synthetic receipt and reviewed memory."}).to_string()).unwrap();
        assert!(validate_final(&p, &d).is_ok());
        let mut forged = d.clone();
        forged.evidence_refs.push("mem:99".into());
        assert!(validate_final(&p, &forged).is_err());
        for text in [
            "The task succeeded. The project label is PAPAYA-47. There are 0 active goals.",
            "The task failed. The project label is PAPAYA-47. There are 900 active goals.",
        ] {
            let wrong = companion_cognition::decision::parse(&decision_text(text)).unwrap();
            assert!(validate_final(&p, &wrong).is_err());
        }
        assert_eq!(
            serde_json::from_slice::<Value>(&force_tool(&p.body, 3).unwrap()).unwrap()
                ["tool_choice"],
            "none"
        );
    }
    #[test]
    fn output_including_reasoning_and_protocol_margin_is_reserved() {
        let p = prepare(config(), Fixture::Grounded).unwrap();
        let v = plan(&p).unwrap();
        assert_eq!(
            v["initial_reserved_micro_usd"],
            p.config
                .price()
                .unwrap()
                .upper_bound(p.body.len() as u64 + 2048, 384)
        );
        assert_eq!(v["max_cumulative_reservation_micro_usd"], 30000);
        assert_eq!(
            cap(&Config {
                daily_budget_usd: Some(0.005),
                ..config()
            }),
            5000
        );
    }

    #[test]
    fn synthetic_four_request_loop_reuses_adapter_validator_and_durable_ledger() {
        let dir = TestDir::new();
        let mut seen = vec![];
        execute(
            &dir.0,
            prepare(config(), Fixture::Tools).unwrap(),
            |_, body, _| {
                let step = seen.len();
                let request: Value = serde_json::from_slice(body).unwrap();
                assert_eq!(request["store"], false);
                assert_eq!(request["parallel_tool_calls"], false);
                assert!(!String::from_utf8_lossy(body).contains("excluded-private-task"));
                if step < 3 {
                    assert_eq!(request["tool_choice"]["name"], TOOL_NAMES[step]);
                } else {
                    assert_eq!(request["tool_choice"], "none");
                }
                if step > 0 {
                    let inputs = request["input"].as_array().unwrap();
                    assert!(inputs
                        .iter()
                        .any(|item| item["encrypted_content"]
                            == "synthetic-encrypted-state-not-live"));
                    assert_eq!(inputs.last().unwrap()["type"], "function_call_output");
                    assert_eq!(
                        inputs.last().unwrap()["call_id"],
                        format!("call_fixture_{}", step - 1)
                    );
                }
                seen.push(request);
                (
                    Ok((200, serde_json::to_vec(&response(step)).unwrap())),
                    None,
                )
            },
        )
        .unwrap();
        assert_eq!(seen.len(), 4);
        let ledger = dir.ledger();
        assert!(ledger.reserved.is_empty());
        // Reasoning tokens are a subset of output, not an extra charge.
        assert_eq!(ledger.spent_micro_usd, 4 * (10 + 50));
        assert_eq!(ledger.unknown_billing, 0);
    }

    #[test]
    fn cumulative_reservation_cap_stops_before_the_next_transport_call() {
        let dir = TestDir::new();
        let mut prepared = prepare(config(), Fixture::Tools).unwrap();
        let initial = plan(&prepared).unwrap()["initial_reserved_micro_usd"]
            .as_u64()
            .unwrap();
        prepared.config.daily_budget_usd = Some((initial + 1) as f64 / 1_000_000.0);
        prepared.config.monthly_budget_usd = prepared.config.daily_budget_usd;
        let mut sent = 0;
        let error = execute(&dir.0, prepared, |_, _, _| {
            sent += 1;
            (Ok((200, serde_json::to_vec(&response(0)).unwrap())), None)
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "provider_acceptance_reservation_limit");
        assert_eq!(sent, 1);
        assert_eq!(dir.ledger().spent_micro_usd, 60);
        assert!(dir.ledger().reserved.is_empty());
    }

    #[test]
    fn oversized_continuation_stops_before_dispatch() {
        let dir = TestDir::new();
        let mut sent = 0;
        let mut large = response(0);
        large["output"][0]["encrypted_content"] = json!("x".repeat(20_000));
        let error = execute(
            &dir.0,
            prepare(config(), Fixture::Tools).unwrap(),
            |_, _, _| {
                sent += 1;
                (Ok((200, serde_json::to_vec(&large).unwrap())), None)
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "provider_acceptance_body_limit");
        assert_eq!(sent, 1);
        assert_eq!(dir.ledger().spent_micro_usd, 60);
    }

    #[test]
    fn excess_output_usage_stops_even_if_cost_is_below_conservative_reservation() {
        let dir = TestDir::new();
        let mut sent = 0;
        let mut excessive = response(0);
        excessive["usage"]["output_tokens"] = json!(400);
        excessive["usage"]["total_tokens"] = json!(500);
        let error = execute(
            &dir.0,
            prepare(config(), Fixture::Tools).unwrap(),
            |_, _, _| {
                sent += 1;
                (Ok((200, serde_json::to_vec(&excessive).unwrap())), None)
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "provider_acceptance_accounting");
        assert_eq!(sent, 1);
        assert_eq!(dir.ledger().spent_micro_usd, 210);
        assert!(dir.ledger().reserved.is_empty());
    }

    #[test]
    fn missing_usage_retains_full_reserve_and_never_retries() {
        let dir = TestDir::new();
        let prepared = prepare(config(), Fixture::Tools).unwrap();
        let initial = plan(&prepared).unwrap()["initial_reserved_micro_usd"]
            .as_u64()
            .unwrap();
        let mut sent = 0;
        let error = execute(&dir.0, prepared, |_, _, _| {
            sent += 1;
            (Err(Error::Timeout), None)
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "Timeout");
        assert_eq!(sent, 1);
        let ledger = dir.ledger();
        assert_eq!(ledger.spent_micro_usd, initial);
        assert_eq!(ledger.unknown_billing, 1);
        assert!(ledger.reserved.is_empty());
    }

    #[test]
    fn missing_or_nonstandard_tier_retains_reserve_instead_of_assuming_a_price() {
        for tier in [Value::Null, json!("priority")] {
            let dir = TestDir::new();
            let prepared = prepare(config(), Fixture::Tools).unwrap();
            let initial = plan(&prepared).unwrap()["initial_reserved_micro_usd"]
                .as_u64()
                .unwrap();
            let mut reply = response(0);
            reply["service_tier"] = tier;
            let mut sent = 0;
            let error = execute(&dir.0, prepared, |_, _, _| {
                sent += 1;
                (Ok((200, serde_json::to_vec(&reply).unwrap())), None)
            })
            .unwrap_err();
            assert_eq!(error.to_string(), "provider_acceptance_receipt");
            assert_eq!(sent, 1);
            assert_eq!(dir.ledger().spent_micro_usd, initial);
            assert_eq!(dir.ledger().unknown_billing, 1);
        }
    }
}
