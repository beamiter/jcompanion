//! In-flight work-card requests for one exact observed context.
//! No selected text is retained here while waiting for a review.
use companion_protocol::{ContextRef, ConversationAction, Reply, Request, SelectionEvidence};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

struct Capture {
    source: String,
    at: u64,
    digest: [u8; 32],
}

impl Capture {
    fn matches(&self, evidence: &SelectionEvidence) -> bool {
        self.source == evidence.source_event_id
            && self.at == evidence.captured_at_ms
            && self.digest == <[u8; 32]>::from(Sha256::digest(evidence.text.as_bytes()))
    }
}

#[derive(Default)]
pub(super) struct CardRequests {
    turn: Option<String>,
    selection: Option<Capture>,
    packet: Option<String>,
    pub reviews: VecDeque<Reply>,
}

impl CardRequests {
    fn replace_packet(&mut self, id: Option<String>) {
        self.packet = id;
        self.reviews
            .retain(|r| matches!(r, Reply::ContextAccessReview { .. }));
    }

    pub fn current_turn(&self, id: &str) -> bool {
        self.turn.as_deref() == Some(id)
    }

    pub fn finished(&mut self, id: &str) {
        if self.current_turn(id) {
            self.turn = None;
        }
    }

    /// True when a new turn or a conversation control retires the previous
    /// source preview and progress. Re-observing the same pane is a no-op.
    pub fn request(&mut self, current: &ContextRef, request: &Request) -> bool {
        match request {
            Request::ContextAccessRequested {
                context,
                text,
                source_event_id,
                captured_at_ms,
            } if context == current => {
                self.reviews
                    .retain(|r| !matches!(r, Reply::ContextAccessReview { .. }));
                self.selection = Some(Capture {
                    source: source_event_id.clone(),
                    at: *captured_at_ms,
                    digest: Sha256::digest(text.as_bytes()).into(),
                });
            }
            Request::WorkspaceContextBegin {
                context, packet_id, ..
            } if context == current => {
                self.replace_packet(Some(packet_id.clone()));
            }
            Request::WorkspaceContextCancel { context, packet_id }
                if context == current && self.packet.as_ref() == Some(packet_id) =>
            {
                self.replace_packet(None);
            }
            Request::DialogueStart {
                context,
                turn_id,
                approved_selection,
                ..
            }
            | Request::DialogueStartRouted {
                context,
                turn_id,
                approved_selection,
                ..
            } if context == current => {
                // Sending a reviewed selection consumes the one-use access
                // and invalidates the associated workspace upload.
                if approved_selection.is_some() {
                    *self = Self::default();
                }
                self.turn = Some(turn_id.clone());
                return true;
            }
            Request::DialogueStartWorkspace {
                context,
                turn_id,
                packet_id,
                ..
            } if context == current => {
                if self.packet.as_ref() == Some(packet_id) {
                    self.replace_packet(None);
                }
                self.turn = Some(turn_id.clone());
                return true;
            }
            Request::ConversationControl {
                context,
                action:
                    ConversationAction::New
                    | ConversationAction::Clear
                    | ConversationAction::Pause
                    | ConversationAction::RevokeSelection,
            } if context == current => {
                *self = Self::default();
                return true;
            }
            _ => {}
        }
        false
    }

    /// Check the active request before consuming a bounded queue slot.
    pub fn accepts_review(&mut self, current: &ContextRef, reply: &Reply) -> bool {
        match reply {
            Reply::ContextAccessReview { evidence } => {
                evidence.context == *current
                    && self
                        .selection
                        .take_if(|capture| capture.matches(evidence))
                        .is_some()
            }
            Reply::WorkspaceContextProgress {
                context, packet_id, ..
            }
            | Reply::WorkspaceContextReview {
                context, packet_id, ..
            } => context == current && self.packet.as_ref() == Some(packet_id),
            _ => false,
        }
    }
}
