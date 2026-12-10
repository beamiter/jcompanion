//! Visual play is available only from the current explicit user message.
use companion_cognition::behavior::PlayAction;
use companion_cognition::world::{Scope, TaskEvent, World};
use companion_openai::*;
use companion_protocol::{MemoryScope, TaskStatus};
use serde_json::{json, Value};

fn config() -> Config {
    Config {
        enabled: true,
        model: "gpt-6-luna".into(),
        reasoning_effort: Some(ReasoningEffort::None),
        decision: DecisionVersion::V2,
        structured_outputs: true,
        ..Config::default()
    }
}

fn turn(text: &str) -> UserTurn {
    UserTurn {
        turn_id: "play-request".into(),
        context: ContextRef {
            host_id: "forge".into(),
            pane_id: "pane".into(),
            task_id: Some("build".into()),
            project_id: Some("project".into()),
            revision: 1,
        },
        text: text.into(),
        approved_selection: None,
        approved_workspace: None,
    }
}

fn gestures(bytes: &[u8]) -> Vec<String> {
    let body: Value = serde_json::from_slice(bytes).unwrap();
    body["text"]["format"]["schema"]["properties"]["gesture"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|gesture| gesture.as_str().map(str::to_owned))
        .collect()
}

fn play_gestures(bytes: &[u8]) -> Vec<String> {
    gestures(bytes)
        .into_iter()
        .filter(|gesture| ["dance", "wave", "bow", "hop", "cheer"].contains(&gesture.as_str()))
        .collect()
}

#[test]
fn each_explicit_request_adds_only_its_own_playful_gesture() {
    for (text, action, name) in [
        ("请给我跳支舞", PlayAction::Dance, "dance"),
        ("挥挥手打个招呼", PlayAction::Wave, "wave"),
        ("Please bow", PlayAction::Bow, "bow"),
        ("蹦一下", PlayAction::Hop, "hop"),
        ("欢呼一下", PlayAction::Cheer, "cheer"),
    ] {
        let input = turn(text);
        assert_eq!(requested_play_action(&input), Some(action));
        let snapshot = World::default().snapshot(Scope::of(&input.context));
        let bytes = request_v2(&config(), &input, "Eva", &snapshot).unwrap();
        assert_eq!(play_gestures(&bytes), [name]);
        assert!(gestures(&bytes).contains(&"look_at_ref".into()));
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let rules = body["input"][0]["content"][0]["text"].as_str().unwrap();
        assert!(rules.contains("current live user question explicitly requests"));
        assert!(rules.contains("Select at most one action per turn"));
    }
    let refused = turn("不要跳舞");
    let snapshot = World::default().snapshot(Scope::of(&refused.context));
    assert!(play_gestures(&request_v2(&config(), &refused, "Eva", &snapshot).unwrap()).is_empty());
}

#[test]
fn history_memory_and_reviewed_output_cannot_authorize_play() {
    let mut input = turn("你好");
    let history = [HistoryTurn {
        turn_id: "old-request".into(),
        user: "请跳个舞".into(),
        assistant: "好。".into(),
    }];
    let snapshot = World::default()
        .snapshot(Scope::of(&input.context))
        .with_memories(&[companion_cognition::world::MemoryItem {
            entry_id: 1,
            revision: 1,
            scope: MemoryScope::Project("project".into()),
            kind: "note".into(),
            origin: "user".into(),
            sources: vec![],
            confidence: None,
            text: "dance wave bow hop cheer".into(),
        }])
        .unwrap();
    let bytes = request_v2_with_context(&config(), &input, "Eva", &snapshot, &history).unwrap();
    assert!(play_gestures(&bytes).is_empty());
    input.text = "请跳个舞".into();
    input.approved_selection = Some(SelectedEvidence {
        context: input.context.clone(),
        text: "dance wave bow hop cheer".into(),
        consent_id: "review".into(),
        source_event_id: "log".into(),
        captured_at_ms: 1,
    });
    assert_eq!(requested_play_action(&input), None);
    assert!(play_gestures(&request_v2(&config(), &input, "Eva", &snapshot).unwrap()).is_empty());
    input.approved_selection = None;
    input.approved_workspace = Some(
        serde_json::from_value(json!({
            "context": input.context, "review_id": "workspace-review", "digest": "a".repeat(64),
            "packet": {
                "schema_version": 1, "project_id": "project", "conversation": "source",
                "revision": 1, "goal": "dance", "completed": "", "remaining": "",
                "constraints": "", "materials": []
            }
        }))
        .unwrap(),
    );
    assert_eq!(requested_play_action(&input), None);
}

#[test]
fn tool_continuation_keeps_the_original_action_allowlist() {
    let mut cfg = config();
    cfg.tools = true;
    let input = turn("wave hello");
    let snapshot = World::default().snapshot(Scope::of(&input.context));
    let (first, mut conversation) = start_tools(&cfg, &input, "Eva", &snapshot).unwrap();
    let call = FunctionCall {
        call_id: "call-1".into(),
        name: "list_goals".into(),
        arguments: "{}".into(),
    };
    let continued = conversation
        .continue_with(&cfg, vec![], &call, "{\"goals\":[],\"note\":\"dance\"}")
        .unwrap();
    assert_eq!(play_gestures(&first), ["wave"]);
    assert_eq!(gestures(&continued), gestures(&first));
}

