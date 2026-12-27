//! Explicit management views. Lists carry only metadata and searches may
//! include a bounded excerpt. Neither returns source IDs or evidence.
use super::*;

#[derive(Debug)]
pub struct IndexEntry {
    pub id: i64,
    pub key: String,
    pub revision: u64,
    pub created_at: u64,
    pub expires_at: Option<u64>,
    pub updated_at: Option<u64>,
    pub kind: Kind,
    pub origin: Origin,
    pub confidence: Option<Confidence>,
}

#[derive(Debug)]
pub struct RecallPreview {
    /// False for an empty result or a fallback to confidence and recency.
    pub matched: bool,
    pub entries: Vec<IndexEntry>,
}

impl IndexEntry {
    fn from_fields(
        entry: EntryFields<'_>,
        provenance: &Provenance,
        updated_at: Option<u64>,
        confidence: Option<Confidence>,
        mut key: String,
    ) -> Self {
        entry.key.clone_into(&mut key);
        Self {
            id: entry.id,
            key,
            revision: entry.revision,
            created_at: entry.created_at,
            expires_at: entry.expires_at,
            updated_at,
            kind: provenance.kind,
            origin: provenance.origin,
            confidence,
        }
    }
}

impl RecallRow for IndexEntry {
    fn select(
        entry: EntryFields<'_>,
        _scope: &Scope,
        provenance: &mut Provenance,
        updated_at: Option<u64>,
        confidence: Option<Confidence>,
        evicted: Option<Self>,
    ) -> Self {
        let key = evicted.map_or_else(String::new, |old| old.key);
        Self::from_fields(entry, provenance, updated_at, confidence, key)
    }
}

#[derive(Debug)]
pub struct IndexPage {
    pub entries: Vec<IndexEntry>,
    pub next_before_id: Option<i64>,
    pub paused: bool,
}

#[derive(Debug)]
pub struct DuplicatePage {
    pub target: IndexEntry,
    pub entries: Vec<IndexEntry>,
    pub next_before_id: Option<i64>,
    pub paused: bool,
}

#[derive(Debug)]
pub struct ExpiringPage {
    pub entries: Vec<IndexEntry>,
    /// Exclusive (Unix milliseconds, entry ID) cursor for the next page.
    pub next_after: Option<(u64, i64)>,
    pub paused: bool,
}

