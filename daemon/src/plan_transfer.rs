//! One-use, exact-target plan-control offers. These session-only capabilities
//! grant no operation or task reporting authority.
use companion_protocol::{ContextRef, Host};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

pub const LIFETIME_MS: u64 = 5 * 60 * 1000;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Participant {
    pub peer: u64,
    pub host: Host,
    pub context: ContextRef,
}
#[derive(Clone)]
pub struct Offer {
    pub source: Participant,
    pub receiver: Participant,
    pub plan_id: String,
    pub evidence_digest: String,
    pub control_revision: u64,
    expires: Instant,
}
#[derive(Default)]
pub struct Transfers(HashMap<String, Offer>);
impl Transfers {
    pub fn issue(
        &mut self,
        source: Participant,
        receiver: Participant,
        plan_id: String,
        evidence_digest: String,
        control_revision: u64,
        now: Instant,
    ) -> Result<String, &'static str> {
        self.0.retain(|_, offer| offer.expires > now);
        if source.peer == receiver.peer {
            return Err("plan_transfer_same_owner");
        }
        if source.context.project_id.is_none()
            || source.context.project_id != receiver.context.project_id
        {
            return Err("plan_transfer_project_mismatch");
        }
        self.0.retain(|_, offer| offer.plan_id != plan_id);
        if self.0.len() >= 32 {
            return Err("plan_transfer_limit");
        }
        let code = crate::storage::random_id().map_err(|_| "plan_transfer_unavailable")?;
        self.0.insert(
            code.clone(),
            Offer {
                source,
                receiver,
                plan_id,
                evidence_digest,
                control_revision,
                expires: now + Duration::from_millis(LIFETIME_MS),
            },
        );
        Ok(code)
    }
    pub fn get(&self, code: &str, now: Instant) -> Option<&Offer> {
        self.0.get(code).filter(|offer| offer.expires > now)
    }
    pub fn consume(&mut self, code: &str) {
        self.0.remove(code);
    }
    pub fn invalidate_peer(&mut self, peer: u64) {
        self.0
            .retain(|_, offer| offer.source.peer != peer && offer.receiver.peer != peer);
    }
    pub fn context_changed(&mut self, peer: u64, context: Option<&ContextRef>) {
        self.0.retain(|_, offer| {
            (offer.source.peer != peer || Some(&offer.source.context) == context)
                && (offer.receiver.peer != peer || Some(&offer.receiver.context) == context)
        });
    }
    pub fn invalidate_plan(&mut self, id: &str) {
        self.0.retain(|_, offer| offer.plan_id != id);
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_protocol::RetirementCapability;
    fn participant(peer: u64) -> Participant {
        Participant {
            peer,
            host: Host {
                id: format!("host-{peer}"),
                incarnation: 1,
                surface_id: "surface".into(),
                retirement: RetirementCapability::NativePresented,
            },
            context: ContextRef {
                host_id: format!("host-{peer}"),
                pane_id: "pane".into(),
                task_id: None,
                project_id: Some("project".into()),
                revision: 1,
            },
        }
    }
    #[test]
    fn offers_are_expiring_one_use_exact_scope_and_superseded() {
        let now = Instant::now();
        let mut transfers = Transfers::default();
        let old = transfers
            .issue(
                participant(1),
                participant(2),
                "plan".into(),
                "a".repeat(64),
                0,
                now,
            )
            .unwrap();
        assert!(companion_protocol::valid_transfer_code(&old));
        assert!(transfers.get(&old, now).is_some());
        assert!(transfers
            .get(&old, now + Duration::from_millis(LIFETIME_MS + 1))
            .is_none());
        let code = transfers
            .issue(
                participant(1),
                participant(3),
                "plan".into(),
                "b".repeat(64),
                1,
                now,
            )
            .unwrap();
        assert!(transfers.get(&old, now).is_none());
        assert_eq!(transfers.get(&code, now).unwrap().receiver.peer, 3);
        let mut changed = participant(3).context;
        changed.revision += 1;
        transfers.context_changed(3, Some(&changed));
        assert!(transfers.get(&code, now).is_none());
        let code = transfers
            .issue(
                participant(1),
                participant(2),
                "plan".into(),
                "c".repeat(64),
                2,
                now,
            )
            .unwrap();
        transfers.consume(&code);
        assert!(transfers.get(&code, now).is_none());
        let code = transfers
            .issue(
                participant(1),
                participant(2),
                "plan".into(),
                "c".repeat(64),
                2,
                now,
            )
            .unwrap();
        transfers.invalidate_plan("plan");
        assert!(transfers.get(&code, now).is_none());
    }
}
