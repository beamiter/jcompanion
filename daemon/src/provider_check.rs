//! Explicit connection check. Live mode sends only a baked-in fixture and
//! accounts for every emitted request in the locked profile.
use crate::{credentials, providers::CurlTransport, storage, usage_ledger};
use companion_cognition::{
    budget::{Lane, Settled},
    tools::{self, ToolCall},
    world::{Scope, World},
};
use companion_openai::{
    self as adapter, Config, ContextRef, DecisionVersion, Error, Step, UserTurn,
};
use companion_protocol::provider::ModelRole;
use serde_json::json;
use std::{
    ffi::OsString,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[path = "provider_acceptance.rs"]
mod acceptance;

const SMOKE_LIMIT_MICRO_USD: u64 = 10_000;
const MAX_SMOKE_REQUESTS: u32 = 4;

pub fn run(arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let invalid = || {
        io::Error::other(
            "usage: jcompaniond --provider-check PRIVATE_PROFILE [--role fast|work|deep] [--plan|--live [--acceptance-fixture text|grounded|tools | --connection-fixture | --cancel-after-ms 1..10000]]",
    )
    };
    let mut arguments = arguments.peekable();
    let dir = PathBuf::from(arguments.next().ok_or_else(invalid)?);
    let role = if arguments.peek().is_some_and(|arg| arg == "--role") {
        arguments.next();
        match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
            Some("fast") => ModelRole::Fast,
            Some("work") => ModelRole::Work,
            Some("deep") => ModelRole::Deep,
            _ => return Err(invalid()),
        }
    } else {
        ModelRole::Work
    };
    let (live, plan) = match arguments.next().as_deref().and_then(|arg| arg.to_str()) {
        None => (false, false),
        Some("--live") => (true, false),
        Some("--plan") => (false, true),
        _ => return Err(invalid()),
    };
    let (connection_fixture, cancel_after, acceptance_fixture) = match arguments.next() {
        None => (false, None, None),
        Some(flag) if (live || plan) && flag == "--acceptance-fixture" => (
            false,
            None,
            Some(
                arguments
                    .next()
                    .as_deref()
                    .and_then(|v| v.to_str())
                    .and_then(acceptance::Fixture::parse)
                    .ok_or_else(invalid)?,
            ),
        ),
        Some(flag) if live && flag == "--connection-fixture" => (true, None, None),
        Some(flag) if live && flag == "--cancel-after-ms" => (
            false,
            Some(
                arguments
                    .next()
                    .and_then(|arg| arg.to_str()?.parse::<u64>().ok())
                    .filter(|ms| (1..=10_000).contains(ms))
                    .ok_or_else(invalid)?,
            ),
            None,
        ),
        _ => return Err(invalid()),
    };
    if arguments.next().is_some() {
        return Err(invalid());
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|_| io::Error::other("provider_profile"))?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other("provider_profile_not_private"));
    }
    let config = crate::read_provider_config(&dir).map_err(io::Error::other)?;
    config.validate().map_err(io::Error::other)?;
    let mut config = config.resolve_role(role).map_err(io::Error::other)?;
    // The plan path deliberately branches before any credential resolution.
    if plan || acceptance_fixture.is_some() {
        return acceptance::run(
            &dir,
            config,
            acceptance_fixture.unwrap_or(acceptance::Fixture::Grounded),
            live,
        );
    }
    if connection_fixture {
        config.max_output_tokens = config.max_output_tokens.min(64);
        config.timeout_ms = config.timeout_ms.min(15_000);
    }
    let credential = credentials::resolve(&config.credential, &AtomicBool::new(false));
    let status = match &credential {
        Ok(_) => "available".to_owned(),
        Err(error) => error.to_string(),
    };
    println!(
        "{}",
        json!({
            "check": "local",
            "enabled": config.enabled,
            "model": config.model,
            "role": role,
            "credential_source": config.credential.source(),
            "credential_status": status,
            "known_price": config.price().is_some(),
            "price_version": companion_cognition::budget::PRICE_VERSION,
            "live_cap_micro_usd": live.then_some(SMOKE_LIMIT_MICRO_USD),
        })
    );
    // The check only reports presence. Curl resolves its own key at send time.
    credential.map_err(io::Error::other)?;
    if live {
        return smoke(&dir, config, cancel_after, connection_fixture);
    }
    Ok(())
}

