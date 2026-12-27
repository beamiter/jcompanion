//! Review upcoming expirations without fetching individual memory bodies.
use super::*;

fn usage() -> io::Error {
    io::Error::other("usage: jcompaniond --memory-expiring --scope global|project:ID|task:ID [--days 1..365 | --after CURSOR] [--kind KIND] [--limit 1..20] [--zh] [--socket PATH]")
}

// Scope names may contain colons. Compare the whole canonical token so that
// reusing a cursor with an omitted filter cannot silently broaden the query.
fn token(c: MemoryExpiryCursor, scope: &MemoryScope, kind: Option<MemoryManagementKind>) -> String {
    let kind = serde_json::json!(kind);
    format!(
        "{}:{}:{}:{}:{}",
        c.until_ms,
        c.expires_at,
        c.id,
        kind.as_str().unwrap_or("all"),
        scope_name(scope)
    )
}

fn cursor(
    input: &str,
    scope: &MemoryScope,
    kind: Option<MemoryManagementKind>,
) -> Option<MemoryExpiryWindow> {
    let mut parts = input.splitn(4, ':');
    let c = MemoryExpiryCursor {
        until_ms: parts.next()?.parse().ok()?,
        expires_at: parts.next()?.parse().ok()?,
        id: parts.next()?.parse().ok()?,
    };
    let window = MemoryExpiryWindow::After(c);
    (window.valid() && input == token(c, scope, kind)).then_some(window)
}

struct Query {
    scope: MemoryScope,
    window: MemoryExpiryWindow,
    limit: u8,
    kind: Option<MemoryManagementKind>,
    zh: bool,
}

impl Query {
    fn parse(mut arguments: impl Iterator<Item = OsString>) -> io::Result<(Self, Option<PathBuf>)> {
        let (mut scope, mut socket, mut limit, mut days, mut after, mut kind) =
            (None, None, None, None, None, None);
        let mut zh = false;
        while let Some(flag) = arguments.next() {
            if flag == "--zh" && !zh {
                zh = true;
                continue;
            }
            let argument = arguments.next().ok_or_else(usage)?;
            match flag.to_str() {
                Some("--scope") if scope.is_none() => {
                    scope = Some(argument.to_str().and_then(parse_scope).ok_or_else(usage)?);
                }
                Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(argument)),
                Some("--kind") if kind.is_none() => {
                    kind = Some(parse_kind(argument).ok_or_else(usage)?)
                }
                Some("--limit") if limit.is_none() => {
                    limit = Some(
                        argument
                            .to_str()
                            .and_then(|n| n.parse::<u8>().ok())
                            .filter(|n| (1..=20).contains(n))
                            .ok_or_else(usage)?,
                    );
                }
                Some("--days") if days.is_none() && after.is_none() => {
                    days = Some(
                        argument
                            .to_str()
                            .and_then(|n| n.parse::<u16>().ok())
                            .ok_or_else(usage)?,
                    );
                }
                Some("--after") if after.is_none() && days.is_none() => {
                    after = Some(argument.into_string().map_err(|_| usage())?);
                }
                _ => return Err(usage()),
            }
        }
        let scope = scope.ok_or_else(usage)?;
        let window = match after {
            Some(input) => cursor(&input, &scope, kind).ok_or_else(|| {
                io::Error::other(
                    "invalid --after cursor, reuse next_after with the same --scope and --kind",
                )
            })?,
            None => MemoryExpiryWindow::Days(days.unwrap_or(7)),
        };
        if !window.valid() {
            return Err(usage());
        }
        Ok((
            Self {
                scope,
                window,
                limit: limit.unwrap_or(8),
                kind,
                zh,
            },
            socket,
        ))
    }

    fn validate(
        &self,
        now: u64,
        until: u64,
        entries: &[MemoryIndexEntry],
        next: Option<MemoryExpiryCursor>,
    ) -> io::Result<()> {
        let limit = usize::from(self.limit);
        if self.window.until_ms(now) != Some(until)
            || entries.len() > limit
            || next.is_some() && entries.len() != limit
        {
            return Err(changed());
        }
        let mut last = match self.window {
            MemoryExpiryWindow::Days(_) => None,
            MemoryExpiryWindow::After(c) => Some(c),
        };
        for (index, row) in entries.iter().enumerate() {
            let at = row.expires_at.ok_or_else(changed)?;
            if row.expired
                || at <= now
                || at > until
                || row.id <= 0
                || row.revision == 0
                || !identifier(&row.key)
                || self.kind.is_some_and(|kind| kind != row.kind)
                || last.is_some_and(|c| (at, row.id) <= (c.expires_at, c.id))
                || entries[..index].iter().any(|earlier| earlier.id == row.id)
            {
                return Err(changed());
            }
            last = Some(MemoryExpiryCursor {
                until_ms: until,
                expires_at: at,
                id: row.id,
            });
        }
        if next.is_some() && next != last {
            return Err(changed());
        }
        Ok(())
    }
}

