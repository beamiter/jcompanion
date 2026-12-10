//! Decision v2: the semantic object a model may propose for one cognitive turn.
//!
//! This is a separate contract from the five-field v1 `Suggestion`; a v1 parser
//! never sees it and it never reuses the v1 schema name. Parsing proves only that
//! the text is a well-formed proposal. Whether it may change the body, show an
//! offer, or queue a memory candidate is decided later by `validate`.
use companion_protocol::strict_json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SCHEMA_NAME: &str = "eva_decision_v2";
pub const MAX_TEXT: usize = 16384;
pub const MAX_UTTERANCE: usize = 2048;
pub const MAX_EXPLANATION: usize = 512;
pub const MAX_SUMMARY: usize = 512;
pub const MAX_EVIDENCE_REFS: usize = 8;
pub const MAX_MEMORY_CANDIDATES: usize = 2;
pub const MAX_MEMORY_CONTENT: usize = 512;
pub const MAX_REF: usize = 192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Staying quiet is a valid decision, not a failure.
    Silence,
    Reply,
    OfferHelp,
    ReportStatus,
    AskClarification,
}
impl Mode {
    pub const ALL: [Mode; 5] = [
        Mode::Silence,
        Mode::Reply,
        Mode::OfferHelp,
        Mode::ReportStatus,
        Mode::AskClarification,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Silence => "silence",
            Mode::Reply => "reply",
            Mode::OfferHelp => "offer_help",
            Mode::ReportStatus => "report_status",
            Mode::AskClarification => "ask_clarification",
        }
    }
}

/// Body behaviours the model may pick. They neither cover the input area nor
/// change desktop configuration; residence moves (follow focus) are not here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gesture {
    SitAtAnchor,
    LookAtRef,
    GuardTask,
    Stretch,
    Peek,
    Retreat,
    CelebrateBriefly,
    Rest,
    Dance,
    Wave,
    Bow,
    Hop,
    Cheer,
}
impl Gesture {
    pub const ALL: [Gesture; 13] = [
        Gesture::SitAtAnchor,
        Gesture::LookAtRef,
        Gesture::GuardTask,
        Gesture::Stretch,
        Gesture::Peek,
        Gesture::Retreat,
        Gesture::CelebrateBriefly,
        Gesture::Rest,
        Gesture::Dance,
        Gesture::Wave,
        Gesture::Bow,
        Gesture::Hop,
        Gesture::Cheer,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Gesture::SitAtAnchor => "sit_at_anchor",
            Gesture::LookAtRef => "look_at_ref",
            Gesture::GuardTask => "guard_task",
            Gesture::Stretch => "stretch",
            Gesture::Peek => "peek",
            Gesture::Retreat => "retreat",
            Gesture::CelebrateBriefly => "celebrate_briefly",
            Gesture::Rest => "rest",
            Gesture::Dance => "dance",
            Gesture::Wave => "wave",
            Gesture::Bow => "bow",
            Gesture::Hop => "hop",
            Gesture::Cheer => "cheer",
        }
    }
    pub fn play_action(self) -> Option<companion_core::behavior::PlayAction> {
        use companion_core::behavior::PlayAction;
        match self {
            Self::Dance => Some(PlayAction::Dance),
            Self::Wave => Some(PlayAction::Wave),
            Self::Bow => Some(PlayAction::Bow),
            Self::Hop => Some(PlayAction::Hop),
            Self::Cheer => Some(PlayAction::Cheer),
            _ => None,
        }
    }
    /// Gestures that point at something need an attention target.
    pub fn needs_target(self) -> bool {
        matches!(
            self,
            Gesture::LookAtRef | Gesture::GuardTask | Gesture::CelebrateBriefly
        )
    }
}

