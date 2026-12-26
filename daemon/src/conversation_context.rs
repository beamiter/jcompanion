//! Session-local working context. Durable history remains metadata-only.
//! Reviewed selections are retained only under an explicit expiring grant.
use crate::dialogue::{same_context, Ledger};
use companion_openai::{DialogueHistory, UserTurn, MAX_HISTORY_BYTES, MAX_HISTORY_TURNS};
use companion_protocol::{
    ContextRef, ConversationAction, HistorySource, Host, Reply, SelectionEvidence,
};
use std::{
    collections::{HashMap, VecDeque},
    io,
    time::{Duration, Instant},
};

const MAX_CONVERSATIONS: usize = 32;
const MAX_RECORDED_TURNS: usize = 64;
const HISTORY_LIFETIME: Duration = Duration::from_secs(8 * 3600);
const SELECTION_LIFETIME: Duration = Duration::from_secs(30 * 60);
const TRANSFER_LIFETIME: Duration = Duration::from_secs(5 * 60);
const MAX_TRANSFERS: usize = 32;

#[derive(Clone)]
struct RecordedTurn {
    id: String,
    context: ContextRef,
    started: Instant,
    // This includes the dependency of every carried item. One grant at a
    // time avoids ever combining two separately authorized selections.
    selection_grant: Option<String>,
}

pub(crate) struct ExportedConversation {
    id: String,
    paused: bool,
    turns: VecDeque<RecordedTurn>,
}

pub(crate) struct Transfer {
    pub source: u64,
    pub host: Host,
    pub context: ContextRef,
    pub conversation: ExportedConversation,
    expires: Instant,
}

impl Transfer {
    pub fn matches_destination(&self, host: &Host, context: &ContextRef) -> bool {
        if self.context.project_id != context.project_id || self.context.task_id != context.task_id
        {
            return false;
        }
        // The code authorizes a move of the exact conversation. A workspace
        // ID by itself never makes a conversation available to another host.
        self.context.project_id.is_some()
            || self.context.task_id.is_some()
            || (&self.host == host && same_context(&self.context, context))
    }
}

#[derive(Default)]
pub(crate) struct Transfers(HashMap<String, Transfer>);

