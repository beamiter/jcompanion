//! Monotonic milliseconds supplied by caller; resume invalidates deadlines, never catches up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pose {
    Idle,
    Blink,
    LookAt,
    Sit,
    CurlUp,
    Stretch,
    Peek,
    Retreat,
    Walk,
    Listen,
    Speak,
    GuardFailure,
    CelebrateBriefly,
}
impl Pose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Blink => "blink",
            Self::LookAt => "look_at",
            Self::Sit => "sit",
            Self::CurlUp => "curl_up",
            Self::Stretch => "stretch",
            Self::Peek => "peek",
            Self::Retreat => "retreat",
            Self::Walk => "walk",
            Self::Listen => "listen",
            Self::Speak => "speak",
            Self::GuardFailure => "guard_failure",
            Self::CelebrateBriefly => "celebrate_briefly",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Full,
    Calm,
    Static,
}

/// Explicit playful gestures rendered as short timelines of existing poses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayAction {
    Dance,
    Wave,
    Bow,
    Hop,
    Cheer,
}

impl PlayAction {
    fn poses(self) -> &'static [Pose] {
        use Pose::*;
        match self {
            Self::Dance => &[
                Sit,
                Walk,
                Stretch,
                Walk,
                Peek,
                Walk,
                Stretch,
                CelebrateBriefly,
                Walk,
                Sit,
            ],
            Self::Wave => &[LookAt, Peek, LookAt, Peek, Blink, Sit],
            Self::Bow => &[Sit, CurlUp, CurlUp, Stretch, Sit],
            Self::Hop => &[Sit, Stretch, CelebrateBriefly, Stretch, Sit],
            Self::Cheer => &[
                LookAt,
                CelebrateBriefly,
                Stretch,
                CelebrateBriefly,
                Stretch,
                Blink,
                Sit,
            ],
        }
    }
}

const PLAY_STEP_MS: u64 = 200;
const PLAY_WAIT_MS: u64 = 20_000;

#[derive(Clone, Debug)]
struct PlayingAction {
    action: PlayAction,
    requested: u64,
    started: Option<u64>,
}