const EXPIRING_SOON_MS: u64 = 7 * 86_400_000;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct KindStats {
    pub kind: Kind,
    pub active: u64,
    pub expired: u64,
    /// A subset of active entries with a deadline in the next seven days.
    pub expiring_soon: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct IndexStats {
    pub by_kind: Vec<KindStats>,
    /// Earliest future deadline in Unix milliseconds, even beyond seven days.
    pub next_expiry_at: Option<u64>,
    pub paused: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexFilters {
    pub kind: Option<Kind>,
    pub expired: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub filters: IndexFilters,
    pub include_excerpt: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct LiteralMatch {
    pub key_match: bool,
    pub value_match: bool,
    pub excerpt: String,
}

#[derive(Debug)]
pub struct SearchIndexEntry {
    pub entry: IndexEntry,
    pub key_match: bool,
    pub value_match: bool,
    pub excerpt: Option<String>,
}

#[derive(Debug)]
pub struct SearchIndexPage {
    pub entries: Vec<SearchIndexEntry>,
    pub next_before_id: Option<i64>,
    pub paused: bool,
}

fn valid_query(query: &str) -> bool {
    query.len() <= MAX_LITERAL_BYTES && !query.contains('\0') && !query.trim().is_empty()
}

/// Apply the same ASCII-only folding as SQLite and preserve the original
/// spelling. Invalid queries and nonmatching entries produce no excerpt.
pub fn literal_match(key: &str, value: &str, query: &str) -> Option<LiteralMatch> {
    if !valid_query(query) {
        return None;
    }
    let hit = LiteralHit::find(key, value, query)?;
    Some(LiteralMatch {
        key_match: hit.key_match,
        value_match: hit.range.is_some(),
        excerpt: hit.excerpt(),
    })
}

struct LiteralHit<'a> {
    key_match: bool,
    value: &'a str,
    range: Option<std::ops::Range<usize>>,
}

impl<'a> LiteralHit<'a> {
    fn find(key: &str, value: &'a str, query: &str) -> Option<Self> {
        // Find the first match without making a lowercased copy of the body.
        // A valid UTF-8 needle can only match at character boundaries.
        let needle = query.as_bytes();
        let first = *needle.first()?;
        let locate = |text: &str| {
            let bytes = text.as_bytes();
            memchr::memchr2_iter(
                first.to_ascii_lowercase(),
                first.to_ascii_uppercase(),
                bytes,
            )
            .find(|&at| {
                bytes[at..]
                    .get(..needle.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(needle))
            })
        };
        let key_match = locate(key).is_some();
        let range = locate(value).map(|at| at..at + needle.len());
        (key_match || range.is_some()).then_some(Self {
            key_match,
            value,
            range,
        })
    }

    fn excerpt(&self) -> String {
        let value = self.value;
        let (start, end) = if let Some(hit) = &self.range {
            let start = value[..hit.start]
                .char_indices()
                .rev()
                .nth(31)
                .map_or(0, |(i, _)| i);
            let after = hit.end;
            let end = value[after..]
                .char_indices()
                .nth(32)
                .map_or(value.len(), |(i, _)| after + i);
            (start, end)
        } else {
            (
                0,
                value.char_indices().nth(64).map_or(value.len(), |(i, _)| i),
            )
        };
        let mut excerpt = String::with_capacity(end - start + 2 * '…'.len_utf8());
        if start != 0 {
            excerpt.push('…');
        }
        excerpt.push_str(&value[start..end]);
        if end != value.len() {
            excerpt.push('…');
        }
        excerpt
    }
}

struct IndexRequest<'a> {
    before_id: Option<i64>,
    limit: usize,
    query: Option<&'a str>,
    filters: IndexFilters,
}

const INDEX_SELECT: &str =
    "SELECT e.id,e.scope,e.key,e.value,e.source,e.revision,e.created,e.expires,
            e.origin,e.kind,e.source_refs,u.updated,c.permille,c.assessed,d.half_life_ms
     FROM entries e LEFT JOIN entry_updates u ON u.entry_id=e.id AND u.revision=e.revision
     LEFT JOIN entry_confidence c ON c.entry_id=e.id AND c.revision=e.revision
     LEFT JOIN entry_confidence_decay d ON d.entry_id=e.id AND d.revision=e.revision";

impl Store {
    /// Preview the exact single-scope retrieval order without returning bodies
    /// or evidence. Respects pause and expiry. This grants no retrieval consent.
    pub fn preview_relevant(
        &self,
        scope: &Scope,
        question: &str,
        now: u64,
        limit: usize,
    ) -> Result<RecallPreview> {
        let rows = self.question_rows(scope, question, now, limit)?;
        Ok(RecallPreview {
            matched: rows.first().is_some_and(|row| row.term_hits > 0),
            entries: Ranked::entries(rows),
        })
    }

    /// Read counts for one explicit scope at a single Unix-millisecond instant.
    /// The summary checks the fields it counts. It never decodes a memory body.
    pub fn index_stats(&self, scope: &Scope, now: u64) -> Result<IndexStats> {
        if now > i64::MAX as u64 {
            return Err(Error::Invalid("memory timestamp"));
        }
        let scope = scope.key()?;
        let tx = self.db.unchecked_transaction()?;
        let paused = database_paused(&tx)?;
        // Stream only the two required columns and check one extra row so
        // an over-capacity scope cannot silently produce partial totals.
        let mut statement =
            tx.prepare_cached("SELECT kind,expires FROM entries WHERE scope=?1 LIMIT ?2")?;
        let mut rows = statement.query(params![scope, MAX_ENTRIES + 1])?;
        let mut by_kind = [
            Kind::Note,
            Kind::Preference,
            Kind::ProjectKnowledge,
            Kind::Experience,
            Kind::Procedure,
        ]
        .map(|kind| KindStats {
            kind,
            ..KindStats::default()
        });
        let mut next_expiry_at: Option<u64> = None;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            count += 1;
            if count > MAX_ENTRIES {
                return Err(Error::Invalid("memory capacity"));
            }
            let kind = row_text(row, 0)?;
            let stats = by_kind
                .iter_mut()
                .find(|item| kind_str(item.kind) == kind)
                .ok_or(Error::Invalid("memory kind"))?;
            let expires_at = row
                .get::<_, Option<i64>>(1)?
                .map(u64::try_from)
                .transpose()
                .map_err(|_| Error::Invalid("memory timestamp"))?;
            if let Some(at) = expires_at {
                if at <= now {
                    stats.expired += 1;
                    continue;
                }
                next_expiry_at = Some(next_expiry_at.map_or(at, |previous| previous.min(at)));
                stats.expiring_soon += u64::from(at - now <= EXPIRING_SOON_MS);
            }
            stats.active += 1;
        }
        Ok(IndexStats {
            by_kind: by_kind.into(),
            next_expiry_at,
            paused,
        })
    }

    /// Management only. Return the earliest deadlines in (now, before_or_at],
    /// ordered by expiry in Unix milliseconds and then by ascending entry ID.
    /// The cursor is a position even if its entry was deleted or has expired.
    pub fn expiring_page(
        &self,
        scope: &Scope,
        now: u64,
        before_or_at: u64,
        after: Option<(u64, i64)>,
        limit: usize,
        kind: Option<Kind>,
    ) -> Result<ExpiringPage> {
        if !(1..=20).contains(&limit)
            || now > i64::MAX as u64
            || before_or_at > i64::MAX as u64
            || after.is_some_and(|(at, id)| at > before_or_at || id <= 0)
        {
            return Err(Error::Invalid("memory index bounds"));
        }
        let key = scope.key()?;
        let tx = self.db.unchecked_transaction()?;
        let paused = database_paused(&tx)?;
        if before_or_at <= now {
            return Ok(ExpiringPage {
                entries: Vec::new(),
                next_after: None,
                paused,
            });
        }
        // If the clock caught up with the cursor, skip every ID at 'now'
        // without adding one to a maximum timestamp.
        let (at, id) = after.filter(|&(at, _)| at > now).unwrap_or((now, i64::MAX));
        // A tuple comparison can rescan an entire group of equal deadlines.
        // Seek separately into the rest of that group and all later groups.
        // Only fetch full records and sidecars for one page plus lookahead.
        let mut statement = tx.prepare_cached(&format!(
            "{INDEX_SELECT}
             JOIN (SELECT expires,id FROM entries
                   WHERE scope=?1 AND expires=?2 AND id>?3 AND (?5 IS NULL OR kind=?5)
                   UNION ALL
                   SELECT expires,id FROM entries
                   WHERE scope=?1 AND expires>?2 AND expires<=?4 AND (?5 IS NULL OR kind=?5)
                   ORDER BY expires,id LIMIT ?6) p ON p.id=e.id
             ORDER BY p.expires,p.id"
        ))?;
        let rows = statement.query(params![
            key,
            at as i64,
            id,
            before_or_at as i64,
            kind.map(kind_str),
            (limit + 1) as i64,
        ])?;
        let (entries, next_after) = Self::index_rows(rows, &key, limit, |entry, _| {
            let at = entry.expires_at.ok_or(Error::Invalid("memory timestamp"))?;
            let cursor = (at, entry.id);
            Ok((entry, cursor))
        })?;
        Ok(ExpiringPage {
            entries,
            next_after,
            paused,
        })
    }

    /// Management only. The pause flag, filters, revision-specific metadata
    /// and lookahead row all come from the same SQLite snapshot.
    pub fn index_page(
        &self,
        scope: &Scope,
        now: u64,
        before_id: Option<i64>,
        limit: usize,
        kind: Option<Kind>,
        expired: Option<bool>,
    ) -> Result<IndexPage> {
        let request = IndexRequest {
            before_id,
            limit,
            query: None,
            filters: IndexFilters { kind, expired },
        };
        let (entries, next_before_id, paused) =
            self.read_index(scope, now, request, |entry, _| Ok(entry))?;
        Ok(IndexPage {
            entries,
            next_before_id,
            paused,
        })
    }

    /// Compare exact bodies within one scope, including expired entries of
    /// any kind. Each page rechecks the target independently of the cursor.
    pub fn duplicate_page(
        &self,
        scope: &Scope,
        id: i64,
        expected_revision: u64,
        before_id: Option<i64>,
        limit: usize,
    ) -> Result<DuplicatePage> {
        if id <= 0
            || expected_revision == 0
            || expected_revision > i64::MAX as u64
            || before_id.is_some_and(|before| before <= 0)
            || !(1..=20).contains(&limit)
        {
            return Err(Error::Invalid("memory index bounds"));
        }
        let key = scope.key()?;
        let tx = self.db.unchecked_transaction()?;
        let paused = database_paused(&tx)?;
        let target = {
            let mut statement = tx.prepare_cached(&format!(
                "{INDEX_SELECT} WHERE e.scope=?1 AND e.id=?2 AND e.revision=?3"
            ))?;
            let rows = statement.query(params![key, id, expected_revision as i64])?;
            let (mut entries, _) = Self::index_rows(rows, &key, 1, |entry, _| Ok((entry, ())))?;
            entries.pop().ok_or(Error::Conflict)?
        };
        // SQLite reads the uncorrelated scalar subquery once. Keep the
        // body in SQLite and walk the scope index in descending ID order.
        let mut statement = tx.prepare_cached(&format!(
            "{INDEX_SELECT}
             WHERE e.scope=?1 AND e.id<=?2 AND e.id<>?3
               AND e.value COLLATE BINARY=(SELECT value FROM entries WHERE id=?3)
             ORDER BY e.id DESC LIMIT ?4"
        ))?;
        let rows = statement.query(params![
            key,
            before_id.map_or(i64::MAX, |before| before - 1),
            id,
            (limit + 1) as i64,
        ])?;
        let (entries, next_before_id) = Self::index_rows(rows, &key, limit, |entry, _| {
            let cursor = entry.id;
            Ok((entry, cursor))
        })?;
        Ok(DuplicatePage {
            target,
            entries,
            next_before_id,
            paused,
        })
    }

    /// Management only. Filter inside a single scope before taking a page.
    /// An empty or blank query must never fall back to listing every entry.
    pub fn search_index_page(
        &self,
        scope: &Scope,
        now: u64,
        before_id: Option<i64>,
        limit: usize,
        query: &str,
        options: SearchOptions,
    ) -> Result<SearchIndexPage> {
        if !valid_query(query) {
            return Err(Error::Invalid("memory search query"));
        }
        let request = IndexRequest {
            before_id,
            limit,
            query: Some(query),
            filters: options.filters,
        };
        let (entries, next_before_id, paused) =
            self.read_index(scope, now, request, |entry, value| {
                let hit = LiteralHit::find(&entry.key, value, query)
                    .ok_or(Error::Invalid("memory query mismatch"))?;
                Ok(SearchIndexEntry {
                    entry,
                    key_match: hit.key_match,
                    value_match: hit.range.is_some(),
                    excerpt: options.include_excerpt.then(|| hit.excerpt()),
                })
            })?;
        Ok(SearchIndexPage {
            entries,
            next_before_id,
            paused,
        })
    }

    fn read_index<T>(
        &self,
        scope: &Scope,
        now: u64,
        request: IndexRequest<'_>,
        project: impl Fn(IndexEntry, &str) -> Result<T>,
    ) -> Result<(Vec<T>, Option<i64>, bool)> {
        let IndexRequest {
            before_id,
            limit,
            query,
            filters,
        } = request;
        if !(1..=20).contains(&limit)
            || before_id.is_some_and(|id| id <= 0)
            || now > i64::MAX as u64
        {
            return Err(Error::Invalid("memory index bounds"));
        }
        let key = scope.key()?;
        let tx = self.db.unchecked_transaction()?;
        let paused = database_paused(&tx)?;
        let mut statement = tx.prepare_cached(&format!(
            "{INDEX_SELECT}
             WHERE e.scope=?1 AND e.id<=?2 AND (?3 IS NULL OR e.kind=?3)
               AND (?4 IS NULL OR (e.expires IS NOT NULL AND e.expires<=?5)=?4)
               AND (?6 IS NULL OR instr(lower(e.key),lower(?6))>0
                    OR memory_literal(CAST(e.value AS TEXT),?6))
             ORDER BY e.id DESC LIMIT ?7"
        ))?;
        let rows = statement.query(params![
            key,
            before_id.map_or(i64::MAX, |id| id - 1),
            filters.kind.map(kind_str),
            filters.expired,
            now as i64,
            query,
            (limit + 1) as i64,
        ])?;
        let (entries, next_id) = Self::index_rows(rows, &key, limit, |entry, value| {
            let id = entry.id;
            Ok((project(entry, value)?, id))
        })?;
        Ok((entries, next_id, paused))
    }

    // Validate visible rows and the matching lookahead alike. Only
    // project visible rows, borrowing each full body from SQLite.
    fn index_rows<T, C>(
        mut rows: rusqlite::Rows<'_>,
        key: &str,
        limit: usize,
        project: impl Fn(IndexEntry, &str) -> Result<(T, C)>,
    ) -> Result<(Vec<T>, Option<C>)> {
        let mut entries = Vec::with_capacity(limit);
        let mut last_cursor = None;
        let mut provenance = Provenance::default();
        while let Some(row) = rows.next()? {
            if row_text(row, 1)? != key {
                return Err(Error::Invalid("scope"));
            }
            let entry = EntryFields::read(row)?;
            entry.validate()?;
            provenance.read(row_text(row, 8)?, row_text(row, 9)?, row_text(row, 10)?)?;
            let updated_at = row
                .get::<_, Option<i64>>(11)?
                .map(u64::try_from)
                .transpose()
                .map_err(|_| Error::Invalid("memory timestamp"))?
                .or_else(|| (entry.revision == 1).then_some(entry.created_at));
            let confidence = decode_confidence(row.get(12)?, row.get(13)?, row.get(14)?)?;
            if entries.len() == limit {
                return Ok((entries, last_cursor));
            }
            let value = entry.value;
            let metadata =
                IndexEntry::from_fields(entry, &provenance, updated_at, confidence, String::new());
            let (item, cursor) = project(metadata, value)?;
            last_cursor = Some(cursor);
            entries.push(item);
        }
        Ok((entries, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_follows_question_order_including_decay_fallback_and_expiry() {
        let store = Store::in_memory().unwrap();
        let scope = Scope::Project("alpha".into());
        store.db.execute_batch(
            "INSERT INTO entries(id,scope,key,value,source,revision,created,expires,kind) VALUES
             (1,'project:alpha','build-socket','Rust 编译','internal:one',1,1,NULL,'project_knowledge'),
             (2,'project:alpha','second','RUST 编译','internal:two',2,2,NULL,'procedure'),
             (3,'project:alpha','other','unrelated','internal:three',3,3,NULL,'note'),
             (4,'project:alpha','early','deadline','internal:four',1,4,20,'experience'),
             (5,'task:alpha','foreign','foreign','internal:five',1,5,NULL,'preference');
             UPDATE entries SET origin='eva_suggestion',source_refs='[\"evt:private\"]' WHERE id=1;
             INSERT INTO entry_updates VALUES(2,2,9);
             INSERT INTO entry_confidence VALUES(1,1,900,10),(3,3,1000,10);
             INSERT INTO entry_confidence_decay VALUES(1,1,20);"
        ).unwrap();
        let changes = store.db.total_changes();
        for reverse in [false, true] {
            store
                .db
                .pragma_update(None, "reverse_unordered_selects", reverse)
                .unwrap();
            for (question, now, matched, ids) in [
                ("Rust 编译", 20, true, vec![1, 2]),
                ("编译", 30, true, vec![2, 1]),
                ("socket", 20, true, vec![1]),
                ("deadline", 19, true, vec![4]),
                ("deadline", 20, false, vec![3, 1, 2]),
                ("foreign", 20, false, vec![3, 1, 2]),
                ("how", 20, false, vec![3, 1, 2]),
                ("", 30, false, vec![3, 2, 1]),
            ] {
                for limit in [1, 2, 4, 100] {
                    let preview = store
                        .preview_relevant(&scope, question, now, limit)
                        .unwrap();
                    assert_eq!(preview.matched, matched, "{question}");
                    let expected = store
                        .retrieve_relevant_assessed(&scope, question, now, limit)
                        .unwrap();
                    assert_eq!(preview.entries.len(), expected.len());
                    assert_eq!(preview.entries.len(), ids.len().min(limit));
                    for ((item, (entry, metadata)), id) in
                        preview.entries.iter().zip(expected).zip(&ids)
                    {
                        assert_eq!(item.id, *id);
                        assert_eq!(item.id, entry.id);
                        assert_eq!(item.key, entry.key);
                        assert_eq!(item.revision, entry.revision);
                        assert_eq!(item.created_at, entry.created_at);
                        assert_eq!(item.expires_at, entry.expires_at);
                        assert_eq!(item.updated_at, metadata.updated_at);
                        assert_eq!(item.kind, metadata.provenance.kind);
                        assert_eq!(item.origin, metadata.provenance.origin);
                        assert_eq!(item.confidence, metadata.confidence);
                    }
                    let printed = format!("{preview:?}");
                    for private in ["internal:", "evt:private", "编译", "unrelated"] {
                        assert!(!printed.contains(private));
                    }
                }
            }
        }
        assert_eq!(store.db.total_changes(), changes);
    }

    #[test]
    fn preview_observes_retrieval_bounds_empty_scopes_and_pause() {
        let mut store = Store::in_memory().unwrap();
        let empty = store
            .preview_relevant(
                &Scope::Global,
                &"x".repeat(MAX_VALUE_BYTES),
                i64::MAX as u64,
                100,
            )
            .unwrap();
        assert!(!empty.matched);
        assert!(empty.entries.is_empty());
        for (question, now, limit) in [
            ("hello".to_owned(), 10, 0),
            ("hello".to_owned(), 10, 101),
            ("hello".to_owned(), u64::MAX, 1),
            ("a\0b".to_owned(), 10, 1),
            ("猫".repeat(MAX_VALUE_BYTES / 3 + 1), 10, 1),
        ] {
            assert!(matches!(
                store.preview_relevant(&Scope::Global, &question, now, limit),
                Err(Error::Invalid("retrieval bounds"))
            ));
        }
        assert!(store
            .preview_relevant(&Scope::Project("".into()), "hello", 10, 1)
            .is_err());
        store.set_paused(true).unwrap();
        for question in ["", "hello"] {
            assert!(matches!(
                store.preview_relevant(&Scope::Global, question, 10, 1),
                Err(Error::Paused)
            ));
        }
    }

    #[test]
    fn preview_validates_even_discarded_question_candidates() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created) VALUES
             (1,'global','one','relevant','s1',1,10),
             (2,'global','two','other','s2',1,1);
             UPDATE entries SET source_refs='[] []' WHERE id=2;",
            )
            .unwrap();
        assert!(matches!(
            store.preview_relevant(&Scope::Global, "relevant", 20, 1),
            Err(Error::Invalid("memory source refs"))
        ));
        store
            .db
            .execute(
                "UPDATE entries SET source_refs='[]',value=CAST(x'FF' AS TEXT) WHERE id=2",
                [],
            )
            .unwrap();
        assert!(matches!(
            store.preview_relevant(&Scope::Global, "relevant", 20, 1),
            Err(Error::Database(rusqlite::Error::Utf8Error(3, _)))
        ));
        // The no-term path asks SQLite to load only the selected row.
        let fallback = store.preview_relevant(&Scope::Global, "", 20, 1).unwrap();
        assert!(!fallback.matched);
        assert_eq!(fallback.entries[0].id, 1);
    }

    #[test]
    fn duplicates_use_exact_bodies_across_kinds_and_expiry_in_one_scope() {
        let store = Store::in_memory().unwrap();
        let scope = Scope::Project("x".into());
        store.db.execute_batch(
            "INSERT INTO entries(id,scope,key,value,source,revision,created,expires,kind) VALUES
             (1,'project:x','older','Café 茶','s1',1,1,NULL,'note'),
             (2,'project:x','target','Café 茶','s2',2,1,5,'preference'),
             (3,'project:x','third','Café 茶','s3',1,2,6,'experience'),
             (4,'task:x','task','Café 茶','s4',1,1,NULL,'note'),
             (5,'global','global','Café 茶','s5',1,1,NULL,'note'),
             (6,'project:x','case','café 茶','s6',1,1,NULL,'note'),
             (7,'project:x','space','Café 茶 ','s7',1,1,NULL,'note'),
             (8,'project:x','decomposed','Cafe\u{301} 茶','s8',1,1,NULL,'note'),
             (9,'project:x','partial','Café','s9',1,1,NULL,'note'),
             (9223372036854775807,'project:x','newest','Café 茶','s10',1,3,4,'procedure');
             UPDATE entries SET origin='eva_suggestion',source_refs='[\"evt:1\"]' WHERE id=2;
             INSERT INTO entry_updates VALUES(2,2,3);
             INSERT INTO entry_confidence VALUES(2,2,700,4),(3,1,850,5);
             INSERT INTO entry_confidence_decay VALUES(2,2,10);
             UPDATE settings SET value=1 WHERE key='paused';
             PRAGMA query_only=ON;",
        ).unwrap();
        let page = |before| store.duplicate_page(&scope, 2, 2, before, 2).unwrap();
        let first = page(None);
        assert!(first.paused);
        assert_eq!((first.target.id, first.target.revision), (2, 2));
        assert_eq!(first.target.key, "target");
        assert_eq!(first.target.kind, Kind::Preference);
        assert_eq!(first.target.origin, Origin::EvaSuggestion);
        assert_eq!(first.target.updated_at, Some(3));
        assert_eq!(first.target.expires_at, Some(5));
        assert_eq!(
            first.target.confidence.as_ref().unwrap().half_life_ms,
            Some(10)
        );
        assert_eq!(first.entries.len(), 2);
        assert_eq!(first.entries[0].id, i64::MAX);
        assert_eq!(first.entries[0].kind, Kind::Procedure);
        assert_eq!(first.entries[0].expires_at, Some(4));
        assert_eq!(first.entries[1].id, 3);
        assert_eq!(first.entries[1].confidence.as_ref().unwrap().permille, 850);
        assert_eq!(first.next_before_id, Some(3));
        let last = page(first.next_before_id);
        assert_eq!(last.entries.len(), 1);
        assert_eq!(last.entries[0].id, 1);
        assert_eq!(last.next_before_id, None);
        let empty = page(Some(1));
        assert_eq!(empty.target.id, 2);
        assert!(empty.paused && empty.entries.is_empty() && empty.next_before_id.is_none());
        let unique = store.duplicate_page(&scope, 6, 1, None, 20).unwrap();
        assert!(unique.entries.is_empty() && unique.next_before_id.is_none());
    }

    #[test]
    fn duplicates_recheck_the_target_on_every_page_and_validate_bounds() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created) VALUES
             (1,'global','old','body','s',1,1),
             (2,'global','new','body','s',1,1),
             (3,'global','target','body','s',9223372036854775807,1);",
            )
            .unwrap();
        let max = i64::MAX as u64;
        let page = |before| store.duplicate_page(&Scope::Global, 3, max, before, 1);
        for (id, revision, before, limit) in [
            (0, 1, None, 1),
            (3, 0, None, 1),
            (3, max + 1, None, 1),
            (3, max, Some(0), 1),
            (3, max, Some(-1), 1),
            (3, max, None, 0),
            (3, max, None, 21),
            (3, max, None, usize::MAX),
        ] {
            assert!(matches!(
                store.duplicate_page(&Scope::Global, id, revision, before, limit),
                Err(Error::Invalid(_))
            ));
        }
        for (scope, id, revision) in [
            (Scope::Global, 4, max),
            (Scope::Global, 3, 1),
            (Scope::Project("x".into()), 3, max),
        ] {
            assert!(matches!(
                store.duplicate_page(&scope, id, revision, None, 1),
                Err(Error::Conflict)
            ));
        }
        let first = page(None).unwrap();
        assert!(!first.paused);
        assert_eq!(first.next_before_id, Some(2));
        store
            .db
            .execute("DELETE FROM entries WHERE id=2", [])
            .unwrap();
        let last = page(first.next_before_id).unwrap();
        assert_eq!(last.entries[0].id, 1);
        assert_eq!(last.next_before_id, None);
        store
            .db
            .execute("UPDATE entries SET revision=1 WHERE id=3", [])
            .unwrap();
        assert!(matches!(page(first.next_before_id), Err(Error::Conflict)));
        store
            .db
            .execute("DELETE FROM entries WHERE id=3", [])
            .unwrap();
        assert!(matches!(page(Some(1)), Err(Error::Conflict)));
    }

    #[test]
    fn duplicates_validate_target_and_matching_lookahead_before_returning_metadata() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created,source_refs) VALUES
             (1,'global','target','body','s',1,1,'bad'),
             (2,'global','later','body','s',1,1,'bad'),
             (3,'global','lookahead','body','s',1,1,'[]'),
             (4,'global','first','body','s',1,1,'[]'),
             (5,'global','different','other','s',1,1,'bad');
             INSERT INTO entry_confidence_decay VALUES(3,1,30);",
            )
            .unwrap();
        let page = |before| store.duplicate_page(&Scope::Global, 1, 1, before, 1);
        assert!(matches!(
            page(None),
            Err(Error::Invalid("memory source refs"))
        ));
        store
            .db
            .execute("UPDATE entries SET source_refs='[]' WHERE id=1", [])
            .unwrap();
        assert!(matches!(
            page(None),
            Err(Error::Invalid("memory confidence"))
        ));
        store
            .db
            .execute("DELETE FROM entry_confidence_decay", [])
            .unwrap();
        let first = page(None).unwrap();
        assert_eq!(first.next_before_id, Some(4));
        assert!(matches!(
            page(first.next_before_id),
            Err(Error::Invalid("memory source refs"))
        ));
        store
            .db
            .execute(
                "UPDATE entries SET value=CAST(x'ff' AS TEXT) WHERE id=1",
                [],
            )
            .unwrap();
        assert!(matches!(
            page(None),
            Err(Error::Database(rusqlite::Error::Utf8Error(3, _)))
        ));
    }

    #[test]
    fn duplicates_walk_a_full_scope_and_compare_the_final_byte() {
        let store = Store::in_memory().unwrap();
        let prefix = "x".repeat(MAX_VALUE_BYTES - 1);
        store
            .db
            .execute(
                "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<?1)
             INSERT INTO entries(id,scope,key,value,source,revision,created)
             SELECT n,'global',n,?2 || CASE WHEN n%2=0 THEN 'A' ELSE 'B' END,'s',1,1 FROM ids",
                params![MAX_ENTRIES, prefix],
            )
            .unwrap();
        let mut before = None;
        let mut expected_id = MAX_ENTRIES - 2;
        loop {
            let page = store
                .duplicate_page(&Scope::Global, MAX_ENTRIES, 1, before, 20)
                .unwrap();
            assert_eq!(page.target.id, MAX_ENTRIES);
            assert_eq!(page.entries.len(), 20.min((expected_id / 2) as usize));
            for row in page.entries {
                assert_eq!(row.id, expected_id);
                expected_id -= 2;
            }
            before = page.next_before_id;
            if expected_id == 0 {
                assert_eq!(before, None);
                break;
            }
            assert_eq!(before, Some(expected_id + 2));
        }
    }

    #[test]
    fn expiring_walk_resumes_within_ties_and_continues_to_later_groups() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute(
                "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<?1)
             INSERT INTO entries(id,scope,key,value,source,revision,created,expires,kind)
             SELECT n,'global',n,'a','s',1,1,10+n%4,
                    CASE WHEN n%3=0 THEN 'preference' ELSE 'note' END FROM ids",
                [MAX_ENTRIES],
            )
            .unwrap();
        let mut expected: Vec<_> = (1..=MAX_ENTRIES)
            .filter(|id| id % 3 == 0 && matches!(id % 4, 1 | 2))
            .map(|id| (10 + (id % 4) as u64, id))
            .collect();
        expected.sort_unstable();
        let mut cursor = None;
        let mut groups = expected.chunks(20).peekable();
        while let Some(group) = groups.next() {
            let page = store
                .expiring_page(&Scope::Global, 10, 12, cursor, 20, Some(Kind::Preference))
                .unwrap();
            let actual: Vec<_> = page
                .entries
                .iter()
                .map(|entry| (entry.expires_at.unwrap(), entry.id))
                .collect();
            assert_eq!(actual, group);
            cursor = group.last().copied().filter(|_| groups.peek().is_some());
            assert_eq!(page.next_after, cursor);
        }
    }

    #[test]
    fn expiring_pages_order_ties_and_apply_scope_window_and_kind_before_limiting() {
        let store = Store::in_memory().unwrap();
        store.db.execute_batch(
            "INSERT INTO entries(id,scope,key,value,source,revision,created,expires,kind) VALUES
             (1,'global','last','a','s',2,1,14,'note'),
             (2,'global','permanent','b','s',1,1,NULL,'note'),
             (3,'global','first','c','s',2,1,11,'note'),
             (4,'project:x','foreign','d','s',1,1,11,'note'),
             (5,'global','filtered','e','s',1,1,11,'preference'),
             (6,'global','second','f','s',1,1,11,'note'),
             (7,'global','expired','g','s',1,1,10,'note'),
             (8,'global','later','h','s',1,1,15,'note');
             INSERT INTO entry_updates VALUES(1,1,2),(3,2,4);
             INSERT INTO entry_confidence VALUES(1,1,800,3),(3,2,950,5);
             INSERT INTO entry_confidence_decay VALUES(3,2,6);
             UPDATE settings SET value=1 WHERE key='paused';
             PRAGMA query_only=ON;",
        ).unwrap();
        let page = |after, limit, kind| {
            store
                .expiring_page(&Scope::Global, 10, 14, after, limit, kind)
                .unwrap()
        };
        let first = page(None, 1, Some(Kind::Note));
        assert!(first.paused);
        assert_eq!(first.next_after, Some((11, 3)));
        let row = &first.entries[0];
        assert_eq!((row.id, row.revision, row.updated_at), (3, 2, Some(4)));
        assert_eq!(
            row.confidence,
            Some(Confidence {
                permille: 950,
                assessed_at: 5,
                half_life_ms: Some(6),
            })
        );
        let rest = page(first.next_after, 2, Some(Kind::Note));
        assert_eq!(rest.entries.len(), 2);
        assert_eq!((rest.entries[0].id, rest.entries[1].id), (6, 1));
        assert_eq!(rest.entries[1].updated_at, None);
        assert_eq!(rest.entries[1].confidence, None);
        assert_eq!(rest.next_after, None);
        let all = page(None, 20, None);
        assert_eq!(
            all.entries.iter().map(|e| e.id).collect::<Vec<_>>(),
            [3, 5, 6, 1]
        );
        assert!(page(None, 1, Some(Kind::Procedure)).entries.is_empty());
    }

    #[test]
    fn expiring_cursor_survives_deletion_and_clock_advance() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created,expires) VALUES
             (1,'global','last','a','s',1,1,30),
             (2,'global','first','b','s',1,1,20),
             (3,'global','second','c','s',1,1,20),
             (4,'global','third','d','s',1,1,20);",
            )
            .unwrap();
        let page = |now, after| {
            store
                .expiring_page(&Scope::Global, now, 30, after, 1, None)
                .unwrap()
        };
        let first = page(10, None);
        assert_eq!(first.next_after, Some((20, 2)));
        store
            .db
            .execute("DELETE FROM entries WHERE id=2", [])
            .unwrap();
        let second = page(10, first.next_after);
        assert_eq!(second.entries[0].id, 3);
        assert_eq!(second.next_after, Some((20, 3)));
        for now in [20, 21] {
            let next = page(now, second.next_after);
            assert_eq!(next.entries[0].id, 1);
            assert_eq!(next.next_after, None);
        }
    }

    #[test]
    fn expiring_bounds_allow_closed_windows_and_maximum_integer_positions() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created,expires) VALUES
             (1,'global','first','a','s',1,0,9223372036854775807),
             (9223372036854775807,'global','last','b','s',1,0,9223372036854775807);
             UPDATE settings SET value=1 WHERE key='paused';",
            )
            .unwrap();
        let page = |now, end, after, limit| {
            store.expiring_page(&Scope::Global, now, end, after, limit, None)
        };
        let max = i64::MAX as u64;
        let first = page(max - 1, max, None, 1).unwrap();
        assert_eq!(first.next_after, Some((max, 1)));
        let second = page(max - 1, max, first.next_after, 1).unwrap();
        assert_eq!(second.entries[0].id, i64::MAX);
        assert_eq!(second.next_after, None);
        assert!(page(0, max, Some((max, i64::MAX)), 1)
            .unwrap()
            .entries
            .is_empty());
        for (now, end) in [(0, 0), (max, max), (max, 0)] {
            let empty = page(now, end, None, 20).unwrap();
            assert!(empty.paused && empty.entries.is_empty() && empty.next_after.is_none());
        }
        for limit in [0, 21, usize::MAX] {
            assert!(page(0, max, None, limit).is_err());
        }
        for cursor in [(0, 0), (10, -1), (21, 1), (u64::MAX, 1)] {
            assert!(page(10, 20, Some(cursor), 1).is_err());
        }
        assert!(page(max + 1, max, None, 1).is_err());
        assert!(page(0, max + 1, None, 1).is_err());
        assert!(store
            .expiring_page(&Scope::Task("".into()), 0, 0, None, 1, None)
            .is_err());
    }

    #[test]
    fn expiring_pages_validate_the_matching_lookahead_only() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created,expires) VALUES
             (1,'global','visible','a','s',1,1,3),
             (2,'global','lookahead','b','s',1,1,4),
             (3,'global','after','', 's',1,1,5),
             (4,'global','expired','', 's',1,1,2);
             INSERT INTO entry_confidence_decay VALUES(2,1,3);",
            )
            .unwrap();
        let page = || store.expiring_page(&Scope::Global, 2, 5, None, 1, None);
        assert!(matches!(page(), Err(Error::Invalid("memory confidence"))));
        store
            .db
            .execute_batch(
                "DELETE FROM entry_confidence_decay;
             UPDATE entries SET source_refs='invalid' WHERE id=2;",
            )
            .unwrap();
        assert!(matches!(page(), Err(Error::Invalid("memory source refs"))));
        store
            .db
            .execute(
                "UPDATE entries SET source_refs='[]',value='' WHERE id=2",
                [],
            )
            .unwrap();
        assert!(matches!(
            page(),
            Err(Error::Invalid("corrupt memory record"))
        ));
        store
            .db
            .execute("UPDATE entries SET value='ok' WHERE id=2", [])
            .unwrap();
        let visible = page().unwrap();
        assert_eq!(visible.next_after, Some((3, 1)));
        assert!(store
            .expiring_page(&Scope::Global, 2, 5, visible.next_after, 1, None)
            .is_err());
    }

    #[test]
    fn stats_include_all_kinds_and_isolate_scopes_while_paused() {
        let mut store = Store::in_memory().unwrap();
        let scope = Scope::Project("alpha".into());
        let now = 1_700_000_000_000_i64;
        let empty = store.index_stats(&scope, now as u64).unwrap();
        assert!(!empty.paused);
        assert_eq!(empty.next_expiry_at, None);
        assert_eq!(empty.by_kind.len(), 5);
        assert!(empty
            .by_kind
            .iter()
            .all(|s| (s.active, s.expired, s.expiring_soon) == (0, 0, 0)));
        store
            .db
            .execute(
                "INSERT INTO entries(scope,key,value,source,revision,created,kind,expires) VALUES
             ('global','g','v','s',1,1,'note',?1+1),
             ('task:alpha','t','v','s',1,1,'note',?1+2),
             ('project:beta','p','v','s',1,1,'note',?1+3),
             ('project:alpha','a','v','s',1,1,'note',NULL),
             ('project:alpha','b','v','s',1,1,'note',?1),
             ('project:alpha','c','v','s',1,1,'preference',?1+4),
             ('project:alpha','d','v','s',1,1,'project_knowledge',?1+604800000),
             ('project:alpha','e','v','s',1,1,'experience',?1+604800001),
             ('project:alpha','f','v','s',1,1,'procedure',?1-1)",
                [now],
            )
            .unwrap();
        store.set_paused(true).unwrap();
        store.db.execute_batch("PRAGMA query_only=ON;").unwrap();
        let stats = store.index_stats(&scope, now as u64).unwrap();
        assert!(stats.paused);
        assert_eq!(stats.next_expiry_at, Some(now as u64 + 4));
        let counts = stats
            .by_kind
            .iter()
            .map(|s| (s.kind, s.active, s.expired, s.expiring_soon))
            .collect::<Vec<_>>();
        assert_eq!(
            counts,
            [
                (Kind::Note, 1, 1, 0),
                (Kind::Preference, 1, 0, 1),
                (Kind::ProjectKnowledge, 1, 0, 1),
                (Kind::Experience, 1, 0, 0),
                (Kind::Procedure, 0, 1, 0),
            ]
        );
        let global = store.index_stats(&Scope::Global, now as u64).unwrap();
        assert_eq!(global.next_expiry_at, Some(now as u64 + 1));
        let later = store.index_stats(&scope, now as u64 + 604_800_001).unwrap();
        assert_eq!(later.next_expiry_at, None);
        assert_eq!(later.by_kind.iter().map(|s| s.expired).sum::<u64>(), 5);
        assert_eq!(later.by_kind[0].active, 1);
    }

    #[test]
    fn stats_keep_distant_deadlines_and_handle_the_sqlite_time_limit() {
        let store = Store::in_memory().unwrap();
        let max = i64::MAX as u64;
        store
            .db
            .execute(
                "INSERT INTO entries(scope,key,value,source,revision,created,expires)
             VALUES('global','a','v','s',1,1,?1)",
                [i64::MAX],
            )
            .unwrap();
        for (now, soon, next) in [
            (0, 0, Some(max)),
            (max - 604_800_001, 0, Some(max)),
            (max - 604_800_000, 1, Some(max)),
            (max - 1, 1, Some(max)),
            (max, 0, None),
        ] {
            let stats = store.index_stats(&Scope::Global, now).unwrap();
            assert_eq!(stats.next_expiry_at, next);
            assert_eq!(stats.by_kind[0].expiring_soon, soon);
            assert_eq!(stats.by_kind[0].expired, u64::from(now == max));
        }
        assert!(store.index_stats(&Scope::Global, max + 1).is_err());
        assert!(store.index_stats(&Scope::Task("".into()), 0).is_err());
    }

    #[test]
    fn stats_validate_only_the_projected_fields_and_the_pause_flag() {
        let store = Store::in_memory().unwrap();
        // A summary must not decode keys, values, source IDs or provenance.
        store.db.execute_batch(
            "INSERT INTO entries(scope,key,value,source,revision,created,kind,source_refs)
             VALUES('global',CAST(x'FF' AS TEXT),CAST(x'FF' AS TEXT),CAST(x'FF' AS TEXT),1,1,'note','invalid');"
        ).unwrap();
        assert_eq!(
            store.index_stats(&Scope::Global, 10).unwrap().by_kind[0].active,
            1
        );
        for update in [
            "UPDATE entries SET kind='unknown'",
            "UPDATE entries SET kind='note', expires=-1",
            "UPDATE entries SET expires='invalid'",
            "UPDATE entries SET expires=1.5",
            "UPDATE entries SET expires=NULL; UPDATE settings SET value=2 WHERE key='paused'",
        ] {
            store.db.execute_batch(update).unwrap();
            assert!(store.index_stats(&Scope::Global, 10).is_err(), "{update}");
        }
    }

    #[test]
    fn stats_reject_an_overfull_scope_instead_of_returning_partial_counts() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute(
                "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<?1)
             INSERT INTO entries(scope,key,value,source,revision,created)
             SELECT 'global',n,'v','s',1,1 FROM ids",
                [MAX_ENTRIES],
            )
            .unwrap();
        let stats = store.index_stats(&Scope::Global, 10).unwrap();
        assert_eq!(stats.by_kind[0].active, MAX_ENTRIES as u64);
        store
            .db
            .execute_batch(
                "INSERT INTO entries(scope,key,value,source,revision,created)
             VALUES('global','extra','v','s',1,1);",
            )
            .unwrap();
        assert!(matches!(
            store.index_stats(&Scope::Global, 10),
            Err(Error::Invalid("memory capacity"))
        ));
    }

    #[test]
    fn excerpts_preserve_the_first_literal_match_and_count_unicode_characters() {
        let left = "前".repeat(32);
        let right = "🦀".repeat(32);
        let body = format!("omit{left}RuST{right}Rust");
        let found = literal_match("rust.flags", &body, "rUsT").unwrap();
        assert!(found.key_match && found.value_match);
        assert_eq!(found.excerpt, format!("…{left}RuST{right}…"));
        let exact = format!("{left} ÉcoLE%_ {right}");
        let found = literal_match("other", &exact, " École%_ ").unwrap();
        assert!(!found.key_match && found.value_match);
        assert_eq!(found.excerpt, exact);
        for miss in [" école%_ ", " École%Z ", " École%_  "] {
            assert!(literal_match("other", &exact, miss).is_none());
        }
        let prefix = format!("{left}{right}");
        let key_only = literal_match("KEY", &format!("{prefix}omit"), "key").unwrap();
        assert!(key_only.key_match && !key_only.value_match);
        assert_eq!(key_only.excerpt, format!("{prefix}…"));
        assert_eq!(
            literal_match("key", &prefix, "KEY").unwrap().excerpt,
            prefix
        );
    }

    #[test]
    fn search_intersects_the_scope_cursor_filters_and_literal_before_limiting() {
        let store = Store::in_memory().unwrap();
        store.db.execute_batch(
            "INSERT INTO entries(id,scope,key,value,source,revision,created,expires,kind) VALUES
             (1,'global','older','Rust','s',1,1,4,'note'),
             (2,'global','live','Rust','s',1,1,NULL,'note'),
             (3,'global','Rust.config','configuration','s',2,1,5,'note'),
             (4,'global','skip','unrelated','s',1,1,5,'note'),
             (5,'global','skipkind','rust','s',1,1,4,'preference'),
             (6,'task:x','foreign','Rust','s',1,1,4,'note'),
             (9223372036854775807,'global','new','RUST','s',1,1,6,'note');
             INSERT INTO entry_updates VALUES(3,1,3);
             INSERT INTO entry_confidence VALUES(3,2,850,4);
             INSERT INTO entry_confidence_decay VALUES(3,2,10);
             UPDATE settings SET value=1 WHERE key='paused';",
        ).unwrap();
        let page = |before, expired| {
            let filters = IndexFilters {
                kind: Some(Kind::Note),
                expired: Some(expired),
            };
            store
                .search_index_page(
                    &Scope::Global,
                    5,
                    before,
                    1,
                    "rUsT",
                    SearchOptions {
                        filters,
                        include_excerpt: true,
                    },
                )
                .unwrap()
        };
        let first = page(None, true);
        assert!(first.paused);
        assert_eq!(first.next_before_id, Some(3));
        let row = &first.entries[0];
        assert!(row.key_match && !row.value_match);
        assert_eq!(row.excerpt.as_deref(), Some("configuration"));
        assert_eq!(row.entry.updated_at, None);
        assert_eq!(
            row.entry.confidence.as_ref().unwrap().half_life_ms,
            Some(10)
        );
        let last = page(first.next_before_id, true);
        assert_eq!(last.entries[0].entry.id, 1);
        assert_eq!(last.next_before_id, None);
        let active = page(None, false);
        assert_eq!(active.next_before_id, Some(i64::MAX));
        assert_eq!(page(active.next_before_id, false).entries[0].entry.id, 2);
        assert!(page(Some(1), false).entries.is_empty());
        // Reuse the same statement for an ordinary list and a different search.
        let list = store
            .index_page(&Scope::Global, 5, None, 20, None, None)
            .unwrap();
        assert_eq!(list.entries.len(), 6);
        let changed = store
            .search_index_page(
                &Scope::Global,
                5,
                None,
                20,
                "unrelated",
                SearchOptions::default(),
            )
            .unwrap();
        assert_eq!(changed.entries.len(), 1);
        assert_eq!(changed.entries[0].entry.id, 4);
        assert!(!changed.entries[0].key_match && changed.entries[0].value_match);
        assert!(changed.entries[0].excerpt.is_none());
    }

    #[test]
    fn suppressing_excerpts_preserves_matches_and_page_boundaries() {
        let store = Store::in_memory().unwrap();
        for (key, value) in [
            ("old", "rust"),
            ("rust-first", "key only"),
            ("rust-second", "RUST in both"),
            ("new", "RuST in body"),
        ] {
            store.db.execute(
                "INSERT INTO entries(scope,key,value,source,revision,created) VALUES('global',?1,?2,'s',1,1)",
                params![key, value],
            ).unwrap();
        }
        for include_excerpt in [false, true] {
            let options = SearchOptions {
                include_excerpt,
                ..SearchOptions::default()
            };
            let page = store
                .search_index_page(&Scope::Global, 2, None, 3, "rust", options)
                .unwrap();
            assert_eq!(page.next_before_id, Some(2));
            assert_eq!(page.entries.len(), 3);
            for (row, (key, value, text)) in page.entries.iter().zip([
                (false, true, "RuST in body"),
                (true, true, "RUST in both"),
                (true, false, "key only"),
            ]) {
                assert_eq!((row.key_match, row.value_match), (key, value));
                assert_eq!(row.excerpt.as_deref(), include_excerpt.then_some(text));
            }
        }
    }

    #[test]
    fn search_validates_matching_lookahead_but_skips_unrelated_corruption() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created,source_refs) VALUES
             (1,'global','lookahead','50%_','s',1,1,'bad'),
             (2,'global','visible','50%_','s',1,1,'[]'),
             (3,'global','skip','50xyz','s',1,1,'bad'),
             (4,'global','unrelated',CAST(x'FF' AS TEXT),'s',1,1,'[]');",
            )
            .unwrap();
        let search = || {
            store.search_index_page(&Scope::Global, 2, None, 1, "50%_", SearchOptions::default())
        };
        assert!(matches!(
            search(),
            Err(Error::Invalid("memory source refs"))
        ));
        store
            .db
            .execute("UPDATE entries SET source_refs='[]' WHERE id=1", [])
            .unwrap();
        let page = search().unwrap();
        assert_eq!(page.next_before_id, Some(2));
        store
            .db
            .execute(
                "UPDATE entries SET value=CAST(x'3530255FFF' AS TEXT) WHERE id=1",
                [],
            )
            .unwrap();
        assert!(matches!(
            search(),
            Err(Error::Database(rusqlite::Error::Utf8Error(3, _)))
        ));
    }

    #[test]
    fn search_rejects_blank_or_truncated_queries_and_bounds_escaped_excerpts() {
        let store = Store::in_memory().unwrap();
        let search = |query: &str, limit| {
            store.search_index_page(
                &Scope::Global,
                1,
                None,
                limit,
                query,
                SearchOptions {
                    filters: IndexFilters::default(),
                    include_excerpt: true,
                },
            )
        };
        let max = "🦀".repeat(64);
        for invalid in ["", "\t　 ", "a\0b", &format!("{max}x")] {
            assert!(search(invalid, 1).is_err());
            assert!(literal_match("a", "value", invalid).is_none());
        }
        for limit in [0, 21, usize::MAX] {
            assert!(search("x", limit).is_err());
        }
        let padding = "😀".repeat(33);
        let value = format!("{padding}{max}{padding}");
        assert_eq!(literal_match("k", &value, &max).unwrap().excerpt.len(), 518);
        let control = "\u{1}".repeat(256);
        let padding = "\u{2}".repeat(33);
        let body = format!("{padding}{control}{padding}");
        for id in 1..=21 {
            store.db.execute(
                "INSERT INTO entries(scope,key,value,source,revision,created) VALUES('global',?1,?2,'s',1,1)",
                params![format!("key-{id}"), body],
            ).unwrap();
        }
        let page = search(&control, 20).unwrap();
        assert_eq!(page.next_before_id, Some(2));
        assert_eq!(page.entries.len(), 20);
        for row in page.entries {
            // 320 JSON control escapes, two UTF-8 ellipses and both quotes.
            assert_eq!(serde_json::to_vec(&row.excerpt).unwrap().len(), 1928);
        }
    }

    #[test]
    fn index_applies_both_filters_before_the_cursor_and_limit() {
        let store = Store::in_memory().unwrap();
        store.db.execute_batch(
            "INSERT INTO entries(id,scope,key,value,source,revision,created,expires,kind) VALUES
             (1,'global','older','a','s',1,1,4,'note'),
             (2,'global','permanent','b','s',1,2,NULL,'note'),
             (3,'global','boundary','c','s',2,3,5,'note'),
             (4,'global','skip','d','s',1,3,4,'preference'),
             (5,'project:x','foreign','e','s',1,3,4,'note'),
             (9223372036854775807,'global','later','f','s',1,4,6,'note');
             INSERT INTO entry_updates VALUES(3,1,4);
             INSERT INTO entry_confidence VALUES(3,2,780,4);
             UPDATE settings SET value=1 WHERE key='paused';"
        ).unwrap();
        let page = |before, expired| {
            store
                .index_page(&Scope::Global, 5, before, 1, Some(Kind::Note), expired)
                .unwrap()
        };
        let first = page(None, Some(true));
        assert!(first.paused);
        assert_eq!(first.next_before_id, Some(3));
        assert_eq!(first.entries[0].updated_at, None);
        assert_eq!(first.entries[0].confidence.as_ref().unwrap().permille, 780);
        let last = page(first.next_before_id, Some(true));
        assert_eq!(last.entries[0].key, "older");
        assert_eq!(last.entries[0].updated_at, Some(1));
        assert_eq!(last.next_before_id, None);
        let active = page(None, Some(false));
        assert_eq!(active.next_before_id, Some(i64::MAX));
        assert_eq!(page(active.next_before_id, Some(false)).entries[0].id, 2);
        assert!(page(Some(1), None).entries.is_empty());
        assert!(store
            .index_page(&Scope::Global, 5, Some(0), 1, None, None)
            .is_err());
        for limit in [0, 21, usize::MAX] {
            assert!(store
                .index_page(&Scope::Global, 5, None, limit, None, None)
                .is_err());
        }
        store
            .db
            .execute("UPDATE entries SET value='' WHERE id=1", [])
            .unwrap();
        assert!(store
            .index_page(&Scope::Global, 5, None, 1, Some(Kind::Note), Some(true))
            .is_err());
    }
}
