//! Chinese views of complete, validated pages. Keys and scope names are
//! protocol identifiers. Treat every excerpt as untrusted terminal text.
use super::*;

pub(super) fn scopes(mut out: impl Write, names: &[String], next: Option<&str>) -> io::Result<()> {
    if names.is_empty() {
        return writeln!(out, "本页没有记忆范围。");
    }
    writeln!(
        out,
        "本页有 {} 个记忆范围。查看其中一个时使用 --scope 加范围名。",
        names.len()
    )?;
    for name in names {
        writeln!(out, "  {name}")?;
    }
    if let Some(after) = next {
        writeln!(out, "下一页使用 --after {after}")?;
    }
    Ok(())
}

pub(super) fn label(row: &MemoryIndexEntry) -> String {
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

fn header(mut out: impl Write, scope: &MemoryScope, paused: bool, count: usize) -> io::Result<()> {
    let state = if paused { "已暂停" } else { "未暂停" };
    writeln!(
        out,
        "{} · 模型检索{state} · 本页 {count} 条",
        scope_name(scope)
    )
}

fn utc(ms: u64) -> String {
    let Ok(seconds) = libc::time_t::try_from(ms / 1000) else {
        return format!("Unix 毫秒 {ms}");
    };
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: gmtime_r writes to caller-owned storage and returns null
    // when the timestamp cannot be represented.
    let tm = unsafe {
        if libc::gmtime_r(&seconds, tm.as_mut_ptr()).is_null() {
            return format!("Unix 毫秒 {ms}");
        }
        tm.assume_init()
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} UTC",
        i64::from(tm.tm_year) + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        ms % 1000
    )
}

fn entry(mut out: impl Write, row: &MemoryIndexEntry) -> io::Result<()> {
    let origin = match row.origin {
        MemoryManagementOrigin::User => "用户录入",
        MemoryManagementOrigin::EvaSuggestion => "Eva 建议",
    };
    write!(out, "{} · {origin}", label(row))?;
    if let Some(value) = &row.confidence {
        write!(out, " · 评定置信度 {}‰", value.permille)?;
        if let Some(current) = value.effective_permille {
            if current != value.permille {
                write!(out, " · 当前 {}‰", current)?;
            }
        }
    }
    if let Some(at) = row.expires_at {
        write!(out, " · 到期 {}", utc(at))?;
    } else {
        write!(out, " · 无期限")?;
    }
    writeln!(out)
}

pub(super) fn index(mut out: impl Write, scope: &MemoryScope, page: &IndexPage) -> io::Result<()> {
    match &page.rows {
        IndexRows::List(rows) => {
            header(&mut out, scope, page.paused, rows.len())?;
            for row in rows {
                entry(&mut out, row)?;
            }
        }
        IndexRows::Search(rows) => {
            header(&mut out, scope, page.paused, rows.len())?;
            for row in rows {
                entry(&mut out, &row.entry)?;
                let hit = match (row.key_match, row.value_match) {
                    (true, true) => "键名和正文",
                    (true, false) => "键名",
                    (false, true) => "正文",
                    (false, false) => unreachable!("validated match"),
                };
                write!(out, "  命中{hit}")?;
                if let Some(text) = &row.excerpt {
                    write!(
                        out,
                        " · 摘录 {}",
                        terminal_safe_json(&serde_json::json!(text))
                    )?;
                }
                writeln!(out)?;
            }
        }
    }
    if let Some(id) = page.next {
        writeln!(out, "下一页保留原查询条件，加上 --before-id {id}")?;
    }
    Ok(())
}

pub(super) fn expiring(
    mut out: impl Write,
    scope: &MemoryScope,
    paused: bool,
    now: u64,
    until: u64,
    rows: &[MemoryIndexEntry],
    next: Option<&str>,
) -> io::Result<()> {
    header(&mut out, scope, paused, rows.len())?;
    writeln!(out, "查询时间 {} · 到期截止 {}", utc(now), utc(until))?;
    for row in rows {
        let at = row.expires_at.expect("validated expiry");
        let minutes = (at - now).div_ceil(60_000);
        writeln!(out, "{} · 到期 {}", label(row), utc(at))?;
        writeln!(
            out,
            "  约剩 {} 天 {} 小时 {} 分钟",
            minutes / 1440,
            minutes / 60 % 24,
            minutes % 60
        )?;
    }
    if let Some(cursor) = next {
        writeln!(
            out,
            "下一页保留范围和分类，去掉 --days，使用 --after {cursor}"
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_boundaries_keep_milliseconds() {
        assert_eq!(utc(0), "1970-01-01 00:00:00.000 UTC");
        assert_eq!(utc(951_868_799_999), "2000-02-29 23:59:59.999 UTC");
        assert_eq!(utc(951_868_800_001), "2000-03-01 00:00:00.001 UTC");
        assert!(!utc(u64::MAX).is_empty());
    }
}