impl PlayingAction {
    fn pose_at(&self, now: u64) -> Option<Pose> {
        let step = now.checked_sub(self.started?)? / PLAY_STEP_MS;
        self.action
            .poses()
            .get(usize::try_from(step).ok()?)
            .copied()
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Work {
    #[default]
    Unknown,
    Running,
    NeedsReview,
    Succeeded,
    Failed,
}
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub locked: bool,
    pub hidden: bool,
    pub input: bool,
    pub selecting: bool,
    pub listening: bool,
    pub playing: bool,
    pub text_output: bool,
    pub work: Work,
    pub work_event: Option<String>,
    pub quiet: bool,
    pub idle_since: u64,
    /// The resident host animates neutral Calm idle locally.
    /// Explicit actions, observed work and other poses keep their own policy.
    pub local_calm_idle: bool,
}
/// A bounded behaviour chosen by validated cognition and executed locally.
/// It never outranks input avoidance, review attention, listening or speech,
/// and it ends at its deadline, on lock/hide, on body movement, and (when
/// asked) on user input or a change of the observed work fact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Directed {
    pub pose: Pose,
    pub until: u64,
    pub end_on_input: bool,
    pub end_on_work_change: bool,
}
#[derive(Clone, Debug)]
pub struct Scheduler {
    seed: u64,
    pub pose: Pose,
    next: u64,
    last_now: u64,
    work: Work,
    work_event: Option<String>,
    celebrate_until: u64,
    movement: Option<u64>,
    peek_until: u64,
    directed: Option<Directed>,
    play: Option<PlayingAction>,
    milestones: crate::milestones::Milestones,
}
impl Scheduler {
    pub fn new(seed: u64) -> Self {
        Self {
            seed: seed.max(1),
            pose: Pose::Idle,
            next: 0,
            last_now: 0,
            work: Work::Unknown,
            work_event: None,
            celebrate_until: 0,
            movement: None,
            peek_until: 0,
            directed: None,
            play: None,
            milestones: crate::milestones::Milestones::default(),
        }
    }
    pub fn direct(&mut self, d: Directed) {
        self.play = None;
        self.directed = Some(d);
    }
    /// Start one bounded action. Another action or validated direction replaces it.
    pub fn play_action(&mut self, action: PlayAction, now_ms: u64) {
        if now_ms < self.last_now || now_ms.saturating_sub(self.last_now) > 10000 {
            self.resume(now_ms);
        }
        self.directed = None;
        self.play = Some(PlayingAction {
            action,
            requested: now_ms,
            started: Some(now_ms),
        });
        self.next = now_ms
            .saturating_add(action.poses().len() as u64 * PLAY_STEP_MS)
            .saturating_add(1000);
    }
    /// Queue the explicit action while a native host is obscuring the body
    /// for input. The animation clock starts only once the host is ready.
    pub fn play_action_after_input(&mut self, action: PlayAction, now_ms: u64) {
        self.play_action(action, now_ms);
        if let Some(play) = &mut self.play {
            play.started = None;
        }
    }
    pub fn directed(&self) -> Option<&Directed> {
        self.directed.as_ref()
    }
    pub fn take_milestone(&mut self) -> Option<crate::milestones::Milestone> {
        self.milestones.take_milestone()
    }
    pub fn take_milestone_for(&mut self, identity: &str) -> Option<crate::milestones::Milestone> {
        self.milestones.take_milestone_for(identity)
    }
    pub fn success_count(&self) -> usize {
        self.milestones.success_count()
    }
    pub fn transfer_started(&mut self, now: u64) {
        self.movement = Some(now);
        self.directed = None;
        self.play = None;
    }
    pub fn content_entered_view(&mut self, now: u64) {
        self.peek_until = now.saturating_add(700);
    }
    pub fn resume(&mut self, now: u64) {
        self.movement = None;
        self.peek_until = 0;
        self.next = now.saturating_add(5000);
        self.last_now = now;
        self.celebrate_until = 0;
        self.directed = None;
        self.play = None;
        self.pose = Pose::Idle;
    }
    pub fn tick(&mut self, now: u64, f: &Facts, m: Motion) -> Option<Pose> {
        self.tick_with_work(now, f, m).0
    }

