use companion_cognition::world::{Scope, World};
use companion_openai::{request_v2, Config, ContextRef, DecisionVersion, Personality, UserTurn};
use serde_json::Value;

#[test]
fn profile_presets_are_typed_and_appear_only_in_trusted_rules() {
    let context = ContextRef {
        host_id: "forge".into(),
        pane_id: "pane".into(),
        task_id: None,
        project_id: None,
        revision: 1,
    };
    let turn = UserTurn {
        turn_id: "turn".into(),
        context: context.clone(),
        text: "解释这个报错。".into(),
        approved_selection: None,
        approved_workspace: None,
    };
    let snapshot = World::default().snapshot(Scope::of(&context));
    let mut config = Config {
        enabled: true,
        model: "gpt-6-luna".into(),
        structured_outputs: true,
        decision: DecisionVersion::V2,
        ..Config::default()
    };
    for (preset, expected) in [
        (Personality::Quiet, "Voice preset: quiet."),
        (Personality::Talkative, "Voice preset: talkative."),
        (Personality::DryHumor, "Voice preset: dry_humor."),
    ] {
        config.personality = preset;
        let bytes = request_v2(&config, &turn, "Eva", &snapshot).unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body["input"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(expected));
        assert_eq!(body["input"][1]["content"][0]["text"], turn.text);
        assert_eq!(
            Config::from_json(&serde_json::to_vec(&config).unwrap())
                .unwrap()
                .personality,
            preset
        );
    }
    let mut raw = serde_json::to_value(&config).unwrap();
    raw["personality"] = "invented_preset".into();
    assert!(Config::from_json(&serde_json::to_vec(&raw).unwrap()).is_err());
    raw.as_object_mut().unwrap().remove("personality");
    assert_eq!(
        Config::from_json(&serde_json::to_vec(&raw).unwrap())
            .unwrap()
            .personality,
        Personality::Quiet
    );
}