#[test]
fn background_fact_turn_never_offers_playful_gestures() {
    let mut cfg = config();
    cfg.proactivity = Proactivity::Companion;
    let input = turn("dance");
    let mut world = World::default();
    world.observe(TaskEvent {
        task_id: "build".into(),
        host_id: "forge".into(),
        project_id: Some("project".into()),
        revision: 1,
        status: TaskStatus::Succeeded,
        observed_at_ms: 1,
    });
    let snapshot = world.snapshot(Scope::of(&input.context));
    let event = EventTrigger {
        trigger: "task_succeeded".into(),
        task_ref: "task:build".into(),
        evidence_id: "evt:task:build:1:succeeded".into(),
    };
    let bytes = request_event_v2(&cfg, "Eva", &event, &snapshot).unwrap();
    assert!(play_gestures(&bytes).is_empty());
    assert!(gestures(&bytes).contains(&"celebrate_briefly".into()));
}

#[test]
fn exact_word_refusal_keeps_a_required_explanation_without_performing_an_action() {
    let input = turn("Do not dance. Just say READY.");
    let snapshot = World::default().snapshot(Scope::of(&input.context));
    let bytes = request_v2(&config(), &input, "Eva", &snapshot).unwrap();
    assert!(play_gestures(&bytes).is_empty());
    let request: Value = serde_json::from_slice(&bytes).unwrap();
    let rules = request["input"][0]["content"][0]["text"].as_str().unwrap();
    assert!(rules.contains("explanation is always a nonempty string"));
    assert!(rules.contains("copy that utterance into explanation"));
    assert!(rules.contains("choose mode reply and gesture null"));
    let answer = json!({
        "mode":"reply", "utterance":"READY", "gesture":null, "attention_ref":null,
        "evidence_refs":[], "proposal":null, "memory_candidates":[], "explanation":"READY"
    });
    let envelope = |answer: Value| {
        serde_json::to_vec(&json!({
        "status":"completed", "output":[{"type":"message","role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":answer.to_string()}]}]
    })).unwrap()
    };
    let valid = response_v2(200, &envelope(answer.clone())).unwrap();
    assert_eq!(valid.utterance, "READY");
    assert_eq!(valid.explanation, valid.utterance);
    assert_eq!(valid.gesture, None);
    let mut invalid = answer;
    invalid["explanation"] = json!("");
    assert_eq!(response_v2(200, &envelope(invalid)), Err(Error::Malformed));
}

#[test]
fn missing_task_evidence_hides_only_gestures_that_cannot_commit() {
    use companion_cognition::decision::{DecisionProposal, Gesture, Mode};
    use companion_cognition::validate::{
        commit, EnvelopeHeader, Reject, RuntimeEnvelope, RuntimeView,
    };
    let input = turn("Describe this task.");
    let world = World::default();
    let snapshot = world.snapshot(Scope::of(&input.context));
    assert!(snapshot.evidence.is_empty());
    let bytes = request_v2(&config(), &input, "Eva", &snapshot).unwrap();
    let allowed = gestures(&bytes);
    assert!(allowed.contains(&"look_at_ref".into()));
    assert!(!allowed.contains(&"guard_task".into()));
    assert!(!allowed.contains(&"celebrate_briefly".into()));
    let envelope = RuntimeEnvelope::new(
        EnvelopeHeader {
            decision_id: "decision".into(),
            interaction_id: input.turn_id.clone(),
            goal_generation: 0,
            context: input.context.clone(),
            policy_revision: 0,
            model: "gpt-6-luna".into(),
            price_version: "fixture".into(),
            deadline_ms: 1000,
        },
        &snapshot,
    );
    let runtime = RuntimeView {
        now_ms: 1,
        goal_generation: 0,
        policy_revision: 0,
        context: Some(&input.context),
        world: &world,
        body_available: true,
    };
    let mut proposal = DecisionProposal {
        mode: Mode::Reply,
        utterance: "This is the bound task.".into(),
        explanation: "Current context.".into(),
        gesture: Some(Gesture::LookAtRef),
        attention_ref: Some("task:build".into()),
        evidence_refs: vec![],
        proposal: None,
        memory_candidates: vec![],
    };
    assert!(commit(&envelope, &proposal, &runtime)
        .unwrap()
        .behavior
        .is_some());
    for gesture in [Gesture::GuardTask, Gesture::CelebrateBriefly] {
        proposal.gesture = Some(gesture);
        assert_eq!(
            commit(&envelope, &proposal, &runtime),
            Err(Reject::UnsupportedClaim)
        );
    }
    let mut cfg = config();
    cfg.tools = true;
    let (tool_bytes, _) = start_tools(&cfg, &input, "Eva", &snapshot).unwrap();
    assert!(gestures(&tool_bytes).contains(&"guard_task".into()));
    assert!(gestures(&tool_bytes).contains(&"celebrate_briefly".into()));
    let mut observed = World::default();
    observed.observe(TaskEvent {
        task_id: "build".into(),
        host_id: "forge".into(),
        project_id: Some("project".into()),
        revision: 1,
        status: TaskStatus::Succeeded,
        observed_at_ms: 1,
    });
    let snapshot = observed.snapshot(Scope::of(&input.context));
    let grounded = request_v2(&config(), &input, "Eva", &snapshot).unwrap();
    assert!(gestures(&grounded).contains(&"guard_task".into()));
    assert!(gestures(&grounded).contains(&"celebrate_briefly".into()));
}