    /// Identify the branch that actually chose the pose. A directed glance
    /// or a playful cheer must not acquire credit for a concurrent task.
    pub fn tick_with_work(
        &mut self,
        now: u64,
        f: &Facts,
        m: Motion,
    ) -> (Option<Pose>, Option<Work>) {
        if now < self.last_now || now.saturating_sub(self.last_now) > 10000 {
            self.resume(now)
        }
        self.last_now = now;
        if f.work != self.work || f.work_event != self.work_event {
            self.work_event = f.work_event.clone();
            self.work = f.work;
            if f.work == Work::Succeeded {
                let first_observation = f
                    .work_event
                    .as_deref()
                    .is_none_or(|identity| self.milestones.observe_success(identity));
                self.celebrate_until = if first_observation {
                    now.saturating_add(1200)
                } else {
                    0
                };
            }
            if self.directed.as_ref().is_some_and(|d| d.end_on_work_change) {
                self.directed = None;
            }
        }
        if self.directed.as_ref().is_some_and(|d| now >= d.until) {
            self.directed = None;
        }
        if m == Motion::Static
            || f.selecting
            || self.play.as_ref().is_some_and(|play| {
                if play.started.is_some() {
                    f.input || play.pose_at(now).is_none()
                } else {
                    now.saturating_sub(play.requested) >= PLAY_WAIT_MS
                }
            })
        {
            self.play = None;
        }
        if f.locked || f.hidden {
            self.directed = None;
            self.play = None;
            return (None, None);
        }
        if (f.input || f.selecting) && self.directed.as_ref().is_some_and(|d| d.end_on_input) {
            self.directed = None;
        }
        if !f.input && f.work != Work::NeedsReview && !f.listening && !f.playing && !f.text_output {
            if let Some(play) = self.play.as_mut().filter(|play| play.started.is_none()) {
                play.started = Some(now);
                self.next = now
                    .saturating_add(play.action.poses().len() as u64 * PLAY_STEP_MS)
                    .saturating_add(1000);
            }
        }
        let mut source = None;
        let p = if f.input || f.selecting {
            Pose::Retreat
        } else if f.work == Work::NeedsReview {
            source = Some(f.work);
            Pose::LookAt
        } else if f.listening {
            Pose::Listen
        } else if f.playing || f.text_output {
            Pose::Speak
        } else if let Some(pose) = self.play.as_ref().and_then(|play| play.pose_at(now)) {
            pose
        } else if let Some(d) = &self.directed {
            d.pose
        } else if f.work == Work::Failed {
            source = Some(f.work);
            Pose::GuardFailure
        } else if f.work == Work::Succeeded && now < self.celebrate_until {
            source = Some(f.work);
            Pose::CelebrateBriefly
        } else if f.work == Work::Succeeded
            && self.celebrate_until > 0
            && now < self.celebrate_until.saturating_add(700)
        {
            Pose::Stretch
        } else if f.work == Work::Running {
            source = Some(f.work);
            Pose::LookAt
        } else if m != Motion::Static && self.movement.is_some_and(|t| now.saturating_sub(t) < 900)
        {
            match now.saturating_sub(self.movement.unwrap()) {
                0..=119 => Pose::LookAt,
                120..=199 => Pose::Sit,
                200..=599 => Pose::Walk,
                _ => Pose::Sit,
            }
        } else if now < self.peek_until && m != Motion::Static && !f.quiet {
            Pose::Peek
        } else if now.saturating_sub(f.idle_since) > 120000 {
            Pose::CurlUp
        } else if m == Motion::Static || f.quiet {
            Pose::Sit
        } else if m == Motion::Full || f.local_calm_idle {
            // Full, and Calm on capable hosts, have a continuous idle clip.
            // Repeated pose broadcasts would reset the local clock.
            Pose::Idle
        } else if now >= self.next {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            self.next = now.saturating_add(8000);
            let candidates = [
                Candidate {
                    pose: Pose::Blink,
                    relevance: 20,
                    preference: 0,
                    novelty: 3,
                    interruption: 0,
                    repetition: if self.pose == Pose::Blink { 5 } else { 0 },
                    eligible: true,
                },
                Candidate {
                    pose: Pose::Sit,
                    relevance: 18,
                    preference: 0,
                    novelty: 3,
                    interruption: 0,
                    repetition: if self.pose == Pose::Sit { 5 } else { 0 },
                    eligible: true,
                },
            ];
            select_candidate(&candidates, self.seed).unwrap_or(Pose::Idle)
        } else if matches!(self.pose, Pose::Blink | Pose::Sit)
            && self.next.saturating_sub(now) > 7000
        {
            // In Calm the first closed-eye frame begins at 300 ms (600 ms
            // for Night). Hold the chosen gesture long enough to be visible.
            self.pose
        } else {
            Pose::Idle
        };
        self.pose = p;
        (Some(p), source)
    }
}

#[cfg(test)]
mod play_tests {
    use super::*;

    #[test]
    fn playful_actions_have_distinct_bounded_timelines_and_resume_idle() {
        let actions = [
            PlayAction::Dance,
            PlayAction::Wave,
            PlayAction::Bow,
            PlayAction::Hop,
            PlayAction::Cheer,
        ];
        let mut timelines = Vec::new();
        for action in actions {
            let mut scheduler = Scheduler::new(1);
            scheduler.play_action(action, 20_000);
            let duration = action.poses().len() as u64 * PLAY_STEP_MS;
            assert!((900..=2600).contains(&duration));
            let timeline: Vec<_> = (0..duration)
                .step_by(PLAY_STEP_MS as usize)
                .map(|elapsed| scheduler.tick(20_000 + elapsed, &Facts::default(), Motion::Calm))
                .collect();
            assert_eq!(
                timeline,
                action.poses().iter().copied().map(Some).collect::<Vec<_>>()
            );
            assert!(!timelines.contains(&timeline));
            timelines.push(timeline);
            assert_eq!(
                scheduler.tick(20_000 + duration, &Facts::default(), Motion::Calm),
                Some(Pose::Idle)
            );
            assert!(scheduler.play.is_none());
        }
    }

