//! Explicit project materials retained only for one reviewed request.
use crate::{identifier, ContextRef};
use serde::{Deserialize, Serialize};
pub const MAX_WORKSPACE_TEXT: usize = 65_536;
pub const MAX_WORKSPACE_UPLOAD: usize = 524_288;
pub const MAX_WORKSPACE_CHUNK: usize = 4_096;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceMaterialSource {
    pub conversation: String,
    pub event_id: String,
    pub revision: String,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum WorkspaceMaterialKind {
    Note,
    FileExcerpt,
    Diff,
    Log,
    ConversationExcerpt,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceMaterial {
    pub id: String,
    pub label: String,
    pub kind: WorkspaceMaterialKind,
    pub text: String,
    pub source: Option<WorkspaceMaterialSource>,
    pub truncated: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceContextPacket {
    pub schema_version: u32,
    pub project_id: String,
    pub conversation: String,
    pub revision: u64,
    pub goal: String,
    pub completed: String,
    pub remaining: String,
    pub constraints: String,
    pub materials: Vec<WorkspaceMaterial>,
}
impl WorkspaceContextPacket {
    pub fn valid(&self) -> bool {
        let text_valid = |s: &str| {
            !s.chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        };
        let mut ids = std::collections::BTreeSet::new();
        let mut bytes =
            self.goal.len() + self.completed.len() + self.remaining.len() + self.constraints.len();
        if self.schema_version != 1
            || !identifier(&self.project_id)
            || !identifier(&self.conversation)
            || self.revision == 0
            || self.materials.len() > 16
            || ![
                &self.goal,
                &self.completed,
                &self.remaining,
                &self.constraints,
            ]
            .into_iter()
            .all(|s| text_valid(s))
        {
            return false;
        }
        for m in &self.materials {
            bytes = bytes
                .saturating_add(m.label.len())
                .saturating_add(m.text.len());
            if !identifier(&m.id)
                || !ids.insert(&m.id)
                || m.label.len() > 256
                || !text_valid(&m.label)
                || !text_valid(&m.text)
                || m.source.as_ref().is_some_and(|s| {
                    !identifier(&s.conversation)
                        || !identifier(&s.event_id)
                        || s.revision.is_empty()
                        || s.revision.len() > 256
                        || !text_valid(&s.revision)
                })
            {
                return false;
            }
        }
        bytes <= MAX_WORKSPACE_TEXT
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceContextEvidence {
    pub context: ContextRef,
    pub review_id: String,
    pub digest: String,
    pub packet: WorkspaceContextPacket,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet() -> WorkspaceContextPacket {
        WorkspaceContextPacket {
            schema_version: 1,
            project_id: "alpha".into(),
            conversation: "conversation".into(),
            revision: 3,
            goal: String::new(),
            completed: String::new(),
            remaining: String::new(),
            constraints: String::new(),
            materials: vec![WorkspaceMaterial {
                id: "material".into(),
                label: String::new(),
                kind: WorkspaceMaterialKind::FileExcerpt,
                text: "x".repeat(MAX_WORKSPACE_TEXT),
                source: Some(WorkspaceMaterialSource {
                    conversation: "source".into(),
                    event_id: "event".into(),
                    revision: "revision".into(),
                }),
                truncated: false,
            }],
        }
    }
    #[test]
    fn exact_workspace_budget_preserves_unicode_and_rejects_ambiguous_sources() {
        let mut value = packet();
        assert!(value.valid());
        value.materials[0].text.push('x');
        assert!(!value.valid());
        value.materials[0].text = "中文".repeat(MAX_WORKSPACE_TEXT / 6);
        assert!(value.valid());
        value.materials.push(value.materials[0].clone());
        assert!(!value.valid());
        value.materials.pop();
        value.materials[0].source.as_mut().unwrap().revision.clear();
        assert!(!value.valid());
    }
}