fn smoke(
    dir: &Path,
    config: Config,
    cancel_after: Option<u64>,
    connection_fixture: bool,
) -> io::Result<()> {
    if !config.enabled || config.max_requests_per_session == 0 {
        return Err(io::Error::other("provider_disabled"));
    }
    let price = config
        .price()
        .ok_or_else(|| io::Error::other("provider_price_unknown"))?;
    let _lock =
        storage::Store::open(dir).map_err(|_| io::Error::other("provider_profile_in_use"))?;
    let mut budget = usage_ledger::Book::open(dir);
    let mut limits = config.budget_limits();
    limits.daily_micro_usd = limits.daily_micro_usd.min(SMOKE_LIMIT_MICRO_USD);
    let turn = UserTurn {
        turn_id: format!("smoke-{}", storage::random_id()?),
        context: ContextRef {
            host_id: "smoke".into(),
            pane_id: "smoke".into(),
            task_id: None,
            project_id: None,
            revision: 0,
        },
        text: if config.tools {
            "Use list_goals with an empty argument object exactly once. Say how many goals were returned."
        } else {
            "Say Eva is ready. This is a connectivity check."
        }.into(),
        approved_selection: None,
        approved_workspace: None,
    };
    let identity = "Eva";
    let snapshot = World::default().snapshot(Scope::of(&turn.context));
    let targets = Default::default();
    let (mut body, mut tools) = if connection_fixture {
        (
            adapter::connection_test_request(&config).map_err(io::Error::other)?,
            None,
        )
    } else if config.tools {
        let (body, tools) =
            adapter::start_tools(&config, &turn, identity, &snapshot).map_err(io::Error::other)?;
        (body, Some(tools))
    } else {
        let body = if config.decision == DecisionVersion::V2 {
            adapter::request_v2(&config, &turn, identity, &snapshot)
        } else {
            adapter::request(&config, &turn, identity, &[], &targets)
        }
        .map_err(io::Error::other)?;
        (body, None)
    };
    let rounds = config.max_requests_per_session.min(MAX_SMOKE_REQUESTS);
    let mut tool_seen = false;
    for attempt in 0..rounds {
        let reservation = format!("{}-{attempt}", turn.turn_id);
        let upper = budget
            .reserve(
                &reservation,
                Lane::User,
                &config.model,
                price,
                body.len() as u64,
                u64::from(config.max_output_tokens),
                &limits,
            )
            .map_err(|err| io::Error::other(err.as_str()))?;
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(ms) = cancel_after {
            let cancel = Arc::clone(&cancel);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(ms));
                cancel.store(true, Ordering::Release);
            });
        }
        let started = Instant::now();
        let mut first_output_ms = None;
        let result = CurlTransport.send_observed(&config, &body, &cancel, || {
            first_output_ms = Some(started.elapsed().as_millis());
        });
        let elapsed_ms = started.elapsed().as_millis();
        let usage = result.as_ref().ok().and_then(|(status, bytes)| {
            (200..300)
                .contains(status)
                .then(|| adapter::usage(bytes).ok().flatten())
                .flatten()
        });
        let settled = if result.as_ref().err().is_some_and(Error::before_dispatch) {
            budget.release(&reservation);
            None
        } else {
            budget.settle(
                &reservation,
                usage.as_ref().and_then(adapter::Usage::standard_billing),
            )
        };
        let (accounting, amount) = match settled {
            Some(Settled::Usage(amount)) => ("provider_usage", amount),
            Some(Settled::Unknown(amount)) => ("unknown_billing", amount),
            None => ("released_before_dispatch", 0),
        };
        println!(
            "{}",
            json!({
                "check": "live",
                "attempt": attempt + 1,
                "fixture": if connection_fixture { "connection" } else { "dialogue" },
                "model": config.model,
                "stream": config.stream,
                "elapsed_ms": elapsed_ms,
                "first_output_text_ms": first_output_ms,
                "http": result.as_ref().ok().map(|(status, _)| *status),
                "reserved_micro_usd": upper,
                "accounting": accounting,
                "estimated_micro_usd": amount,
                "usage": usage,
            })
        );
        let (status, bytes) = result.map_err(io::Error::other)?;
        if connection_fixture {
            adapter::connection_test_response(&config, status, &bytes).map_err(io::Error::other)?;
            println!("{{\"result\":\"connection_fixture_verified\"}}");
        } else if let Some(dialogue) = tools.as_mut() {
            match adapter::response_step(status, &bytes).map_err(io::Error::other)? {
                (Step::Call(call), carried)
                    if !tool_seen
                        && tools::parse_call(&call.name, &call.arguments)
                            == Ok(ToolCall::ListGoals) =>
                {
                    tool_seen = true;
                    body = dialogue
                        .continue_with(
                            &config,
                            carried,
                            &call,
                            r#"{"status":"ok","data":{"goals":[]}}"#,
                        )
                        .map_err(io::Error::other)?;
                    continue;
                }
                (Step::Final(_), _) if tool_seen => {
                    println!("{{\"result\":\"tool_and_strict_schema_verified\"}}")
                }
                _ => return Err(io::Error::other("provider_fixture_tool_not_completed")),
            }
        } else if config.decision == DecisionVersion::V2 {
            adapter::response_v2(status, &bytes).map_err(io::Error::other)?;
            println!("{{\"result\":\"strict_schema_verified\"}}");
        } else {
            adapter::response(&config, status, &bytes, &targets).map_err(io::Error::other)?;
            println!("{{\"result\":\"reply_verified\"}}");
        }
        return Ok(());
    }
    Err(io::Error::other("provider_fixture_request_limit"))
}