    #[test]
    fn explicit_play_works_in_quiet_but_static_discards_it() {
        let quiet = Facts {
            quiet: true,
            ..Facts::default()
        };
        let mut scheduler = Scheduler::new(1);
        scheduler.play_action(PlayAction::Wave, 100);
        assert_eq!(scheduler.tick(300, &quiet, Motion::Calm), Some(Pose::Peek));
        assert_eq!(scheduler.tick(400, &quiet, Motion::Static), Some(Pose::Sit));
        assert!(scheduler.play.is_none());
        assert_eq!(scheduler.tick(500, &quiet, Motion::Calm), Some(Pose::Sit));
    }

    #[test]
    fn input_selection_lock_and_hide_cancel_without_later_replay() {
        let interruptions = [
            Facts {
                input: true,
                ..Facts::default()
            },
            Facts {
                selecting: true,
                ..Facts::default()
            },
            Facts {
                hidden: true,
                ..Facts::default()
            },
            Facts {
                locked: true,
                ..Facts::default()
            },
        ];
        for facts in interruptions {
            let mut scheduler = Scheduler::new(1);
            scheduler.play_action(PlayAction::Dance, 100);
            scheduler.tick(100, &Facts::default(), Motion::Full);
            scheduler.tick(300, &facts, Motion::Full);
            assert!(scheduler.play.is_none());
            assert_eq!(
                scheduler.tick(500, &Facts::default(), Motion::Full),
                Some(Pose::Idle)
            );
        }
    }

    #[test]
    fn observed_review_listening_and_speech_outrank_the_timeline() {
        let mut scheduler = Scheduler::new(1);
        scheduler.play_action(PlayAction::Dance, 100);
        assert_eq!(
            scheduler.tick(
                100,
                &Facts {
                    work: Work::NeedsReview,
                    ..Facts::default()
                },
                Motion::Full
            ),
            Some(Pose::LookAt)
        );
        assert_eq!(
            scheduler.tick(
                300,
                &Facts {
                    listening: true,
                    ..Facts::default()
                },
                Motion::Full
            ),
            Some(Pose::Listen)
        );
        assert_eq!(
            scheduler.tick(
                500,
                &Facts {
                    playing: true,
                    ..Facts::default()
                },
                Motion::Full
            ),
            Some(Pose::Speak)
        );
        assert_eq!(
            scheduler.tick(
                700,
                &Facts {
                    text_output: true,
                    ..Facts::default()
                },
                Motion::Full
            ),
            Some(Pose::Speak)
        );
        assert_eq!(
            scheduler.tick(900, &Facts::default(), Motion::Full),
            Some(Pose::Peek)
        );
    }

    #[test]
    fn directions_actions_transfer_and_resume_replace_or_cancel_play() {
        let mut scheduler = Scheduler::new(1);
        scheduler.play_action(PlayAction::Dance, 100);
        scheduler.direct(Directed {
            pose: Pose::GuardFailure,
            until: 4000,
            end_on_input: true,
            end_on_work_change: true,
        });
        assert!(scheduler.play.is_none());
        assert_eq!(
            scheduler.tick(100, &Facts::default(), Motion::Full),
            Some(Pose::GuardFailure)
        );
        scheduler.play_action(PlayAction::Wave, 200);
        assert!(scheduler.directed().is_none());
        assert_eq!(
            scheduler.tick(400, &Facts::default(), Motion::Full),
            Some(Pose::Peek)
        );
        scheduler.play_action(PlayAction::Bow, 500);
        assert_eq!(
            scheduler.tick(700, &Facts::default(), Motion::Full),
            Some(Pose::CurlUp)
        );
        scheduler.transfer_started(800);
        assert!(scheduler.play.is_none());
        scheduler.play_action(PlayAction::Cheer, 900);
        scheduler.resume(1000);
        assert!(scheduler.play.is_none());
        assert_eq!(
            scheduler.tick(1000, &Facts::default(), Motion::Full),
            Some(Pose::Idle)
        );
    }

