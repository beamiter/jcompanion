//! Bounded observations of unexpected connection loss and confirmed process exit.
//! Kernel process observations are supplied by the caller, independently of body retirement.
use companion_protocol::{ContextRef, Host};
use std::collections::VecDeque;

const MAX_LOSSES: usize = 64;
const CONFIRM_WINDOW_MS: u64 = 2 * 1000;
const LOSS_LIFETIME_MS: u64 = 5 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessIdentity {
    pub pid: u32,
    pub start_ticks: u64,
}

pub(crate) struct Source {
    pub connection: u64,
    pub host: Host,
    pub context: ContextRef,
    pub process: ProcessIdentity,
    pub application: Option<&'static str>,
}

pub(crate) struct Displayed {
    pub peer: u64,
    pub notice_id: String,
    pub context: ContextRef,
}

pub(crate) struct Entry {
    pub source: Source,
    pub expires_at_ms: u64,
    pub confirm_by_ms: u64,
    pub signal: Option<u8>,
    pub displayed: Option<Displayed>,
    confirmed_exit: bool,
    shown: bool,
}

impl Entry {
    pub fn confirmation_pending(&self, now_ms: u64) -> bool {
        !self.confirmed_exit && now_ms < self.confirm_by_ms
    }

    pub fn ready(&self, now_ms: u64) -> bool {
        self.confirmed_exit && !self.shown && now_ms < self.expires_at_ms
    }

    pub fn mark_shown(&mut self, display: Displayed) {
        self.shown = true;
        self.displayed = Some(display);
    }
}

#[derive(Default)]
pub(crate) struct Losses(VecDeque<Entry>);

impl Losses {
    /// The caller admits only authenticated, unplanned terminal disconnections.
    /// Returning the removed entry lets it release its process observer and notice.
    pub fn record(&mut self, source: Source, now_ms: u64) -> Option<Entry> {
        if source.connection == 0
            || source.process.pid == 0
            || source.process.start_ticks == 0
            || source.host.id != source.context.host_id
        {
            return None;
        }
        if self.0.iter().any(|entry| {
            entry.source.connection == source.connection
                || (entry.source.process == source.process
                    && entry.source.context.project_id == source.context.project_id)
        }) {
            // Repeated observation cannot replace a source identity or renew its age.
            return None;
        }
        let removed = if self.0.len() == MAX_LOSSES {
            self.0.pop_front()
        } else {
            None
        };
        self.0.push_back(Entry {
            source,
            expires_at_ms: now_ms.saturating_add(CONFIRM_WINDOW_MS),
            confirm_by_ms: now_ms.saturating_add(CONFIRM_WINDOW_MS),
            signal: None,
            displayed: None,
            confirmed_exit: false,
            shown: false,
        });
        removed
    }

    pub fn confirm_exit(
        &mut self,
        connection: u64,
        process: &ProcessIdentity,
        signal: Option<u8>,
        now_ms: u64,
    ) -> bool {
        let Some(entry) = self.0.iter_mut().find(|entry| {
            entry.source.connection == connection && &entry.source.process == process
        }) else {
            return false;
        };
        if entry.confirmed_exit {
            return true;
        }
        if now_ms >= entry.confirm_by_ms || signal.is_some_and(|signal| !(1..=64).contains(&signal))
        {
            return false;
        }
        entry.confirmed_exit = true;
        entry.signal = signal;
        entry.expires_at_ms = now_ms.saturating_add(LOSS_LIFETIME_MS);
        true
    }

    pub fn clear(&mut self, connection: u64) -> Option<Entry> {
        let index = self
            .0
            .iter()
            .position(|entry| entry.source.connection == connection)?;
        self.0.remove(index)
    }

    /// Reconnection or supersession must invalidate pending observations of that host.
    pub fn cancel_host(&mut self, host_id: &str) -> Vec<Entry> {
        let mut removed = Vec::new();
        let mut index = 0;
        while index < self.0.len() {
            if self.0[index].source.host.id == host_id {
                removed.push(self.0.remove(index).expect("located loss"));
            } else {
                index += 1;
            }
        }
        removed
    }

