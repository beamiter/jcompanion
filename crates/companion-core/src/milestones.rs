//! Bounded progress for one coordinator run. Callers pass only identities from
//! accepted task facts; replying to a question never earns progress.
use std::collections::BTreeSet;

const MAX_SUCCESSES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Milestone {
    FirstSuccess,
    FiveSuccesses,
    TwentySuccesses,
}

impl Milestone {
    pub fn text(self) -> &'static str {
        match self {
            Self::FirstSuccess => "第一颗星：Eva 见证了本轮第一次成功。",
            Self::FiveSuccesses => "默契渐长：Eva 已见证本轮 5 次成功。",
            Self::TwentySuccesses => "可靠搭档：Eva 已见证本轮 20 次成功。",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Milestones {
    successes: BTreeSet<String>,
    pending: Vec<(String, Milestone)>,
}

impl Milestones {
    /// Keeps the bounded identities for this entire run. At capacity, new
    /// facts earn no further progress; old facts can never be replayed as new.
    pub fn observe_success(&mut self, identity: &str) -> bool {
        if identity.is_empty() || identity.len() > 512 || self.successes.len() >= MAX_SUCCESSES {
            return false;
        }
        if !self.successes.insert(identity.to_owned()) {
            return false;
        }
        let milestone = match self.successes.len() {
            1 => Some(Milestone::FirstSuccess),
            5 => Some(Milestone::FiveSuccesses),
            20 => Some(Milestone::TwentySuccesses),
            _ => None,
        };
        if let Some(milestone) = milestone {
            self.pending.push((identity.to_owned(), milestone));
        }
        true
    }

    pub fn success_count(&self) -> usize {
        self.successes.len()
    }

    pub fn take_milestone(&mut self) -> Option<Milestone> {
        (!self.pending.is_empty()).then(|| self.pending.remove(0).1)
    }

    /// A deferred award belongs to the exact fact that earned it. Focus on
    /// another task cannot consume or relabel the award.
    pub fn take_milestone_for(&mut self, identity: &str) -> Option<Milestone> {
        let position = self
            .pending
            .iter()
            .position(|(source, _)| source == identity)?;
        Some(self.pending.remove(position).1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_successes_unlock_once_and_replay_never_earns_progress() {
        let mut progress = Milestones::default();
        for count in 1..=20 {
            let identity = format!("host:task-{count}:3");
            assert!(progress.observe_success(&identity));
            assert!(!progress.observe_success(&identity));
            assert_eq!(progress.success_count(), count);
            let expected = match count {
                1 => Some(Milestone::FirstSuccess),
                5 => Some(Milestone::FiveSuccesses),
                20 => Some(Milestone::TwentySuccesses),
                _ => None,
            };
            assert_eq!(progress.take_milestone(), expected);
            assert_eq!(progress.take_milestone(), None);
        }
        assert!(progress.observe_success("host:task-20:4"));
    }

    #[test]
    fn capacity_keeps_earlier_identity_deduplication() {
        let mut progress = Milestones::default();
        for count in 0..MAX_SUCCESSES {
            assert!(progress.observe_success(&format!("host:task-{count}:1")));
        }
        assert!(!progress.observe_success("host:new:1"));
        assert!(!progress.observe_success("host:task-0:1"));
        assert_eq!(progress.success_count(), MAX_SUCCESSES);
    }

    #[test]
    fn deferred_awards_keep_their_exact_source_until_that_source_can_show_them() {
        let mut progress = Milestones::default();
        for count in 1..=5 {
            progress.observe_success(&format!("host:task-{count}:3"));
        }
        assert_eq!(progress.take_milestone_for("host:other:3"), None);
        assert_eq!(
            progress.take_milestone_for("host:task-5:3"),
            Some(Milestone::FiveSuccesses)
        );
        assert_eq!(
            progress.take_milestone_for("host:task-1:3"),
            Some(Milestone::FirstSuccess)
        );
        assert_eq!(progress.take_milestone_for("host:task-1:3"), None);
    }
}
