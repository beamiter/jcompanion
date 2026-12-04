//! Whether a new fact deserves a cognitive turn (design section 11).
//!
//! Hard filters run first: authorization, desktop, budget, novelty, repetition,
//! rate and concurrency. Only then is the value scored, and the score only ranks
//! what already passed; it is never a permission. With no new fact the answer
//! is always "skip", so an idle desktop costs zero requests.
use crate::budget;
use crate::world::Observed;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

pub const HOUR_MS: u64 = 3_600_000;
pub const TYPING_QUIET_MS: u64 = 3000;
pub const BUSY_RETRY_MS: u64 = 5000;
pub const CAUSE_COOLDOWN_MS: u64 = 30 * 60 * 1000;
/// A dismissed notice keeps its cause quiet this long.
pub const DISMISSED_QUIET_MS: u64 = 4 * HOUR_MS;
pub const MAX_CAUSES: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proactivity {
    /// Cognition only when the user asks.
    #[default]
    Quiet,
    /// Short judgement on important changes of authorized tasks.
    Companion,
    Assistant,
    Agent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    TaskFailed,
    AgentProgressIdle,
    ValidationFailed,
    ProjectDependencyConflict,
    TerminalHostExit,
    TaskNeedsReview,
    TaskSucceeded,
    TaskRunning,
    TaskUnknown,
    GoalExpired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conditions {
    pub now_ms: u64,
    pub proactivity: Proactivity,
    /// Desktop unlocked and its state known.
    pub desktop_usable: bool,
    pub voice_active: bool,
    pub inflight: bool,
    pub budget: budget::State,
    /// Last observed user input on the body's host.
    pub last_input_ms: Option<u64>,
    pub focus_mode: bool,
    /// The fact concerns the current context or a task the user is waiting on.
    pub relevant: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    NoNewFact,
    Quiet,
    DesktopUnavailable,
    Budget,
    NotRelevant,
    Repeated,
    RateLimited,
    LowValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Skip(Skip),
    /// Try again no earlier than this time if the fact is still current.
    Defer {
        until_ms: u64,
    },
    Cognize {
        score: i32,
    },
}

#[derive(Clone, Debug)]
pub struct Limiter {
    pub per_hour: usize,
    recent: VecDeque<u64>,
    causes: HashMap<String, u64>,
    quiet_until: HashMap<String, u64>,
}
impl Default for Limiter {
    fn default() -> Self {
        Self {
            per_hour: 2,
            recent: VecDeque::new(),
            causes: HashMap::new(),
            quiet_until: HashMap::new(),
        }
    }
}

fn value(t: Trigger, c: &Conditions) -> i32 {
    let (novelty, help) = match t {
        Trigger::TaskFailed | Trigger::ValidationFailed | Trigger::TerminalHostExit => (3, 2),
        Trigger::TaskNeedsReview
        | Trigger::AgentProgressIdle
        | Trigger::ProjectDependencyConflict => (3, 2),
        Trigger::TaskSucceeded => (2, 0),
        Trigger::GoalExpired => (2, 1),
        Trigger::TaskRunning | Trigger::TaskUnknown => (0, 0),
    };
    let relevance = if c.relevant { 3 } else { 1 };
    let interruption = if c.focus_mode { 3 } else { 0 };
    let uncertainty = if t == Trigger::TaskUnknown { 2 } else { 0 };
    let cost = 3;
    relevance + novelty + help - interruption - uncertainty - cost
}

impl Limiter {
    pub fn evaluate(&self, t: Trigger, cause: &str, observed: Observed, c: &Conditions) -> Wake {
        if observed != Observed::New {
            return Wake::Skip(Skip::NoNewFact);
        }
        if c.proactivity == Proactivity::Quiet {
            return Wake::Skip(Skip::Quiet);
        }
        if !c.desktop_usable {
            return Wake::Skip(Skip::DesktopUnavailable);
        }
        if c.budget != budget::State::Normal {
            return Wake::Skip(Skip::Budget);
        }
        if !c.relevant {
            return Wake::Skip(Skip::NotRelevant);
        }
        if self
            .causes
            .get(cause)
            .is_some_and(|t| c.now_ms.saturating_sub(*t) < CAUSE_COOLDOWN_MS)
            || self.quiet_until.get(cause).is_some_and(|t| c.now_ms < *t)
        {
            return Wake::Skip(Skip::Repeated);
        }
        let in_hour = self
            .recent
            .iter()
            .filter(|t| c.now_ms.saturating_sub(**t) < HOUR_MS)
            .count();
        if in_hour >= self.per_hour {
            return Wake::Skip(Skip::RateLimited);
        }
        let score = value(t, c);
        if score <= 0 {
            return Wake::Skip(Skip::LowValue);
        }
        if c.inflight || c.voice_active {
            return Wake::Defer {
                until_ms: c.now_ms.saturating_add(BUSY_RETRY_MS),
            };
        }
        if let Some(last) = c.last_input_ms {
            let quiet_at = last.saturating_add(TYPING_QUIET_MS);
            if c.now_ms < quiet_at {
                return Wake::Defer { until_ms: quiet_at };
            }
        }
        Wake::Cognize { score }
    }

    /// The user closed a notice for this cause: keep that cause quiet longer.
    pub fn dismissed(&mut self, cause: &str, now_ms: u64) {
        if self.quiet_until.len() >= MAX_CAUSES {
            self.quiet_until.retain(|_, t| now_ms < *t);
        }
        if self.quiet_until.len() < MAX_CAUSES {
            self.quiet_until
                .insert(cause.into(), now_ms.saturating_add(DISMISSED_QUIET_MS));
        }
    }

    /// Record only once a turn was actually dispatched.
    pub fn dispatched(&mut self, cause: &str, now_ms: u64) {
        while self
            .recent
            .front()
            .is_some_and(|t| now_ms.saturating_sub(*t) >= HOUR_MS)
        {
            self.recent.pop_front();
        }
        self.recent.push_back(now_ms);
        if self.causes.len() >= MAX_CAUSES {
            self.causes
                .retain(|_, t| now_ms.saturating_sub(*t) < CAUSE_COOLDOWN_MS);
        }
        if self.causes.len() < MAX_CAUSES {
            self.causes.insert(cause.into(), now_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(now: u64) -> Conditions {
        Conditions {
            now_ms: now,
            proactivity: Proactivity::Companion,
            desktop_usable: true,
            voice_active: false,
            inflight: false,
            budget: budget::State::Normal,
            last_input_ms: None,
            focus_mode: false,
            relevant: true,
        }
    }

    /// A03: eight idle hours with no new fact never wake cognition.
    #[test]
    fn no_new_fact_never_wakes() {
        let l = Limiter::default();
        let mut wakes = 0;
        for minute in 0..(8 * 60) {
            let now = minute * 60_000;
            for observed in [Observed::Duplicate, Observed::Stale, Observed::Full] {
                if matches!(
                    l.evaluate(Trigger::TaskFailed, "task:b:failed", observed, &ok(now)),
                    Wake::Cognize { .. }
                ) {
                    wakes += 1;
                }
            }
        }
        assert_eq!(wakes, 0);
    }

    #[test]
    fn hard_filters_precede_scoring() {
        let l = Limiter::default();
        let e = |c: Conditions| l.evaluate(Trigger::TaskFailed, "c", Observed::New, &c);
        assert_eq!(
            e(Conditions {
                proactivity: Proactivity::Quiet,
                ..ok(0)
            }),
            Wake::Skip(Skip::Quiet)
        );
        assert_eq!(
            e(Conditions {
                desktop_usable: false,
                ..ok(0)
            }),
            Wake::Skip(Skip::DesktopUnavailable)
        );
        assert_eq!(
            e(Conditions {
                budget: budget::State::BackgroundPaused,
                ..ok(0)
            }),
            Wake::Skip(Skip::Budget)
        );
        assert_eq!(
            e(Conditions {
                relevant: false,
                ..ok(0)
            }),
            Wake::Skip(Skip::NotRelevant)
        );
        assert!(matches!(e(ok(0)), Wake::Cognize { .. }));
        assert_eq!(
            l.evaluate(Trigger::TaskRunning, "c", Observed::New, &ok(0)),
            Wake::Skip(Skip::LowValue)
        );
    }

    #[test]
    fn typing_and_inflight_defer_instead_of_interrupting() {
        let l = Limiter::default();
        let c = Conditions {
            last_input_ms: Some(10_000),
            ..ok(11_000)
        };
        assert_eq!(
            l.evaluate(Trigger::TaskFailed, "c", Observed::New, &c),
            Wake::Defer { until_ms: 13_000 }
        );
        let c = Conditions {
            inflight: true,
            ..ok(20_000)
        };
        assert_eq!(
            l.evaluate(Trigger::TaskFailed, "c", Observed::New, &c),
            Wake::Defer { until_ms: 25_000 }
        );
        // Focus mode lowers value: a success no longer interrupts.
        let c = Conditions {
            focus_mode: true,
            ..ok(0)
        };
        assert_eq!(
            l.evaluate(Trigger::TaskSucceeded, "c", Observed::New, &c),
            Wake::Skip(Skip::LowValue)
        );
        assert!(matches!(
            l.evaluate(Trigger::TaskFailed, "c", Observed::New, &c),
            Wake::Cognize { .. }
        ));
    }

    #[test]
    fn dismissal_quiets_that_cause_only() {
        let mut l = Limiter::default();
        l.dismissed("task:a:failed", 0);
        let later = CAUSE_COOLDOWN_MS + 1;
        assert_eq!(
            l.evaluate(
                Trigger::TaskFailed,
                "task:a:failed",
                Observed::New,
                &ok(later)
            ),
            Wake::Skip(Skip::Repeated)
        );
        assert!(matches!(
            l.evaluate(
                Trigger::TaskFailed,
                "task:b:failed",
                Observed::New,
                &ok(later)
            ),
            Wake::Cognize { .. }
        ));
        assert!(matches!(
            l.evaluate(
                Trigger::TaskFailed,
                "task:a:failed",
                Observed::New,
                &ok(DISMISSED_QUIET_MS)
            ),
            Wake::Cognize { .. }
        ));
    }

    #[test]
    fn two_per_hour_and_same_cause_aggregated() {
        let mut l = Limiter::default();
        l.dispatched("task:a:failed", 0);
        assert_eq!(
            l.evaluate(
                Trigger::TaskFailed,
                "task:a:failed",
                Observed::New,
                &ok(60_000)
            ),
            Wake::Skip(Skip::Repeated)
        );
        l.dispatched("task:b:failed", 60_000);
        assert_eq!(
            l.evaluate(
                Trigger::TaskFailed,
                "task:c:failed",
                Observed::New,
                &ok(120_000)
            ),
            Wake::Skip(Skip::RateLimited)
        );
        assert!(matches!(
            l.evaluate(
                Trigger::TaskFailed,
                "task:c:failed",
                Observed::New,
                &ok(HOUR_MS + 1)
            ),
            Wake::Cognize { .. }
        ));
        assert!(matches!(
            l.evaluate(
                Trigger::TaskFailed,
                "task:a:failed",
                Observed::New,
                &ok(CAUSE_COOLDOWN_MS + HOUR_MS)
            ),
            Wake::Cognize { .. }
        ));
    }
}
