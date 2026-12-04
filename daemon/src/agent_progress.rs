//! Connection-local timing for authenticated native task progress receipts.
//! A fresh equal cursor proves liveness without claiming productive progress.
use std::collections::HashMap;

pub(crate) const INACTIVITY_MS: u64 = 5 * 60 * 1000;
pub(crate) const HEARTBEAT_GAP_MS: u64 = 90 * 1000;
const MAX_OPERATIONS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Sample {
    pub revision: u64,
    pub runtime_id: String,
    pub epoch: u64,
    pub sequence: u64,
}

pub(crate) struct Inactivity {
    pub sample: Sample,
    heartbeat_at: u64,
    progressed_at: u64,
    notified: bool,
    notice: Option<String>,
    retired_runtimes: Vec<String>,
}

impl Inactivity {
    fn new(sample: Sample, now: u64) -> Self {
        Self {
            sample,
            heartbeat_at: now,
            progressed_at: now,
            notified: false,
            notice: None,
            retired_runtimes: Vec::new(),
        }
    }

    pub fn fresh(&self, now: u64) -> bool {
        now.checked_sub(self.heartbeat_at)
            .is_some_and(|age| age < HEARTBEAT_GAP_MS)
    }

    pub fn ready(&self, now: u64) -> bool {
        self.fresh(now)
            && !self.notified
            && now
                .checked_sub(self.progressed_at)
                .is_some_and(|age| age >= INACTIVITY_MS)
    }

    #[cfg(test)]
    fn notice_id(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn show(&mut self, notice_id: String) {
        self.notified = true;
        self.notice = Some(notice_id);
    }

    /// Withdrawing a notice does not create another notice for the same episode.
    pub fn withdraw(&mut self) -> Option<String> {
        self.notice.take()
    }
}

#[derive(Default)]
pub(crate) struct Monitor {
    entries: HashMap<String, Inactivity>,
}

impl Monitor {
    /// Only the caller's validated, currently working operation may be observed.
    /// Return a shown notice that positive progress or a fresh episode revoked.
    pub fn observe(
        &mut self,
        operation: &str,
        sample: &Sample,
        now: u64,
    ) -> Result<Option<String>, &'static str> {
        if let Some(old) = self.entries.get_mut(operation) {
            let same_runtime = sample.runtime_id == old.sample.runtime_id;
            if sample.revision < old.sample.revision
                || old.retired_runtimes.contains(&sample.runtime_id)
                || (same_runtime
                    && (sample.epoch < old.sample.epoch
                        || (sample.epoch == old.sample.epoch
                            && sample.sequence < old.sample.sequence)))
            {
                return Err("stale_agent_progress");
            }
            if *sample != old.sample || !old.fresh(now) {
                let mut retired = std::mem::take(&mut old.retired_runtimes);
                if !same_runtime {
                    if retired.len() >= 16 {
                        retired.remove(0);
                    }
                    retired.push(old.sample.runtime_id.clone());
                }
                let revoked = old.withdraw();
                *old = Inactivity::new(sample.clone(), now);
                old.retired_runtimes = retired;
                return Ok(revoked);
            }
            old.heartbeat_at = now;
            return Ok(None);
        }
        if self.entries.len() >= MAX_OPERATIONS {
            return Err("agent_progress_limit");
        }
        self.entries
            .insert(operation.to_owned(), Inactivity::new(sample.clone(), now));
        Ok(None)
    }

    pub fn clear(&mut self, operation: &str) -> Option<String> {
        self.entries
            .remove(operation)
            .and_then(|mut entry| entry.withdraw())
    }

