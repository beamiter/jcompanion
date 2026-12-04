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

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    CompilationFailed,
    TestFailed,
    TestRegression,
}

/// A bounded interpretation returned only by the opt-in Workspace query.
/// The existing shell receipt remains the authority for this exact attempt.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub schema_version: u32,
    pub origin_operation_id: String,
    pub validation_operation_id: String,
    pub run_id: String,
    pub validation_attempt: u64,
    pub kind: FindingKind,
    pub count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_attempt: Option<u64>,
}

impl Finding {
    pub fn valid_for(&self, receipt: &Receipt) -> bool {
        self.schema_version == 1
            && receipt.valid_for(&self.origin_operation_id)
            && receipt.exit_code != 0
            && self.validation_operation_id == receipt.validation_operation_id
            && self.run_id == receipt.run_id
            && self.validation_attempt == receipt.validation_attempt
            && (1..=1024).contains(&self.count)
            && match self.kind {
                FindingKind::TestRegression => self
                    .baseline_attempt
                    .is_some_and(|baseline| baseline > 0 && baseline < self.validation_attempt),
                FindingKind::CompilationFailed | FindingKind::TestFailed => {
                    self.baseline_attempt.is_none()
                }
            }
    }

    pub fn notice_text(&self) -> String {
        let attempt = self.validation_attempt;
        let count = self.count;
        match self.kind {
            FindingKind::CompilationFailed => {
                format!("任务的第 {attempt} 次验证发现编译失败，记录到 {count} 条编译错误。")
            }
            FindingKind::TestFailed => {
                format!("任务的第 {attempt} 次验证发现 {count} 个测试失败。")
            }
            FindingKind::TestRegression => format!(
                "任务的第 {attempt} 次验证发现 {count} 个测试回归。这些测试在第 {} 次验证中通过。",
                self.baseline_attempt
                    .expect("validated regression baseline"),
            ),
        }
    }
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
pub(crate) mod tests {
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

    pub(crate) fn finding(receipt: &Receipt, kind: FindingKind) -> Finding {
        Finding {
            schema_version: 1,
            origin_operation_id: receipt.origin_operation_id.clone(),
            validation_operation_id: receipt.validation_operation_id.clone(),
            run_id: receipt.run_id.clone(),
            validation_attempt: receipt.validation_attempt,
            kind,
            count: 2,
            baseline_attempt: (kind == FindingKind::TestRegression)
                .then_some(receipt.validation_attempt.saturating_sub(1)),
        }
    }

    #[test]
    fn typed_findings_require_exact_failed_receipts_and_a_prior_regression_attempt() {
        let mut failed = receipt("operation");
        failed.exit_code = 7;
        failed.validation_attempt = 3;
        for (kind, label) in [
            (FindingKind::CompilationFailed, "编译失败"),
            (FindingKind::TestFailed, "测试失败"),
            (FindingKind::TestRegression, "测试回归"),
        ] {
            let valid = finding(&failed, kind);
            assert!(valid.valid_for(&failed));
            assert!(valid.notice_text().contains(label));
            assert!(!valid.valid_for(&receipt("operation")));
        }
        let valid = finding(&failed, FindingKind::TestRegression);
        for mutate in [
            |finding: &mut Finding| finding.schema_version = 2,
            |finding: &mut Finding| finding.origin_operation_id = "other-operation".into(),
            |finding: &mut Finding| finding.validation_operation_id = "other-run".into(),
            |finding: &mut Finding| finding.run_id = "validation-other".into(),
            |finding: &mut Finding| finding.validation_attempt = 4,
            |finding: &mut Finding| finding.count = 0,
            |finding: &mut Finding| finding.count = 1025,
            |finding: &mut Finding| finding.baseline_attempt = None,
            |finding: &mut Finding| finding.baseline_attempt = Some(0),
            |finding: &mut Finding| finding.baseline_attempt = Some(3),
            |finding: &mut Finding| finding.baseline_attempt = Some(4),
        ] {
            let mut invalid = valid.clone();
            mutate(&mut invalid);
            assert!(!invalid.valid_for(&failed));
        }
        let mut unexpected_baseline = finding(&failed, FindingKind::CompilationFailed);
        unexpected_baseline.baseline_attempt = Some(1);
        assert!(!unexpected_baseline.valid_for(&failed));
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
