//! One connection owns one bounded upload and one-use project material review.
use companion_protocol::*;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(60);

/// Release each expired review independently, including while the peer is idle.
pub(crate) fn expire_pending_reviews(
    selection: &mut Option<(SelectionEvidence, bool, Instant)>,
    upload: &mut Option<Upload>,
    now: Instant,
) {
    if selection
        .as_ref()
        .is_some_and(|(_, _, created)| now.saturating_duration_since(*created) >= LIFETIME)
    {
        *selection = None;
    }
    if upload
        .as_ref()
        .is_some_and(|upload| now.saturating_duration_since(upload.created) >= LIFETIME)
    {
        *upload = None;
    }
}

pub(crate) struct Upload {
    context: ContextRef,
    packet_id: String,
    conversation: String,
    revision: u64,
    expected_bytes: usize,
    digest: String,
    text: String,
    index: u32,
    created: Instant,
    reviewed: Option<WorkspaceContextEvidence>,
}
impl Upload {
    pub fn begin(
        context: ContextRef,
        packet_id: String,
        conversation: String,
        revision: u64,
        bytes: usize,
        digest: String,
    ) -> Self {
        Self {
            context,
            packet_id,
            conversation,
            revision,
            expected_bytes: bytes,
            digest,
            text: String::new(),
            index: 0,
            created: Instant::now(),
            reviewed: None,
        }
    }
    pub fn belongs_to(&self, context: &ContextRef, packet_id: &str) -> bool {
        &self.context == context && self.packet_id == packet_id
    }
    fn matches(&self, context: &ContextRef, packet_id: &str) -> bool {
        &self.context == context && self.packet_id == packet_id && self.created.elapsed() < LIFETIME
    }
    pub fn progress(&self) -> Reply {
        Reply::WorkspaceContextProgress {
            context: self.context.clone(),
            packet_id: self.packet_id.clone(),
            next_index: self.index,
            received_bytes: self.text.len(),
        }
    }
    pub fn chunk(
        &mut self,
        context: &ContextRef,
        packet_id: &str,
        index: u32,
        text: &str,
    ) -> Result<(), &'static str> {
        if !self.matches(context, packet_id)
            || index != self.index
            || self.reviewed.is_some()
            || self.text.len().saturating_add(text.len()) > self.expected_bytes
        {
            return Err("workspace_context_chunk_stale");
        }
        self.text.push_str(text);
        self.index += 1;
        Ok(())
    }
    pub fn review(&mut self, context: &ContextRef, packet_id: &str) -> Result<Reply, &'static str> {
        if !self.matches(context, packet_id)
            || self.text.len() != self.expected_bytes
            || format!("{:x}", Sha256::digest(self.text.as_bytes())) != self.digest
        {
            return Err("workspace_context_incomplete");
        }
        let packet: WorkspaceContextPacket =
            serde_json::from_str(&self.text).map_err(|_| "workspace_context_invalid")?;
        jagent::validate_no_duplicate_members(self.text.as_bytes())
            .map_err(|_| "workspace_context_invalid")?;
        if !packet.valid()
            || Some(&packet.project_id) != context.project_id.as_ref()
            || packet.conversation != self.conversation
            || packet.revision != self.revision
        {
            return Err("workspace_context_invalid");
        }
        let review_id = crate::storage::random_id().map_err(|_| "workspace_context_unavailable")?;
        let text_bytes = packet.goal.len()
            + packet.completed.len()
            + packet.remaining.len()
            + packet.constraints.len()
            + packet
                .materials
                .iter()
                .map(|m| m.label.len() + m.text.len())
                .sum::<usize>();
        let reply = Reply::WorkspaceContextReview {
            context: context.clone(),
            packet_id: packet_id.into(),
            conversation: packet.conversation.clone(),
            revision: packet.revision,
            review_id: review_id.clone(),
            digest: self.digest.clone(),
            material_count: packet.materials.len(),
            text_bytes,
        };
        self.reviewed = Some(WorkspaceContextEvidence {
            context: context.clone(),
            review_id,
            digest: self.digest.clone(),
            packet,
        });
        Ok(reply)
    }
    pub fn consume(
        mut self,
        context: &ContextRef,
        packet_id: &str,
        review_id: &str,
        digest: &str,
    ) -> Result<WorkspaceContextEvidence, &'static str> {
        if !self.matches(context, packet_id) {
            return Err("workspace_context_stale_review");
        }
        self.reviewed
            .take()
            .filter(|e| e.review_id == review_id && e.digest == digest)
            .ok_or("workspace_context_stale_review")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_expiry_drops_partial_and_reviewed_packet_storage_at_the_deadline() {
        let context = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision: 1,
        };
        let packet = WorkspaceContextPacket {
            schema_version: 1,
            project_id: "project".into(),
            conversation: "conversation".into(),
            revision: 1,
            goal: "private goal".into(),
            completed: String::new(),
            remaining: String::new(),
            constraints: String::new(),
            materials: Vec::new(),
        };
        let text = serde_json::to_string(&packet).unwrap();
        let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
        for reviewed in [false, true] {
            let mut upload = Upload::begin(
                context.clone(),
                "packet".into(),
                "conversation".into(),
                1,
                text.len(),
                digest.clone(),
            );
            upload.chunk(&context, "packet", 0, &text).unwrap();
            if reviewed {
                upload.review(&context, "packet").unwrap();
            }
            let created = upload.created;
            let mut pending = Some(upload);
            expire_pending_reviews(
                &mut None,
                &mut pending,
                created + LIFETIME - Duration::from_nanos(1),
            );
            let retained = pending
                .as_ref()
                .expect("the unexpired packet remains available");
            assert_eq!(retained.text, text);
            assert_eq!(retained.reviewed.is_some(), reviewed);
            expire_pending_reviews(&mut None, &mut pending, created + LIFETIME);
            assert!(
                pending.is_none(),
                "expiry must release all retained packet storage"
            );
            expire_pending_reviews(
                &mut None,
                &mut pending,
                created + LIFETIME + Duration::from_secs(1),
            );
            assert!(pending.is_none());
        }
    }

    #[test]
    fn an_expiring_selection_preserves_a_newer_workspace_upload() {
        let context = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision: 1,
        };
        let started = Instant::now();
        let evidence = SelectionEvidence {
            context: context.clone(),
            text: "selected evidence".into(),
            source_event_id: "selection".into(),
            captured_at_ms: 0,
            consent_id: "consent".into(),
        };
        let mut selection = Some((evidence, false, started));
        let mut workspace = Upload::begin(
            context,
            "packet".into(),
            "conversation".into(),
            1,
            1,
            "digest".into(),
        );
        workspace.created = started + Duration::from_secs(1);
        let mut workspace = Some(workspace);

        expire_pending_reviews(&mut selection, &mut workspace, started + LIFETIME);
        assert!(selection.is_none());
        assert!(workspace.is_some());
        expire_pending_reviews(
            &mut selection,
            &mut workspace,
            started + Duration::from_secs(1) + LIFETIME,
        );
        assert!(workspace.is_none());
    }
}