    pub fn entries_mut(&mut self) -> impl Iterator<Item = (&str, &mut Inactivity)> {
        self.entries
            .iter_mut()
            .map(|(operation, entry)| (operation.as_str(), entry))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Sample {
        Sample {
            revision: 4,
            runtime_id: "runtime-a".into(),
            epoch: 2,
            sequence: 10,
        }
    }

    #[test]
    fn restarting_the_runtime_resets_observation_and_rejects_the_replaced_cursor() {
        let mut monitor = Monitor::default();
        let before = sample();
        monitor.observe("operation", &before, 0).unwrap();
        entry(&mut monitor).show("notice".into());
        let restarted = Sample {
            runtime_id: "runtime-b".into(),
            epoch: 1,
            sequence: 0,
            ..before.clone()
        };
        assert_eq!(
            monitor.observe("operation", &restarted, 10).unwrap(),
            Some("notice".into())
        );
        assert!(!entry(&mut monitor).ready(11));
        assert_eq!(
            monitor.observe("operation", &before, 12),
            Err("stale_agent_progress")
        );
    }

    fn entry(monitor: &mut Monitor) -> &mut Inactivity {
        monitor.entries.get_mut("operation").unwrap()
    }

    fn heartbeat_until(monitor: &mut Monitor, sample: &Sample, until: u64) {
        for now in (60_000..=until).step_by(60_000) {
            monitor.observe("operation", sample, now).unwrap();
        }
    }

    #[test]
    fn equal_fresh_heartbeats_allow_one_notice_at_the_inactivity_deadline() {
        let mut monitor = Monitor::default();
        let sample = sample();
        monitor.observe("operation", &sample, 0).unwrap();
        heartbeat_until(&mut monitor, &sample, INACTIVITY_MS);
        assert!(!entry(&mut monitor).ready(INACTIVITY_MS - 1));
        assert!(entry(&mut monitor).ready(INACTIVITY_MS));
        entry(&mut monitor).show("notice".into());
        monitor
            .observe("operation", &sample, INACTIVITY_MS + 60_000)
            .unwrap();
        assert!(!entry(&mut monitor).ready(INACTIVITY_MS + 60_000));
        assert_eq!(entry(&mut monitor).withdraw().as_deref(), Some("notice"));
        assert!(!entry(&mut monitor).ready(INACTIVITY_MS + 60_000));
    }

    #[test]
    fn positive_progress_revokes_the_notice_and_starts_another_episode() {
        let mut monitor = Monitor::default();
        let sample = sample();
        monitor.observe("operation", &sample, 0).unwrap();
        heartbeat_until(&mut monitor, &sample, INACTIVITY_MS);
        entry(&mut monitor).show("notice".into());
        let progressed = Sample {
            sequence: sample.sequence + 1,
            ..sample
        };
        assert_eq!(
            monitor
                .observe("operation", &progressed, INACTIVITY_MS)
                .unwrap()
                .as_deref(),
            Some("notice")
        );
        assert!(!entry(&mut monitor).ready(INACTIVITY_MS));
        for now in (360_000..=600_000).step_by(60_000) {
            monitor.observe("operation", &progressed, now).unwrap();
        }
        assert!(entry(&mut monitor).ready(600_000));
    }

    #[test]
    fn lost_heartbeat_never_accumulates_inactivity_debt() {
        let mut monitor = Monitor::default();
        let sample = sample();
        monitor.observe("operation", &sample, 0).unwrap();
        assert!(!entry(&mut monitor).fresh(HEARTBEAT_GAP_MS));
        assert!(!entry(&mut monitor).ready(INACTIVITY_MS));
        monitor
            .observe("operation", &sample, INACTIVITY_MS)
            .unwrap();
        assert!(!entry(&mut monitor).ready(INACTIVITY_MS));
        assert!(!entry(&mut monitor).ready(INACTIVITY_MS + 1));
    }

    #[test]
    fn stale_cursor_does_not_refresh_liveness_or_change_the_notice() {
        let mut monitor = Monitor::default();
        let sample = sample();
        monitor.observe("operation", &sample, 0).unwrap();
        entry(&mut monitor).show("notice".into());
        for stale in [
            Sample {
                revision: sample.revision - 1,
                ..sample.clone()
            },
            Sample {
                epoch: sample.epoch - 1,
                ..sample.clone()
            },
            Sample {
                sequence: sample.sequence - 1,
                ..sample
            },
        ] {
            assert_eq!(
                monitor.observe("operation", &stale, HEARTBEAT_GAP_MS - 1),
                Err("stale_agent_progress")
            );
        }
        assert!(!entry(&mut monitor).fresh(HEARTBEAT_GAP_MS));
        assert_eq!(entry(&mut monitor).notice_id(), Some("notice"));
    }

    #[test]
    fn new_run_revision_or_stale_heartbeat_revokes_previous_notice() {
        for next in [
            Sample {
                revision: 5,
                ..sample()
            },
            Sample {
                epoch: 3,
                sequence: 0,
                ..sample()
            },
            sample(),
        ] {
            let mut monitor = Monitor::default();
            monitor.observe("operation", &sample(), 0).unwrap();
            entry(&mut monitor).show("notice".into());
            assert_eq!(
                monitor
                    .observe("operation", &next, HEARTBEAT_GAP_MS)
                    .unwrap()
                    .as_deref(),
                Some("notice")
            );
            assert!(!entry(&mut monitor).ready(HEARTBEAT_GAP_MS));
        }
    }

    #[test]
    fn capacity_fails_closed_and_clear_releases_a_slot_and_notice() {
        let mut monitor = Monitor::default();
        for index in 0..MAX_OPERATIONS {
            monitor
                .observe(&format!("op-{index}"), &sample(), 0)
                .unwrap();
        }
        assert_eq!(
            monitor.observe("overflow", &sample(), 0),
            Err("agent_progress_limit")
        );
        monitor
            .entries
            .get_mut("op-0")
            .unwrap()
            .show("notice".into());
        assert_eq!(monitor.clear("op-0").as_deref(), Some("notice"));
        assert_eq!(monitor.clear("op-0"), None);
        assert_eq!(monitor.observe("overflow", &sample(), 0), Ok(None));
    }
}
