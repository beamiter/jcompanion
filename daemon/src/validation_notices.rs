//! Bounded pending and displayed notices for authenticated failed validations.
use crate::shell_validation::{Finding, Receipt};
use companion_protocol::ContextRef;
use std::collections::VecDeque;

const MAX_NOTICES: usize = 64;
const PENDING_LIFETIME_MS: u64 = 5 * 60 * 1000;
const MAX_PLAN_DESTINATIONS: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Audience {
    Origin,
    Plan(crate::plan_runtime::PlanValidationGrant),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Displayed {
    pub peer: u64,
    pub notice_id: String,
    pub context: ContextRef,
    pub audience: Audience,
    pub body: companion_protocol::Token,
}

struct PlanDestination {
    plan_id: String,
    host_id: String,
    pane_id: String,
}

pub(crate) struct Entry {
    pub receipt: Receipt,
    pub finding: Option<Finding>,
    pub expires_at_ms: u64,
    pub displayed: Option<Displayed>,
    origin_seen: bool,
    plan_destinations: Vec<PlanDestination>,
}

impl Entry {
    pub fn pending(&self, now_ms: u64) -> bool {
        self.displayed.is_none() && now_ms < self.expires_at_ms
    }

    pub fn can_display(&self, now_ms: u64, audience: &Audience, context: &ContextRef) -> bool {
        if !self.pending(now_ms) {
            return false;
        }
        match audience {
            Audience::Origin => !self.origin_seen,
            Audience::Plan(grant) => {
                self.plan_destinations.len() < MAX_PLAN_DESTINATIONS
                    && !self.plan_destinations.iter().any(|destination| {
                        destination.plan_id == grant.plan_id
                            && destination.host_id == context.host_id
                            && destination.pane_id == context.pane_id
                    })
            }
        }
    }

    pub fn mark_displayed(&mut self, displayed: Displayed) {
        match &displayed.audience {
            Audience::Origin => self.origin_seen = true,
            Audience::Plan(grant) => {
                let seen = self.plan_destinations.iter().any(|destination| {
                    destination.plan_id == grant.plan_id
                        && destination.host_id == displayed.context.host_id
                        && destination.pane_id == displayed.context.pane_id
                });
                if !seen && self.plan_destinations.len() < MAX_PLAN_DESTINATIONS {
                    self.plan_destinations.push(PlanDestination {
                        plan_id: grant.plan_id.clone(),
                        host_id: displayed.context.host_id.clone(),
                        pane_id: displayed.context.pane_id.clone(),
                    });
                }
            }
        }
        self.displayed = Some(displayed);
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
                origin_seen: false,
                plan_destinations: Vec::new(),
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
            audience: Audience::Origin,
            body: companion_protocol::Token {
                companion_id: "eva".into(),
                host_id: "host".into(),
                incarnation: 1,
                boot_id: "boot".into(),
                epoch: 1,
                surface_id: "surface".into(),
            },
        }
    }

    #[test]
    fn duplicate_receipts_preserve_the_deadline_and_replacements_withdraw() {
        let mut notices = Notices::default();
        notices.record(failed("op"), None, 10);
        notices.0[0].1.mark_displayed(displayed("old"));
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
        notices.0[0].1.mark_displayed(displayed("keep"));
        assert!(notices.record(failed("next"), None, 1).is_none());
        assert_eq!(notices.0.len(), MAX_NOTICES);
        assert!(!notices.0.iter().any(|(operation, _)| operation == "op-1"));
        for (_, entry) in &mut notices.0 {
            entry.mark_displayed(displayed("shown"));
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
        notices.0[0].1.mark_displayed(displayed("shown"));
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

    fn plan_audience(revision: u64) -> Audience {
        Audience::Plan(crate::plan_runtime::PlanValidationGrant {
            plan_id: "plan-shared".into(),
            control_revision: revision,
            origin: displayed("source").context,
            task_id: "native-task".into(),
        })
    }

    #[test]
    fn withdrawn_notices_can_reach_an_unseen_receiver_without_aba_reposts() {
        let mut notices = Notices::default();
        notices.record(failed("op"), None, 0);
        let entry = &mut notices.0[0].1;
        let origin = displayed("origin");
        assert!(entry.can_display(1, &Audience::Origin, &origin.context));
        entry.mark_displayed(origin);
        assert!(!entry.can_display(2, &plan_audience(1), &displayed("other").context));
        let revoked = entry.displayed.take().unwrap();
        assert_eq!(revoked.notice_id, "origin");
        assert!(!entry.can_display(3, &Audience::Origin, &revoked.context));

        let mut receiver = displayed("receiver");
        receiver.context.host_id = "receiver".into();
        receiver.body.host_id = "receiver".into();
        receiver.audience = plan_audience(1);
        assert!(entry.can_display(4, &receiver.audience, &receiver.context));
        entry.mark_displayed(receiver.clone());
        let mut new_body = receiver.clone();
        new_body.body.epoch += 1;
        assert_ne!(entry.displayed.as_ref().unwrap(), &new_body);
        let mut aba = receiver.clone();
        aba.audience = plan_audience(3);
        aba.context.revision += 1;
        aba.body.epoch += 1;
        assert_ne!(entry.displayed.as_ref().unwrap(), &aba);
        entry.displayed.take();
        assert!(!entry.can_display(5, &aba.audience, &aba.context));
        let mut next = aba;
        next.context.pane_id = "next-pane".into();
        assert!(entry.can_display(6, &next.audience, &next.context));
        entry.mark_displayed(next);
        entry.displayed.take();
        assert!(!entry.can_display(PENDING_LIFETIME_MS, &plan_audience(5), &revoked.context));
    }

    #[test]
    fn duplicate_receipts_keep_seen_routes_and_new_attempts_reset_them() {
        let mut notices = Notices::default();
        notices.record(failed("op"), None, 10);
        let original = displayed("origin");
        notices.0[0].1.mark_displayed(original.clone());
        notices.0[0].1.displayed.take();
        notices.record(failed("op"), None, 100);
        assert_eq!(notices.0[0].1.expires_at_ms, 10 + PENDING_LIFETIME_MS);
        assert!(!notices.0[0]
            .1
            .can_display(101, &Audience::Origin, &original.context));
        let mut newer = failed("op");
        newer.validation_attempt += 1;
        notices.record(newer, None, 200);
        assert!(notices.0[0]
            .1
            .can_display(201, &Audience::Origin, &original.context));
        assert_eq!(notices.0[0].1.expires_at_ms, 200 + PENDING_LIFETIME_MS);
    }

    #[test]
    fn plan_destinations_are_bounded_without_forgetting_seen_routes() {
        let mut notices = Notices::default();
        notices.record(failed("op"), None, 0);
        let entry = &mut notices.0[0].1;
        for index in 0..MAX_PLAN_DESTINATIONS {
            let mut destination = displayed("route");
            destination.context.pane_id = format!("pane-{index}");
            destination.audience = plan_audience(1);
            assert!(entry.can_display(1, &destination.audience, &destination.context));
            entry.mark_displayed(destination);
            entry.displayed.take();
        }
        let unseen = displayed("unseen");
        assert!(!entry.can_display(2, &plan_audience(2), &unseen.context));
        assert_eq!(entry.plan_destinations.len(), MAX_PLAN_DESTINATIONS);
        assert!(entry.can_display(3, &Audience::Origin, &unseen.context));
    }
}