    pub fn entries_mut(&mut self) -> impl Iterator<Item = &mut Entry> {
        self.0.iter_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_protocol::RetirementCapability;

    fn source(connection: u64) -> Source {
        Source {
            connection,
            host: Host {
                id: "host".into(),
                incarnation: 1,
                surface_id: "surface".into(),
                retirement: RetirementCapability::NativePresented,
            },
            context: ContextRef {
                host_id: "host".into(),
                pane_id: "pane".into(),
                task_id: None,
                project_id: Some("project".into()),
                revision: 1,
            },
            process: ProcessIdentity {
                pid: 123,
                start_ticks: 456,
            },
            application: Some("Anvil"),
        }
    }

    #[test]
    fn only_the_captured_process_can_confirm_exit_before_expiry() {
        let mut losses = Losses::default();
        losses.record(source(1), 10);
        assert!(!losses.0[0].ready(20));
        let reused = ProcessIdentity {
            pid: 123,
            start_ticks: 457,
        };
        assert!(!losses.confirm_exit(1, &reused, None, 20));
        assert!(!losses.confirm_exit(2, &source(1).process, None, 20));
        assert!(losses.confirm_exit(1, &source(1).process, Some(11), 20));
        assert!(losses.0[0].ready(20));
        assert!(!losses.0[0].ready(20 + LOSS_LIFETIME_MS));
        assert_eq!(losses.0[0].signal, Some(11));
        let mut expired = Losses::default();
        expired.record(source(1), 0);
        assert!(expired.0[0].confirmation_pending(CONFIRM_WINDOW_MS - 1));
        assert!(!expired.0[0].confirmation_pending(CONFIRM_WINDOW_MS));
        assert!(!expired.confirm_exit(1, &source(1).process, None, CONFIRM_WINDOW_MS));
        assert!(!expired.0[0].ready(CONFIRM_WINDOW_MS));
    }

    #[test]
    fn duplicates_do_not_renew_identity_or_redisplay_a_notice() {
        let mut losses = Losses::default();
        losses.record(source(1), 0);
        losses.confirm_exit(1, &source(1).process, None, 1);
        losses.0[0].mark_shown(Displayed {
            peer: 9,
            notice_id: "notice".into(),
            context: source(1).context,
        });
        losses.0[0].displayed.take();
        let mut other = source(1);
        other.process.start_ticks = 999;
        losses.record(other, 30);
        assert_eq!(losses.0[0].source.process.start_ticks, 456);
        assert_eq!(losses.0[0].expires_at_ms, 1 + LOSS_LIFETIME_MS);
        assert!(!losses.0[0].ready(31));
    }

    #[test]
    fn capacity_and_reconnection_return_entries_for_observer_cleanup() {
        let mut losses = Losses::default();
        for connection in 1..=MAX_LOSSES as u64 {
            let mut instance = source(connection);
            instance.process.pid = 1000 + connection as u32;
            losses.record(instance, 0);
        }
        assert_eq!(losses.record(source(100), 1).unwrap().source.connection, 1);
        assert_eq!(losses.clear(100).unwrap().source.connection, 100);
        assert_eq!(losses.cancel_host("foreign").len(), 0);
        assert_eq!(losses.cancel_host("host").len(), MAX_LOSSES - 1);
        assert_eq!(losses.entries_mut().count(), 0);
    }

    #[test]
    fn one_process_produces_one_observation_per_project() {
        let mut losses = Losses::default();
        losses.record(source(1), 0);
        let mut second_window = source(2);
        second_window.host.id = "other-window".into();
        second_window.context.host_id = "other-window".into();
        losses.record(second_window, 1);
        assert_eq!(losses.entries_mut().count(), 1);
        let mut other_project = source(3);
        other_project.context.project_id = Some("other-project".into());
        losses.record(other_project, 2);
        assert_eq!(losses.entries_mut().count(), 2);
    }
}