impl Transfers {
    pub fn issue(
        &mut self,
        source: u64,
        host: Host,
        context: ContextRef,
        conversation: ExportedConversation,
        now: Instant,
    ) -> Result<String, &'static str> {
        self.0.retain(|_, transfer| transfer.expires > now);
        self.invalidate(source);
        self.revoke(&host, &context);
        if self.0.len() >= MAX_TRANSFERS {
            return Err("transfer_limit");
        }
        let code = crate::storage::random_id().map_err(|_| "transfer_unavailable")?;
        self.0.insert(
            code.clone(),
            Transfer {
                source,
                host,
                context,
                conversation,
                expires: now + TRANSFER_LIFETIME,
            },
        );
        Ok(code)
    }

    pub fn get(&self, code: &str, now: Instant) -> Option<&Transfer> {
        self.0.get(code).filter(|transfer| transfer.expires > now)
    }

    pub fn take(&mut self, code: &str, now: Instant) -> Option<Transfer> {
        self.0
            .remove(code)
            .filter(|transfer| transfer.expires > now)
    }

    pub fn invalidate(&mut self, source: u64) {
        self.0.retain(|_, transfer| transfer.source != source);
    }

    pub fn invalidate_context(&mut self, source: u64, context: &ContextRef) {
        self.0
            .retain(|_, transfer| transfer.source != source || &transfer.context == context);
    }

    pub fn revoke(&mut self, host: &Host, context: &ContextRef) {
        self.0.retain(|_, transfer| {
            &transfer.host != host || !same_context(&transfer.context, context)
        });
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

struct Conversation {
    id: String,
    scope: ContextRef,
    paused: bool,
    turns: VecDeque<RecordedTurn>,
}

struct Grant {
    conversation_id: String,
    evidence: SelectionEvidence,
    expires: Instant,
}

struct Pending {
    conversation_id: String,
    turn: RecordedTurn,
}

#[derive(Default)]
pub(crate) struct Conversations {
    // Oldest-used first, scoped to one authenticated host connection.
    conversations: VecDeque<Conversation>,
    compaction: bool,
    grant: Option<Grant>,
    pending: Option<Pending>,
}

pub(crate) struct Prepared {
    pending: Pending,
    may_replay: bool,
    pub history: DialogueHistory,
}

impl Prepared {
    pub fn withhold(&mut self) {
        self.may_replay = false;
    }
}

impl Conversations {
    pub fn enable_compaction(&mut self) {
        self.compaction = true;
    }

    fn record_limit(&self) -> usize {
        if self.compaction {
            MAX_RECORDED_TURNS
        } else {
            MAX_HISTORY_TURNS * 2
        }
    }

    pub fn export(
        &self,
        context: &ContextRef,
        ledger: &Ledger,
        now: Instant,
    ) -> Result<ExportedConversation, &'static str> {
        if self.pending.is_some() {
            return Err("transfer_busy");
        }
        let conversation = self
            .conversations
            .iter()
            .find(|conversation| same_context(&conversation.scope, context))
            .ok_or("transfer_no_conversation")?;
        let turns = conversation
            .turns
            .iter()
            .filter(|turn| {
                turn.selection_grant.is_none()
                    && now.saturating_duration_since(turn.started) < HISTORY_LIFETIME
                    && ledger.history_pair(&turn.id, &turn.context).is_some()
            })
            .cloned()
            .collect();
        Ok(ExportedConversation {
            id: conversation.id.clone(),
            paused: conversation.paused,
            turns,
        })
    }

    pub fn can_receive(&self, context: &ContextRef) -> bool {
        self.pending.is_none()
            && !self.conversations.iter().any(|conversation| {
                same_context(&conversation.scope, context)
                    && (!conversation.turns.is_empty()
                        || self
                            .grant
                            .as_ref()
                            .is_some_and(|grant| grant.conversation_id == conversation.id))
            })
    }

    /// Drop the issuing host's working view once the destination has accepted
    /// the exact export. The separate read-only ledger remains available.
    pub fn move_out(&mut self, conversation: &ExportedConversation) {
        self.conversations
            .retain(|current| current.id != conversation.id);
        if self
            .grant
            .as_ref()
            .is_some_and(|grant| grant.conversation_id == conversation.id)
        {
            self.revoke();
        }
    }

    pub fn import(&mut self, context: ContextRef, mut exported: ExportedConversation) {
        self.conversations
            .retain(|current| !same_context(&current.scope, &context));
        if self.conversations.len() >= MAX_CONVERSATIONS {
            self.conversations.pop_front();
        }
        let excess = exported.turns.len().saturating_sub(self.record_limit());
        exported.turns.drain(..excess);
        self.conversations.push_back(Conversation {
            id: exported.id,
            scope: context,
            paused: exported.paused,
            turns: exported.turns,
        });
    }

    /// Read-only working history granted by the consumed import. Match the
    /// destination's full context (including revision), and resolve text from
    /// the original live ledger rather than copying or rewriting audit rows.
    pub fn history(
        &self,
        ledger: &Ledger,
        context: &ContextRef,
        scope: companion_protocol::history::Scope,
        before: Option<&str>,
        now: Instant,
    ) -> Result<(Vec<companion_protocol::history::Entry>, Option<String>), &'static str> {
        if scope != companion_protocol::history::Scope::Context {
            return ledger.history(context, scope, before);
        }
        let transferred = self
            .conversations
            .iter()
            .find(|conversation| conversation.scope == *context)
            .map(|conversation| {
                conversation
                    .turns
                    .iter()
                    .filter(|turn| {
                        turn.selection_grant.is_none()
                            && now.saturating_duration_since(turn.started) < HISTORY_LIFETIME
                    })
                    .map(|turn| (turn.id.clone(), turn.context.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        ledger.history_with_transferred(context, scope, before, &transferred)
    }

    fn ensure(&mut self, context: &ContextRef) -> io::Result<&mut Conversation> {
        let conversation = if let Some(index) = self
            .conversations
            .iter()
            .position(|c| same_context(&c.scope, context))
        {
            self.conversations.remove(index).expect("located")
        } else {
            Conversation {
                id: crate::storage::random_id()?,
                scope: context.clone(),
                paused: false,
                turns: VecDeque::new(),
            }
        };
        if self.conversations.len() == MAX_CONVERSATIONS {
            self.conversations.pop_front();
        }
        self.conversations.push_back(conversation);
        Ok(self.conversations.back_mut().expect("inserted"))
    }

    pub fn grant(&mut self, evidence: SelectionEvidence, now: Instant) -> io::Result<()> {
        let conversation_id = self.ensure(&evidence.context)?.id.clone();
        self.grant = Some(Grant {
            conversation_id,
            evidence,
            expires: now + SELECTION_LIFETIME,
        });
        Ok(())
    }

    pub fn has_selection_grant(&self) -> bool {
        self.grant.is_some()
    }

    /// Drop all material derived from this grant from the next request and
    /// return the in-flight turn that can no longer commit a result.
    pub fn revoke(&mut self) -> Option<String> {
        let grant = self.grant.take()?;
        let consent = Some(grant.evidence.consent_id.as_str());
        for conversation in &mut self.conversations {
            conversation
                .turns
                .retain(|turn| turn.selection_grant.as_deref() != consent);
        }
        self.pending
            .as_ref()
            .filter(|pending| pending.turn.selection_grant.as_deref() == consent)
            .map(|pending| pending.turn.id.clone())
    }

    pub fn invalidate_if(&mut self, context: Option<&ContextRef>, now: Instant) -> Option<String> {
        if self
            .grant
            .as_ref()
            .is_some_and(|g| Some(&g.evidence.context) != context || now >= g.expires)
        {
            return self.revoke();
        }
        None
    }

    pub fn control(
        &mut self,
        context: &ContextRef,
        action: ConversationAction,
    ) -> io::Result<Option<String>> {
        use ConversationAction::*;
        let conversation = self.ensure(context)?;
        let id = conversation.id.clone();
        match action {
            New | Clear => {
                conversation.id = crate::storage::random_id()?;
                conversation.turns.clear();
                if action == New {
                    conversation.paused = false;
                }
            }
            Pause => conversation.paused = true,
            Resume => conversation.paused = false,
            Inspect | RevokeSelection => {}
        }
        match action {
            New | Clear | Pause => {
                self.revoke();
                Ok(self
                    .pending
                    .as_ref()
                    .filter(|p| p.conversation_id == id)
                    .map(|p| p.turn.id.clone()))
            }
            RevokeSelection => Ok(self.revoke()),
            Inspect | Resume => Ok(None),
        }
    }

    pub fn prepare(
        &mut self,
        turn: &mut UserTurn,
        ledger: &Ledger,
        now: Instant,
    ) -> io::Result<Prepared> {
        let compaction = self.compaction;
        let id = self.ensure(&turn.context)?.id.clone();
        let conversation = self.conversations.back().expect("ensured");
        let grant = self.grant.as_ref().filter(|grant| {
            grant.conversation_id == id
                && grant.evidence.context == turn.context
                && grant.expires > now
                && turn
                    .approved_selection
                    .as_ref()
                    .is_none_or(|evidence| evidence == &grant.evidence)
        });
        let mut history = DialogueHistory::default();
        if !conversation.paused {
            if let Some(grant) = grant {
                turn.approved_selection = Some(grant.evidence.clone());
            }
            let mut bytes = 0usize;
            // Derive excerpts from the same eligible source turns as exact
            // history. Nothing derived survives withdrawal of a source.
            for old in conversation.turns.iter().rev().filter(|old| {
                now.saturating_duration_since(old.started) < HISTORY_LIFETIME
                    && old.selection_grant.as_ref().is_none_or(|consent| {
                        grant.is_some_and(|g| &g.evidence.consent_id == consent)
                    })
            }) {
                let Some(pair) = ledger.history_pair(&old.id, &old.context) else {
                    continue;
                };
                // Raw UTF-8 is a lower bound on encoded size. A full recent
                // window or an oversize pair needs no full JSON allocation.
                let available = MAX_HISTORY_BYTES - bytes;
                let size = (history.recent.len() < MAX_HISTORY_TURNS
                    && pair.user.len().saturating_add(pair.assistant.len()) <= available)
                    .then(|| pair.encoded_bytes())
                    .filter(|size| *size <= available);
                if let Some(size) = size {
                    bytes += size;
                    history.recent.push(pair);
                } else if compaction {
                    history.compacted.include(&pair);
                }
                if !compaction && history.recent.len() == MAX_HISTORY_TURNS {
                    break;
                }
            }
        }
        history.recent.reverse();
        let selection_grant = grant
            .filter(|g| turn.approved_selection.as_ref() == Some(&g.evidence))
            .map(|g| g.evidence.consent_id.clone());
        let may_replay = !conversation.paused
            && (turn.approved_selection.is_none() || selection_grant.is_some());
        Ok(Prepared {
            pending: Pending {
                conversation_id: id,
                turn: RecordedTurn {
                    id: turn.turn_id.clone(),
                    context: turn.context.clone(),
                    started: now,
                    selection_grant,
                },
            },
            may_replay,
            history,
        })
    }

    pub fn started(&mut self, prepared: Prepared) {
        let record_limit = self.record_limit();
        let Prepared {
            pending,
            may_replay,
            ..
        } = prepared;
        if may_replay {
            if let Some(conversation) = self
                .conversations
                .iter_mut()
                .find(|c| c.id == pending.conversation_id)
            {
                conversation.turns.retain(|turn| {
                    pending.turn.started.saturating_duration_since(turn.started) < HISTORY_LIFETIME
                });
                if conversation.turns.len() >= record_limit {
                    conversation.turns.pop_front();
                }
                conversation.turns.push_back(pending.turn.clone());
            }
        }
        self.pending = Some(pending);
    }

    /// Memory results have independent retrieval permissions. Keep derived
    /// dialogue on the local card, outside the working context.
    pub fn withhold(&mut self, turn_id: &str) {
        for conversation in &mut self.conversations {
            conversation.turns.retain(|turn| turn.id != turn_id);
        }
    }

    pub fn finished(&mut self, turn_id: &str) {
        if self.pending.as_ref().is_some_and(|p| p.turn.id == turn_id) {
            self.pending = None;
        }
    }

    pub fn status(
        &self,
        context: &ContextRef,
        turn: Option<(&str, &DialogueHistory, bool)>,
        now: Instant,
    ) -> Option<Reply> {
        let conversation = self
            .conversations
            .iter()
            .find(|c| same_context(&c.scope, context))?;
        Some(Reply::ConversationContext {
            context: context.clone(),
            conversation_id: conversation.id.clone(),
            paused: conversation.paused,
            selection_expires_in_ms: self
                .grant
                .as_ref()
                .filter(|g| g.conversation_id == conversation.id && g.expires > now)
                .map(|g| (g.expires - now).as_millis() as u64),
            turn_id: turn.map(|(id, _, _)| id.to_owned()),
            used_turn_ids: turn
                .map(|(_, history, _)| history.recent.iter().map(|t| t.turn_id.clone()).collect())
                .unwrap_or_default(),
            used_turns: turn
                .filter(|(_, _, sources)| *sources)
                .map(|(_, history, _)| {
                    history
                        .recent
                        .iter()
                        .map(|t| HistorySource {
                            turn_id: t.turn_id.clone(),
                            user: t.user.clone(),
                            assistant: t.assistant.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            used_compacted_turn_ids: turn
                .map(|(_, history, _)| history.compacted.turn_ids().map(str::to_owned).collect())
                .unwrap_or_default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogue::Route;
    use companion_openai::HistoryTurn;

    fn context() -> ContextRef {
        ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 1,
        }
    }

    fn user_turn(id: &str, context: &ContextRef) -> UserTurn {
        UserTurn {
            turn_id: id.into(),
            text: format!("Question {id}"),
            context: context.clone(),
            approved_selection: None,
            approved_workspace: None,
        }
    }

    fn selection(context: &ContextRef) -> SelectionEvidence {
        SelectionEvidence {
            context: context.clone(),
            text: "reviewed source".into(),
            source_event_id: "selection".into(),
            captured_at_ms: 1,
            consent_id: "grant-1".into(),
        }
    }

    fn record(
        conversations: &mut Conversations,
        ledger: &mut Ledger,
        id: &str,
        context: &ContextRef,
        reply: &str,
        now: Instant,
    ) {
        let mut turn = user_turn(id, context);
        let prepared = conversations.prepare(&mut turn, ledger, now).unwrap();
        ledger
            .begin_input(&turn, Route::TextResponses, None)
            .unwrap();
        conversations.started(prepared);
        ledger.finish_output(id, reply).unwrap();
        conversations.finished(id);
    }

    #[test]
    fn consumed_transfer_history_pages_exact_live_pairs_without_rewriting_origins() {
        use companion_protocol::history::Scope;
        let dir = std::env::temp_dir().join(format!(
            "eva-transfer-history-{}",
            crate::storage::random_id().unwrap()
        ));
        std::fs::create_dir(&dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut ledger = Ledger::open(&dir, "eva", "boot").unwrap();
        let now = Instant::now();
        let source = context();
        let destination = ContextRef {
            host_id: "browser".into(),
            pane_id: "mission".into(),
            ..source.clone()
        };
        let mut original = Conversations::default();
        for index in 0..10 {
            record(
                &mut original,
                &mut ledger,
                &format!("turn-{index}"),
                &source,
                "Original reply",
                now,
            );
        }
        // A ledger turn outside the consumed working view is never imported.
        let other = user_turn("unrelated", &source);
        ledger
            .begin_input(&other, Route::TextResponses, None)
            .unwrap();
        ledger
            .finish_output("unrelated", "Not transferred")
            .unwrap();
        let exported = original.export(&source, &ledger, now).unwrap();
        original.move_out(&exported);
        let mut receiver = Conversations::default();
        receiver.import(destination.clone(), exported);
        assert!(ledger
            .history(&destination, Scope::Context, None)
            .unwrap()
            .0
            .is_empty());
        let (first, next) = receiver
            .history(&ledger, &destination, Scope::Context, None, now)
            .unwrap();
        assert_eq!(first.len(), 8);
        assert!(first
            .iter()
            .all(|entry| entry.source.as_ref() == Some(&source)
                && entry.reply.as_deref() == Some("Original reply")
                && entry.turn_id != "unrelated"));
        let (second, end) = receiver
            .history(&ledger, &destination, Scope::Context, next.as_deref(), now)
            .unwrap();
        assert_eq!(second.len(), 2);
        assert!(end.is_none());
        assert!(second
            .iter()
            .all(|entry| !first.iter().any(|earlier| earlier.cursor == entry.cursor)));
        let changed = ContextRef {
            revision: destination.revision + 1,
            ..destination.clone()
        };
        assert!(receiver
            .history(&ledger, &changed, Scope::Context, None, now)
            .unwrap()
            .0
            .is_empty());
        let stranger = ContextRef {
            pane_id: "other".into(),
            ..destination.clone()
        };
        assert!(receiver
            .history(&ledger, &stranger, Scope::Context, None, now)
            .unwrap()
            .0
            .is_empty());
        assert!(receiver
            .history(
                &ledger,
                &destination,
                Scope::Context,
                next.as_deref(),
                now + HISTORY_LIFETIME
            )
            .is_err());
        assert_eq!(
            receiver
                .history(&ledger, &destination, Scope::Project, None, now)
                .unwrap(),
            ledger.history(&destination, Scope::Project, None).unwrap()
        );
        // The original ledger remains intact; neither persistence nor grants
        // were rewritten to make the destination impersonate the source.
        assert_eq!(
            ledger.history(&source, Scope::Context, None).unwrap().0[0].turn_id,
            "unrelated"
        );
        let reopened = Ledger::open(&dir, "eva", "next-boot").unwrap();
        assert!(receiver
            .history(&reopened, &destination, Scope::Context, None, now)
            .unwrap()
            .0
            .is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn transfer_codes_expire_and_unscoped_codes_bind_the_whole_host() {
        let now = Instant::now();
        let mut conversations = Conversations::default();
        let mut ledger = Ledger::default();
        let context = ContextRef {
            project_id: None,
            ..context()
        };
        record(
            &mut conversations,
            &mut ledger,
            "local",
            &context,
            "answer",
            now,
        );
        let source = Host {
            id: context.host_id.clone(),
            incarnation: 1,
            surface_id: "surface".into(),
            retirement: companion_protocol::RetirementCapability::NativePresented,
        };
        let mut codes = Transfers::default();
        let code = codes
            .issue(
                1,
                source.clone(),
                context.clone(),
                conversations.export(&context, &ledger, now).unwrap(),
                now,
            )
            .unwrap();
        let transfer = codes.get(&code, now).unwrap();
        assert!(transfer.matches_destination(&source, &context));
        assert!(!transfer.matches_destination(
            &Host {
                incarnation: 2,
                ..source.clone()
            },
            &context
        ));
        assert!(!transfer.matches_destination(
            &Host {
                surface_id: "other-surface".into(),
                ..source
            },
            &context
        ));
        assert!(codes.get(&code, now + TRANSFER_LIFETIME).is_none());
        assert!(codes.take(&code, now + TRANSFER_LIFETIME).is_none());
    }

    #[test]
    fn history_keeps_recent_complete_pairs_within_the_serialized_budget() {
        let now = Instant::now();
        let mut conversations = Conversations::default();
        conversations.enable_compaction();
        let mut ledger = Ledger::default();
        let context = context();
        for i in 0..10 {
            record(
                &mut conversations,
                &mut ledger,
                &format!("t{i}"),
                &context,
                "好",
                now,
            );
        }
        let mut current = user_turn("next", &context);
        let p = conversations.prepare(&mut current, &ledger, now).unwrap();
        assert_eq!(p.history.recent.len(), MAX_HISTORY_TURNS);
        assert_eq!(p.history.recent.first().unwrap().turn_id, "t4");
        assert_eq!(p.history.recent.last().unwrap().turn_id, "t9");
        assert_eq!(
            p.history.compacted.turn_ids().collect::<Vec<_>>(),
            ["t0", "t1", "t2", "t3"]
        );
        let oversized = "\u{1}".repeat(8192);
        record(
            &mut conversations,
            &mut ledger,
            "over",
            &context,
            &oversized,
            now,
        );
        let p = conversations.prepare(&mut current, &ledger, now).unwrap();
        assert!(p.history.recent.iter().all(|pair| pair.turn_id != "over"));
        assert!(p.history.compacted.turn_ids().any(|id| id == "over"));
        assert!(
            p.history
                .recent
                .iter()
                .map(HistoryTurn::encoded_bytes)
                .sum::<usize>()
                <= MAX_HISTORY_BYTES
        );
        conversations.withhold("over");
        let p = conversations.prepare(&mut current, &ledger, now).unwrap();
        assert!(p.history.compacted.turn_ids().all(|id| id != "over"));
        let expired = conversations
            .prepare(&mut current, &ledger, now + HISTORY_LIFETIME)
            .unwrap();
        assert!(expired.history.recent.is_empty());
        assert!(expired.history.compacted.is_empty());
    }

    #[test]
    fn grant_expires_and_a_revision_change_invalidates_in_flight_dependencies() {
        let now = Instant::now();
        let mut conversations = Conversations::default();
        let mut ledger = Ledger::default();
        let context = context();
        conversations.grant(selection(&context), now).unwrap();
        record(
            &mut conversations,
            &mut ledger,
            "selected",
            &context,
            "derived",
            now,
        );
        let mut turn = user_turn("following", &context);
        let p = conversations.prepare(&mut turn, &ledger, now).unwrap();
        assert!(turn.approved_selection.is_some());
        assert_eq!(p.history.recent[0].assistant, "derived");
        conversations.started(p);
        let next_revision = ContextRef {
            revision: 2,
            ..context.clone()
        };
        assert_eq!(
            conversations
                .invalidate_if(Some(&next_revision), now)
                .as_deref(),
            Some("following")
        );
        conversations.finished("following");

        // Viewing the original scope again cannot resurrect the revoked material.
        let mut turn = user_turn("unbound", &context);
        let p = conversations.prepare(&mut turn, &ledger, now).unwrap();
        assert!(turn.approved_selection.is_none() && p.history.recent.is_empty());
        conversations.grant(selection(&context), now).unwrap();
        let p = conversations
            .prepare(&mut turn, &ledger, now + SELECTION_LIFETIME)
            .unwrap();
        assert!(turn.approved_selection.is_none() && p.history.recent.is_empty());
    }
}