    #[test]
    fn queued_action_waits_for_the_work_card_to_unblock_the_body() {
        let mut scheduler = Scheduler::new(1);
        let editing = Facts {
            input: true,
            ..Facts::default()
        };
        scheduler.tick(100, &editing, Motion::Calm);
        scheduler.play_action_after_input(PlayAction::Hop, 100);
        assert_eq!(
            scheduler.tick(3_000, &editing, Motion::Calm),
            Some(Pose::Retreat)
        );
        assert_eq!(
            scheduler.tick(3_200, &Facts::default(), Motion::Calm),
            Some(Pose::Sit)
        );
        assert_eq!(
            scheduler.tick(3_400, &Facts::default(), Motion::Calm),
            Some(Pose::Stretch)
        );
        assert_eq!(
            scheduler.tick(3_500, &editing, Motion::Calm),
            Some(Pose::Retreat)
        );
        assert!(scheduler.play.is_none());
    }

    #[test]
    fn queued_actions_expire_while_blocked() {
        let mut scheduler = Scheduler::new(1);
        let editing = Facts {
            input: true,
            ..Facts::default()
        };
        scheduler.tick(100, &editing, Motion::Full);
        scheduler.play_action_after_input(PlayAction::Dance, 100);
        for now in (1_100..=20_100).step_by(1_000) {
            assert_eq!(
                scheduler.tick(now, &editing, Motion::Full),
                Some(Pose::Retreat)
            );
        }
        assert!(scheduler.play.is_none());
    }
}

