//! Conversational recall and locally bound memory proposal scopes.
use companion_cognition::world::{Scope, TaskEvent, World};
use companion_openai::*;
use companion_protocol::TaskStatus;
use serde_json::{json, Value};

fn config() -> Config {
    Config {
        enabled: true,
        model: "gpt-6.2-astra".into(),
        reasoning_effort: Some(ReasoningEffort::High),
        decision: DecisionVersion::V2,
        structured_outputs: true,
        ..Config::default()
    }
}
fn turn(task: bool, project: bool) -> UserTurn {
    UserTurn {
        turn_id: "relay-policy".into(),
        context: ContextRef {
            host_id: "forge".into(),
            pane_id: "pane".into(),
            task_id: task.then(|| "build".into()),
            project_id: project.then(|| "project".into()),
            revision: 1,
        },
        text: "记录当前分支和接力代号，换窗口后继续。".into(),
        approved_selection: None,
        approved_workspace: None,
    }
}
fn scopes(body: &[u8]) -> Value {
    let body: Value = serde_json::from_slice(body).unwrap();
    body["text"]["format"]["schema"]["properties"]["memory_candidates"]["items"]["properties"]
        ["scope"]["enum"]
        .clone()
}
fn modes(body: &[u8]) -> Value {
    let body: Value = serde_json::from_slice(body).unwrap();
    body["text"]["format"]["schema"]["properties"]["mode"]["enum"].clone()
}
#[test]
fn durable_memory_scopes_are_limited_to_actual_context() {
    let cfg = config();
    for (task, project, expected) in [
        (false, false, json!(["global"])),
        (true, false, json!(["task", "global"])),
        (false, true, json!(["project", "global"])),
        (true, true, json!(["task", "project", "global"])),
    ] {
        let input = turn(task, project);
        let snapshot = World::default().snapshot(Scope::of(&input.context));
        let bytes = request_v2(&cfg, &input, "Eva", &snapshot).unwrap();
        assert_eq!(scopes(&bytes), expected);
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let rules = body["input"][0]["content"][0]["text"].as_str().unwrap();
        assert!(rules.contains("Conversational recall"));
        assert!(rules.contains("leave memory_candidates empty"));
        assert!(rules.contains("Memory entries marked authorized_for_current_turn"));
        assert!(body["text"]["format"]["strict"].as_bool().unwrap());
    }
}
#[test]
fn tool_continuation_preserves_the_same_scope_schema() {
    let mut cfg = config();
    cfg.tools = true;
    let input = turn(false, true);
    let snapshot = World::default().snapshot(Scope::of(&input.context));
    let (initial, mut conversation) = start_tools(&cfg, &input, "Eva", &snapshot).unwrap();
    assert_eq!(scopes(&initial), json!(["project", "global"]));
    assert!(modes(&initial)
        .as_array()
        .unwrap()
        .contains(&json!("report_status")));
    let call = FunctionCall {
        call_id: "call-1".into(),
        name: "list_goals".into(),
        arguments: "{}".into(),
    };
    let continued = conversation
        .continue_with(&cfg, vec![], &call, "{\"goals\":[]}")
        .unwrap();
    assert_eq!(scopes(&continued), scopes(&initial));
    assert_eq!(modes(&continued), modes(&initial));
}

#[test]
fn waiting_reply_requires_evidence_before_it_can_be_a_status_report() {
    let cfg = config();
    let mut input = turn(true, true);
    input.text = "任务还在跑，请陪我等一下。".into();
    let mut world = World::default();
    let no_receipt = world.snapshot(Scope::of(&input.context));
    let body = request_v2(&cfg, &input, "Eva", &no_receipt).unwrap();
    let allowed = modes(&body);
    assert!(allowed.as_array().unwrap().contains(&json!("reply")));
    assert!(!allowed
        .as_array()
        .unwrap()
        .contains(&json!("report_status")));

    world.observe(TaskEvent {
        task_id: "build".into(),
        host_id: "forge".into(),
        project_id: Some("project".into()),
        revision: 1,
        status: TaskStatus::Running,
        observed_at_ms: 1,
    });
    let receipt = world.snapshot(Scope::of(&input.context));
    assert!(!receipt.evidence.is_empty());
    let body = request_v2(&cfg, &input, "Eva", &receipt).unwrap();
    assert!(modes(&body)
        .as_array()
        .unwrap()
        .contains(&json!("report_status")));
}
