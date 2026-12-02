//! Best-effort local evaluation counts. Content and deduplication keys never
//! leave volatile state. Only coalesced totals reach the private profile.
use companion_protocol::{strict_json, AgentValidation, ContextRef};
use serde::{Deserialize, Serialize};
use std::collections::{hash_map::RandomState, VecDeque};
use std::fs::OpenOptions;
use std::hash::BuildHasher;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

const FILE: &str = "evaluation-counters.json";
const FILE_LIMIT: u64 = 1024;
const SAVE_INTERVAL: Duration = Duration::from_secs(1);
const QUESTION_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_QUESTIONS: usize = 256;

#[derive(Clone, Copy)]
pub enum Event {
    SuggestionAccepted,
    SuggestionDeclined,
    ReminderDismissed,
    RepeatQuestion,
    VerificationPassed,
    VerificationFailed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Counts {
    suggestions_accepted: u64,
    suggestions_declined: u64,
    repeat_questions: u64,
    reminders_dismissed: u64,
    verification_passed: u64,
    verification_failed: u64,
}

impl Counts {
    fn increment(&mut self, event: Event) {
        let count = match event {
            Event::SuggestionAccepted => &mut self.suggestions_accepted,
            Event::SuggestionDeclined => &mut self.suggestions_declined,
            Event::ReminderDismissed => &mut self.reminders_dismissed,
            Event::RepeatQuestion => &mut self.repeat_questions,
            Event::VerificationPassed => &mut self.verification_passed,
            Event::VerificationFailed => &mut self.verification_failed,
        };
        *count = count.saturating_add(1);
    }

    fn merge(&mut self, delta: Self) {
        self.suggestions_accepted = self
            .suggestions_accepted
            .saturating_add(delta.suggestions_accepted);
        self.suggestions_declined = self
            .suggestions_declined
            .saturating_add(delta.suggestions_declined);
        self.repeat_questions = self.repeat_questions.saturating_add(delta.repeat_questions);
        self.reminders_dismissed = self
            .reminders_dismissed
            .saturating_add(delta.reminders_dismissed);
        self.verification_passed = self
            .verification_passed
            .saturating_add(delta.verification_passed);
        self.verification_failed = self
            .verification_failed
            .saturating_add(delta.verification_failed);
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    counts: Counts,
}

fn read_counts(path: &Path) -> io::Result<Counts> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Counts::default()),
        Err(error) => return Err(error),
    };
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid local evaluation counters",
        )
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o7777 != 0o600
        || metadata.len() > FILE_LIMIT
    {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(invalid());
    }
    let value = strict_json::parse(&bytes).map_err(|_| invalid())?;
    let doc: Document = serde_json::from_value(value).map_err(|_| invalid())?;
    if doc.schema != 1 {
        return Err(invalid());
    }
    Ok(doc.counts)
}

fn write_counts(path: PathBuf, pending: Receiver<Counts>) -> io::Result<()> {
    let mut total = read_counts(&path)?;
    while let Ok(delta) = pending.recv() {
        total.merge(delta);
        for extra in pending.try_iter() {
            total.merge(extra);
        }
        let bytes = serde_json::to_vec(&Document {
            schema: 1,
            counts: total,
        })?;
        crate::dialogue_store::write_private(&path, &bytes)?;
    }
    Ok(())
}

pub struct Feedback {
    hasher: RandomState,
    questions: VecDeque<(u64, Instant)>,
    validation_pending: VecDeque<u64>,
    delta: Counts,
    flush_at: Option<Instant>,
    writer: Option<SyncSender<Counts>>,
}

