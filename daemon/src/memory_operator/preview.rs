//! Preview ranked candidates in one scope before dialogue encoding and budgeting.
use super::*;

fn usage() -> io::Error {
    io::Error::other("usage: jcompaniond --memory-preview --scope global|project:ID|task:ID [--explain] [--zh] [--socket PATH]")
}

pub fn preview(arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let ScopeOptions {
        scope,
        socket,
        zh,
        explain,
    } = scope_options(arguments, usage, true)?;
    let action = Action::Preview { explain };
    let Some((mut client, context)) = management_client_with_prompt(socket, &scope, action, zh)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::Unsupported {
                io::Error::other(if explain {
                    "upgrade the coordinator to use --memory-preview --explain"
                } else {
                    "upgrade the coordinator to use --memory-preview"
                })
            } else {
                read_error(e)
            }
        })?
    else {
        return Ok(());
    };
    // Never put the question in argv or echo it in a review or receipt.
    let terminal = cfg!(target_os = "linux") && io::stdin().is_terminal();
    let limit = if terminal {
        TERMINAL_LIMIT
    } else {
        MAX_PREVIEW_QUESTION_BYTES
    };
    if zh {
        write!(
            io::stderr(),
            "输入问题（单行，最多 {limit} 个 UTF-8 字节，仅本地预览）　"
        )?;
    } else {
        write!(
            io::stderr(),
            "Question (one line, up to {limit} UTF-8 bytes, local preview only): "
        )?;
    }
    let question = read_line_field(io::stdin().lock(), limit, terminal)
        .filter(|q| !q.trim().is_empty())
        .ok_or_else(|| io::Error::other("invalid or incomplete preview question"))?;
    let request = if explain {
        Request::MemoryPreviewExplain {
            context: context.clone(),
            scope: scope.clone(),
            question,
        }
    } else {
        Request::MemoryPreview {
            context: context.clone(),
            scope: scope.clone(),
            question,
        }
    };
    client.send(request).map_err(read_error)?;
    let reply = action
        .wait(&mut client, |r| {
            matches!(
                r,
                Reply::MemoryPreview { .. } | Reply::MemoryPreviewExplained { .. }
            )
        })
        .map_err(|e| match e.to_string().as_str() {
            "memory_paused" => io::Error::other("memory_paused"),
            _ => read_error(e),
        })?;
    let (returned, resolved, as_of_ms, selection, entries, reasons) = match reply {
        Reply::MemoryPreview {
            context,
            scope,
            as_of_ms,
            selection,
            entries,
        } if !explain => (context, scope, as_of_ms, selection, entries, None),
        Reply::MemoryPreviewExplained {
            context,
            scope,
            as_of_ms,
            selection,
            entries,
        } if explain => {
            let (entries, reasons): (Vec<_>, Vec<_>) = entries
                .into_iter()
                .map(|row| (row.entry, row.reason))
                .unzip();
            (context, scope, as_of_ms, selection, entries, Some(reasons))
        }
        _ => return Err(changed()),
    };
    if returned != context || resolved != scope {
        return Err(changed());
    }
    validate(&entries, selection, as_of_ms)?;
    let budget = reasons
        .as_ref()
        .map(|r| measure(&entries, r, selection))
        .transpose()?;
    let mut output = io::stdout().lock();
    if zh {
        let mode = match selection {
            MemoryPreviewSelection::Matched => "命中问题中的词或短语",
            MemoryPreviewSelection::Fallback => "未命中，按置信度和更新时间列出候选",
            MemoryPreviewSelection::Empty => "没有可用的记忆",
        };
        writeln!(output, "{} · {mode}", scope_name(&scope))?;
        for (i, row) in entries.iter().enumerate() {
            let kind = stats::KINDS
                .iter()
                .find(|(k, _)| *k == row.kind)
                .map_or("记忆", |(_, name)| *name);
            let confidence = row.confidence.as_ref().map_or_else(
                || "未评估".to_owned(),
                |c| format!("有效置信度 {}‰", c.effective_permille.unwrap_or(c.permille)),
            );
            writeln!(
                output,
                "{}. {} · ID {} · 版本 {} · {kind} · {confidence}",
                i + 1,
                row.key,
                row.id,
                row.revision
            )?;
            if let Some(reasons) = &reasons {
                let item = &reasons[i];
                writeln!(
                    output,
                    "   命中词 {} · 短语 {} · v1 {} 字节 · v2 {} 字节",
                    item.term_hits, item.phrase_hits, item.v1_bytes, item.v2_bytes
                )?;
            }
        }
        if let Some(budget) = budget {
            for (name, bytes) in [("v1", budget.v1_bytes), ("v2", budget.v2_bytes)] {
                let status = if bytes > DIALOGUE_MEMORY_BYTES {
                    format!("超出 {} 字节", bytes - DIALOGUE_MEMORY_BYTES)
                } else {
                    format!("剩余 {} 字节", DIALOGUE_MEMORY_BYTES - bytes)
                };
                writeln!(
                    output,
                    "{name} · {bytes}/{DIALOGUE_MEMORY_BYTES} 字节 · {status}"
                )?;
            }
            return writeln!(
                output,
                "仅估算本范围。对话会合并所有已授权范围再检查限额。未调用模型或授予读取权限。"
            );
        }
        return writeln!(
            output,
            "仅预览本范围内的候选，尚未应用上下文长度限制。未调用模型或授予读取权限。"
        );
    }
    let mut report = serde_json::json!({
        "scope": scope, "as_of_ms": as_of_ms, "selection": selection, "entries": entries,
        "model_retrieval_granted": false, "context_budget_applied": false,
    });
    if let (Some(reasons), Some(budget)) = (reasons, budget) {
        for (i, reason) in reasons.into_iter().enumerate() {
            report["entries"][i]["reason"] = serde_json::json!(reason);
        }
        report["budget"] = serde_json::json!(budget);
    }
    writeln!(output, "{}", terminal_safe_json(&report))
}

