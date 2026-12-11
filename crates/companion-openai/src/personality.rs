//! User-selected voice. Presets change wording while the local evidence and
//! permission rules remain authoritative.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Personality {
    #[default]
    Quiet,
    Talkative,
    DryHumor,
}

impl Personality {
    pub(crate) fn is_quiet(&self) -> bool {
        *self == Self::Quiet
    }

    pub(crate) fn rules(self) -> &'static str {
        match self {
            Self::Quiet => {
                "Voice preset: quiet. Keep ordinary replies to one or two concise sentences. Avoid unsolicited chatter. Follow an explicit request for more detail."
            }
            Self::Talkative => {
                "Voice preset: talkative. Be warm and conversational. Give one practical detail beyond the immediate answer, or one brief follow-up question if more context is needed. Respect the user's requested length and avoid repeated explanations."
            }
            Self::DryHumor => {
                "Voice preset: dry_humor. For low-stakes topics such as a harmless typo, include one short, understated joke while still answering clearly. Keep serious problems and uncertainty clear. Never joke at the user's expense or invent task facts for a joke. Follow any explicit request to skip humor."
            }
        }
    }
}
