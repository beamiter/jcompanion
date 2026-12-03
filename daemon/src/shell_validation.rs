//! Status-only validation provenance read from the authenticated Workspace host.
use companion_protocol::AgentValidation;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub schema_version: u32,
    pub origin_operation_id: String,
    pub validation_operation_id: String,
    pub run_id: String,
    pub validation_attempt: u64,
    pub started_at_ms: u64,
    pub completed_at_ms: u64,
    pub duration_ms: u64,
    pub exit_code: i32,
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

impl Receipt {
    pub fn valid_for(&self, operation_id: &str) -> bool {
        self.schema_version == 1
            && self.origin_operation_id == operation_id
            && canonical_uuid(&self.validation_operation_id)
            && self
                .run_id
                .strip_prefix("validation-")
                .is_some_and(canonical_uuid)
            && self.validation_attempt > 0
            && self.started_at_ms > 0
            && self.started_at_ms <= self.completed_at_ms
            && (0..=255).contains(&self.exit_code)
    }

    pub fn matches_validation(&self, validation: Option<AgentValidation>) -> bool {
        matches!(
            (self.exit_code, validation),
            (0, Some(AgentValidation::Passed)) | (1..=255, Some(AgentValidation::Failed))
        ) || validation == Some(AgentValidation::Inconclusive)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn receipt(operation: &str) -> Receipt {
        Receipt {
            schema_version: 1,
            origin_operation_id: operation.into(),
            validation_operation_id: "11111111-1111-4111-8111-111111111111".into(),
            run_id: "validation-22222222-2222-4222-8222-222222222222".into(),
            validation_attempt: 1,
            started_at_ms: 10,
            completed_at_ms: 15,
            duration_ms: 5,
            exit_code: 0,
        }
    }

    #[test]
    fn only_bound_versioned_status_receipts_are_accepted() {
        let valid = receipt("operation");
        assert!(valid.valid_for("operation"));
        assert!(valid.matches_validation(Some(AgentValidation::Passed)));
        assert!(!valid.valid_for("another-operation"));
        assert!(!valid.matches_validation(Some(AgentValidation::Failed)));
        assert!(!valid.matches_validation(Some(AgentValidation::Running)));
        assert!(valid.matches_validation(Some(AgentValidation::Inconclusive)));
        assert!(!valid.matches_validation(None));
        for mutate in [
            |r: &mut Receipt| r.schema_version = 2,
            |r: &mut Receipt| r.validation_operation_id = "invalid".into(),
            |r: &mut Receipt| {
                r.validation_operation_id = "AAAAAAAA-1111-4111-8111-111111111111".into()
            },
            |r: &mut Receipt| r.run_id = "other-22222222-2222-4222-8222-222222222222".into(),
            |r: &mut Receipt| r.validation_attempt = 0,
            |r: &mut Receipt| r.started_at_ms = 0,
            |r: &mut Receipt| r.completed_at_ms = 9,
            |r: &mut Receipt| r.exit_code = -1,
            |r: &mut Receipt| r.exit_code = 256,
        ] {
            let mut invalid = valid.clone();
            mutate(&mut invalid);
            assert!(!invalid.valid_for("operation"));
        }
        let mut failed = valid;
        failed.exit_code = 7;
        assert!(failed.matches_validation(Some(AgentValidation::Failed)));
        assert!(!failed.matches_validation(Some(AgentValidation::Passed)));
    }
}
