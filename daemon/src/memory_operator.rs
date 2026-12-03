//! Explicit local confidence review through the normal authenticated host IPC.
use companion_client::{terminal_safe_json, Client};
use companion_protocol::*;
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

fn usage() -> io::Error {
    io::Error::other("usage: jcompaniond --memory-confidence ENTRY_ID --scope global|project:ID|task:ID --value 0..1000|unknown [--half-life-ms INTERVAL] [--socket PATH]")
}

fn wait(client: &mut Client, matches: impl Fn(&Reply) -> bool) -> io::Result<Reply> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        for reply in client.poll()? {
            match &reply {
                Reply::Rejected { reason } | Reply::OperationError { reason, .. } => {
                    return Err(io::Error::other(reason.clone()));
                }
                Reply::MemoryResult { status, .. }
                    if !matches!(
                        status.as_str(),
                        "committed"
                            | "cancelled"
                            | "paused"
                            | "resumed"
                            | "management_scope_granted_not_model_access"
                    ) =>
                {
                    return Err(io::Error::other(status.clone()));
                }
                _ => {}
            }
            if matches(&reply) {
                return Ok(reply);
            }
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "memory outcome unknown; inspect the same entry before retrying",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn confirm(value: serde_json::Value) -> io::Result<bool> {
    println!("{}", terminal_safe_json(&value));
    print!("Approve this exact review? [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim() == "y")
}

pub fn run(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let id: i64 = arguments
        .next()
        .and_then(|s| s.into_string().ok())
        .and_then(|s| s.parse().ok())
        .filter(|id| *id > 0 && *id < i64::MAX)
        .ok_or_else(usage)?;
    let (mut scope, mut value, mut socket) = (None, None, None);
    let mut half_life_ms = None;
    while let Some(flag) = arguments.next() {
        let argument = arguments.next().ok_or_else(usage)?;
        match flag.to_str() {
            Some("--scope") if scope.is_none() => {
                let argument = argument.to_str().ok_or_else(usage)?;
                scope = Some(if argument == "global" {
                    MemoryScope::Global
                } else if let Some(id) = argument.strip_prefix("project:") {
                    MemoryScope::Project(id.into())
                } else if let Some(id) = argument.strip_prefix("task:") {
                    MemoryScope::Task(id.into())
                } else {
                    return Err(usage());
                });
            }
            Some("--value") if value.is_none() => {
                value = Some(if argument == "unknown" {
                    None
                } else {
                    Some(
                        argument
                            .to_str()
                            .and_then(|s| s.parse::<u16>().ok())
                            .filter(|value| *value <= 1000)
                            .ok_or_else(usage)?,
                    )
                });
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(argument)),
            Some("--half-life-ms") if half_life_ms.is_none() => {
                half_life_ms = Some(
                    argument
                        .to_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .filter(|value| *value > 0 && *value <= i64::MAX as u64)
                        .ok_or_else(usage)?,
                );
            }
            _ => return Err(usage()),
        }
    }
    let scope = scope.filter(valid_scope).ok_or_else(usage)?;
    let confidence_permille = value.ok_or_else(usage)?;
    if confidence_permille.is_none() && half_life_ms.is_some() {
        return Err(usage());
    }
    let socket = socket
        .or_else(|| std::env::var_os("EVA_COMPANION_SOCKET").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(|p| PathBuf::from(p).join("jcompanion/eva.sock"))
        })
        .ok_or_else(|| io::Error::other("select the local daemon with --socket"))?;
    let session =
        std::env::var("XDG_SESSION_ID").map_err(|_| io::Error::other("XDG_SESSION_ID required"))?;
    let host_id = format!(
        "memory-review-{}-{}",
        std::process::id(),
        crate::storage::random_id()?
    );
    let context = ContextRef {
        host_id: host_id.clone(),
        pane_id: "memory-review".into(),
        task_id: None,
        project_id: None,
        revision: 1,
    };
    let mut client = Client::connect_with_features(
        socket,
        session,
        Host {
            id: host_id,
            incarnation: 1,
            surface_id: "local-memory-cli".into(),
            retirement: RetirementCapability::None,
        },
        vec![
            HostFeature::WithdrawalResumeV1,
            HostFeature::DialogueHistoryV1,
            HostFeature::VoiceTextV1,
            HostFeature::CognitionNoticeV1,
            HostFeature::CognitionProposalV1,
            HostFeature::MemoryManagementMetadataV1,
            HostFeature::MemoryConfidenceV1,
        ],
    )?;
    let Reply::HostAccepted {
        features,
        connection_nonce,
        ..
    } = wait(&mut client, |r| matches!(r, Reply::HostAccepted { .. }))?
    else {
        unreachable!()
    };
    if !features.contains(&HostFeature::MemoryConfidenceV1) {
        return Err(io::Error::other("memory confidence is unavailable"));
    }
    client.send(Request::ActivateHost {
        connection_nonce: connection_nonce.clone(),
    })?;
    let Reply::HostActivated {
        admission_epoch, ..
    } = wait(&mut client, |r| matches!(r, Reply::HostActivated { .. }))?
    else {
        unreachable!()
    };
    client.send(Request::HostMetadata {
        connection_nonce,
        admission_epoch,
        metadata: HostMetadata::ContextObserved {
            context: context.clone(),
        },
    })?;
    if scope != MemoryScope::Global {
        client.send(Request::MemoryScopeReviewRequested {
            context: context.clone(),
            scope: scope.clone(),
        })?;
        let Reply::MemoryScopeReview {
            review_id,
            digest,
            context: reviewed_context,
            scope: reviewed_scope,
        } = wait(&mut client, |r| {
            matches!(r, Reply::MemoryScopeReview { .. })
        })?
        else {
            unreachable!()
        };
        if reviewed_context != context || reviewed_scope != scope {
            return Err(io::Error::other("memory scope review changed"));
        }
        if !confirm(
            serde_json::json!({"management_scope":scope,"model_retrieval_granted":false,"entry_id":id}),
        )? {
            return Ok(());
        }
        client.send(Request::MemoryScopeApprove {
            context: context.clone(),
            review_id,
            digest,
        })?;
        let Reply::MemoryResult { status, .. } =
            wait(&mut client, |r| matches!(r, Reply::MemoryResult { .. }))?
        else {
            unreachable!()
        };
        if status != "management_scope_granted_not_model_access" {
            return Err(io::Error::other(status));
        }
    }
    client.send(Request::MemoryList {
        context: context.clone(),
        scope: scope.clone(),
        query: String::new(),
        before_id: Some(id + 1),
    })?;
    let Reply::MemoryListWithMetadata {
        entries,
        context: listed_context,
        scope: listed_scope,
        ..
    } = wait(&mut client, |r| {
        matches!(r, Reply::MemoryListWithMetadata { .. })
    })?
    else {
        unreachable!()
    };
    if listed_context != context || listed_scope != scope {
        return Err(io::Error::other("memory list context changed"));
    }
    let row = entries
        .into_iter()
        .find(|row| row.entry.id == id)
        .ok_or_else(|| io::Error::other("memory entry is outside the reviewed scope"))?;
    client.send(Request::MemoryPropose {
        context: context.clone(),
        change: MemoryChange::SetConfidence {
            id,
            expected_revision: row.entry.revision,
            confidence_permille,
            half_life_ms,
        },
    })?;
    let Reply::MemoryReview {
        review,
        context: reviewed_context,
    } = wait(&mut client, |r| matches!(r, Reply::MemoryReview { .. }))?
    else {
        unreachable!()
    };
    if review.target.as_ref() != Some(&row.entry)
        || reviewed_context != context
        || !matches!(&review.change, MemoryChange::SetConfidence {
        id: reviewed_id, expected_revision, confidence_permille: reviewed_confidence, half_life_ms: reviewed_half_life
    } if *reviewed_id == id && *expected_revision == row.entry.revision && *reviewed_confidence == confidence_permille && *reviewed_half_life == half_life_ms)
    {
        return Err(io::Error::other("memory confidence review changed"));
    }
    if !confirm(
        serde_json::json!({"previous_metadata":row.metadata,"half_life_ms":half_life_ms,"review":review}),
    )? {
        client.send(Request::MemoryCancel {
            review_id: review.id,
        })?;
        return Ok(());
    }
    client.send(Request::MemoryApprove {
        context,
        review_id: review.id,
        digest: review.digest,
    })?;
    let Reply::MemoryResult { status, review_id } =
        wait(&mut client, |r| matches!(r, Reply::MemoryResult { .. }))?
    else {
        unreachable!()
    };
    if status != "committed" || review_id != Some(review.id) {
        return Err(io::Error::other(status));
    }
    println!("memory_confidence_committed {id}");
    Ok(())
}