#[derive(Debug, serde::Serialize)]
struct Budget {
    limit_bytes: usize,
    v1_bytes: usize,
    v2_bytes: usize,
    v1_fits: bool,
    v2_fits: bool,
}

fn measure(
    entries: &[MemoryIndexEntry],
    reasons: &[MemoryPreviewReason],
    selection: MemoryPreviewSelection,
) -> io::Result<Budget> {
    if entries.len() != reasons.len() || entries.len() > MEMORY_RECALL_LIMIT {
        return Err(changed());
    }
    let (mut v1_bytes, mut v2_bytes) = (0, 0);
    let mut previous = usize::MAX;
    for (entry, item) in entries.iter().zip(reasons) {
        let prefix = entry.key.len() + 2;
        if item.term_hits > 16
            || item.phrase_hits > item.term_hits.saturating_sub(1)
            || (item.term_hits > 0) != (selection == MemoryPreviewSelection::Matched)
            || item.term_hits + item.phrase_hits > previous
            || item.v2_bytes <= prefix
            || item.v2_bytes > prefix + companion_memory::MAX_VALUE_BYTES
            || item.v1_bytes <= item.v2_bytes
            || item.v1_bytes > MAX_FRAME
        {
            return Err(changed());
        }
        previous = item.term_hits + item.phrase_hits;
        v1_bytes += item.v1_bytes;
        v2_bytes += item.v2_bytes;
    }
    Ok(Budget {
        limit_bytes: DIALOGUE_MEMORY_BYTES,
        v1_bytes,
        v2_bytes,
        v1_fits: v1_bytes <= DIALOGUE_MEMORY_BYTES,
        v2_fits: v2_bytes <= DIALOGUE_MEMORY_BYTES,
    })
}

