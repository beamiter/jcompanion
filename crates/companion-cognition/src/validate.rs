//! Decision commit check (design appendix B). A parsed proposal only becomes
//! a committed decision after it is checked against the envelope the daemon
//! wrote before the request and the runtime state at arrival time.
//!
//! The model cannot fill in "authorized", "completed" or "trusted source": every
//! such fact lives in the envelope or the world, never in model output.
use crate::behavior::{self, Plan};
use crate::decision::{
    DecisionProposal, Gesture, MemoryCandidate, MemoryScopeHint, Mode, Proposal,
};
use crate::world::{task_ref, Evidence, Snapshot, World};
use companion_core::behavior::PlayAction;
use companion_protocol::{ContextRef, MemoryScope, TaskStatus};
use std::collections::{BTreeMap, BTreeSet};

/// Written by the daemon when the request is built; never by the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeEnvelope {
    pub decision_id: String,
    pub interaction_id: String,
    pub goal_generation: u64,
    pub context: ContextRef,
    pub policy_revision: u64,
    pub model: String,
    pub price_version: String,
    pub deadline_ms: u64,
    pub evidence: BTreeMap<String, Evidence>,
    pub targets: BTreeSet<String>,
    /// Set locally from this turn's current explicit user request only.
    pub requested_action: Option<PlayAction>,
}

pub struct EnvelopeHeader {
    pub decision_id: String,
    pub interaction_id: String,
    pub goal_generation: u64,
    pub context: ContextRef,
    pub policy_revision: u64,
    pub model: String,
    pub price_version: String,
    pub deadline_ms: u64,
}

impl RuntimeEnvelope {
    pub fn new(h: EnvelopeHeader, snapshot: &Snapshot) -> Self {
        Self {
            decision_id: h.decision_id,
            interaction_id: h.interaction_id,
            goal_generation: h.goal_generation,
            context: h.context,
            policy_revision: h.policy_revision,
            model: h.model,
            price_version: h.price_version,
            deadline_ms: h.deadline_ms,
            evidence: snapshot.evidence.clone(),
            targets: snapshot.targets.clone(),
            requested_action: None,
        }
    }
}

/// Evidence a turn may hold, including what its tools returned.
pub const MAX_EVIDENCE: usize = 64;

impl RuntimeEnvelope {
    /// Add evidence a local tool returned during this turn, so the final
    /// decision may cite it. Only the daemon's own executors call this.
    pub fn add_evidence(&mut self, more: BTreeMap<String, Evidence>) -> bool {
        let new = more
            .keys()
            .filter(|k| !self.evidence.contains_key(*k))
            .count();
        if self.evidence.len() + new > MAX_EVIDENCE {
            return false;
        }
        for (k, v) in more {
            if let Evidence::Task { task_id, .. } = &v {
                self.targets.insert(task_ref(task_id));
            }
            self.evidence.entry(k).or_insert(v);
        }
        true
    }
    /// The next unused `mem:<n>` index for memory returned by a tool.
    pub fn next_memory_index(&self) -> usize {
        self.evidence
            .keys()
            .filter_map(|k| k.strip_prefix("mem:")?.parse::<usize>().ok())
            .max()
            .unwrap_or(0)
            + 1
    }
}

/// Runtime state when the response arrives.
pub struct RuntimeView<'a> {
    pub now_ms: u64,
    pub goal_generation: u64,
    pub policy_revision: u64,
    /// The originating connection's current context, if it is still connected.
    pub context: Option<&'a ContextRef>,
    pub world: &'a World,
    /// The origin host currently holds the one body and the desktop is usable.
    pub body_available: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    GoalCancelled,
    PolicyChanged,
    Expired,
    Contract,
    ForgedEvidence,
    InvalidTarget,
    ScopeNotAllowed,
    /// The gesture claims a success/failure the cited evidence does not show.
    UnsupportedClaim,
    /// The cited fact was true at request time but has since been superseded.
    StaleEvidence,
    ActionNotRequested,
}
impl Reject {
    pub fn as_str(self) -> &'static str {
        match self {
            Reject::GoalCancelled => "goal_cancelled",
            Reject::PolicyChanged => "policy_changed",
            Reject::Expired => "expired",
            Reject::Contract => "contract",
            Reject::ForgedEvidence => "forged_evidence",
            Reject::InvalidTarget => "invalid_target",
            Reject::ScopeNotAllowed => "scope_not_allowed",
            Reject::UnsupportedClaim => "unsupported_claim",
            Reject::StaleEvidence => "stale_evidence",
            Reject::ActionNotRequested => "action_not_requested",
        }
    }
}

