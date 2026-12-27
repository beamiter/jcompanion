//! A bounded management view. No values, source IDs or evidence leave this module.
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
pub struct IndexPage {
    pub entries: Vec<IndexEntry>,
    pub next_before_id: Option<i64>,
    pub paused: bool,
}

impl Store {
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
        if !(1..=20).contains(&limit)
            || before_id.is_some_and(|id| id <= 0)
            || now > i64::MAX as u64
        {
            return Err(Error::Invalid("memory index bounds"));
        }
        let key = scope.key()?;
        let tx = self.db.unchecked_transaction()?;
        let paused = database_paused(&tx)?;
        // Borrow the body and provenance for the usual corruption checks.
        // No body string is allocated or sent to the listing client.
        let mut statement = tx.prepare_cached(
            "SELECT e.id,e.scope,e.key,e.value,e.source,e.revision,e.created,e.expires,
                    e.origin,e.kind,e.source_refs,u.updated,c.permille,c.assessed,d.half_life_ms
             FROM entries e LEFT JOIN entry_updates u ON u.entry_id=e.id AND u.revision=e.revision
             LEFT JOIN entry_confidence c ON c.entry_id=e.id AND c.revision=e.revision
             LEFT JOIN entry_confidence_decay d ON d.entry_id=e.id AND d.revision=e.revision
             WHERE e.scope=?1 AND e.id<=?2 AND (?3 IS NULL OR e.kind=?3)
               AND (?4 IS NULL OR (e.expires IS NOT NULL AND e.expires<=?5)=?4)
             ORDER BY e.id DESC LIMIT ?6",
        )?;
        let mut rows = statement.query(params![
            key,
            before_id.map_or(i64::MAX, |id| id - 1),
            kind.map(kind_str),
            expired,
            now as i64,
            (limit + 1) as i64,
        ])?;
        let mut entries = Vec::<IndexEntry>::with_capacity(limit);
        let mut next_before_id = None;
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
                next_before_id = entries.last().map(|e| e.id);
                break;
            }
            entries.push(IndexEntry {
                id: entry.id,
                key: entry.key.to_owned(),
                revision: entry.revision,
                created_at: entry.created_at,
                expires_at: entry.expires_at,
                updated_at,
                kind: provenance.kind,
                origin: provenance.origin,
                confidence,
            });
        }
        Ok(IndexPage {
            entries,
            next_before_id,
            paused,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
