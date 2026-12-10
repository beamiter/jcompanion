//! Semantic gesture -> local behaviour. The model picks "guard this task" or
//! "sit quietly"; frames, timing and end conditions are decided here and played
//! by the local scheduler, never by the model.
use crate::decision::Gesture;
pub use companion_core::behavior::PlayAction;
use companion_core::behavior::{Directed, Pose};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub gesture: Gesture,
    pub target_ref: Option<String>,
    pub directed: Directed,
    /// A locally bounded visual sequence, authorized by the current user turn.
    pub action: Option<PlayAction>,
}

/// One possible playful action mentioned by the current user message. The
/// model still decides whether that message requests it. Callers never pass
/// history, selected output, workspace materials or background event text here.
pub fn requested_action(text: &str) -> Option<PlayAction> {
    let text = text.to_lowercase();
    if [
        "不要",
        "别跳",
        "别挥",
        "别招",
        "别鞠",
        "别蹦",
        "别欢呼",
        "别加油",
        "别庆祝",
        "请别",
        "不用",
        "不需要",
        "不必",
        "无需",
        "不许",
        "停止",
        "don't",
        "don’t",
        "do not",
        "never",
        "stop",
        "without doing it",
    ]
    .iter()
    .any(|negative| text.contains(negative))
    {
        return None;
    }
    let actions: &[(&[&str], PlayAction)] = &[
        (
            &[
                "跳个舞",
                "跳个小舞",
                "跳支舞",
                "跳一支舞",
                "跳一段舞",
                "跳一小段舞",
                "跳段舞",
                "来段舞",
                "跳舞",
                "扭两下",
                "dance",
                "a jig",
                "quick jig",
                "little jig",
            ],
            PlayAction::Dance,
        ),
        (
            &[
                "挥挥手",
                "挥手",
                "挥个手",
                "挥一下手",
                "挥一下小手",
                "挥一下你的小手",
                "挥一挥手",
                "招个手",
                "招手",
                "摆摆手",
                "打个招呼",
                "wave",
            ],
            PlayAction::Wave,
        ),
        (
            &[
                "鞠躬",
                "鞠个躬",
                "鞠一个躬",
                "鞠一躬",
                "行个礼",
                "行礼",
                "bow",
            ],
            PlayAction::Bow,
        ),
        (
            &[
                "蹦一下",
                "跳一下",
                "蹦跶",
                "蹦跳",
                "hop",
                "jump",
                "little bounce",
                "bounce once",
            ],
            PlayAction::Hop,
        ),
        (
            &[
                "欢呼",
                "喝彩",
                "加油",
                "庆祝一下",
                "cheer",
                "quick celebration",
                "little celebration",
            ],
            PlayAction::Cheer,
        ),
    ];
    let mut first = None;
    for &(phrases, action) in actions {
        for &phrase in phrases {
            for (at, matched) in text.match_indices(phrase) {
                if phrase.is_ascii() {
                    let before = text[..at].chars().next_back();
                    let after = text[at + matched.len()..].chars().next();
                    if before.is_some_and(|letter| letter.is_ascii_alphanumeric())
                        || after.is_some_and(|letter| letter.is_ascii_alphanumeric())
                    {
                        continue;
                    }
                } else if text[..at].ends_with(['别', '不']) {
                    return None;
                }
                if first.is_none_or(|(earliest, _)| at < earliest) {
                    first = Some((at, action));
                }
            }
        }
    }
    first.map(|(_, action)| action)
}

/// (pose, duration ms, end on input, end when the observed work fact changes)
fn shape(g: Gesture) -> (Pose, u64, bool, bool) {
    match g {
        Gesture::SitAtAnchor => (Pose::Sit, 6000, true, false),
        Gesture::LookAtRef => (Pose::LookAt, 4000, true, true),
        Gesture::GuardTask => (Pose::GuardFailure, 8000, true, true),
        Gesture::Stretch => (Pose::Stretch, 1500, true, false),
        Gesture::Peek => (Pose::Peek, 700, true, false),
        // Stepping aside for the user is not itself cancelled by typing.
        Gesture::Retreat => (Pose::Retreat, 3000, false, false),
        Gesture::CelebrateBriefly => (Pose::CelebrateBriefly, 1200, true, true),
        Gesture::Rest => (Pose::CurlUp, 10000, true, true),
        Gesture::Dance | Gesture::Wave | Gesture::Bow | Gesture::Hop | Gesture::Cheer => {
            (Pose::Sit, 2000, true, true)
        }
    }
}

