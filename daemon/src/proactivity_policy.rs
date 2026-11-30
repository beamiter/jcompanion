//! Temporary restrictions on proactive provider turns. Explicit requests and
//! local goal receipts are handled outside this module.
use companion_protocol::{
    ProactivityAction as Action, ProactivityStatus as Status, ProactivityView,
};
use std::collections::HashMap;

const TWO_HOURS_MS: u64 = 2 * 60 * 60 * 1000;
const MAX_PAUSED_TASKS: usize = 128;

#[derive(Default)]
pub struct Policy {
    focus_until: Option<u64>,
    task_until: HashMap<String, u64>,
}

impl Policy {
    pub fn expire(&mut self, now: u64) -> bool {
        let expired_focus = self.focus_until.is_some_and(|until| until <= now);
        if expired_focus {
            self.focus_until = None;
        }
        let before = self.task_until.len();
        self.task_until.retain(|_, until| *until > now);
        expired_focus || self.task_until.len() != before
    }

    pub fn deadline(&self) -> Option<u64> {
        self.focus_until
            .into_iter()
            .chain(self.task_until.values().copied())
            .min()
    }

    pub fn suppresses(&self, task: &str, now: u64) -> bool {
        self.focus_until.is_some_and(|until| until > now)
            || self.task_until.get(task).is_some_and(|until| *until > now)
    }

    pub fn change(&mut self, action: Action, task: Option<&str>, now: u64) -> (Status, bool) {
        let until = now.saturating_add(TWO_HOURS_MS);
        let changed = match action {
            Action::Inspect => false,
            Action::FocusTwoHours => {
                if self.focus_until.is_some_and(|current| current > now) {
                    false
                } else {
                    self.focus_until = Some(until);
                    true
                }
            }
            Action::EndFocus => self.focus_until.take().is_some(),
            Action::PauseTask => {
                let Some(task) = task else {
                    return (Status::TaskUnavailable, false);
                };
                if self
                    .task_until
                    .get(task)
                    .is_some_and(|current| *current > now)
                {
                    return (Status::Ready, false);
                }
                if self.task_until.len() >= MAX_PAUSED_TASKS {
                    return (Status::LimitReached, false);
                }
                self.task_until.insert(task.into(), until);
                true
            }
            Action::ResumeTask => {
                let Some(task) = task else {
                    return (Status::TaskUnavailable, false);
                };
                self.task_until.remove(task).is_some()
            }
        };
        (Status::Ready, changed)
    }

    pub fn view(&self, task: Option<&str>, now: u64, status: Status) -> ProactivityView {
        let remaining = |until| (until > now).then(|| until - now);
        ProactivityView {
            focus_remaining_ms: self.focus_until.and_then(remaining),
            task_remaining_ms: task
                .and_then(|task| self.task_until.get(task).copied())
                .and_then(remaining),
            task_available: task.is_some(),
            status,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_limits_are_monotonic_and_repeated_actions_do_not_extend_them() {
        let mut policy = Policy::default();
        assert_eq!(
            policy.change(Action::PauseTask, None, 10),
            (Status::TaskUnavailable, false)
        );
        assert_eq!(
            policy.change(Action::PauseTask, Some("a"), 10),
            (Status::Ready, true)
        );
        assert_eq!(
            policy.change(Action::PauseTask, Some("a"), 100),
            (Status::Ready, false)
        );
        assert!(policy.suppresses("a", 100));
        assert!(!policy.suppresses("b", 100));
        assert_eq!(
            policy.change(Action::FocusTwoHours, None, 101),
            (Status::Ready, true)
        );
        assert_eq!(
            policy.change(Action::FocusTwoHours, Some("b"), 102),
            (Status::Ready, false)
        );
        assert!(policy.suppresses("b", 103));
        assert_eq!(policy.deadline(), Some(10 + TWO_HOURS_MS));
        assert!(policy.expire(10 + TWO_HOURS_MS));
        assert_eq!(
            policy
                .view(Some("a"), 10 + TWO_HOURS_MS, Status::Ready)
                .task_remaining_ms,
            None
        );
        assert_eq!(policy.deadline(), Some(101 + TWO_HOURS_MS));
        assert!(policy.expire(101 + TWO_HOURS_MS));
        assert!(!policy.suppresses("a", 101 + TWO_HOURS_MS));
        assert_eq!(policy.deadline(), None);
    }

    #[test]
    fn independent_task_capacity_recovers_as_each_pause_is_resumed() {
        let mut policy = Policy::default();
        for task in 0..MAX_PAUSED_TASKS {
            assert_eq!(
                policy.change(Action::PauseTask, Some(&task.to_string()), 1),
                (Status::Ready, true)
            );
        }
        assert_eq!(
            policy.change(Action::PauseTask, Some("extra"), 2),
            (Status::LimitReached, false)
        );
        assert_eq!(
            policy.change(Action::ResumeTask, Some("0"), 3),
            (Status::Ready, true)
        );
        assert_eq!(
            policy.change(Action::PauseTask, Some("extra"), 4),
            (Status::Ready, true)
        );
    }
}