/// Review-only offers. None of these is executed by accepting a decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    GetTaskStatus,
    OpenTaskView,
    OfferAgentTask,
    RequestContextAccess,
    /// Watch this task and tell the user when it finishes. Becomes a goal only
    /// after the user approves the exact proposal.
    WatchTask,
}
impl ProposalKind {
    pub const ALL: [ProposalKind; 5] = [
        ProposalKind::GetTaskStatus,
        ProposalKind::OpenTaskView,
        ProposalKind::OfferAgentTask,
        ProposalKind::RequestContextAccess,
        ProposalKind::WatchTask,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            ProposalKind::GetTaskStatus => "get_task_status",
            ProposalKind::OpenTaskView => "open_task_view",
            ProposalKind::OfferAgentTask => "offer_agent_task",
            ProposalKind::RequestContextAccess => "request_context_access",
            ProposalKind::WatchTask => "watch_task",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub kind: ProposalKind,
    pub target_ref: String,
    pub summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScopeHint {
    Task,
    Project,
    Global,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKindHint {
    Note,
    Preference,
    ProjectKnowledge,
    Experience,
    Procedure,
}

/// A suggested memory. It is not saved: the user must approve the exact text.
/// `supersedes` names a `mem:<n>` evidence id from this turn when the user is
/// correcting that entry; the correction then replaces it, with a revision check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryCandidate {
    pub scope: MemoryScopeHint,
    pub kind: MemoryKindHint,
    pub content: String,
    pub evidence_refs: Vec<String>,
    pub supersedes: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionProposal {
    pub mode: Mode,
    pub utterance: String,
    pub gesture: Option<Gesture>,
    pub attention_ref: Option<String>,
    pub evidence_refs: Vec<String>,
    pub proposal: Option<Proposal>,
    pub memory_candidates: Vec<MemoryCandidate>,
    pub explanation: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContractError {
    TooLarge,
    Malformed,
    /// Structurally valid JSON whose fields contradict each other.
    Inconsistent,
}

const TOP: [&str; 8] = [
    "mode",
    "utterance",
    "gesture",
    "attention_ref",
    "evidence_refs",
    "proposal",
    "memory_candidates",
    "explanation",
];
const PROPOSAL: [&str; 3] = ["kind", "target_ref", "summary"];
const CANDIDATE: [&str; 5] = ["scope", "kind", "content", "evidence_refs", "supersedes"];

fn names<T: Copy>(all: &[T], f: fn(T) -> &'static str) -> Vec<Value> {
    all.iter().map(|v| Value::from(f(*v))).collect()
}

/// Strict Structured Outputs schema: every object closes with
/// `additionalProperties:false`, every declared field is required, and
/// nullable fields allow null explicitly.
pub fn schema() -> Value {
    let mut gestures = names(&Gesture::ALL, Gesture::as_str);
    gestures.push(Value::Null);
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": TOP,
        "properties": {
            "mode": {"type": "string", "enum": names(&Mode::ALL, Mode::as_str)},
            "utterance": {"type": "string"},
            "gesture": {"type": ["string", "null"], "enum": gestures},
            "attention_ref": {"type": ["string", "null"]},
            "evidence_refs": {"type": "array", "items": {"type": "string"}},
            "proposal": {"anyOf": [
                {"type": "null"},
                {
                    "type": "object",
                    "additionalProperties": false,
                    "required": PROPOSAL,
                    "properties": {
                        "kind": {"type": "string", "enum": names(&ProposalKind::ALL, ProposalKind::as_str)},
                        "target_ref": {"type": "string"},
                        "summary": {"type": "string"}
                    }
                }
            ]},
            "memory_candidates": {"type": "array", "items": {
                "type": "object",
                "additionalProperties": false,
                "required": CANDIDATE,
                "properties": {
                    "scope": {"type": "string", "enum": ["task", "project", "global"]},
                    "kind": {"type": "string", "enum": ["note", "preference", "project_knowledge", "experience", "procedure"]},
                    "content": {"type": "string"},
                    "evidence_refs": {"type": "array", "items": {"type": "string"}},
                    "supersedes": {"type": ["string", "null"]}
                }
            }},
            "explanation": {"type": "string"}
        }
    })
}

fn exact_keys(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
}

/// References are opaque local identifiers such as `task:build-42` or
/// `evt:task:build-42:7:failed`; they never carry free text.
pub fn valid_ref(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_REF
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
}

/// Visible text may contain line breaks but no terminal or C1 control bytes.
fn displayable(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
}

fn refs_ok(refs: &[String]) -> bool {
    refs.len() <= MAX_EVIDENCE_REFS
        && refs.iter().all(|r| valid_ref(r))
        && refs.iter().enumerate().all(|(i, r)| !refs[..i].contains(r))
}

/// Parse the model's assistant text. Duplicate members are rejected at every
/// depth, every object must carry exactly its declared fields (a missing
/// nullable field is not silently `null`), and no partial object is returned.
pub fn parse(text: &str) -> Result<DecisionProposal, ContractError> {
    if text.len() > MAX_TEXT {
        return Err(ContractError::TooLarge);
    }
    let v = strict_json::parse(text.as_bytes()).map_err(|_| ContractError::Malformed)?;
    if !exact_keys(&v, &TOP) {
        return Err(ContractError::Malformed);
    }
    if !v["proposal"].is_null() && !exact_keys(&v["proposal"], &PROPOSAL) {
        return Err(ContractError::Malformed);
    }
    let candidates = v["memory_candidates"]
        .as_array()
        .ok_or(ContractError::Malformed)?;
    if candidates.len() > MAX_MEMORY_CANDIDATES {
        return Err(ContractError::TooLarge);
    }
    if !candidates.iter().all(|c| exact_keys(c, &CANDIDATE)) {
        return Err(ContractError::Malformed);
    }
    let d: DecisionProposal = serde_json::from_value(v).map_err(|_| ContractError::Malformed)?;
    d.check()?;
    Ok(d)
}

impl DecisionProposal {
    /// Local bounds and internal consistency. Says nothing about whether the
    /// referenced evidence exists; that is `validate`'s job.
    pub fn check(&self) -> Result<(), ContractError> {
        use ContractError::*;
        if self.utterance.len() > MAX_UTTERANCE
            || self.explanation.len() > MAX_EXPLANATION
            || self.evidence_refs.len() > MAX_EVIDENCE_REFS
        {
            return Err(TooLarge);
        }
        if !displayable(&self.utterance) || !displayable(&self.explanation) {
            return Err(Malformed);
        }
        if self.explanation.trim().is_empty() || !refs_ok(&self.evidence_refs) {
            return Err(Malformed);
        }
        if self.attention_ref.as_deref().is_some_and(|r| !valid_ref(r)) {
            return Err(Malformed);
        }
        if let Some(p) = &self.proposal {
            if p.summary.len() > MAX_SUMMARY {
                return Err(TooLarge);
            }
            if !valid_ref(&p.target_ref) || p.summary.trim().is_empty() || !displayable(&p.summary)
            {
                return Err(Malformed);
            }
        }
        for c in &self.memory_candidates {
            if c.content.len() > MAX_MEMORY_CONTENT {
                return Err(TooLarge);
            }
            if c.content.trim().is_empty()
                || !displayable(&c.content)
                || !refs_ok(&c.evidence_refs)
                || c.supersedes
                    .as_deref()
                    .is_some_and(|r| !r.starts_with("mem:") || !valid_ref(r))
            {
                return Err(Malformed);
            }
        }
        if self
            .gesture
            .is_some_and(|g| g.needs_target() && self.attention_ref.is_none())
        {
            return Err(Inconsistent);
        }
        if self.gesture.and_then(Gesture::play_action).is_some()
            && (self.mode != Mode::Reply
                || self.attention_ref.is_some()
                || !self.evidence_refs.is_empty()
                || self.proposal.is_some()
                || !self.memory_candidates.is_empty())
        {
            return Err(Inconsistent);
        }
        match self.mode {
            // Quiet means quiet: no text, no offer, no new memory.
            Mode::Silence => {
                if !self.utterance.trim().is_empty()
                    || self.proposal.is_some()
                    || !self.memory_candidates.is_empty()
                {
                    return Err(Inconsistent);
                }
            }
            Mode::OfferHelp => {
                if self.utterance.trim().is_empty() || self.proposal.is_none() {
                    return Err(Inconsistent);
                }
            }
            // A status report must point at what it reports.
            Mode::ReportStatus => {
                if self.utterance.trim().is_empty() || self.evidence_refs.is_empty() {
                    return Err(Inconsistent);
                }
            }
            Mode::Reply | Mode::AskClarification => {
                if self.utterance.trim().is_empty() {
                    return Err(Inconsistent);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playful_visual_gestures_are_plain_replies_without_task_or_memory_claims() {
        for gesture in [
            Gesture::Dance,
            Gesture::Wave,
            Gesture::Bow,
            Gesture::Hop,
            Gesture::Cheer,
        ] {
            let valid = json!({
                "mode": "reply", "utterance": "好，给你表演一下。", "gesture": gesture.as_str(),
                "attention_ref": null, "evidence_refs": [], "proposal": null,
                "memory_candidates": [], "explanation": "按当前请求做一个短动作。"
            });
            assert_eq!(parse(&valid.to_string()).unwrap().gesture, Some(gesture));
            for (field, value) in [
                ("mode", json!("report_status")),
                ("attention_ref", json!("task:build")),
                ("evidence_refs", json!(["evt:task:build:1:succeeded"])),
                (
                    "proposal",
                    json!({"kind":"watch_task", "target_ref":"task:build", "summary":"watch"}),
                ),
                (
                    "memory_candidates",
                    json!([{"scope":"global", "kind":"preference", "content":"always dance", "evidence_refs":[], "supersedes":null}]),
                ),
            ] {
                let mut invalid = valid.clone();
                invalid[field] = value;
                assert_eq!(
                    parse(&invalid.to_string()),
                    Err(ContractError::Inconsistent),
                    "{field}"
                );
            }
        }
    }

    fn base() -> Value {
        json!({
            "mode": "offer_help",
            "utterance": "这次构建失败了。需要我交给当前 Agent 检查吗？",
            "gesture": "guard_task",
            "attention_ref": "task:build-42",
            "evidence_refs": ["evt:task:build-42:3:failed"],
            "proposal": {"kind": "offer_agent_task", "target_ref": "task:build-42", "summary": "检查构建失败原因"},
            "memory_candidates": [],
            "explanation": "收到了这次构建的失败回执。"
        })
    }
    fn text(v: &Value) -> String {
        serde_json::to_string(v).unwrap()
    }

    #[test]
    fn design_example_parses() {
        let d = parse(&text(&base())).unwrap();
        assert_eq!(d.mode, Mode::OfferHelp);
        assert_eq!(d.gesture, Some(Gesture::GuardTask));
        assert_eq!(d.proposal.unwrap().kind, ProposalKind::OfferAgentTask);
    }

    /// Strict mode needs every object closed and every property required.
    #[test]
    fn schema_is_closed_and_fully_required_at_every_depth() {
        fn walk(v: &Value, objects: &mut usize) {
            match v {
                Value::Object(o) => {
                    if o.get("type") == Some(&json!("object")) {
                        *objects += 1;
                        assert_eq!(o["additionalProperties"], json!(false));
                        let mut props: Vec<_> = o["properties"]
                            .as_object()
                            .unwrap()
                            .keys()
                            .cloned()
                            .collect();
                        let mut req: Vec<String> = o["required"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_str().unwrap().to_owned())
                            .collect();
                        props.sort();
                        req.sort();
                        assert_eq!(props, req);
                    }
                    o.values().for_each(|v| walk(v, objects));
                }
                Value::Array(a) => a.iter().for_each(|v| walk(v, objects)),
                _ => {}
            }
        }
        let mut objects = 0;
        walk(&schema(), &mut objects);
        assert_eq!(objects, 3);
    }

    #[test]
    fn missing_nullable_field_is_not_null() {
        for key in TOP {
            let mut v = base();
            v.as_object_mut().unwrap().remove(key);
            assert_eq!(parse(&text(&v)), Err(ContractError::Malformed), "{key}");
        }
        let mut v = base();
        v["proposal"].as_object_mut().unwrap().remove("summary");
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
    }

    #[test]
    fn duplicates_unknown_and_nested_extras_rejected() {
        let dup = text(&base()).replacen("\"mode\":", "\"mode\":\"reply\",\"mode\":", 1);
        assert_eq!(parse(&dup), Err(ContractError::Malformed));
        let mut v = base();
        v["shell"] = json!("rm -rf /");
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
        let mut v = base();
        v["proposal"]["authorized"] = json!(true);
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
        let mut v = base();
        v["memory_candidates"] = json!([{"scope":"task","kind":"note","content":"x","evidence_refs":[],"supersedes":null,"saved":true}]);
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
        let mut v = base();
        v["gesture"] = json!("follow_focus");
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
    }

    #[test]
    fn json_looking_prose_is_not_a_decision() {
        assert_eq!(
            parse(&format!("Sure! {}", text(&base()))),
            Err(ContractError::Malformed)
        );
        assert_eq!(parse(""), Err(ContractError::Malformed));
    }

    #[test]
    fn silence_means_no_text_offer_or_memory() {
        let mut v = base();
        v["mode"] = json!("silence");
        assert_eq!(parse(&text(&v)), Err(ContractError::Inconsistent));
        v["utterance"] = json!("");
        v["proposal"] = Value::Null;
        v["gesture"] = json!("sit_at_anchor");
        v["attention_ref"] = Value::Null;
        let d = parse(&text(&v)).unwrap();
        assert_eq!(d.mode, Mode::Silence);
        v["memory_candidates"] = json!([{"scope":"task","kind":"note","content":"x","evidence_refs":[],"supersedes":null}]);
        assert_eq!(parse(&text(&v)), Err(ContractError::Inconsistent));
    }

    #[test]
    fn pointing_gestures_need_a_target_and_reports_need_evidence() {
        let mut v = base();
        v["attention_ref"] = Value::Null;
        assert_eq!(parse(&text(&v)), Err(ContractError::Inconsistent));
        let mut v = base();
        v["mode"] = json!("report_status");
        v["proposal"] = Value::Null;
        v["evidence_refs"] = json!([]);
        assert_eq!(parse(&text(&v)), Err(ContractError::Inconsistent));
        let mut v = base();
        v["mode"] = json!("offer_help");
        v["proposal"] = Value::Null;
        assert_eq!(parse(&text(&v)), Err(ContractError::Inconsistent));
    }

    #[test]
    fn bounds_controls_and_reference_syntax() {
        let mut v = base();
        v["utterance"] = json!("x".repeat(MAX_UTTERANCE + 1));
        assert_eq!(parse(&text(&v)), Err(ContractError::TooLarge));
        let mut v = base();
        v["utterance"] = json!("ok\u{1b}]52;c;Zm9v\u{7}");
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
        let mut v = base();
        v["utterance"] = json!("ok\u{9b}31m");
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
        let mut v = base();
        v["attention_ref"] = json!("task:build 42; rm");
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
        let mut v = base();
        v["evidence_refs"] = json!(["evt:a", "evt:a"]);
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
        let mut v = base();
        v["evidence_refs"] = json!((0..9).map(|i| format!("evt:{i}")).collect::<Vec<_>>());
        assert_eq!(parse(&text(&v)), Err(ContractError::TooLarge));
        let mut v = base();
        v["explanation"] = json!("  ");
        assert_eq!(parse(&text(&v)), Err(ContractError::Malformed));
        let mut v = base();
        v["memory_candidates"] = json!([
            {"scope":"task","kind":"note","content":"a","evidence_refs":[],"supersedes":null},
            {"scope":"task","kind":"note","content":"b","evidence_refs":[],"supersedes":null},
            {"scope":"task","kind":"note","content":"c","evidence_refs":[],"supersedes":null}
        ]);
        assert_eq!(parse(&text(&v)), Err(ContractError::TooLarge));
        let mut v = base();
        v["utterance"] = json!("第一行\n第二行\t缩进");
        assert!(parse(&text(&v)).is_ok());
    }
}
