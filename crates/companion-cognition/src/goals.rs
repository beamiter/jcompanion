//! User-approved goals (design sections 08, 11, 15).
//!
//! A goal lets Eva notice and tell; it never authorizes execution. "Watch this
//! build" means: the next terminal status of this task, at or after the run it
//! was created for, is reported once. The daemon persists the book; goals
//! survive restarts and are evaluated on receipts from any host that owns the
//! task. A model can only propose a goal; creation needs the user.
use crate::world::TaskEvent;
use companion_protocol::TaskStatus;
use serde::{Deserialize, Serialize};

pub const SCHEMA: u32 = 1;
pub const MAX_ACTIVE: usize = 32;
pub const MAX_CLOSED: usize = 64;
pub const DEFAULT_TTL_MS: u64 = 24 * 3_600_000;
pub const MAX_TTL_MS: u64 = 7 * 24 * 3_600_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Fulfilled,
    Expired,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Origin {
    /// The user pressed "watch this task".
    Explicit,
    /// The user approved Eva's exact proposal from this decision.
    ApprovedSuggestion { decision_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub revision: u64,
    pub status: TaskStatus,
    pub observed_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Goal {
    pub goal_id: String,
    pub task_id: String,
    pub project_id: Option<String>,
    /// Only receipts at or after this revision count ("this run").
    pub baseline_revision: u64,
    pub notify_on: Vec<TaskStatus>,
    /// Unix epoch milliseconds.
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub origin: Origin,
    pub status: Status,
    pub outcome: Option<Outcome>,
    /// The fulfilment notice reached a host that showed it.
    pub delivered: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalError {
    Invalid,
    Duplicate,
    Full,
}
impl GoalError {
    pub fn as_str(self) -> &'static str {
        match self {
            GoalError::Invalid => "goal_invalid",
            GoalError::Duplicate => "goal_already_active",
            GoalError::Full => "goal_limit",
        }
    }
}

fn ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
}

fn terminal(s: TaskStatus) -> bool {
    matches!(
        s,
        TaskStatus::Failed | TaskStatus::Succeeded | TaskStatus::NeedsReview
    )
}

/// The default: tell when it fails, needs review, or succeeds.
pub fn default_notify_on() -> Vec<TaskStatus> {
    vec![
        TaskStatus::Failed,
        TaskStatus::NeedsReview,
        TaskStatus::Succeeded,
    ]
}

/// Which run a new goal is for: the current one while it is still going, else
/// the next one. Without any fact yet, any run counts.
pub fn baseline_for(latest: Option<(u64, TaskStatus)>) -> u64 {
    match latest {
        None => 0,
        Some((rev, s)) if terminal(s) => rev.saturating_add(1),
        Some((rev, _)) => rev,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalBook {
    pub schema: u32,
    pub next: u64,
    pub goals: Vec<Goal>,
}

pub struct NewGoal<'a> {
    pub task_id: &'a str,
    pub project_id: Option<&'a str>,
    pub baseline_revision: u64,
    pub notify_on: Vec<TaskStatus>,
    pub now_ms: u64,
    pub ttl_ms: u64,
    pub origin: Origin,
}

impl GoalBook {
    pub fn new() -> Self {
        Self {
            schema: SCHEMA,
            next: 0,
            goals: Vec::new(),
        }
    }

    /// Structural check for a loaded book; anything off fails closed.
    pub fn valid(&self) -> bool {
        self.schema == SCHEMA
            && self.goals.len() <= MAX_ACTIVE + MAX_CLOSED
            && self.goals.iter().all(|g| {
                ident(&g.goal_id)
                    && ident(&g.task_id)
                    && g.project_id.as_deref().is_none_or(ident)
                    && !g.notify_on.is_empty()
                    && g.notify_on.len() <= 3
                    && g.notify_on.iter().all(|s| terminal(*s))
                    && g.expires_at_ms > g.created_at_ms
                    && match &g.origin {
                        Origin::Explicit => true,
                        Origin::ApprovedSuggestion { decision_id } => ident(decision_id),
                    }
                    && (g.status == Status::Fulfilled) == g.outcome.is_some()
            })
            && self.active().count() <= MAX_ACTIVE
    }

    pub fn active(&self) -> impl Iterator<Item = &Goal> {
        self.goals.iter().filter(|g| g.status == Status::Active)
    }

    pub fn get(&self, goal_id: &str) -> Option<&Goal> {
        self.goals.iter().find(|g| g.goal_id == goal_id)
    }

    pub fn create(&mut self, n: NewGoal<'_>) -> Result<&Goal, GoalError> {
        if !ident(n.task_id)
            || n.project_id.is_some_and(|p| !ident(p))
            || n.notify_on.is_empty()
            || n.notify_on.len() > 3
            || !n.notify_on.iter().all(|s| terminal(*s))
            || n.ttl_ms == 0
            || n.ttl_ms > MAX_TTL_MS
        {
            return Err(GoalError::Invalid);
        }
        if self.active().any(|g| g.task_id == n.task_id) {
            return Err(GoalError::Duplicate);
        }
        if self.active().count() >= MAX_ACTIVE {
            return Err(GoalError::Full);
        }
        self.compact();
        self.next = self.next.saturating_add(1);
        let mut notify_on = n.notify_on;
        notify_on.dedup();
        self.goals.push(Goal {
            goal_id: format!("goal-{}", self.next),
            task_id: n.task_id.into(),
            project_id: n.project_id.map(str::to_owned),
            baseline_revision: n.baseline_revision,
            notify_on,
            created_at_ms: n.now_ms,
            expires_at_ms: n.now_ms.saturating_add(n.ttl_ms),
            origin: n.origin,
            status: Status::Active,
            outcome: None,
            delivered: false,
        });
        Ok(self.goals.last().expect("just pushed"))
    }

    /// A new receipt: returns the goals it fulfilled. Older runs, other
    /// statuses and a different registered project do not count.
    pub fn observe(&mut self, e: &TaskEvent) -> Vec<String> {
        let mut done = Vec::new();
        for g in self.goals.iter_mut().filter(|g| g.status == Status::Active) {
            let project_ok = match (&g.project_id, &e.project_id) {
                (Some(a), Some(b)) => a == b,
                (Some(_), None) => false,
                (None, _) => true,
            };
            if g.task_id == e.task_id
                && project_ok
                && e.revision >= g.baseline_revision
                && g.notify_on.contains(&e.status)
                && e.observed_at_ms < g.expires_at_ms
            {
                g.status = Status::Fulfilled;
                g.outcome = Some(Outcome {
                    revision: e.revision,
                    status: e.status,
                    observed_at_ms: e.observed_at_ms,
                });
                done.push(g.goal_id.clone());
            }
        }
        done
    }

    pub fn expire(&mut self, now_ms: u64) -> Vec<String> {
        let mut gone = Vec::new();
        for g in self.goals.iter_mut().filter(|g| g.status == Status::Active) {
            if now_ms >= g.expires_at_ms {
                g.status = Status::Expired;
                gone.push(g.goal_id.clone());
            }
        }
        gone
    }

    pub fn cancel(&mut self, goal_id: &str) -> bool {
        match self
            .goals
            .iter_mut()
            .find(|g| g.goal_id == goal_id && g.status == Status::Active)
        {
            Some(g) => {
                g.status = Status::Cancelled;
                true
            }
            None => false,
        }
    }

    /// Fulfilled goals whose notice has not been shown yet.
    pub fn undelivered(&self) -> impl Iterator<Item = &Goal> {
        self.goals
            .iter()
            .filter(|g| g.status == Status::Fulfilled && !g.delivered)
    }

    pub fn mark_delivered(&mut self, goal_id: &str) -> bool {
        match self
            .goals
            .iter_mut()
            .find(|g| g.goal_id == goal_id && g.status == Status::Fulfilled)
        {
            Some(g) if !g.delivered => {
                g.delivered = true;
                true
            }
            _ => false,
        }
    }

    /// Keep every active goal and the newest closed ones.
    fn compact(&mut self) {
        let closed = self
            .goals
            .iter()
            .filter(|g| g.status != Status::Active)
            .count();
        let mut drop = closed.saturating_sub(MAX_CLOSED - 1);
        self.goals.retain(|g| {
            if drop > 0 && g.status != Status::Active {
                drop -= 1;
                false
            } else {
                true
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal<'a>(task: &'a str, baseline: u64, now: u64) -> NewGoal<'a> {
        NewGoal {
            task_id: task,
            project_id: Some("alpha"),
            baseline_revision: baseline,
            notify_on: default_notify_on(),
            now_ms: now,
            ttl_ms: DEFAULT_TTL_MS,
            origin: Origin::Explicit,
        }
    }
    fn ev(task: &str, project: Option<&str>, rev: u64, status: TaskStatus, at: u64) -> TaskEvent {
        TaskEvent {
            task_id: task.into(),
            host_id: "ember".into(),
            project_id: project.map(str::to_owned),
            revision: rev,
            status,
            observed_at_ms: at,
        }
    }

    #[test]
    fn baseline_is_this_run_while_running_else_the_next() {
        assert_eq!(baseline_for(None), 0);
        assert_eq!(baseline_for(Some((4, TaskStatus::Running))), 4);
        assert_eq!(baseline_for(Some((4, TaskStatus::Failed))), 5);
        assert_eq!(baseline_for(Some((4, TaskStatus::Succeeded))), 5);
    }

    #[test]
    fn only_this_run_terminal_status_of_this_task_fulfils_once() {
        let mut b = GoalBook::new();
        let id = b.create(goal("build", 4, 1000)).unwrap().goal_id.clone();
        assert!(b
            .observe(&ev("build", Some("alpha"), 3, TaskStatus::Failed, 2000))
            .is_empty());
        assert!(b
            .observe(&ev("build", Some("alpha"), 4, TaskStatus::Running, 2000))
            .is_empty());
        assert!(b
            .observe(&ev("lint", Some("alpha"), 4, TaskStatus::Failed, 2000))
            .is_empty());
        assert!(b
            .observe(&ev("build", Some("beta"), 4, TaskStatus::Failed, 2000))
            .is_empty());
        // A receipt from any host that holds the task counts.
        assert_eq!(
            b.observe(&ev("build", Some("alpha"), 4, TaskStatus::Failed, 3000)),
            std::slice::from_ref(&id)
        );
        assert!(b
            .observe(&ev("build", Some("alpha"), 5, TaskStatus::Succeeded, 4000))
            .is_empty());
        let g = b.get(&id).unwrap();
        assert_eq!(g.status, Status::Fulfilled);
        assert_eq!(g.outcome.as_ref().unwrap().status, TaskStatus::Failed);
        assert_eq!(b.undelivered().count(), 1);
        assert!(b.mark_delivered(&id));
        assert!(!b.mark_delivered(&id));
        assert_eq!(b.undelivered().count(), 0);
    }

    #[test]
    fn duplicates_limits_expiry_cancel_and_round_trip() {
        let mut b = GoalBook::new();
        b.create(goal("build", 0, 0)).unwrap();
        assert_eq!(
            b.create(goal("build", 0, 0)).unwrap_err(),
            GoalError::Duplicate
        );
        let mut bad = goal("x", 0, 0);
        bad.notify_on = vec![TaskStatus::Running];
        assert_eq!(b.create(bad).unwrap_err(), GoalError::Invalid);
        let mut bad = goal("x", 0, 0);
        bad.ttl_ms = MAX_TTL_MS + 1;
        assert_eq!(b.create(bad).unwrap_err(), GoalError::Invalid);
        for i in 1..MAX_ACTIVE {
            b.create(goal(&format!("t{i}"), 0, 0)).unwrap();
        }
        assert_eq!(
            b.create(goal("one-more", 0, 0)).unwrap_err(),
            GoalError::Full
        );
        assert!(b.cancel("goal-2"));
        assert!(!b.cancel("goal-2"));
        assert_eq!(b.expire(DEFAULT_TTL_MS).len(), MAX_ACTIVE - 1);
        // Expired goals no longer fire.
        assert!(b
            .observe(&ev(
                "build",
                Some("alpha"),
                9,
                TaskStatus::Failed,
                DEFAULT_TTL_MS + 1
            ))
            .is_empty());
        let back: GoalBook = serde_json::from_slice(&serde_json::to_vec(&b).unwrap()).unwrap();
        assert_eq!(back, b);
        assert!(back.valid());
    }

    #[test]
    fn closed_goals_are_compacted_but_active_ones_kept() {
        let mut b = GoalBook::new();
        for i in 0..(MAX_CLOSED + 10) {
            let id = b
                .create(goal(&format!("t{i}"), 0, 0))
                .unwrap()
                .goal_id
                .clone();
            b.cancel(&id);
        }
        b.create(goal("live", 0, 0)).unwrap();
        assert!(b.goals.len() <= MAX_CLOSED + 1);
        assert_eq!(b.active().count(), 1);
        assert!(b.valid());
        let mut broken = b.clone();
        broken.goals[0].status = Status::Fulfilled;
        assert!(!broken.valid(), "fulfilled without an outcome");
    }
}