fn validate(
    entries: &[MemoryIndexEntry],
    selection: MemoryPreviewSelection,
    now: u64,
) -> io::Result<()> {
    if !(1..=i64::MAX as u64).contains(&now)
        || entries.len() > MEMORY_RECALL_LIMIT
        || entries.is_empty() != (selection == MemoryPreviewSelection::Empty)
    {
        return Err(changed());
    }
    // Ranked results need not be ordered by ID. Reject duplicates, expired
    // records and unsafe labels before printing any part of the preview.
    for (i, row) in entries.iter().enumerate() {
        if row.id <= 0
            || !(1..=i64::MAX as u64).contains(&row.revision)
            || !identifier(&row.key)
            || row.expired
            || row.expires_at.is_some_and(|t| t <= now)
            || entries[..i]
                .iter()
                .any(|other| other.id == row.id || other.key == row.key)
            || row.confidence.as_ref().is_some_and(|c| {
                c.permille > 1000
                    || c.half_life_ms == Some(0)
                    || c.half_life_ms.is_some() != c.effective_permille.is_some()
                    || c.effective_permille.is_some_and(|v| v > c.permille)
            })
        {
            return Err(changed());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use MemoryPreviewSelection::*;

    #[test]
    fn explanations_check_order_counts_and_both_inclusive_limits() {
        let row = MemoryIndexEntry {
            id: 1,
            revision: 1,
            key: "a".into(),
            kind: MemoryManagementKind::Note,
            created_at: 1,
            expired: false,
            expires_at: None,
            updated_at: None,
            origin: MemoryManagementOrigin::User,
            confidence: None,
        };
        let reason = MemoryPreviewReason {
            term_hits: 2,
            phrase_hits: 1,
            v1_bytes: 2048,
            v2_bytes: 1800,
        };
        let first = std::slice::from_ref(&row);
        let check = |why| measure(first, &[why], Matched);
        let sum = measure(
            &[row.clone(), row.clone()],
            &[reason.clone(), reason.clone()],
            Matched,
        )
        .unwrap();
        assert!(sum.v1_fits && sum.v2_fits);
        assert_eq!(sum.v1_bytes, DIALOGUE_MEMORY_BYTES);
        let v2_only = check(MemoryPreviewReason {
            v1_bytes: 4300,
            v2_bytes: 4096,
            ..reason
        })
        .unwrap();
        assert!(!v2_only.v1_fits && v2_only.v2_fits);
        let large = check(MemoryPreviewReason {
            v1_bytes: 4300,
            v2_bytes: 4097,
            ..reason
        })
        .unwrap();
        assert!(!large.v1_fits && !large.v2_fits);
        assert!(measure(&[], &[], Empty).unwrap().v2_fits);
        assert!(measure(first, &[], Matched).is_err());
        assert!(measure(first, std::slice::from_ref(&reason), Fallback).is_err());
        let weak = MemoryPreviewReason {
            term_hits: 1,
            phrase_hits: 0,
            ..reason
        };
        assert!(measure(
            &[row.clone(), row.clone()],
            &[weak, reason.clone()],
            Matched
        )
        .is_err());
        for bad in [
            MemoryPreviewReason {
                term_hits: 0,
                phrase_hits: 0,
                ..reason
            },
            MemoryPreviewReason {
                term_hits: 17,
                ..reason
            },
            MemoryPreviewReason {
                phrase_hits: 2,
                ..reason
            },
            MemoryPreviewReason {
                v1_bytes: usize::MAX,
                ..reason
            },
            MemoryPreviewReason {
                v2_bytes: 3,
                ..reason
            },
            MemoryPreviewReason {
                v2_bytes: 2048,
                ..reason
            },
            MemoryPreviewReason {
                v2_bytes: 8196,
                v1_bytes: 8500,
                ..reason
            },
        ] {
            assert!(check(bad).is_err());
        }
    }

    #[test]
    fn accepts_ranked_results_only_when_selection_and_metadata_agree() {
        let row = |id| MemoryIndexEntry {
            id,
            key: format!("key-{id}"),
            revision: 1,
            kind: MemoryManagementKind::Note,
            created_at: 1,
            expired: false,
            expires_at: Some(51),
            updated_at: None,
            origin: MemoryManagementOrigin::User,
            confidence: None,
        };
        let check = |rows: &[MemoryIndexEntry]| validate(rows, Matched, 50);
        assert!(validate(&[], Empty, 50).is_ok());
        assert!(validate(&[], Fallback, 50).is_err());
        assert!(validate(&[row(1)], Empty, 50).is_err());
        assert!(validate(&[row(1)], Matched, 0).is_err());
        assert!(check(&[row(2), row(1), row(3), row(4)]).is_ok());
        assert!(check(&[row(2), row(1), row(3), row(4), row(5)]).is_err());
        for invalid in [
            row(0),
            row(1),
            MemoryIndexEntry {
                key: row(1).key,
                ..row(2)
            },
            MemoryIndexEntry {
                key: "unexpected\nfield".into(),
                ..row(2)
            },
            MemoryIndexEntry {
                revision: 0,
                ..row(2)
            },
            MemoryIndexEntry {
                expired: true,
                ..row(2)
            },
            MemoryIndexEntry {
                expires_at: Some(50),
                ..row(2)
            },
            MemoryIndexEntry {
                confidence: Some(MemoryConfidence {
                    permille: 700,
                    assessed_at: 1,
                    half_life_ms: Some(100),
                    effective_permille: Some(701),
                }),
                ..row(2)
            },
        ] {
            assert!(check(&[row(1), invalid]).is_err());
        }
    }
}