pub fn compile(gesture: Gesture, target_ref: Option<&str>, now_ms: u64) -> Plan {
    let (pose, duration, end_on_input, end_on_work_change) = shape(gesture);
    Plan {
        gesture,
        target_ref: target_ref.map(str::to_owned),
        action: gesture.play_action(),
        directed: Directed {
            pose,
            until: now_ms.saturating_add(duration),
            end_on_input,
            end_on_work_change,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_gesture_is_bounded_and_maps_to_an_existing_pose() {
        for g in Gesture::ALL {
            let p = compile(g, Some("task:x"), 100);
            assert!(
                p.directed.until > 100 && p.directed.until <= 100 + 10000,
                "{g:?}"
            );
            assert!(!matches!(
                p.directed.pose,
                Pose::Walk | Pose::Speak | Pose::Listen
            ));
        }
        assert_eq!(
            compile(Gesture::Rest, None, u64::MAX).directed.until,
            u64::MAX
        );
    }

    #[test]
    fn current_request_matches_one_bounded_action_and_respects_refusals() {
        for (text, action) in [
            ("Eva，给我跳个舞", PlayAction::Dance),
            ("来段舞", PlayAction::Dance),
            ("我想看你跳一小段舞，来吧。", PlayAction::Dance),
            ("先跳一支舞，然后朝我挥挥手。", PlayAction::Dance),
            ("我特别想看你跳舞", PlayAction::Dance),
            ("Please DANCE for me.", PlayAction::Dance),
            ("小家伙，扭两下给我看看。", PlayAction::Dance),
            ("Let us see a quick jig, Eva.", PlayAction::Dance),
            ("挥挥手", PlayAction::Wave),
            ("招个手打个招呼", PlayAction::Wave),
            ("向我挥一下手好吗？", PlayAction::Wave),
            ("朝我挥一下你的小手吧。", PlayAction::Wave),
            ("小家伙，摆摆手说声嗨。", PlayAction::Wave),
            ("Eva，挥个手。", PlayAction::Wave),
            ("Wave hello", PlayAction::Wave),
            ("请鞠一躬", PlayAction::Bow),
            ("请面向我鞠一个躬。", PlayAction::Bow),
            ("小家伙，行个礼吧。", PlayAction::Bow),
            ("take a bow", PlayAction::Bow),
            ("蹦跶一下", PlayAction::Hop),
            ("来个小蹦跳给我看。", PlayAction::Hop),
            ("Do a quick little bounce for me.", PlayAction::Hop),
            ("jump once", PlayAction::Hop),
            ("加油，欢呼一下", PlayAction::Cheer),
            ("小家伙，喝彩一下让我振作。", PlayAction::Cheer),
            ("Show me a quick celebration.", PlayAction::Cheer),
            ("please cheer", PlayAction::Cheer),
        ] {
            assert_eq!(requested_action(text), Some(action), "{text}");
        }
        assert_eq!(requested_action("先挥手再跳舞"), Some(PlayAction::Wave));
        for text in [
            "你好",
            "rainbow waveform workshop cheerful dancer",
            "不要跳舞",
            "别跳一支舞，只回答我。",
            "不用挥一下你的小手。",
            "别招手",
            "别摆摆手",
            "别行个礼",
            "不喝彩",
            "do not dance",
            "Don’t do a little dance.",
            "Tell me what a quick jig means, without doing it.",
            "stop hopping",
        ] {
            assert_eq!(requested_action(text), None, "{text}");
        }
        let plan = compile(Gesture::Dance, None, 100);
        assert_eq!(plan.action, Some(PlayAction::Dance));
        assert_eq!(plan.target_ref, None);
        assert_eq!(
            compile(Gesture::GuardTask, Some("task:x"), 100).action,
            None
        );
    }
}
