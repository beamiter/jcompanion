//! Semantic gesture -> local behaviour. The model picks "guard this task" or
//! "sit quietly"; frames, timing and end conditions are decided here and played
//! by the local scheduler, never by the model.
use crate::decision::Gesture;
use companion_core::behavior::{Directed, Pose};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub gesture: Gesture,
    pub target_ref: Option<String>,
    pub directed: Directed,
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
    }
}

pub fn compile(gesture: Gesture, target_ref: Option<&str>, now_ms: u64) -> Plan {
    let (pose, duration, end_on_input, end_on_work_change) = shape(gesture);
    Plan {
        gesture,
        target_ref: target_ref.map(str::to_owned),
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
}