pub fn expiring(arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (query, socket) = Query::parse(arguments)?;
    let Some((mut client, context)) =
        management_client_with_prompt(socket, &query.scope, Action::Expiring, query.zh).map_err(
            |error| {
                if error.kind() == io::ErrorKind::Unsupported {
                    io::Error::other("upgrade the coordinator to use --memory-expiring")
                } else {
                    read_error(error)
                }
            },
        )?
    else {
        return Ok(());
    };
    client
        .send(Request::MemoryExpiring {
            context: context.clone(),
            scope: query.scope.clone(),
            window: query.window,
            limit: query.limit,
            kind: query.kind,
        })
        .map_err(read_error)?;
    let Reply::MemoryExpiring {
        context: returned,
        scope,
        as_of_ms,
        until_ms,
        entries,
        next_after,
        paused,
    } = Action::Expiring
        .wait(&mut client, |r| matches!(r, Reply::MemoryExpiring { .. }))
        .map_err(read_error)?
    else {
        unreachable!()
    };
    if returned != context || scope != query.scope {
        return Err(changed());
    }
    query.validate(as_of_ms, until_ms, &entries, next_after)?;
    let cursor = next_after.map(|c| token(c, &scope, query.kind));
    if query.zh {
        return zh::expiring(
            io::stdout().lock(),
            &scope,
            paused,
            as_of_ms,
            until_ms,
            &entries,
            cursor.as_deref(),
        );
    }
    let report = serde_json::json!({
        "scope": scope, "kind": query.kind, "paused": paused, "as_of_ms": as_of_ms,
        "until_ms": until_ms, "entries": entries,
        "next_after": cursor,
    });
    writeln!(io::stdout().lock(), "{}", terminal_safe_json(&report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> io::Result<Query> {
        Query::parse(args.iter().map(OsString::from)).map(|pair| pair.0)
    }

    #[test]
    fn continuation_is_bound_to_scope_and_filter_and_replaces_days() {
        let query = parse(&["--scope", "project:web:api", "--kind", "note"]).unwrap();
        assert_eq!(query.window, MemoryExpiryWindow::Days(7));
        assert_eq!(query.limit, 8);
        let c = MemoryExpiryCursor {
            expires_at: 9,
            id: 2,
            until_ms: 10,
        };
        let input = token(c, &query.scope, query.kind);
        let args = [
            "--after",
            &input,
            "--scope",
            "project:web:api",
            "--kind",
            "note",
        ];
        let page = parse(&args).unwrap();
        assert_eq!(page.window, MemoryExpiryWindow::After(c));
        assert!(parse(&args[..4]).is_err());
        for extra in [
            ["--days", "7"],
            ["--after", &input],
            ["--limit", "21"],
            ["--kind", "note"],
        ] {
            assert!(parse(&[&args[..], &extra[..]].concat()).is_err());
        }
        for bad in [
            "10:9:2:note:task:web:api",
            "10:9:2:all:project:web:api",
            "10:11:2:note:project:web:api",
            "10:9:0:note:project:web:api",
            "10:9:02:note:project:web:api",
            "10:9:2:note:project:web:api:",
            "",
        ] {
            assert!(cursor(bad, &query.scope, query.kind).is_none());
        }
    }

    #[test]
    fn validate_full_expiry_page_before_printing_any_keys() {
        let mut query = parse(&["--scope", "global", "--kind", "note", "--limit", "2"]).unwrap();
        let end = 604_800_001;
        let row = |id| MemoryIndexEntry {
            id,
            revision: 1,
            key: format!("k{id}"),
            created_at: 1,
            expires_at: Some(end),
            updated_at: None,
            expired: false,
            kind: MemoryManagementKind::Note,
            origin: MemoryManagementOrigin::User,
            confidence: None,
        };
        let entries = [row(1), row(2)];
        let c = MemoryExpiryCursor {
            until_ms: end,
            expires_at: end,
            id: 2,
        };
        assert!(query.validate(1, end, &entries, Some(c)).is_ok());
        assert!(query.validate(1, end - 1, &entries, None).is_err());
        assert!(query.validate(1, end, &entries[..1], Some(c)).is_err());
        assert!(query
            .validate(1, end, &entries, Some(MemoryExpiryCursor { id: 1, ..c }))
            .is_err());
        for bad in [
            row(1),
            row(0),
            MemoryIndexEntry {
                expires_at: None,
                ..row(2)
            },
            MemoryIndexEntry {
                expires_at: Some(1),
                ..row(2)
            },
            MemoryIndexEntry {
                expires_at: Some(end + 1),
                ..row(2)
            },
            MemoryIndexEntry {
                expires_at: Some(end - 1),
                ..row(2)
            },
            MemoryIndexEntry {
                expired: true,
                ..row(2)
            },
            MemoryIndexEntry {
                kind: MemoryManagementKind::Procedure,
                ..row(2)
            },
            MemoryIndexEntry {
                key: "bad key".into(),
                ..row(2)
            },
        ] {
            assert!(query.validate(1, end, &[row(1), bad], None).is_err());
        }
        query.window = MemoryExpiryWindow::After(c);
        assert!(query.validate(2, end, &entries, None).is_err());
        assert!(query.validate(2, end, &[row(3)], None).is_ok());
        assert!(query.validate(end, end, &[], None).is_ok());
    }
}
