//! Shared provider settings and per-turn model selection.
use crate::work_card::DialogueStatus;
use companion_protocol::{
    provider::{
        CloudMode, ConnectionPhase, ConnectionTestView, CredentialStatus, ModelRole, ModelView,
        ProviderView,
    },
    ContextRef, Reply, Request, SelectionEvidence,
};

#[derive(Default)]
pub struct ProviderCard {
    view: Option<ProviderView>,
    test: Option<ConnectionTestView>,
    check_queued: bool,
    revision: u64,
}

impl ProviderCard {
    pub fn view(&self) -> Option<&ProviderView> {
        self.view.as_ref()
    }

    pub fn test(&self) -> Option<&ConnectionTestView> {
        self.test.as_ref()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    // The protocol has no check ID. A second click must not dispatch another
    // paid probe while the first is still in the worker queue.
    pub(crate) fn begin_check(&mut self) -> Result<(), &'static str> {
        if self.check_queued
            || self
                .test()
                .is_some_and(|t| t.phase == ConnectionPhase::Checking)
        {
            return Err("A connection check is already in progress.");
        }
        self.check_queued = true;
        Ok(())
    }

    pub(crate) fn observe(&mut self, reply: &Reply) -> bool {
        match reply {
            Reply::ProviderState { view } => {
                if self.view.as_ref() != Some(view) {
                    self.view = Some(view.clone());
                    self.revision = self.revision.wrapping_add(1);
                }
            }
            Reply::ProviderCheckResult { view } => {
                self.check_queued = false;
                self.test = Some(view.clone());
                self.revision = self.revision.wrapping_add(1);
            }
            // A refusal before dispatch may arrive instead of a check result.
            // Keep the gate's error path and any acknowledged check intact.
            Reply::OperationError { operation, reason }
                if operation == "provider_controls"
                    || operation == "host_admission" && reason == "host_not_admitted"
                    || operation == "privacy" && reason == "desktop_locked_or_unknown" =>
            {
                self.check_queued = false;
                return false;
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn disconnect(&mut self) {
        self.check_queued = false;
        if self.view.take().is_some() | self.test.take().is_some() {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn dialogue(
        &self,
        role: ModelRole,
        turn_id: String,
        context: ContextRef,
        text: String,
        approved_selection: Option<SelectionEvidence>,
    ) -> Result<Request, &'static str> {
        if role == ModelRole::Work {
            return Ok(Request::DialogueStart {
                turn_id,
                context,
                text,
                approved_selection,
            });
        }
        if !self.view.as_ref().is_some_and(|view| {
            view.mode != CloudMode::Local && view.models.iter().any(|model| model.role == role)
        }) {
            return Err("That model choice is unavailable.");
        }
        Ok(Request::DialogueStartRouted {
            turn_id,
            context,
            text,
            approved_selection,
            role,
        })
    }
}

pub fn role_label(role: ModelRole) -> &'static str {
    match role {
        ModelRole::Fast => "Quick answer",
        ModelRole::Work => "Work",
        ModelRole::Deep => "Deep analysis",
    }
}

pub fn mode_label(mode: CloudMode) -> &'static str {
    match mode {
        CloudMode::Local => "Local companion",
        CloudMode::OnDemand => "Cloud on demand",
        CloudMode::Limited => "Limited proactive suggestions",
    }
}

// Keep cent precision for whole prices without rounding away smaller amounts.
fn usd(amount: u64) -> String {
    let fraction = format!("{:06}", amount % 1_000_000);
    let digits = fraction.trim_end_matches('0').len().max(2);
    format!("${}.{}", amount / 1_000_000, &fraction[..digits])
}

pub fn model_label(model: &ModelView) -> String {
    format!(
        "{} · {} · {}/{} per 1M input/output tokens",
        role_label(model.role),
        model.model,
        usd(model.input_micro_usd_per_mtok),
        usd(model.output_micro_usd_per_mtok),
    )
}

pub fn provider_summary(view: &ProviderView) -> String {
    let credential = match view.credential_status {
        CredentialStatus::Unchecked if view.credential_source.is_some() => {
            "Credential check available"
        }
        CredentialStatus::Unchecked => "No provider is configured",
        CredentialStatus::Available => "Credential available",
        CredentialStatus::Missing => "Credential missing",
        CredentialStatus::Unsafe => "Credential file permissions need attention",
        CredentialStatus::Unavailable => "Credential store unavailable",
    };
    let mut status = format!("{} · {credential}", mode_label(view.mode));
    if view.maximum_mode == CloudMode::Local {
        return status;
    }
    status.push_str(&format!(
        "\nLocal budget available today {}",
        usd(view.remaining_today_micro_usd),
    ));
    if let Some(month) = view.remaining_month_micro_usd {
        status.push_str(&format!(" · this month {}", usd(month)));
    }
    if view.unknown_billing > 0 {
        let count = view.unknown_billing;
        let unit = if count == 1 { "request" } else { "requests" };
        status.push_str(&format!(
            "\nUnknown usage today · {count} {unit} counted in full against the local budget"
        ));
    }
    status
}

pub fn connection_summary(view: &ConnectionTestView) -> String {
    if view.phase == ConnectionPhase::Checking {
        return format!("Checking {}…", role_label(view.role));
    }
    let mut message = match view.status.as_str() {
        "connected" => format!("{} connection verified", role_label(view.role)),
        "credential_available" => "Credential available locally".into(),
        "provider_Cancelled" => "Connection check cancelled".into(),
        "provider_Budget" => "Check blocked by the test limit, request cap or local budget.".into(),
        _ => DialogueStatus::from_wire(&view.status).text.to_owned(),
    };
    if let Some(amount) = view.estimated_micro_usd {
        let label = if view.usage_reported {
            "Local cost estimate"
        } else {
            "Usage unknown · full reservation counted locally"
        };
        message.push_str(&format!("\n{label} {}", usd(amount)));
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_protocol::provider::CredentialSource;

    #[test]
    fn model_rates_and_balances_preserve_micro_dollars() {
        let model = ModelView {
            role: ModelRole::Fast,
            model: "small".into(),
            input_micro_usd_per_mtok: 1,
            output_micro_usd_per_mtok: 1234567,
            price_version: "custom".into(),
            max_output_tokens: 128,
        };
        assert!(model_label(&model).contains("$0.000001/$1.234567"));
        let mut view = ProviderView {
            mode: CloudMode::OnDemand,
            maximum_mode: CloudMode::OnDemand,
            credential_source: Some(CredentialSource::Environment),
            credential_status: CredentialStatus::Available,
            models: vec![model],
            remaining_today_micro_usd: 49,
            remaining_month_micro_usd: Some(1_999_999),
            unknown_billing: 2,
            connection_test_limit_micro_usd: 10_000,
        };
        let text = provider_summary(&view);
        assert!(text.contains("$0.000049") && text.contains("$1.999999"));
        assert!(text.contains("2 requests") && text.contains("counted in full"));
        assert!(!text.contains("pending"));
        view.unknown_billing = 0;
        view.remaining_month_micro_usd = None;
        let text = provider_summary(&view);
        assert!(!text.contains("counted") && !text.contains("month"));
    }

    #[test]
    fn completed_probes_distinguish_unreported_usage_from_an_open_reservation() {
        let mut result = ConnectionTestView {
            role: ModelRole::Deep,
            phase: ConnectionPhase::Finished,
            status: "provider_Cancelled".into(),
            estimated_micro_usd: Some(99),
            usage_reported: false,
        };
        let text = connection_summary(&result);
        assert!(text.contains("check cancelled") && text.contains("counted locally"));
        assert!(text.contains("$0.000099") && !text.contains("Reply stopped"));
        result.status = "connected".into();
        result.usage_reported = true;
        let text = connection_summary(&result);
        assert!(text.contains("connection verified") && text.contains("Local cost estimate"));
        result.status = "provider_Budget".into();
        result.estimated_micro_usd = None;
        result.usage_reported = false;
        let text = connection_summary(&result);
        assert!(text.contains("test limit") && !text.contains('$'));
    }
}
