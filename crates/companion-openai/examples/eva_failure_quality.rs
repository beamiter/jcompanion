//! Offline JSON-lines bridge for benchmarking the failed-command review adapter.
//! Input must contain only fictional commands and output.

use companion_openai::{
    failure_review, usage, Config, ContextRef, DecisionVersion, PriceOverride, ReasoningEffort,
    SelectedEvidence, UserTurn, MAX_SELECTION,
};
use companion_protocol::FAILED_COMMAND_QUESTION;
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};
use std::io::{self, BufRead, Write};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Request,
    Response,
}

#[derive(Deserialize)]
struct Header {
    op: Operation,
}

#[derive(Deserialize)]
struct Fixture {
    exit_status: i32,
    command: String,
    output: String,
}

#[derive(Deserialize)]
struct Request {
    #[serde(flatten)]
    fixture: Fixture,
    model: String,
    reasoning_effort: Option<ReasoningEffort>,
    max_output_tokens: u32,
    price_usd_per_mtok: Option<PriceOverride>,
}

#[derive(Deserialize)]
struct Response<'a> {
    #[serde(flatten)]
    fixture: Fixture,
    #[serde(borrow)]
    envelope: &'a RawValue,
    model: Option<String>,
    price_usd_per_mtok: Option<PriceOverride>,
}

impl Fixture {
    fn turn(self) -> UserTurn {
        let context = ContextRef {
            host_id: "eva-quality-example".into(),
            pane_id: "synthetic-pane".into(),
            task_id: None,
            project_id: None,
            revision: 1,
        };
        // Match companion_host::work_card::failed_command_excerpt at the
        // boundary where a native host submits the reviewed text.
        const COMMAND_BYTES: usize = 1024;
        const OUTPUT_OMITTED: &str = "[Earlier output omitted]\n";
        let mut text = format!("Failed command (exit {})\n", self.exit_status);
        text.push_str(&self.command[..self.command.floor_char_boundary(COMMAND_BYTES)]);
        if self.command.len() > COMMAND_BYTES {
            text.push_str("\n[Command shortened]");
        }
        if !self.output.is_empty() {
            text.push_str("\n\nOutput:\n");
            let available = MAX_SELECTION - text.len();
            if self.output.len() > available {
                text.push_str(OUTPUT_OMITTED);
                let start = self.output.len() - (available - OUTPUT_OMITTED.len());
                text.push_str(&self.output[self.output.ceil_char_boundary(start)..]);
            } else {
                text.push_str(&self.output);
            }
        }
        text.retain(|character| character != '\0');
        UserTurn {
            turn_id: "failure-quality".into(),
            context: context.clone(),
            text: FAILED_COMMAND_QUESTION.into(),
            approved_selection: Some(SelectedEvidence {
                context,
                text,
                consent_id: "synthetic-review".into(),
                source_event_id: "synthetic-output".into(),
                captured_at_ms: 1,
            }),
            approved_workspace: None,
        }
    }
}

fn build_request(input: Request) -> Result<Value, companion_openai::Error> {
    let config = Config {
        enabled: true,
        model: input.model,
        structured_outputs: true,
        max_output_tokens: input.max_output_tokens,
        decision: DecisionVersion::V2,
        reasoning_effort: input.reasoning_effort,
        price_usd_per_mtok: input.price_usd_per_mtok,
        disable_prompt_cache: true,
        ..Config::default()
    };
    let bytes = failure_review::request(&config, &input.fixture.turn(), "Eva")?;
    let price = config
        .price()
        .ok_or(companion_openai::Error::InvalidConfig)?;
    let reserved = price.upper_bound(
        bytes.len() as u64 + 2048,
        u64::from(config.max_output_tokens),
    );
    let body: Value =
        serde_json::from_slice(&bytes).map_err(|_| companion_openai::Error::Malformed)?;
    Ok(json!({"body": body, "reserved_micro_usd": reserved}))
}

fn actual_cost(input: &Response<'_>) -> Option<u64> {
    let bytes = input.envelope.get().as_bytes();
    let usage = usage(bytes).ok().flatten()?;
    if usage.service_tier.as_deref() != Some("default") {
        return None;
    }
    let billing = usage.standard_billing()?;
    if billing.cache_read != 0 || billing.cache_write_30m != 0 || billing.cache_write_12h != 0 {
        return None;
    }
    let config = Config {
        model: input.model.clone()?,
        price_usd_per_mtok: input.price_usd_per_mtok,
        ..Config::default()
    };
    config.validate().ok()?;
    let price = config.price()?;
    Some(price.cost(billing.input, billing.output))
}

fn check_response(input: Response<'_>) -> Value {
    let actual = actual_cost(&input);
    let turn = input.fixture.turn();
    let valid = failure_review::selection(&turn).is_some_and(|selection| {
        failure_review::response(200, input.envelope.get().as_bytes(), selection).is_ok()
    });
    json!({"valid": valid, "actual_micro_usd": actual})
}

fn handle_line(line: &str) -> Value {
    match serde_json::from_str::<Header>(line).map(|header| header.op) {
        Ok(Operation::Request) => match serde_json::from_str::<Request>(line) {
            Ok(request) => {
                build_request(request).unwrap_or_else(|error| json!({"error": error.to_string()}))
            }
            Err(_) => json!({"error": "invalid_request"}),
        },
        Ok(Operation::Response) => match serde_json::from_str::<Response<'_>>(line) {
            Ok(response) => check_response(response),
            Err(_) => json!({"valid": false, "actual_micro_usd": null}),
        },
        Err(_) => json!({"error": "invalid_operation"}),
    }
}

fn main() -> io::Result<()> {
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        writeln!(output, "{}", handle_line(&line?))?;
        output.flush()?;
    }
    Ok(())
}
