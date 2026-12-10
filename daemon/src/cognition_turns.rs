//! Daemon side of decision v2 turns: the runtime envelope written before a
//! request leaves, the generation/policy counters a late result is checked
//! against, and the text shown in the origin card.
use companion_cognition::decision::Proposal;
use companion_cognition::decision::{MemoryScopeHint, Mode, ProposalKind};
use companion_cognition::validate::{Committed, EnvelopeHeader, RuntimeEnvelope};
use companion_cognition::{
    budget::{self, Lane},
    world::Snapshot,
};
use companion_core::behavior::PlayAction;
use companion_protocol::ContextRef;
use std::collections::HashMap;

/// One request is in flight at a time; this bound only guards bookkeeping.
const MAX_PENDING: usize = 64;

#[derive(Default)]
pub struct Turns {
    pending: HashMap<String, RuntimeEnvelope>,
    decisions: u64,
    /// Bumped by explicit cancellation and lock: older results apply nothing.
    pub generation: u64,
    /// Background turns are voided by lock, not by cancelling a dialogue turn.
    pub background_generation: u64,
    /// Bumped by memory pause/scope and comfort changes.
    pub policy_revision: u64,
}

impl Turns {
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        &mut self,
        lane: Lane,
        turn_id: &str,
        context: &ContextRef,
        model: &str,
        now_ms: u64,
        timeout_ms: u64,
        snapshot: &Snapshot,
        requested_action: Option<PlayAction>,
    ) -> RuntimeEnvelope {
        if self.pending.len() >= MAX_PENDING {
            self.pending.clear();
        }
        self.decisions += 1;
        let mut env = RuntimeEnvelope::new(
            EnvelopeHeader {
                decision_id: format!("dec-{}", self.decisions),
                interaction_id: turn_id.into(),
                goal_generation: self.generation_for(lane),
                context: context.clone(),
                policy_revision: self.policy_revision,
                model: model.into(),
                price_version: budget::PRICE_VERSION.into(),
                // Slack for the worker's own bounded exit after its timeout.
                deadline_ms: now_ms.saturating_add(timeout_ms).saturating_add(5000),
            },
            snapshot,
        );
        env.requested_action = requested_action;
        self.pending.insert(turn_id.into(), env.clone());
        env
    }
    /// The envelope of a turn still in flight (tools add evidence to it).
    pub fn envelope_mut(&mut self, turn_id: &str, now_ms: u64) -> Option<&mut RuntimeEnvelope> {
        let generation = self.generation;
        let policy = self.policy_revision;
        self.pending.get_mut(turn_id).filter(|env| {
            now_ms <= env.deadline_ms
                && env.goal_generation == generation
                && env.policy_revision == policy
        })
    }
    pub fn take(&mut self, turn_id: &str) -> Option<RuntimeEnvelope> {
        self.pending.remove(turn_id)
    }
    pub fn forget(&mut self, turn_id: &str) {
        self.pending.remove(turn_id);
    }
    pub fn generation_for(&self, lane: Lane) -> u64 {
        match lane {
            Lane::User => self.generation,
            Lane::Background => self.background_generation,
        }
    }
    /// The user cancelled an explicit turn.
    pub fn cancel_dialogue(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
    /// Lock: nothing in flight may apply afterwards.
    pub fn cancel_all(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.background_generation = self.background_generation.wrapping_add(1);
    }
    pub fn policy_changed(&mut self) {
        self.policy_revision = self.policy_revision.wrapping_add(1);
    }
}

fn offer_label(k: ProposalKind) -> &'static str {
    match k {
        ProposalKind::GetTaskStatus => "查看任务状态",
        ProposalKind::OpenTaskView => "打开任务视图",
        ProposalKind::OfferAgentTask => "交给 Agent 检查",
        ProposalKind::RequestContextAccess => "请你选择并批准要给我看的内容",
        ProposalKind::WatchTask => "盯着这个任务，结束时告诉你",
    }
}

/// One-line label for an offer that was not executed.
pub fn offer_text(o: &Proposal) -> String {
    format!(
        "{} · {} · {}（尚未执行）",
        offer_label(o.kind),
        o.target_ref,
        o.summary.trim()
    )
}

