//! Preview ranked candidates in one scope before dialogue encoding and budgeting.
use super::*;

fn usage() -> io::Error {
    io::Error::other("usage: jcompaniond --memory-preview --scope global|project:ID|task:ID [--zh] [--socket PATH]")
}

pub fn preview(arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (scope, socket, zh) = scope_options(arguments, usage)?;
    let Some((mut client, context)) =
        management_client(socket, &scope, Action::Preview).map_err(|e| {
            if e.kind() == io::ErrorKind::Unsupported {
                io::Error::other("upgrade the coordinator to use --memory-preview")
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
    client
        .send(Request::MemoryPreview {
            context: context.clone(),
            scope: scope.clone(),
            question,
        })
        .map_err(read_error)?;
    let Reply::MemoryPreview {
        context: returned,
        scope: resolved,
        as_of_ms,
        selection,
        entries,
    } = Action::Preview
        .wait(&mut client, |r| matches!(r, Reply::MemoryPreview { .. }))
        .map_err(|e| match e.to_string().as_str() {
            "memory_paused" => io::Error::other("memory_paused"),
            _ => read_error(e),
        })?
    else {
        unreachable!()
    };
    if returned != context || resolved != scope {
        return Err(changed());
    }
    validate(&entries, selection, as_of_ms)?;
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
        }
        return writeln!(
            output,
            "仅预览本范围内的候选，尚未应用上下文长度限制。未调用模型或授予读取权限。"
        );
    }
    let report = serde_json::json!({
        "scope": scope, "as_of_ms": as_of_ms, "selection": selection, "entries": entries,
        "model_retrieval_granted": false, "context_budget_applied": false,
    });
    writeln!(output, "{}", terminal_safe_json(&report))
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