#[derive(Clone, Debug)]
pub struct FocusPolicy {
    pub stable_ms: u64,
    pub dwell_ms: u64,
    candidates: Vec<(String, u64)>,
    last_grant: u64,
}
impl Default for FocusPolicy {
    fn default() -> Self {
        Self {
            stable_ms: 200,
            dwell_ms: 2000,
            candidates: Vec::new(),
            last_grant: 0,
        }
    }
}
impl FocusPolicy {
    pub fn clear(&mut self, id: &str) {
        self.candidates.retain(|(host, _)| host != id);
    }
    pub fn observe(&mut self, id: String, now: u64) {
        // Each host socket preserves its own focus order. A late focus and
        // blur from another socket must not erase the still-focused host.
        if !self.candidates.iter().any(|(host, _)| host == &id) {
            self.candidates.push((id, now));
        }
    }
    pub fn eligible(&self, now: u64) -> Option<&str> {
        self.candidates
            .last()
            .filter(|(_, t)| {
                now.saturating_sub(*t) >= self.stable_ms
                    && now.saturating_sub(self.last_grant) >= self.dwell_ms
            })
            .map(|x| x.0.as_str())
    }
    pub fn granted(&mut self, now: u64) {
        // Retain the last factual focus so a cleared lock can restore the same
        // focused host after retirement; repeated same-owner requests grant nothing.
        self.last_grant = now;
    }
    pub fn resume(&mut self, now: u64) {
        self.candidates.clear();
        self.last_grant = now
    }
}
/// Scoring is only applied after hard eligibility; randomness is at most a two-point tie-break.
#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub pose: Pose,
    pub relevance: i32,
    pub preference: i32,
    pub novelty: i32,
    pub interruption: i32,
    pub repetition: i32,
    pub eligible: bool,
}
pub fn select_candidate(candidates: &[Candidate], seed: u64) -> Option<Pose> {
    candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.eligible)
        .max_by_key(|(i, c)| {
            i64::from(c.relevance) + i64::from(c.preference) + i64::from(c.novelty)
                - i64::from(c.interruption)
                - i64::from(c.repetition)
                + ((seed.rotate_left(*i as u32) % 3) as i64)
        })
        .map(|(_, c)| c.pose)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interleaved_peer_blur_keeps_the_other_focused_host() {
        let mut policy = FocusPolicy::default();
        policy.observe("forge".into(), 2_000);
        policy.observe("anvil".into(), 2_020);
        policy.observe("forge".into(), 2_030);
        assert_eq!(policy.eligible(2_210), None);
        policy.clear("anvil");
        assert_eq!(policy.eligible(2_210), Some("forge"));
        policy.granted(2_210);
        assert_eq!(policy.eligible(4_209), None);
        assert_eq!(policy.eligible(4_210), Some("forge"));
        policy.resume(4_210);
        assert_eq!(policy.eligible(6_211), None);
    }
    #[test]
    fn hard_priority() {
        let mut s = Scheduler::new(9);
        let mut f = Facts {
            input: true,
            playing: true,
            work: Work::Failed,
            ..Facts::default()
        };
        assert_eq!(s.tick(1, &f, Motion::Full), Some(Pose::Retreat));
        f.locked = true;
        assert_eq!(s.tick(2, &f, Motion::Full), None);
    }
    #[test]
    fn idle_clip_is_continuous_until_an_authoritative_pose_takes_over() {
        let mut scheduler = Scheduler::new(4);
        let mut facts = Facts::default();
        for now in (0..=120_000).step_by(100) {
            assert_eq!(scheduler.tick(now, &facts, Motion::Full), Some(Pose::Idle));
        }
        assert_eq!(
            scheduler.tick(120_001, &facts, Motion::Full),
            Some(Pose::CurlUp)
        );
        for (work, expected) in [
            (Work::Running, Pose::LookAt),
            (Work::Failed, Pose::GuardFailure),
            (Work::NeedsReview, Pose::LookAt),
            (Work::Succeeded, Pose::CelebrateBriefly),
        ] {
            facts.work = work;
            assert_eq!(
                scheduler.tick(120_002, &facts, Motion::Full),
                Some(expected)
            );
        }
        facts.input = true;
        assert_eq!(
            scheduler.tick(120_003, &facts, Motion::Full),
            Some(Pose::Retreat)
        );
    }

    #[test]
    fn local_calm_idle_holds_until_authoritative_sleep_and_preserves_legacy_default() {
        assert!(!Facts::default().local_calm_idle);
        let facts = Facts {
            local_calm_idle: true,
            ..Facts::default()
        };
        let mut scheduler = Scheduler::new(1);
        for now in (0..=120_000).step_by(1000) {
            assert_eq!(
                scheduler.tick_with_work(now, &facts, Motion::Calm),
                (Some(Pose::Idle), None)
            );
        }
        assert_eq!(
            scheduler.tick(120_001, &facts, Motion::Calm),
            Some(Pose::CurlUp)
        );
        let mut old = Scheduler::new(1);
        assert!(matches!(
            old.tick(0, &Facts::default(), Motion::Calm),
            Some(Pose::Blink | Pose::Sit)
        ));
    }

    #[test]
    fn local_calm_idle_does_not_change_work_input_voice_quiet_or_explicit_actions() {
        for facts in [
            Facts {
                work: Work::Running,
                ..Facts::default()
            },
            Facts {
                work: Work::NeedsReview,
                ..Facts::default()
            },
            Facts {
                work: Work::Failed,
                ..Facts::default()
            },
            Facts {
                work: Work::Succeeded,
                ..Facts::default()
            },
            Facts {
                input: true,
                ..Facts::default()
            },
            Facts {
                selecting: true,
                ..Facts::default()
            },
            Facts {
                listening: true,
                ..Facts::default()
            },
            Facts {
                playing: true,
                ..Facts::default()
            },
            Facts {
                text_output: true,
                ..Facts::default()
            },
            Facts {
                quiet: true,
                ..Facts::default()
            },
            Facts {
                locked: true,
                ..Facts::default()
            },
            Facts {
                hidden: true,
                ..Facts::default()
            },
        ] {
            let mut old = Scheduler::new(1);
            let mut local = old.clone();
            assert_eq!(
                local.tick_with_work(
                    0,
                    &Facts {
                        local_calm_idle: true,
                        ..facts.clone()
                    },
                    Motion::Calm
                ),
                old.tick_with_work(0, &facts, Motion::Calm)
            );
        }
        for motion in [Motion::Full, Motion::Static] {
            let mut old = Scheduler::new(1);
            let mut local = old.clone();
            assert_eq!(
                local.tick(
                    0,
                    &Facts {
                        local_calm_idle: true,
                        ..Facts::default()
                    },
                    motion
                ),
                old.tick(0, &Facts::default(), motion)
            );
        }
        let mut old = Scheduler::new(1);
        old.play_action(PlayAction::Wave, 0);
        let mut local = old.clone();
        for now in (0..1000).step_by(100) {
            assert_eq!(
                local.tick(
                    now,
                    &Facts {
                        local_calm_idle: true,
                        ..Facts::default()
                    },
                    Motion::Calm
                ),
                old.tick(now, &Facts::default(), Motion::Calm)
            );
        }
    }

    #[test]
    fn calm_holds_one_bounded_gesture_then_rests() {
        let mut scheduler = Scheduler::new(1);
        let facts = Facts::default();
        let initial = scheduler.tick(0, &facts, Motion::Calm);
        assert!(matches!(initial, Some(Pose::Blink | Pose::Sit)));
        assert_eq!(scheduler.tick(900, &facts, Motion::Calm), initial);
        assert_eq!(scheduler.tick(1000, &facts, Motion::Calm), Some(Pose::Idle));
        assert_eq!(scheduler.tick(7999, &facts, Motion::Calm), Some(Pose::Idle));
        assert!(matches!(
            scheduler.tick(8000, &facts, Motion::Calm),
            Some(Pose::Blink | Pose::Sit)
        ));
        assert_eq!(scheduler.tick(8100, &facts, Motion::Full), Some(Pose::Idle));
        assert_eq!(
            scheduler.tick(8200, &facts, Motion::Static),
            Some(Pose::Sit)
        );
    }

    #[test]
    fn deterministic_trace() {
        let mut a = Scheduler::new(4);
        let mut b = a.clone();
        for t in (0..100000).step_by(73) {
            assert_eq!(
                a.tick(t, &Facts::default(), Motion::Full),
                b.tick(t, &Facts::default(), Motion::Full)
            );
        }
        a.resume(900000);
        assert_eq!(
            a.tick(
                900000,
                &Facts {
                    idle_since: 900000,
                    ..Facts::default()
                },
                Motion::Full
            ),
            Some(Pose::Idle)
        );
    }
}
#[cfg(test)]
mod activity_tests {
    use super::*;
    #[test]
    fn new_task_success_restarts_brief_fact_pose() {
        let mut s = Scheduler::new(1);
        let mut f = Facts {
            work: Work::Succeeded,
            work_event: Some("task-a:1".into()),
            ..Facts::default()
        };
        assert_eq!(s.tick(10, &f, Motion::Static), Some(Pose::CelebrateBriefly));
        assert_eq!(s.tick(3000, &f, Motion::Static), Some(Pose::Sit));
        f.work_event = Some("task-b:1".into());
        assert_eq!(
            s.tick(3001, &f, Motion::Static),
            Some(Pose::CelebrateBriefly)
        );
    }
    #[test]
    fn returning_to_the_same_success_does_not_celebrate_or_award_twice() {
        let mut scheduler = Scheduler::new(1);
        let succeeded = Facts {
            work: Work::Succeeded,
            work_event: Some("forge:build:3".into()),
            ..Facts::default()
        };
        assert_eq!(
            scheduler.tick(10, &succeeded, Motion::Static),
            Some(Pose::CelebrateBriefly)
        );
        assert!(scheduler.take_milestone().is_some());
        scheduler.tick(20, &Facts::default(), Motion::Static);
        assert_eq!(
            scheduler.tick(30, &succeeded, Motion::Static),
            Some(Pose::Sit)
        );
        assert_eq!(scheduler.success_count(), 1);
        assert_eq!(scheduler.take_milestone(), None);
        scheduler.resume(100);
        scheduler.tick(101, &Facts::default(), Motion::Static);
        scheduler.tick(102, &succeeded, Motion::Static);
        assert_eq!(scheduler.success_count(), 1);
        assert_eq!(scheduler.take_milestone(), None);
    }
    #[test]
    fn recent_activity_does_not_curl_after_daemon_uptime() {
        let mut s = Scheduler::new(1);
        assert_ne!(
            s.tick(
                200000,
                &Facts {
                    idle_since: 199999,
                    ..Facts::default()
                },
                Motion::Static
            ),
            Some(Pose::CurlUp)
        );
        assert_eq!(
            s.tick(
                400000,
                &Facts {
                    idle_since: 199999,
                    ..Facts::default()
                },
                Motion::Static
            ),
            Some(Pose::CurlUp)
        );
    }
    fn directed(pose: Pose, until: u64) -> Directed {
        Directed {
            pose,
            until,
            end_on_input: true,
            end_on_work_change: true,
        }
    }
    #[test]
    fn directed_pose_is_bounded_and_yields_to_local_facts() {
        let mut s = Scheduler::new(1);
        let f = Facts {
            idle_since: 0,
            ..Facts::default()
        };
        s.tick(10, &f, Motion::Full);
        s.direct(directed(Pose::LookAt, 1000));
        assert_eq!(s.tick(20, &f, Motion::Full), Some(Pose::LookAt));
        // Speech and listening outrank a model-chosen pose without ending it.
        let speaking = Facts {
            playing: true,
            ..f.clone()
        };
        assert_eq!(s.tick(30, &speaking, Motion::Full), Some(Pose::Speak));
        assert_eq!(s.tick(40, &f, Motion::Full), Some(Pose::LookAt));
        // Deadline ends it.
        assert_ne!(s.tick(1000, &f, Motion::Full), Some(Pose::LookAt));
        assert!(s.directed().is_none());
    }
    #[test]
    fn directed_pose_ends_on_input_work_change_lock_and_movement() {
        let f = Facts::default();
        let mut s = Scheduler::new(1);
        s.tick(10, &f, Motion::Calm);
        s.direct(directed(Pose::Sit, 9000));
        let typing = Facts {
            input: true,
            ..f.clone()
        };
        assert_eq!(s.tick(20, &typing, Motion::Calm), Some(Pose::Retreat));
        assert!(s.directed().is_none());

        s.direct(directed(Pose::GuardFailure, 9000));
        let failed = Facts {
            work: Work::Failed,
            work_event: Some("h:build:4".into()),
            ..f.clone()
        };
        // The fact the decision was about changed: the directed pose ends and the
        // local fact pose takes over.
        assert_eq!(s.tick(30, &failed, Motion::Calm), Some(Pose::GuardFailure));
        assert!(s.directed().is_none());

        s.direct(directed(Pose::Sit, 9000));
        let locked = Facts {
            locked: true,
            ..failed.clone()
        };
        assert_eq!(s.tick(40, &locked, Motion::Calm), None);
        assert!(s.directed().is_none());

        s.direct(directed(Pose::Sit, 9000));
        s.transfer_started(50);
        assert!(s.directed().is_none());
    }
    #[test]
    fn directed_pose_can_keep_quiet_over_a_failed_fact() {
        let failed = Facts {
            work: Work::Failed,
            work_event: Some("h:build:4".into()),
            ..Facts::default()
        };
        let mut s = Scheduler::new(1);
        assert_eq!(s.tick(10, &failed, Motion::Full), Some(Pose::GuardFailure));
        s.direct(Directed {
            pose: Pose::Sit,
            until: 5000,
            end_on_input: true,
            end_on_work_change: true,
        });
        assert_eq!(s.tick(20, &failed, Motion::Full), Some(Pose::Sit));
        let review = Facts {
            work: Work::NeedsReview,
            ..failed
        };
        assert_eq!(s.tick(30, &review, Motion::Full), Some(Pose::LookAt));
    }
    #[test]
    fn movement_and_content_cues_are_bounded() {
        let mut s = Scheduler::new(1);
        let f = Facts::default();
        s.transfer_started(1);
        assert_eq!(s.tick(2, &f, Motion::Full), Some(Pose::LookAt));
        assert_eq!(s.tick(250, &f, Motion::Full), Some(Pose::Walk));
        s.resume(50000);
        assert_ne!(s.tick(50001, &f, Motion::Full), Some(Pose::Walk));
        s.content_entered_view(50002);
        assert_eq!(s.tick(50003, &f, Motion::Full), Some(Pose::Peek));
    }
}