impl Feedback {
    pub fn start(profile: &Path) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let path = profile.join(FILE);
        let writer = std::thread::Builder::new()
            .name("eva-evaluation-write".into())
            .spawn(move || {
                if write_counts(path, rx).is_err() {
                    eprintln!("EVA local evaluation counters unavailable");
                }
            })
            .ok()
            .map(|_| tx);
        Self {
            hasher: RandomState::new(),
            questions: VecDeque::new(),
            validation_pending: VecDeque::new(),
            delta: Counts::default(),
            flush_at: None,
            writer,
        }
    }

    pub fn record(&mut self, event: Event, now: Instant) {
        if self.writer.is_some() {
            self.delta.increment(event);
            self.flush_at.get_or_insert(now + SAVE_INTERVAL);
        }
    }

    pub fn accepted_input(&mut self, peer: u64, context: &ContextRef, text: &str, now: Instant) {
        if self.writer.is_none() {
            return;
        }
        self.expire_questions(now);
        // Re-observation can change the revision; the exact native scope and
        // authenticated connection still have to match. No approximate text matching.
        let key = self.hasher.hash_one((
            "question",
            peer,
            &context.host_id,
            &context.pane_id,
            &context.task_id,
            &context.project_id,
            text,
        ));
        if let Some(index) = self.questions.iter().position(|(seen, _)| *seen == key) {
            self.questions.remove(index);
            self.record(Event::RepeatQuestion, now);
        } else if self.questions.len() >= MAX_QUESTIONS {
            self.questions.pop_front();
        }
        self.questions.push_back((key, now + QUESTION_TTL));
    }

    pub fn expect_validation(&mut self, operation: &str) {
        if self.writer.is_none() {
            return;
        }
        let key = self.hasher.hash_one(("validation", operation));
        if !self.validation_pending.contains(&key) {
            if self.validation_pending.len() >= crate::operation_log::MAX_OPERATIONS {
                self.validation_pending.pop_front();
            }
            self.validation_pending.push_back(key);
        }
    }

    /// Count only a result tied to a local dispatch or a fresh Running receipt.
    /// A terminal-only report recovered after restart can be historical.
    pub fn validation(&mut self, operation: &str, validation: AgentValidation, now: Instant) {
        if self.writer.is_none() {
            return;
        }
        if validation == AgentValidation::Running {
            self.expect_validation(operation);
            return;
        }
        let event = match validation {
            AgentValidation::Passed => Some(Event::VerificationPassed),
            AgentValidation::Failed => Some(Event::VerificationFailed),
            AgentValidation::Cancelled | AgentValidation::Inconclusive => None,
            _ => return,
        };
        let key = self.hasher.hash_one(("validation", operation));
        if let Some(index) = self
            .validation_pending
            .iter()
            .position(|entry| *entry == key)
        {
            self.validation_pending.remove(index);
            if let Some(event) = event {
                self.record(event, now);
            }
        }
    }

    fn expire_questions(&mut self, now: Instant) {
        while self
            .questions
            .front()
            .is_some_and(|(_, expires)| *expires <= now)
        {
            self.questions.pop_front();
        }
    }

    pub fn flush_due(&mut self, now: Instant) {
        self.expire_questions(now);
        if self.flush_at.is_none_or(|deadline| deadline > now) {
            return;
        }
        let Some(writer) = self.writer.as_ref() else {
            return;
        };
        match writer.try_send(self.delta) {
            Ok(()) => {
                self.delta = Counts::default();
                self.flush_at = None;
            }
            Err(TrySendError::Full(_)) => self.flush_at = Some(now + SAVE_INTERVAL),
            Err(TrySendError::Disconnected(_)) => {
                self.writer = None;
                self.flush_at = None;
                self.questions.clear();
                self.validation_pending.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel_feedback() -> (Feedback, Receiver<Counts>) {
        let (writer, receiver) = mpsc::sync_channel(1);
        (
            Feedback {
                hasher: RandomState::new(),
                questions: VecDeque::new(),
                validation_pending: VecDeque::new(),
                delta: Counts::default(),
                flush_at: None,
                writer: Some(writer),
            },
            receiver,
        )
    }

    #[test]
    fn volatile_questions_are_exact_bounded_and_expire_while_idle() {
        let (mut feedback, _receiver) = channel_feedback();
        let now = Instant::now();
        let mut context = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: Some("task".into()),
            project_id: Some("project".into()),
            revision: 1,
        };
        feedback.accepted_input(1, &context, "original", now);
        feedback.accepted_input(2, &context, "original", now);
        feedback.accepted_input(1, &context, "original ", now);
        assert_eq!(feedback.delta.repeat_questions, 0);
        context.revision += 1;
        feedback.accepted_input(1, &context, "original", now);
        assert_eq!(feedback.delta.repeat_questions, 1);
        for i in 0..MAX_QUESTIONS {
            feedback.accepted_input(1, &context, &format!("new message {i}"), now);
        }
        assert_eq!(feedback.questions.len(), MAX_QUESTIONS);
        feedback.accepted_input(1, &context, "original", now);
        assert_eq!(feedback.delta.repeat_questions, 1);
        feedback.flush_due(now + QUESTION_TTL);
        assert!(feedback.questions.is_empty());
        feedback.accepted_input(1, &context, "original", now + QUESTION_TTL);
        assert_eq!(feedback.delta.repeat_questions, 0);
    }

    #[test]
    fn coalesced_deltas_never_wait_on_a_blocked_or_unavailable_writer() {
        let (mut feedback, receiver) = channel_feedback();
        let now = Instant::now();
        feedback.record(Event::SuggestionAccepted, now);
        feedback.record(Event::SuggestionDeclined, now);
        feedback.flush_due(now);
        assert!(receiver.try_recv().is_err());
        feedback.flush_due(now + SAVE_INTERVAL);
        feedback.record(Event::ReminderDismissed, now + SAVE_INTERVAL);
        feedback.flush_due(now + 2 * SAVE_INTERVAL);
        assert_eq!(feedback.delta.reminders_dismissed, 1);
        let first = receiver.try_recv().unwrap();
        assert_eq!(
            (first.suggestions_accepted, first.suggestions_declined),
            (1, 1)
        );
        feedback.flush_due(now + 3 * SAVE_INTERVAL);
        assert_eq!(receiver.try_recv().unwrap().reminders_dismissed, 1);
        drop(receiver);
        feedback.record(Event::SuggestionAccepted, now + 3 * SAVE_INTERVAL);
        feedback.flush_due(now + 4 * SAVE_INTERVAL);
        assert!(feedback.writer.is_none());
    }

    #[test]
    fn historical_result_requires_an_observed_new_attempt() {
        let (mut feedback, _receiver) = channel_feedback();
        let now = Instant::now();
        feedback.validation("historical", AgentValidation::Passed, now);
        feedback.validation("historical", AgentValidation::Failed, now);
        assert_eq!(feedback.delta, Counts::default());
        feedback.validation("historical", AgentValidation::Running, now);
        feedback.validation("historical", AgentValidation::Passed, now);
        feedback.validation("historical", AgentValidation::Passed, now);
        feedback.expect_validation("fresh");
        feedback.validation("fresh", AgentValidation::NotRun, now);
        feedback.validation("fresh", AgentValidation::Failed, now);
        feedback.validation("fresh", AgentValidation::Failed, now);
        assert_eq!(
            (
                feedback.delta.verification_passed,
                feedback.delta.verification_failed
            ),
            (1, 1)
        );
    }
}