/// Card text plus the tools this turn used, in order (labels carry no free text).
pub fn render_with_tools(c: &Committed, trace: &[String]) -> String {
    let mut out = render(c);
    if !trace.is_empty() {
        out.push_str("\n使用的工具：");
        out.push_str(&trace.join("，"));
    }
    out
}

/// Card text for a committed decision. Offers and memory candidates are
/// labelled as not executed / not saved: they still need the user's review.
pub fn render(c: &Committed) -> String {
    let mut out = if c.mode == Mode::Silence {
        "（Eva 选择安静陪伴）".to_owned()
    } else {
        c.utterance.trim().to_owned()
    };
    // Plain replies can repeat the same sentence with different wrapping.
    // Keep evidence quotes and review explanations in their original form.
    let repeated_plain_reply = c.mode == Mode::Reply
        && c.evidence_refs.is_empty()
        && c.offer.is_none()
        && c.memory_candidates.is_empty()
        && c.explanation
            .split_whitespace()
            .eq(c.utterance.split_whitespace());
    if c.explanation.trim() != c.utterance.trim() && !repeated_plain_reply {
        out.push_str("\n\n理由：");
        out.push_str(c.explanation.trim());
    }
    if let Some(o) = &c.offer {
        out.push_str("\n\n建议（尚未执行，需要你确认）：");
        out.push_str(offer_label(o.kind));
        out.push_str(" · ");
        out.push_str(&o.target_ref);
        out.push_str(" · ");
        out.push_str(o.summary.trim());
    }
    for m in &c.memory_candidates {
        out.push_str(if m.supersedes.is_some() {
            "\n\n待审阅的记忆更正（尚未保存）："
        } else {
            "\n\n待审阅的记忆建议（尚未保存）："
        });
        out.push_str(match m.candidate.scope {
            MemoryScopeHint::Task => "[任务] ",
            MemoryScopeHint::Project => "[项目] ",
            MemoryScopeHint::Global => "[全局] ",
        });
        out.push_str(m.candidate.content.trim());
    }
    if !c.evidence_refs.is_empty() {
        out.push_str("\n依据：");
        out.push_str(&c.evidence_refs.join(", "));
    }
    if c.behavior
        .as_ref()
        .is_some_and(|plan| plan.action.is_some())
    {
        out.push_str("\n\n如果 Eva 被工作卡挡住，收起卡片就能看到动作。");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_cognition::decision::{MemoryCandidate, MemoryKindHint, Proposal};
    use companion_cognition::validate::CommittedCandidate;

    fn candidate(scope: MemoryScopeHint, content: &str) -> CommittedCandidate {
        CommittedCandidate {
            candidate: MemoryCandidate {
                scope,
                kind: MemoryKindHint::ProjectKnowledge,
                content: content.into(),
                evidence_refs: vec![],
                supersedes: None,
            },
            supersedes: None,
        }
    }

    fn committed() -> Committed {
        Committed {
            decision_id: "dec-1".into(),
            interaction_id: "t".into(),
            mode: Mode::OfferHelp,
            utterance: "构建失败了。".into(),
            explanation: "收到失败回执。".into(),
            evidence_refs: vec!["evt:task:b:3:failed".into()],
            attention_ref: Some("task:b".into()),
            behavior: None,
            offer: Some(Proposal {
                kind: ProposalKind::OfferAgentTask,
                target_ref: "task:b".into(),
                summary: "检查失败原因".into(),
            }),
            memory_candidates: vec![candidate(
                MemoryScopeHint::Project,
                "此项目构建入口是 make verify",
            )],
            for_previous_context: false,
        }
    }

    #[test]
    fn offers_and_memories_are_labelled_unexecuted_and_unsaved() {
        let text = render(&committed());
        assert!(text.starts_with("构建失败了。"));
        assert!(text.contains("建议（尚未执行，需要你确认）：交给 Agent 检查 · task:b"));
        assert!(text.contains("待审阅的记忆建议（尚未保存）：[项目] "));
        assert!(text.contains("依据：evt:task:b:3:failed"));
        let mut quiet = committed();
        quiet.mode = Mode::Silence;
        quiet.utterance.clear();
        quiet.offer = None;
        quiet.memory_candidates.clear();
        assert!(render(&quiet).starts_with("（Eva 选择安静陪伴）"));
    }

    #[test]
    fn identical_explanation_is_not_rendered_twice() {
        let mut turn = committed();
        turn.mode = Mode::Reply;
        turn.explanation = format!(" {} ", turn.utterance);
        turn.offer = None;
        turn.evidence_refs.clear();
        turn.memory_candidates.clear();
        assert_eq!(render(&turn), turn.utterance);
    }

    #[test]
    fn plain_reply_repeated_with_different_wrapping_is_shown_once() {
        let mut turn = committed();
        turn.mode = Mode::Reply;
        turn.utterance = "命令退出码 127\n通常表示找不到命令。".into();
        turn.explanation = "  命令退出码\t127 通常表示找不到命令。\n".into();
        turn.offer = None;
        turn.evidence_refs.clear();
        turn.memory_candidates.clear();
        assert_eq!(render(&turn), turn.utterance);

        turn.explanation = "这只是通常含义。实际原因还需要错误输出。".into();
        let text = render(&turn);
        assert!(text.starts_with(&turn.utterance));
        assert!(text.contains(&format!("\n\n理由：{}", turn.explanation)));
    }

    #[test]
    fn reply_dedup_preserves_review_quotes_offers_memories_and_tool_receipts() {
        let mut turn = committed();
        turn.mode = Mode::Reply;
        turn.utterance = "config/test.toml\nis missing".into();
        turn.explanation = "config/test.toml is missing".into();
        turn.evidence_refs = vec!["sel:approved-output".into()];
        let text = render_with_tools(&turn, &["search_memory(project)".into()]);
        assert!(text.starts_with(&turn.utterance));
        assert!(text.contains("\n\n理由：config/test.toml is missing"));
        assert!(text.contains("\n依据：sel:approved-output"));
        assert!(text.contains("建议（尚未执行，需要你确认）：交给 Agent 检查 · task:b"));
        assert!(text.contains("待审阅的记忆建议（尚未保存）：[项目] 此项目构建入口是 make verify"));
        assert!(text.ends_with("\n使用的工具：search_memory(project)"));
    }

    #[test]
    fn worst_case_render_fits_the_reply_limit() {
        use companion_cognition::decision::*;
        let mut c = committed();
        c.utterance = "长".repeat(MAX_UTTERANCE / 3);
        c.explanation = "x".repeat(MAX_EXPLANATION);
        c.offer.as_mut().unwrap().summary = "y".repeat(MAX_SUMMARY);
        c.memory_candidates =
            vec![
                candidate(MemoryScopeHint::Global, &"z".repeat(MAX_MEMORY_CONTENT));
                MAX_MEMORY_CANDIDATES
            ];
        c.evidence_refs = (0..MAX_EVIDENCE_REFS)
            .map(|_| "e".repeat(MAX_REF))
            .collect();
        assert!(render(&c).len() <= companion_openai::MAX_REPLY);
    }

    #[test]
    fn envelope_carries_counters_at_dispatch_time() {
        let mut t = Turns::default();
        t.cancel_all();
        t.policy_changed();
        let ctx = ContextRef {
            host_id: "h".into(),
            pane_id: "p".into(),
            task_id: None,
            project_id: None,
            revision: 1,
        };
        let env = t.begin(
            Lane::User,
            "t1",
            &ctx,
            "gpt-6.1-sol",
            100,
            1000,
            &Snapshot::default(),
            Some(PlayAction::Dance),
        );
        assert_eq!((env.goal_generation, env.policy_revision), (1, 1));
        assert_eq!(env.deadline_ms, 6100);
        assert_eq!(
            t.envelope_mut("t1", 100).unwrap().requested_action,
            Some(PlayAction::Dance)
        );
        t.cancel_all();
        assert_eq!(t.take("t1").unwrap().goal_generation, 1);
        assert!(t.take("t1").is_none());
        // Cancelling a dialogue turn does not void background turns; lock does.
        t.cancel_dialogue();
        assert_eq!(
            (
                t.generation_for(Lane::User),
                t.generation_for(Lane::Background)
            ),
            (3, 2)
        );
    }
}
