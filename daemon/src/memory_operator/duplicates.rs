//! Compare bodies inside the coordinator. Only management metadata crosses IPC.
use super::*;

pub(super) fn read(
    socket: Option<PathBuf>,
    scope: MemoryScope,
    id: i64,
    revision: u64,
    before_id: Option<i64>,
    limit: usize,
    zh: bool,
) -> io::Result<()> {
    let Some((mut client, context)) = management_client(socket, &scope, Action::Duplicates)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::Unsupported {
                io::Error::other("upgrade the coordinator to use --memory-duplicates")
            } else {
                read_error(e)
            }
        })?
    else {
        return Ok(());
    };
    client
        .send(Request::MemoryDuplicates {
            context: context.clone(),
            scope: scope.clone(),
            id,
            expected_revision: revision,
            before_id,
            limit: limit as u8,
        })
        .map_err(read_error)?;
    let Reply::MemoryDuplicates {
        context: returned,
        scope: resolved,
        as_of_ms,
        target,
        entries,
        next_before_id,
        paused,
    } = Action::Duplicates
        .wait(&mut client, |r| matches!(r, Reply::MemoryDuplicates { .. }))
        .map_err(|err| {
            if err.to_string() == "memory_conflict" {
                changed()
            } else {
                read_error(err)
            }
        })?
    else {
        unreachable!()
    };
    if returned != context || resolved != scope || target.id != id || target.revision != revision {
        return Err(changed());
    }
    validate(
        &target,
        &entries,
        as_of_ms,
        before_id,
        next_before_id,
        limit,
    )?;
    let mut output = io::stdout().lock();
    if zh {
        let state = if paused { "已暂停" } else { "未暂停" };
        writeln!(output, "{} · 模型检索{state}", scope_name(&scope))?;
        writeln!(output, "对照条目　{}", label(&target))?;
        if entries.is_empty() {
            writeln!(output, "本页没有其他正文完全相同的记忆。")?;
        } else {
            writeln!(
                output,
                "本页有 {} 条记忆与对照条目的正文完全相同。",
                entries.len()
            )?;
            for row in &entries {
                writeln!(output, "  {}", label(row))?;
            }
        }
        if let Some(next) = next_before_id {
            writeln!(output, "查看下一页时使用 --before-id {next}")?;
        }
        return Ok(());
    }
    let report = serde_json::json!({
        "scope": scope, "paused": paused, "as_of_ms": as_of_ms, "target": target,
        "entries": entries, "next_before_id": next_before_id,
    });
    writeln!(output, "{}", terminal_safe_json(&report))
}

fn label(row: &MemoryIndexEntry) -> String {
    let kind = stats::KINDS
        .iter()
        .find(|(kind, _)| *kind == row.kind)
        .map_or("记忆", |(_, name)| *name);
    let status = if row.expired { "已过期" } else { "有效" };
    format!(
        "{} · ID {} · 版本 {} · {kind} · {status}",
        row.key, row.id, row.revision
    )
}

fn validate(
    target: &MemoryIndexEntry,
    entries: &[MemoryIndexEntry],
    now: u64,
    before: Option<i64>,
    next: Option<i64>,
    limit: usize,
) -> io::Result<()> {
    let filters = IndexFilters::default();
    filters.validate(std::iter::once(target), None, None, 1)?;
    filters.validate(entries.iter(), before, next, limit)?;
    if !(1..=i64::MAX as u64).contains(&now)
        || entries
            .iter()
            .any(|row| row.id == target.id || row.key == target.key)
        || entries
            .iter()
            .chain([target])
            .any(|row| row.expired != row.expires_at.is_some_and(|at| at <= now))
    {
        return Err(changed());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_target_deadlines_and_the_complete_page_before_output() {
        let row = |id| MemoryIndexEntry {
            id,
            key: format!("key-{id}"),
            revision: 1,
            kind: MemoryManagementKind::Note,
            created_at: 1,
            expired: true,
            expires_at: Some(5),
            updated_at: None,
            origin: MemoryManagementOrigin::User,
            confidence: None,
        };
        let target = row(4);
        let check = |rows: &[MemoryIndexEntry], next| validate(&target, rows, 5, Some(4), next, 2);
        assert!(check(&[row(3), row(2)], Some(2)).is_ok());
        assert!(check(&[row(3)], None).is_ok());
        assert!(check(&[row(3)], Some(3)).is_err());
        assert!(check(&[row(3), row(2)], Some(1)).is_err());
        assert!(check(&[row(3), row(3)], None).is_err());
        assert!(check(&[row(2), row(3)], None).is_err());
        assert!(check(&[row(3), row(2), row(1)], None).is_err());
        assert!(validate(&target, &[row(4)], 5, None, None, 2).is_err());
        assert!(validate(&target, &[], 4, None, None, 2).is_err());
        for invalid in [
            MemoryIndexEntry {
                key: target.key.clone(),
                ..row(1)
            },
            MemoryIndexEntry {
                key: "line\nbreak".into(),
                ..row(1)
            },
            MemoryIndexEntry {
                expired: false,
                ..row(1)
            },
            MemoryIndexEntry {
                revision: 0,
                ..row(1)
            },
        ] {
            assert!(check(&[row(3), invalid], None).is_err());
        }
    }
}