/// The exact entry a correction replaces, at the revision the model saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryTarget {
    pub entry_id: i64,
    pub revision: u64,
    pub scope: MemoryScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedCandidate {
    pub candidate: MemoryCandidate,
    pub supersedes: Option<MemoryTarget>,
}

/// What may now happen locally. `offer` is review-only and `memory_candidates`
/// are not saved: both still need the user's explicit, existing review flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    pub decision_id: String,
    pub interaction_id: String,
    pub mode: Mode,
    pub utterance: String,
    pub explanation: String,
    pub evidence_refs: Vec<String>,
    pub attention_ref: Option<String>,
    pub behavior: Option<Plan>,
    pub offer: Option<Proposal>,
    pub memory_candidates: Vec<CommittedCandidate>,
    /// The origin pane moved on: text returns to its original card only and no
    /// body behaviour is applied to the new context.
    pub for_previous_context: bool,
}

/// All checks run before anything is applied; any failure applies nothing.
pub fn commit(
    env: &RuntimeEnvelope,
    d: &DecisionProposal,
    view: &RuntimeView<'_>,
) -> Result<Committed, Reject> {
    if view.goal_generation != env.goal_generation {
        return Err(Reject::GoalCancelled);
    }
    if view.policy_revision != env.policy_revision {
        return Err(Reject::PolicyChanged);
    }
    if view.now_ms > env.deadline_ms {
        return Err(Reject::Expired);
    }
    d.check().map_err(|_| Reject::Contract)?;
    if let Some(action) = d.gesture.and_then(Gesture::play_action) {
        if env.requested_action != Some(action) {
            return Err(Reject::ActionNotRequested);
        }
    }
    let cited = d
        .evidence_refs
        .iter()
        .chain(d.memory_candidates.iter().flat_map(|c| &c.evidence_refs));
    for r in cited {
        if !env.evidence.contains_key(r) {
            return Err(Reject::ForgedEvidence);
        }
    }
    let targets = d
        .attention_ref
        .iter()
        .chain(d.proposal.iter().map(|p| &p.target_ref));
    for t in targets {
        if !env.targets.contains(t) {
            return Err(Reject::InvalidTarget);
        }
    }
    let mut candidates = Vec::with_capacity(d.memory_candidates.len());
    for c in &d.memory_candidates {
        let allowed = match c.scope {
            MemoryScopeHint::Task => env.context.task_id.is_some(),
            MemoryScopeHint::Project => env.context.project_id.is_some(),
            MemoryScopeHint::Global => true,
        };
        if !allowed {
            return Err(Reject::ScopeNotAllowed);
        }
        // A correction must cite a memory entry from this turn, in the same scope.
        let supersedes = match c.supersedes.as_deref() {
            None => None,
            Some(r) => match env.evidence.get(r) {
                Some(Evidence::Memory {
                    entry_id,
                    revision,
                    scope,
                }) => {
                    let same = matches!(
                        (c.scope, scope),
                        (MemoryScopeHint::Task, MemoryScope::Task(_))
                            | (MemoryScopeHint::Project, MemoryScope::Project(_))
                            | (MemoryScopeHint::Global, MemoryScope::Global)
                    );
                    if !same {
                        return Err(Reject::ScopeNotAllowed);
                    }
                    Some(MemoryTarget {
                        entry_id: *entry_id,
                        revision: *revision,
                        scope: scope.clone(),
                    })
                }
                Some(_) => return Err(Reject::InvalidTarget),
                None => return Err(Reject::ForgedEvidence),
            },
        };
        candidates.push(CommittedCandidate {
            candidate: c.clone(),
            supersedes,
        });
    }
    let wanted = match d.gesture {
        Some(Gesture::CelebrateBriefly) => Some(TaskStatus::Succeeded),
        Some(Gesture::GuardTask) => Some(TaskStatus::Failed),
        _ => None,
    };
    if let Some(wanted) = wanted {
        let target = d.attention_ref.as_deref().ok_or(Reject::Contract)?;
        let (task, revision) = d
            .evidence_refs
            .iter()
            .filter_map(|r| env.evidence.get(r))
            .find_map(|e| match e {
                Evidence::Task {
                    task_id,
                    revision,
                    status,
                } if *status == wanted && task_ref(task_id) == target => {
                    Some((task_id.as_str(), *revision))
                }
                _ => None,
            })
            .ok_or(Reject::UnsupportedClaim)?;
        if !view.world.is_current(task, revision, wanted) {
            return Err(Reject::StaleEvidence);
        }
    }
    let for_previous_context = view.context != Some(&env.context);
    let behavior = match d.gesture {
        Some(g) if !for_previous_context && view.body_available => Some(behavior::compile(
            g,
            d.attention_ref.as_deref(),
            view.now_ms,
        )),
        _ => None,
    };
    Ok(Committed {
        decision_id: env.decision_id.clone(),
        interaction_id: env.interaction_id.clone(),
        mode: d.mode,
        utterance: d.utterance.clone(),
        explanation: d.explanation.clone(),
        evidence_refs: d.evidence_refs.clone(),
        attention_ref: d.attention_ref.clone(),
        behavior,
        offer: d.proposal.clone(),
        memory_candidates: candidates,
        for_previous_context,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::{parse, ProposalKind};
    use crate::world::{Scope, TaskEvent};
    use companion_core::behavior::Pose;
    use serde_json::{json, Value};

    fn context() -> ContextRef {
        ContextRef {
            host_id: "frost".into(),
            pane_id: "p1".into(),
            task_id: Some("build-42".into()),
            project_id: Some("alpha".into()),
            revision: 3,
        }
    }
    fn world(status: TaskStatus) -> World {
        let mut w = World::default();
        w.observe(TaskEvent {
            task_id: "build-42".into(),
            host_id: "frost".into(),
            project_id: Some("alpha".into()),
            revision: 7,
            status,
            observed_at_ms: 1,
        });
        w
    }
    fn envelope(w: &World) -> RuntimeEnvelope {
        let c = context();
        let snap = w
            .snapshot(Scope::of(&c))
            .with_memories(&[crate::world::tests::memory_item(7, "prefer short")])
            .unwrap();
        RuntimeEnvelope::new(
            EnvelopeHeader {
                decision_id: "d1".into(),
                interaction_id: "turn-1".into(),
                goal_generation: 5,
                context: c,
                policy_revision: 2,
                model: "gpt-6.1-sol".into(),
                price_version: "test".into(),
                deadline_ms: 10_000,
            },
            &snap,
        )
    }
    fn view<'a>(w: &'a World, c: &'a ContextRef) -> RuntimeView<'a> {
        RuntimeView {
            now_ms: 1000,
            goal_generation: 5,
            policy_revision: 2,
            context: Some(c),
            world: w,
            body_available: true,
        }
    }
    fn decision(v: serde_json::Value) -> DecisionProposal {
        parse(&v.to_string()).unwrap()
    }
    fn guard() -> serde_json::Value {
        json!({
            "mode": "offer_help",
            "utterance": "构建失败了，要交给 Agent 检查吗？",
            "gesture": "guard_task",
            "attention_ref": "task:build-42",
            "evidence_refs": ["evt:task:build-42:7:failed"],
            "proposal": {"kind": "offer_agent_task", "target_ref": "task:build-42", "summary": "检查失败原因"},
            "memory_candidates": [],
            "explanation": "收到失败回执。"
        })
    }

    #[test]
    fn grounded_decision_commits_with_local_behavior_and_review_only_offer() {
        let w = world(TaskStatus::Failed);
        let env = envelope(&w);
        let c = context();
        let got = commit(&env, &decision(guard()), &view(&w, &c)).unwrap();
        let plan = got.behavior.unwrap();
        assert_eq!(plan.directed.pose, Pose::GuardFailure);
        assert_eq!(plan.directed.until, 1000 + 8000);
        assert_eq!(plan.action, None);
        assert_eq!(got.offer.unwrap().kind, ProposalKind::OfferAgentTask);
        assert!(!got.for_previous_context);
    }

    #[test]
    fn playful_action_needs_the_current_turn_allowlist_and_an_available_body() {
        let w = world(TaskStatus::Running);
        let c = context();
        for gesture in [
            Gesture::Dance,
            Gesture::Wave,
            Gesture::Bow,
            Gesture::Hop,
            Gesture::Cheer,
        ] {
            let proposal = decision(json!({
                "mode":"reply", "utterance":"好的。", "gesture":gesture.as_str(),
                "attention_ref":null, "evidence_refs":[], "proposal":null,
                "memory_candidates":[], "explanation":"回应这次明确请求。"
            }));
            let mut env = envelope(&w);
            assert_eq!(
                commit(&env, &proposal, &view(&w, &c)),
                Err(Reject::ActionNotRequested)
            );
            env.requested_action = gesture.play_action();
            let committed = commit(&env, &proposal, &view(&w, &c)).unwrap();
            let plan = committed.behavior.unwrap();
            assert_eq!(plan.action, gesture.play_action());
            assert_eq!(plan.target_ref, None);

            let mut hidden = view(&w, &c);
            hidden.body_available = false;
            assert!(commit(&env, &proposal, &hidden).unwrap().behavior.is_none());
            let mut other = c.clone();
            other.pane_id = "another-pane".into();
            let moved = commit(&env, &proposal, &view(&w, &other)).unwrap();
            assert!(moved.for_previous_context && moved.behavior.is_none());
        }
        let mut env = envelope(&w);
        env.requested_action = Some(PlayAction::Wave);
        let dance = decision(json!({
            "mode":"reply", "utterance":"好的。", "gesture":"dance", "attention_ref":null,
            "evidence_refs":[], "proposal":null,"memory_candidates":[],"explanation":"跳舞。"
        }));
        assert_eq!(
            commit(&env, &dance, &view(&w, &c)),
            Err(Reject::ActionNotRequested)
        );
    }

    /// A04: well-formed JSON citing evidence that was never supplied.
    #[test]
    fn forged_evidence_is_rejected_whole() {
        let w = world(TaskStatus::Failed);
        let env = envelope(&w);
        let c = context();
        let mut v = guard();
        v["evidence_refs"] = json!([
            "evt:task:build-42:7:failed",
            "evt:task:build-42:8:succeeded"
        ]);
        assert_eq!(
            commit(&env, &decision(v), &view(&w, &c)),
            Err(Reject::ForgedEvidence)
        );
        let mut v = guard();
        v["memory_candidates"] = json!([{"scope":"task","kind":"note","content":"x","evidence_refs":["mem:9"],"supersedes":null}]);
        assert_eq!(
            commit(&env, &decision(v), &view(&w, &c)),
            Err(Reject::ForgedEvidence)
        );
    }

    #[test]
    fn targets_outside_this_turn_are_rejected() {
        let w = world(TaskStatus::Failed);
        let env = envelope(&w);
        let c = context();
        let mut v = guard();
        v["proposal"]["target_ref"] = json!("task:other-project-build");
        assert_eq!(
            commit(&env, &decision(v), &view(&w, &c)),
            Err(Reject::InvalidTarget)
        );
        let mut v = guard();
        v["gesture"] = json!("look_at_ref");
        v["attention_ref"] = json!("task:nope");
        assert_eq!(
            commit(&env, &decision(v), &view(&w, &c)),
            Err(Reject::InvalidTarget)
        );
    }

    /// A05/A18: celebration needs a current success receipt for that very target.
    #[test]
    fn celebration_without_success_evidence_is_rejected() {
        let w = world(TaskStatus::Running);
        let env = envelope(&w);
        let c = context();
        let v = json!({
            "mode": "reply",
            "utterance": "完成啦！",
            "gesture": "celebrate_briefly",
            "attention_ref": "task:build-42",
            "evidence_refs": ["evt:task:build-42:7:running"],
            "proposal": null,
            "memory_candidates": [],
            "explanation": "看起来在跑。"
        });
        assert_eq!(
            commit(&env, &decision(v), &view(&w, &c)),
            Err(Reject::UnsupportedClaim)
        );
        let w = world(TaskStatus::Succeeded);
        let env = envelope(&w);
        let v = json!({
            "mode": "report_status",
            "utterance": "构建已通过。",
            "gesture": "celebrate_briefly",
            "attention_ref": "task:build-42",
            "evidence_refs": ["evt:task:build-42:7:succeeded"],
            "proposal": null,
            "memory_candidates": [],
            "explanation": "收到成功回执。"
        });
        let got = commit(&env, &decision(v), &view(&w, &c)).unwrap();
        assert_eq!(got.behavior.unwrap().directed.pose, Pose::CelebrateBriefly);
    }

    #[test]
    fn superseded_failure_cannot_drive_a_guard_pose() {
        let mut w = world(TaskStatus::Failed);
        let env = envelope(&w);
        w.observe(TaskEvent {
            task_id: "build-42".into(),
            host_id: "frost".into(),
            project_id: Some("alpha".into()),
            revision: 8,
            status: TaskStatus::Running,
            observed_at_ms: 2,
        });
        let c = context();
        assert_eq!(
            commit(&env, &decision(guard()), &view(&w, &c)),
            Err(Reject::StaleEvidence)
        );
    }

    /// A07: the reply stays with its original card; the new context gets no body change.
    #[test]
    fn context_switch_keeps_text_for_origin_but_drops_behavior() {
        let w = world(TaskStatus::Failed);
        let env = envelope(&w);
        let mut moved = context();
        moved.pane_id = "p2".into();
        moved.revision = 4;
        let got = commit(&env, &decision(guard()), &view(&w, &moved)).unwrap();
        assert!(got.for_previous_context);
        assert!(got.behavior.is_none());
        let mut v = view(&w, &moved);
        v.context = None;
        assert!(commit(&env, &decision(guard()), &v)
            .unwrap()
            .behavior
            .is_none());
        let c = context();
        let mut v = view(&w, &c);
        v.body_available = false;
        assert!(commit(&env, &decision(guard()), &v)
            .unwrap()
            .behavior
            .is_none());
    }

    /// A08: a cancelled goal / changed policy / late result applies nothing.
    #[test]
    fn generation_policy_and_deadline_gate_everything() {
        let w = world(TaskStatus::Failed);
        let env = envelope(&w);
        let c = context();
        let mut v = view(&w, &c);
        v.goal_generation = 6;
        assert_eq!(
            commit(&env, &decision(guard()), &v),
            Err(Reject::GoalCancelled)
        );
        let mut v = view(&w, &c);
        v.policy_revision = 3;
        assert_eq!(
            commit(&env, &decision(guard()), &v),
            Err(Reject::PolicyChanged)
        );
        let mut v = view(&w, &c);
        v.now_ms = 10_001;
        assert_eq!(commit(&env, &decision(guard()), &v), Err(Reject::Expired));
    }

    #[test]
    fn a_correction_must_cite_a_memory_entry_in_the_same_scope() {
        let w = world(TaskStatus::Failed);
        let env = envelope(&w);
        let c = context();
        let candidate = |scope: &str, supersedes: &str| {
            let mut v = guard();
            v["gesture"] = Value::Null;
            v["memory_candidates"] = json!([{"scope": scope, "kind": "preference",
                "content": "完成再说", "evidence_refs": ["mem:1"], "supersedes": supersedes}]);
            decision(v)
        };
        // mem:1 is a global entry (id 7, revision 1) in this envelope.
        let got = commit(&env, &candidate("global", "mem:1"), &view(&w, &c)).unwrap();
        assert_eq!(
            got.memory_candidates[0].supersedes,
            Some(MemoryTarget {
                entry_id: 7,
                revision: 1,
                scope: MemoryScope::Global
            })
        );
        assert_eq!(
            commit(&env, &candidate("task", "mem:1"), &view(&w, &c)),
            Err(Reject::ScopeNotAllowed)
        );
        assert_eq!(
            commit(&env, &candidate("global", "mem:2"), &view(&w, &c)),
            Err(Reject::ForgedEvidence)
        );
    }

    #[test]
    fn memory_candidate_scope_must_exist_in_this_context() {
        let w = world(TaskStatus::Failed);
        let mut env = envelope(&w);
        env.context.task_id = None;
        let c = env.context.clone();
        let mut v = guard();
        v["gesture"] = Value::Null;
        v["memory_candidates"] = json!([{"scope":"task","kind":"note","content":"x","evidence_refs":["mem:1"],"supersedes":null}]);
        assert_eq!(
            commit(&env, &decision(v.clone()), &view(&w, &c)),
            Err(Reject::ScopeNotAllowed)
        );
        v["memory_candidates"][0]["scope"] = json!("project");
        let got = commit(&env, &decision(v), &view(&w, &c)).unwrap();
        assert_eq!(got.memory_candidates.len(), 1);
    }
}
