//! Bounded pending and displayed notices for authenticated failed validations.
use crate::shell_validation::{Finding, Receipt};
use companion_protocol::ContextRef;
use std::collections::VecDeque;

const MAX_NOTICES: usize = 64;
const PENDING_LIFETIME_MS: u64 = 5 * 60 * 1000;

pub(crate) struct Displayed {
    pub peer: u64,
    pub notice_id: String,
    pub context: ContextRef,
}

pub(crate) struct Entry {
    pub receipt: Receipt,
    pub finding: Option<Finding>,
    pub expires_at_ms: u64,
    pub displayed: Option<Displayed>,
}

impl Entry {
    pub fn pending(&self, now_ms: u64) -> bool {
        self.displayed.is_none() && now_ms < self.expires_at_ms
    }

    pub fn notice_text(&self) -> String {
        self.finding.as_ref().map_or_else(
            || {
                format!(
                    "任务的第 {} 次验证失败，退出码为 {}。",
                    self.receipt.validation_attempt, self.receipt.exit_code
                )
            },
            Finding::notice_text,
        )
    }
}

#[derive(Default)]
pub(crate) struct Notices(VecDeque<(String, Entry)>);

impl Notices {
    /// The caller checks receipt freshness and current operation provenance.
    /// Return any superseded displayed notice so it can be withdrawn.
    pub fn record(
        &mut self,
        receipt: Receipt,
        finding: Option<Finding>,
        now_ms: u64,
    ) -> Option<Displayed> {
        if receipt.exit_code == 0 || !receipt.valid_for(&receipt.origin_operation_id) {
            return None;
        }
        let replaced = self
            .0
            .iter()
            .position(|(operation, _)| operation == &receipt.origin_operation_id);
        if replaced.is_some_and(|index| self.0[index].1.receipt == receipt) {
            return None;
        }
        let removed = if let Some(index) = replaced {
            self.0.remove(index)
        } else if self.0.len() == MAX_NOTICES {
            let index = self
                .0
                .iter()
                .position(|(_, entry)| entry.displayed.is_none())
                .unwrap_or(0);
            self.0.remove(index)
        } else {
            None
        };
        let finding = finding.filter(|finding| finding.valid_for(&receipt));
        self.0.push_back((
            receipt.origin_operation_id.clone(),
            Entry {
                receipt,
                finding,
                expires_at_ms: now_ms.saturating_add(PENDING_LIFETIME_MS),
                displayed: None,
            },
        ));
        removed.and_then(|(_, entry)| entry.displayed)
    }

    pub fn clear(&mut self, operation: &str) -> Option<Displayed> {
        let index = self.0.iter().position(|(id, _)| id == operation)?;
        self.0.remove(index).and_then(|(_, entry)| entry.displayed)
    }

    pub fn entries_mut(&mut self) -> impl Iterator<Item = (&str, &mut Entry)> {
        self.0
            .iter_mut()
            .map(|(operation, entry)| (operation.as_str(), entry))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(operation: &str) -> Receipt {
        Receipt {
            schema_version: 1,
            origin_operation_id: operation.into(),
            validation_operation_id: "11111111-1111-4111-8111-111111111111".into(),
            run_id: "validation-22222222-2222-4222-8222-222222222222".into(),
            validation_attempt: 1,
            started_at_ms: 10,
            completed_at_ms: 15,
            duration_ms: 5,
            exit_code: 7,
        }
    }

    fn displayed(id: &str) -> Displayed {
        Displayed {
            peer: 1,
            notice_id: id.into(),
            context: ContextRef {
                host_id: "host".into(),
                pane_id: "pane".into(),
                project_id: Some("project".into()),
                task_id: None,
                revision: 1,
            },
        }
    }

    #[test]
    fn duplicate_receipts_preserve_the_deadline_and_replacements_withdraw() {
        let mut notices = Notices::default();
        notices.record(failed("op"), None, 10);
        notices.0[0].1.displayed = Some(displayed("old"));
        assert!(notices.record(failed("op"), None, 20).is_none());
        assert_eq!(notices.0[0].1.expires_at_ms, 10 + PENDING_LIFETIME_MS);
        let mut replacement = failed("op");
        replacement.validation_attempt = 2;
        assert_eq!(
            notices.record(replacement, None, 30).unwrap().notice_id,
            "old"
        );
        assert!(notices.0[0].1.pending(30));
        assert!(!notices.0[0].1.pending(30 + PENDING_LIFETIME_MS));
    }

    #[test]
    fn capacity_evicts_oldest_pending_before_displayed_and_returns_cleanup() {
        let mut notices = Notices::default();
        for index in 0..MAX_NOTICES {
            notices.record(failed(&format!("op-{index}")), None, 0);
        }
        notices.0[0].1.displayed = Some(displayed("keep"));
        assert!(notices.record(failed("next"), None, 1).is_none());
        assert_eq!(notices.0.len(), MAX_NOTICES);
        assert!(!notices.0.iter().any(|(operation, _)| operation == "op-1"));
        for (_, entry) in &mut notices.0 {
            entry.displayed = Some(displayed("shown"));
        }
        assert_eq!(
            notices
                .record(failed("overflow"), None, 2)
                .unwrap()
                .notice_id,
            "shown"
        );
        assert!(notices.clear("overflow").is_none());
        assert_eq!(notices.0.len(), MAX_NOTICES - 1);
    }

    #[test]
    fn success_or_invalid_receipts_do_not_replace_an_existing_failure() {
        let mut notices = Notices::default();
        notices.record(failed("op"), None, 0);
        let mut other = failed("op");
        other.exit_code = 0;
        assert!(notices.record(other.clone(), None, 1).is_none());
        other.exit_code = 7;
        other.schema_version = 2;
        assert!(notices.record(other, None, 2).is_none());
        assert_eq!(notices.0.len(), 1);
        assert_eq!(notices.0[0].1.expires_at_ms, PENDING_LIFETIME_MS);
    }

    #[test]
    fn typed_text_is_attached_once_and_invalid_findings_preserve_generic_failure() {
        use crate::shell_validation::{tests::finding, FindingKind};

        let mut notices = Notices::default();
        let receipt = failed("operation");
        let typed = finding(&receipt, FindingKind::CompilationFailed);
        notices.record(receipt.clone(), Some(typed), 0);
        assert!(notices.0[0].1.notice_text().contains("编译失败"));
        notices.0[0].1.displayed = Some(displayed("shown"));
        assert!(notices.record(receipt.clone(), None, 1).is_none());
        assert_eq!(
            notices.0[0].1.displayed.as_ref().unwrap().notice_id,
            "shown"
        );
        assert!(notices.0[0].1.notice_text().contains("编译失败"));

        let mut next = receipt;
        next.validation_attempt += 1;
        let mut mismatched = finding(&next, FindingKind::TestFailed);
        mismatched.run_id = "validation-stale".into();
        let revoked = notices.record(next, Some(mismatched), 2).unwrap();
        assert_eq!(revoked.notice_id, "shown");
        assert!(notices.0[0].1.finding.is_none());
        assert!(notices.0[0].1.notice_text().contains("验证失败"));
    }
}
