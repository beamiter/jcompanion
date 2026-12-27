//! Aggregate review of one scope. Never fall back to reading individual entries.
use super::*;

pub(super) const KINDS: [(MemoryManagementKind, &str); 5] = [
    (MemoryManagementKind::Note, "笔记"),
    (MemoryManagementKind::Preference, "偏好"),
    (MemoryManagementKind::ProjectKnowledge, "项目知识"),
    (MemoryManagementKind::Experience, "经验"),
    (MemoryManagementKind::Procedure, "流程"),
];

fn usage() -> io::Error {
    io::Error::other("usage: jcompaniond --memory-stats --scope global|project:ID|task:ID [--zh] [--socket PATH]")
}

pub fn stats(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (mut scope, mut socket, mut zh) = (None, None, false);
    while let Some(flag) = arguments.next() {
        match flag.to_str() {
            Some("--scope") if scope.is_none() => {
                let name = arguments.next().ok_or_else(usage)?;
                scope = Some(name.to_str().and_then(parse_scope).ok_or_else(usage)?);
            }
            Some("--socket") if socket.is_none() => {
                socket = Some(PathBuf::from(arguments.next().ok_or_else(usage)?));
            }
            Some("--zh") if !zh => zh = true,
            _ => return Err(usage()),
        }
    }
    let scope = scope.ok_or_else(usage)?;
    let Some((mut client, context)) =
        management_client(socket, &scope, Action::Stats).map_err(|error| {
            if error.kind() == io::ErrorKind::Unsupported {
                io::Error::other("upgrade the coordinator to use --memory-stats")
            } else {
                read_error(error)
            }
        })?
    else {
        return Ok(());
    };
    client
        .send(Request::MemoryStats {
            context: context.clone(),
            scope: scope.clone(),
        })
        .map_err(read_error)?;
    let reply = Action::Stats
        .wait(&mut client, |r| matches!(r, Reply::MemoryStats { .. }))
        .map_err(read_error)?;
    let Reply::MemoryStats {
        context: returned,
        scope: resolved,
        as_of_ms,
        by_kind,
        next_expiry_at,
        paused,
    } = reply
    else {
        unreachable!()
    };
    if returned != context || resolved != scope {
        return Err(invalid());
    }
    let counts = totals(&by_kind, as_of_ms, next_expiry_at)?;
    let mut output = io::stdout().lock();
    if zh {
        let name = match scope {
            MemoryScope::Global => "全局".to_owned(),
            MemoryScope::Project(id) => format!("项目 {id}"),
            MemoryScope::Task(id) => format!("任务 {id}"),
        };
        let state = if paused { "已暂停" } else { "未暂停" };
        writeln!(
            output,
            "{name} · 共 {} 条记忆 · 模型检索{state}",
            counts.active + counts.expired
        )?;
        writeln!(
            output,
            "有效 {} 条，其中 7 天内到期 {} 条。已过期 {} 条。",
            counts.active, counts.expiring_soon, counts.expired
        )?;
        for (row, (_, label)) in by_kind.iter().zip(KINDS) {
            writeln!(
                output,
                "{label}　有效 {}　7 天内到期 {}　已过期 {}",
                row.active, row.expiring_soon, row.expired
            )?;
        }
        if let Some(at) = next_expiry_at {
            let minutes = (at - as_of_ms).div_ceil(60_000);
            writeln!(
                output,
                "下次到期约在 {} 天 {} 小时 {} 分钟后。",
                minutes / 1440,
                minutes / 60 % 24,
                minutes % 60
            )?;
        }
        return Ok(());
    }
    let report = serde_json::json!({
        "scope": scope, "paused": paused, "as_of_ms": as_of_ms,
        "total": counts.active + counts.expired, "active": counts.active, "expired": counts.expired,
        "expiring_soon": counts.expiring_soon, "window_days": 7,
        "next_expiry_at": next_expiry_at, "by_kind": by_kind,
    });
    writeln!(output, "{}", terminal_safe_json(&report))
}

fn invalid() -> io::Error {
    io::Error::other("invalid memory statistics")
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Counts {
    active: u64,
    expired: u64,
    expiring_soon: u64,
}

// Validate the entire snapshot before emitting either output format.
fn totals(rows: &[MemoryKindStats], now: u64, next: Option<u64>) -> io::Result<Counts> {
    let bound = companion_memory::MAX_ENTRIES as u64;
    if rows.len() != KINDS.len() || now > i64::MAX as u64 {
        return Err(invalid());
    }
    let mut counts = Counts::default();
    for (row, (kind, _)) in rows.iter().zip(KINDS) {
        if row.kind != kind
            || row.active > bound
            || row.expired > bound
            || row.expiring_soon > row.active
        {
            return Err(invalid());
        }
        counts.active += row.active;
        counts.expired += row.expired;
        counts.expiring_soon += row.expiring_soon;
    }
    if counts.active + counts.expired > bound
        || next.is_some_and(|at| at <= now || at > i64::MAX as u64 || counts.active == 0)
        || next.is_some_and(|at| at - now <= 7 * 86_400_000) != (counts.expiring_soon > 0)
    {
        return Err(invalid());
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_require_a_complete_consistent_snapshot_before_printing() {
        let mut rows = KINDS.map(|(kind, _)| MemoryKindStats {
            kind,
            active: 0,
            expired: 0,
            expiring_soon: 0,
        });
        assert_eq!(totals(&rows, 1, None).unwrap(), Counts::default());
        assert!(totals(&rows[..4], 1, None).is_err());
        assert!(totals(&rows, 1, Some(2)).is_err());
        rows[0].active = 2;
        rows[1].expired = 1;
        rows[0].expiring_soon = 1;
        assert_eq!(
            totals(&rows, 1, Some(604_800_001)).unwrap(),
            Counts {
                active: 2,
                expired: 1,
                expiring_soon: 1
            }
        );
        for at in [None, Some(0), Some(1), Some(604_800_002), Some(u64::MAX)] {
            assert!(totals(&rows, 1, at).is_err());
        }
        rows[0].expiring_soon = 3;
        assert!(totals(&rows, 1, Some(2)).is_err());
        rows[0].expiring_soon = 0;
        assert!(totals(&rows, 1, Some(2)).is_err());
        assert!(totals(&rows, 1, Some(604_800_002)).is_ok());
        rows[0].active = u64::MAX;
        assert!(totals(&rows, 1, None).is_err());
        rows[0].active = companion_memory::MAX_ENTRIES as u64;
        assert!(totals(&rows, 1, None).is_err());
        rows[0] = rows[1];
        assert!(totals(&rows, 1, None).is_err());
    }
}
