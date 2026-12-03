//! Local explicitly reviewed memory. No file scanning, automatic import or network.
//! The host must call `approve` only from its real review UI, never model output.
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::Path};

pub const MAX_VALUE_BYTES: usize = 8192;
pub const MAX_ENTRIES: i64 = 4096;
pub const MAX_SOURCE_REFS: usize = 8;
pub const SCHEMA: i64 = 2;
#[derive(Debug)]
pub enum Error {
    Database(rusqlite::Error),
    Io(std::io::Error),
    Invalid(&'static str),
    Conflict,
    StaleReview,
    Paused,
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Database(e)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Scope {
    Global,
    Project(String),
    Task(String),
}
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
}
impl Scope {
    fn key(&self) -> Result<String> {
        match self {
            Self::Global => Ok("global".into()),
            Self::Project(id) if identifier(id) => Ok(format!("project:{id}")),
            Self::Task(id) if identifier(id) => Ok(format!("task:{id}")),
            _ => Err(Error::Invalid("scope")),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: i64,
    pub scope: Scope,
    pub key: String,
    pub value: String,
    pub source_event_id: String,
    /// All persisted entries passed explicit user review; never an automatic model write.
    pub consent_status: String,
    pub revision: u64,
    pub created_at: u64,
    pub expires_at: Option<u64>,
}
/// Who put an entry forward. Every persisted entry still passed user review.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The user wrote it (or explicitly saved it) in a host UI.
    #[default]
    User,
    /// Eva suggested it from cited evidence; the user approved the exact text.
    EvaSuggestion,
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Note,
    Preference,
    ProjectKnowledge,
    Experience,
    Procedure,
}
/// Stored beside an entry and covered by its review digest. Source refs are
/// opaque evidence identifiers (e.g. `evt:task:build:3:failed`), never content.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub origin: Origin,
    pub kind: Kind,
    pub source_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryMetadata {
    pub provenance: Provenance,
    /// A pre-upgrade correction can have no trustworthy modification time.
    pub updated_at: Option<u64>,
}
fn origin_str(o: Origin) -> &'static str {
    match o {
        Origin::User => "user",
        Origin::EvaSuggestion => "eva_suggestion",
    }
}
fn kind_str(k: Kind) -> &'static str {
    match k {
        Kind::Note => "note",
        Kind::Preference => "preference",
        Kind::ProjectKnowledge => "project_knowledge",
        Kind::Experience => "experience",
        Kind::Procedure => "procedure",
    }
}
fn source_ref(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 192
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
}
impl Provenance {
    fn valid(&self) -> bool {
        self.source_refs.len() <= MAX_SOURCE_REFS && self.source_refs.iter().all(|r| source_ref(r))
    }
}
fn decode_provenance(origin: &str, kind: &str, refs: &str) -> Result<Provenance> {
    let origin = match origin {
        "user" => Origin::User,
        "eva_suggestion" => Origin::EvaSuggestion,
        _ => return Err(Error::Invalid("memory origin")),
    };
    let kind = match kind {
        "note" => Kind::Note,
        "preference" => Kind::Preference,
        "project_knowledge" => Kind::ProjectKnowledge,
        "experience" => Kind::Experience,
        "procedure" => Kind::Procedure,
        _ => return Err(Error::Invalid("memory kind")),
    };
    let source_refs: Vec<String> =
        serde_json::from_str(refs).map_err(|_| Error::Invalid("memory source refs"))?;
    let p = Provenance {
        origin,
        kind,
        source_refs,
    };
    if !p.valid() {
        return Err(Error::Invalid("memory source refs"));
    }
    Ok(p)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Put {
        scope: Scope,
        key: String,
        value: String,
        source_event_id: String,
        expected_revision: Option<u64>,
        expires_at: Option<u64>,
    },
    Delete {
        id: i64,
        expected_revision: u64,
    },
    Clear {
        scope: Scope,
    },
}
#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub id: u64,
    pub digest: String,
    pub change: Change,
    pub generation: u64,
}
/// Private, single-use approval bound to exact reviewed change and store generation.
pub struct Approved {
    review: Review,
    provenance: Provenance,
    store_id: u64,
}
#[derive(Clone, Debug, Serialize)]
pub struct Page {
    pub entries: Vec<Entry>,
    pub next_cursor: Option<i64>,
}
pub struct Store {
    db: Connection,
    pending: HashMap<u64, Review>,
    provenance: HashMap<u64, Provenance>,
    next: u64,
    generation: u64,
    store_id: u64,
}

fn database_paused(db: &Connection) -> Result<bool> {
    let paused = db.query_row("SELECT value FROM settings WHERE key='paused'", [], |r| {
        r.get::<_, i64>(0)
    })?;
    match paused {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::Invalid("corrupt memory settings")),
    }
}

static STORE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let parent = path
            .parent()
            .ok_or(Error::Invalid("private parent required"))?;
        let m = std::fs::symlink_metadata(parent)?;
        if !m.is_dir() || m.file_type().is_symlink() || m.mode() & 0o077 != 0 {
            return Err(Error::Invalid("private non-symlink parent required"));
        }
        // create_new avoids following a preexisting symlink. SQLite opens only checked regular files.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let f = std::fs::symlink_metadata(path)?;
        if !f.is_file() || f.file_type().is_symlink() || f.mode() & 0o077 != 0 || f.uid() != m.uid()
        {
            return Err(Error::Invalid("private regular memory database required"));
        }
        Self::from_connection(Connection::open(path)?)
    }
    pub fn in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }
    fn from_connection(db: Connection) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_millis(250))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON; PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;
   CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value INTEGER NOT NULL);
   INSERT OR IGNORE INTO settings VALUES('schema',1),('generation',0),('paused',0);
   CREATE TABLE IF NOT EXISTS entries(id INTEGER PRIMARY KEY,scope TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,source TEXT NOT NULL,revision INTEGER NOT NULL,created INTEGER NOT NULL,expires INTEGER,UNIQUE(scope,key));
   CREATE TABLE IF NOT EXISTS derived(entry_id INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,value TEXT NOT NULL);")?;
        let schema: i64 =
            db.query_row("SELECT value FROM settings WHERE key='schema'", [], |r| {
                r.get(0)
            })?;
        if schema == 1 {
            // Additive, transactional: existing entries become user-written notes
            // with no cited sources. A failure leaves schema 1 untouched.
            db.execute_batch(
                "BEGIN IMMEDIATE;
   ALTER TABLE entries ADD COLUMN origin TEXT NOT NULL DEFAULT 'user';
   ALTER TABLE entries ADD COLUMN kind TEXT NOT NULL DEFAULT 'note';
   ALTER TABLE entries ADD COLUMN source_refs TEXT NOT NULL DEFAULT '[]';
   UPDATE settings SET value=2 WHERE key='schema';
   COMMIT;",
            )
            .inspect_err(|_| {
                let _ = db.execute_batch("ROLLBACK;");
            })?;
        } else if schema != SCHEMA {
            return Err(Error::Invalid("unsupported memory schema"));
        }
        // Keep schema-2 entries readable by older clients and coordinators.
        // A matching revision is required so an older writer cannot leave a stale date.
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS entry_updates(
                 entry_id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                 revision INTEGER NOT NULL,
                 updated INTEGER NOT NULL
             );",
        )?;
        let generation: i64 = db.query_row(
            "SELECT value FROM settings WHERE key='generation'",
            [],
            |r| r.get(0),
        )?;
        if generation < 0 {
            return Err(Error::Invalid("corrupt memory settings"));
        }
        database_paused(&db)?;
        let store_id = loop {
            let old = STORE_ID.load(std::sync::atomic::Ordering::Relaxed);
            let new = old
                .checked_add(1)
                .ok_or(Error::Invalid("store id exhausted"))?;
            if STORE_ID
                .compare_exchange_weak(
                    old,
                    new,
                    std::sync::atomic::Ordering::Relaxed,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_ok()
            {
                break old;
            }
        };
        Ok(Self {
            db,
            pending: HashMap::new(),
            provenance: HashMap::new(),
            next: 0,
            generation: generation as u64,
            store_id,
        })
    }
    pub fn paused(&self) -> bool {
        database_paused(&self.db).unwrap_or(true)
    }
    /// Explicit user setting; invalidates outstanding reviews and derived retrievals.
    pub fn set_paused(&mut self, paused: bool) -> Result<()> {
        let generation = self
            .generation
            .checked_add(1)
            .filter(|x| *x <= i64::MAX as u64)
            .ok_or(Error::Invalid("generation exhausted"))?;
        let tx = self.db.transaction()?;
        let actual: i64 = tx.query_row(
            "SELECT value FROM settings WHERE key='generation'",
            [],
            |r| r.get(0),
        )?;
        if actual as u64 != self.generation {
            return Err(Error::Conflict);
        }
        tx.execute(
            "UPDATE settings SET value=?1 WHERE key='paused'",
            [paused as i64],
        )?;
        tx.execute(
            "UPDATE settings SET value=?1 WHERE key='generation'",
            [generation as i64],
        )?;
        tx.commit()?;
        self.generation = generation;
        self.pending.clear();
        self.provenance.clear();
        Ok(())
    }
    pub fn propose(&mut self, change: Change) -> Result<Review> {
        self.propose_with(change, Provenance::default())
    }
    /// A review whose digest also covers where the entry came from. Only a
    /// `Put` carries provenance; anything else must use the default.
    pub fn propose_with(&mut self, change: Change, provenance: Provenance) -> Result<Review> {
        if !provenance.valid()
            || (provenance != Provenance::default() && !matches!(change, Change::Put { .. }))
        {
            return Err(Error::Invalid("memory provenance"));
        }
        if matches!(change, Change::Put { .. }) && database_paused(&self.db)? {
            return Err(Error::Paused);
        }
        if self.pending.len() >= 32 {
            return Err(Error::Invalid("pending review limit"));
        }
        match &change {
            Change::Put {
                scope,
                key,
                value,
                source_event_id,
                expected_revision,
                expires_at,
            } => {
                scope.key()?;
                if !identifier(key)
                    || !identifier(source_event_id)
                    || value.is_empty()
                    || value.len() > MAX_VALUE_BYTES
                    || value.contains('\0')
                    || expected_revision.is_some_and(|r| r == 0 || r >= i64::MAX as u64)
                    || expires_at.is_some_and(|t| t > i64::MAX as u64)
                {
                    return Err(Error::Invalid("memory entry"));
                }
            }
            Change::Delete {
                id,
                expected_revision,
            } if *id <= 0 || *expected_revision == 0 || *expected_revision >= i64::MAX as u64 => {
                return Err(Error::Invalid("memory target"))
            }
            Change::Clear { scope } => {
                scope.key()?;
            }
            _ => {}
        }
        self.next = self
            .next
            .checked_add(1)
            .ok_or(Error::Invalid("review id exhausted"))?;
        // Default provenance keeps the original digest shape.
        let bytes = if provenance == Provenance::default() {
            serde_json::to_vec(&(self.next, self.generation, &change))
        } else {
            serde_json::to_vec(&(self.next, self.generation, &change, &provenance))
        }
        .map_err(|_| Error::Invalid("review encoding"))?;
        let review = Review {
            id: self.next,
            digest: format!("{:x}", Sha256::digest(bytes)),
            change,
            generation: self.generation,
        };
        self.pending.insert(review.id, review.clone());
        self.provenance.insert(review.id, provenance);
        Ok(review)
    }
    /// Caller must bind this UI action to the presented exact scope and digest.
    /// No model-facing endpoint is allowed to call this method automatically.
    pub fn approve(&mut self, id: u64, digest: &str) -> Result<Approved> {
        let r = self.pending.get(&id).ok_or(Error::StaleReview)?;
        if (matches!(r.change, Change::Put { .. }) && database_paused(&self.db)?)
            || r.digest != digest
            || r.generation != self.generation
        {
            return Err(Error::StaleReview);
        }
        Ok(Approved {
            review: self.pending.remove(&id).unwrap(),
            provenance: self.provenance.remove(&id).unwrap_or_default(),
            store_id: self.store_id,
        })
    }
    pub fn cancel(&mut self, id: u64) {
        self.pending.remove(&id);
        self.provenance.remove(&id);
    }
    pub fn commit(&mut self, approved: Approved, now: u64) -> Result<()> {
        let tx = self.db.transaction()?;
        if matches!(approved.review.change, Change::Put { .. }) && database_paused(&tx)? {
            return Err(Error::Paused);
        }
        if approved.store_id != self.store_id || approved.review.generation != self.generation {
            return Err(Error::StaleReview);
        }
        if now > i64::MAX as u64 {
            return Err(Error::Invalid("timestamp"));
        }
        let next = self
            .generation
            .checked_add(1)
            .filter(|x| *x <= i64::MAX as u64)
            .ok_or(Error::Invalid("generation exhausted"))?;
        let refs = serde_json::to_string(&approved.provenance.source_refs)
            .map_err(|_| Error::Invalid("memory source refs"))?;
        let actual: i64 = tx.query_row(
            "SELECT value FROM settings WHERE key='generation'",
            [],
            |r| r.get(0),
        )?;
        if actual as u64 != self.generation {
            return Err(Error::Conflict);
        }
        match approved.review.change {
            Change::Put {
                scope,
                key,
                value,
                source_event_id,
                expected_revision,
                expires_at,
            } => {
                if expires_at.is_some_and(|t| t <= now) {
                    return Err(Error::Invalid("expired proposal"));
                }
                let scope = scope.key()?;
                let old: Option<(i64, i64)> = tx
                    .query_row(
                        "SELECT id,revision FROM entries WHERE scope=?1 AND key=?2",
                        params![scope, key],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let (id, revision) = match (old, expected_revision) {
                    (None, None) => {
                        let count: i64 =
                            tx.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))?;
                        if count >= MAX_ENTRIES {
                            return Err(Error::Invalid("memory capacity"));
                        }
                        tx.execute("INSERT INTO entries(scope,key,value,source,revision,created,expires,origin,kind,source_refs) VALUES(?1,?2,?3,?4,1,?5,?6,?7,?8,?9)",params![scope,key,value,source_event_id,now as i64,expires_at.map(|t|t as i64),origin_str(approved.provenance.origin),kind_str(approved.provenance.kind),refs])?;
                        (tx.last_insert_rowid(), 1)
                    }
                    (Some((id, revision)), Some(expected)) if revision as u64 == expected => {
                        // A correction replaces the current value and its provenance.
                        let next_revision = revision
                            .checked_add(1)
                            .ok_or(Error::Invalid("memory revision exhausted"))?;
                        tx.execute("UPDATE entries SET value=?1,source=?2,revision=revision+1,expires=?3,origin=?4,kind=?5,source_refs=?6 WHERE id=?7",params![value,source_event_id,expires_at.map(|t|t as i64),origin_str(approved.provenance.origin),kind_str(approved.provenance.kind),refs,id])?;
                        tx.execute("DELETE FROM derived WHERE entry_id=?1", [id])?;
                        (id, next_revision)
                    }
                    _ => return Err(Error::Conflict),
                };
                tx.execute(
                    "INSERT INTO entry_updates(entry_id,revision,updated) VALUES(?1,?2,?3)
                     ON CONFLICT(entry_id) DO UPDATE SET revision=excluded.revision, updated=excluded.updated",
                    params![id, revision, now as i64],
                )?;
            }
            Change::Delete {
                id,
                expected_revision,
            } => {
                if tx.execute(
                    "DELETE FROM entries WHERE id=?1 AND revision=?2",
                    params![id, expected_revision as i64],
                )? != 1
                {
                    return Err(Error::Conflict);
                }
            }
            Change::Clear { scope } => {
                tx.execute("DELETE FROM entries WHERE scope=?1", [scope.key()?])?;
            }
        }
        tx.execute(
            "UPDATE settings SET value=?1 WHERE key='generation'",
            [next as i64],
        )?;
        tx.commit()?;
        self.generation = next;
        self.pending.clear();
        self.provenance.clear();
        Ok(())
    }
    /// Explicit management reads remain available when automatic memory use is paused.
    pub fn list(&self, scope: &Scope, now: u64, limit: usize) -> Result<Vec<Entry>> {
        self.search(scope, "", now, limit)
    }
    pub fn search(&self, scope: &Scope, query: &str, now: u64, limit: usize) -> Result<Vec<Entry>> {
        Ok(self
            .list_page(scope, query, now, limit, None, false)?
            .entries)
    }
    /// Model retrieval must use this entry point, and separately hold current context consent.
    pub fn retrieve(
        &self,
        scope: &Scope,
        query: &str,
        now: u64,
        limit: usize,
    ) -> Result<Vec<Entry>> {
        Ok(self
            .retrieve_evidenced(scope, query, now, limit)?
            .into_iter()
            .map(|(entry, _)| entry)
            .collect())
    }
    /// Model retrieval with provenance selected in the same database read as
    /// its entry revision. Recently reviewed corrections take priority over
    /// older text, even when the corrected entry was originally created first.
    /// Legacy corrections without a recorded update time use their creation time.
    pub fn retrieve_evidenced(
        &self,
        scope: &Scope,
        query: &str,
        now: u64,
        limit: usize,
    ) -> Result<Vec<(Entry, Provenance)>> {
        // The pause decision and the rows must come from the same SQLite snapshot.
        let tx = self.db.unchecked_transaction()?;
        if database_paused(&tx)? {
            return Err(Error::Paused);
        }
        if query.len() > 256
            || query.contains('\0')
            || now > i64::MAX as u64
            || limit == 0
            || limit > 100
        {
            return Err(Error::Invalid("retrieval bounds"));
        }
        let mut statement = tx.prepare(
            "SELECT e.id,e.scope,e.key,e.value,e.source,e.revision,e.created,e.expires,
                    e.origin,e.kind,e.source_refs
             FROM entries e LEFT JOIN entry_updates u
               ON u.entry_id=e.id AND u.revision=e.revision
             WHERE e.scope=?1 AND (e.expires IS NULL OR e.expires>?2)
               AND (?3='' OR instr(lower(e.key),lower(?3))>0 OR instr(lower(e.value),lower(?3))>0)
             ORDER BY COALESCE(u.updated,e.created) DESC,e.id DESC LIMIT ?4",
        )?;
        let rows = statement.query_map(
            params![scope.key()?, now as i64, query, limit as i64],
            |r| {
                Ok((
                    decode_row(r)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                ))
            },
        )?;
        rows.map(|row| {
            let (entry, origin, kind, refs) = row?;
            Ok((
                validate_entry(entry)?,
                decode_provenance(&origin, &kind, &refs)?,
            ))
        })
        .collect()
    }
    /// Exact scope, literal search, stable descending ID cursor. No hidden cross-project union.
    /// `include_expired` is only for explicit memory management, never model retrieval.
    pub fn list_page(
        &self,
        scope: &Scope,
        query: &str,
        now: u64,
        limit: usize,
        before_id: Option<i64>,
        include_expired: bool,
    ) -> Result<Page> {
        if query.len() > 256
            || query.contains('\0')
            || now > i64::MAX as u64
            || limit == 0
            || limit > 100
            || before_id.is_some_and(|id| id <= 0)
        {
            return Err(Error::Invalid("retrieval bounds"));
        }
        let key = scope.key()?;
        let mut stmt=self.db.prepare("SELECT id,scope,key,value,source,revision,created,expires FROM entries WHERE scope=?1 AND (?3=1 OR expires IS NULL OR expires>?2) AND (?4='' OR instr(lower(key),lower(?4))>0 OR instr(lower(value),lower(?4))>0) AND (?5 IS NULL OR id<?5) ORDER BY id DESC LIMIT ?6")?;
        let raw = stmt
            .query_map(
                params![
                    key,
                    now as i64,
                    include_expired as i64,
                    query,
                    before_id,
                    (limit + 1) as i64
                ],
                decode_row,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut entries = raw
            .into_iter()
            .map(validate_entry)
            .collect::<Result<Vec<_>>>()?;
        let next_cursor = if entries.len() > limit {
            entries.truncate(limit);
            entries.last().map(|e| e.id)
        } else {
            None
        };
        Ok(Page {
            entries,
            next_cursor,
        })
    }
    /// Explicit management discovery only: scope names, including expired entries.
    /// Does not grant entry access or authorize model retrieval. Works while paused.
    pub fn list_scopes(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<Scope>, Option<String>)> {
        fn decode(key: &str) -> Result<Scope> {
            let scope = if key == "global" {
                Scope::Global
            } else if let Some(id) = key.strip_prefix("project:") {
                Scope::Project(id.into())
            } else if let Some(id) = key.strip_prefix("task:") {
                Scope::Task(id.into())
            } else {
                return Err(Error::Invalid("scope cursor"));
            };
            scope.key()?;
            Ok(scope)
        }
        if limit == 0 || limit > 100 {
            return Err(Error::Invalid("scope page bounds"));
        }
        if let Some(cursor) = after {
            decode(cursor)?;
        }
        let mut stmt = self.db.prepare("SELECT DISTINCT scope FROM entries WHERE (?1 IS NULL OR scope > ?1) ORDER BY scope LIMIT ?2")?;
        let keys = stmt
            .query_map(params![after, (limit + 1) as i64], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let more = keys.len() > limit;
        let visible = &keys[..keys.len().min(limit)];
        let scopes = visible
            .iter()
            .map(|k| decode(k))
            .collect::<Result<Vec<_>>>()?;
        let next = if more { visible.last().cloned() } else { None };
        Ok((scopes, next))
    }
    /// Management lookup includes expired entries so they can still be reviewed/deleted.
    pub fn get(&self, id: i64) -> Result<Option<Entry>> {
        if id <= 0 {
            return Err(Error::Invalid("memory id"));
        }
        self.db.query_row("SELECT id,scope,key,value,source,revision,created,expires FROM entries WHERE id=?1",[id],decode_row).optional()?.map(validate_entry).transpose()
    }

    /// Read management metadata only for the exact listed entry revision.
    pub fn entry_metadata(&self, entry: &Entry) -> Result<Option<EntryMetadata>> {
        if entry.id <= 0 || entry.revision == 0 || entry.revision > i64::MAX as u64 {
            return Err(Error::Invalid("memory identity"));
        }
        let row = self
            .db
            .query_row(
                "SELECT e.origin,e.kind,e.source_refs,e.created,u.updated FROM entries e
             LEFT JOIN entry_updates u ON u.entry_id=e.id AND u.revision=e.revision
             WHERE e.id=?1 AND e.scope=?2 AND e.revision=?3",
                params![entry.id, entry.scope.key()?, entry.revision as i64],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((origin, kind, refs, created, updated)) = row else {
            return Ok(None);
        };
        let timestamp = updated.or_else(|| (entry.revision == 1).then_some(created));
        let updated_at = timestamp
            .map(u64::try_from)
            .transpose()
            .map_err(|_| Error::Invalid("memory timestamp"))?;
        Ok(Some(EntryMetadata {
            provenance: decode_provenance(&origin, &kind, &refs)?,
            updated_at,
        }))
    }
}
fn decode_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    let key: String = r.get(1)?;
    let scope = if key == "global" {
        Scope::Global
    } else if let Some(id) = key.strip_prefix("project:") {
        Scope::Project(id.into())
    } else if let Some(id) = key.strip_prefix("task:") {
        Scope::Task(id.into())
    } else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    Ok(Entry {
        id: r.get(0)?,
        scope,
        key: r.get(2)?,
        value: r.get(3)?,
        source_event_id: r.get(4)?,
        consent_status: "confirmed".into(),
        revision: r.get::<_, i64>(5)? as u64,
        created_at: r.get::<_, i64>(6)? as u64,
        expires_at: r.get::<_, Option<i64>>(7)?.map(|v| v as u64),
    })
}
fn validate_entry(e: Entry) -> Result<Entry> {
    e.scope.key()?;
    if e.id <= 0
        || e.created_at > i64::MAX as u64
        || e.expires_at.is_some_and(|t| t > i64::MAX as u64)
        || e.revision == 0
        || e.revision > i64::MAX as u64
        || !identifier(&e.key)
        || !identifier(&e.source_event_id)
        || e.value.is_empty()
        || e.value.len() > MAX_VALUE_BYTES
        || e.value.contains('\0')
    {
        return Err(Error::Invalid("corrupt memory record"));
    }
    Ok(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(scope: Scope, value: &str) -> Change {
        Change::Put {
            scope,
            key: "preference".into(),
            value: value.into(),
            source_event_id: "explicit-user-1".into(),
            expected_revision: None,
            expires_at: None,
        }
    }
    #[test]
    fn retrieval_prioritizes_reviewed_corrections_without_changing_management_cursor() {
        let mut store = Store::in_memory().unwrap();
        let scope = Scope::Project("alpha".into());
        for (key, time) in [
            ("architecture", 1),
            ("build", 2),
            ("style", 3),
            ("testing", 4),
            ("release", 5),
        ] {
            let review = store
                .propose(Change::Put {
                    scope: scope.clone(),
                    key: key.into(),
                    value: format!("old {key}"),
                    source_event_id: "user-original".into(),
                    expected_revision: None,
                    expires_at: None,
                })
                .unwrap();
            let approved = store.approve(review.id, &review.digest).unwrap();
            store.commit(approved, time).unwrap();
        }
        let original = store
            .search(&scope, "architecture", 6, 1)
            .unwrap()
            .remove(0);
        let review = store
            .propose_with(
                Change::Put {
                    scope: scope.clone(),
                    key: original.key.clone(),
                    value: "reviewed architecture correction".into(),
                    source_event_id: "review-correction".into(),
                    expected_revision: Some(original.revision),
                    expires_at: None,
                },
                suggested(&["evt:task:architecture:2:completed"]),
            )
            .unwrap();
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.commit(approved, 10).unwrap();
        let retrieved = store.retrieve_evidenced(&scope, "", 11, 4).unwrap();
        assert_eq!(retrieved.len(), 4);
        assert_eq!(retrieved[0].0.id, original.id);
        assert_eq!(retrieved[0].0.revision, 2);
        assert_eq!(retrieved[0].0.value, "reviewed architecture correction");
        assert_eq!(
            retrieved[0].1.source_refs,
            ["evt:task:architecture:2:completed"]
        );
        assert_eq!(
            store.retrieve(&scope, "", 11, 1).unwrap()[0],
            retrieved[0].0
        );
        let management = store.list_page(&scope, "", 11, 4, None, false).unwrap();
        assert!(management
            .entries
            .iter()
            .all(|entry| entry.id != original.id));
        assert!(management.next_cursor.is_some());
        assert!(store
            .retrieve(&Scope::Project("beta".into()), "", 11, 4)
            .unwrap()
            .is_empty());
        assert_eq!(
            store.retrieve(&scope, "correction", 11, 1).unwrap()[0].id,
            original.id
        );
        assert!(store.retrieve_evidenced(&scope, "", 11, 0).is_err());
        assert!(store
            .retrieve_evidenced(&scope, &"x".repeat(257), 11, 1)
            .is_err());
        store.set_paused(true).unwrap();
        assert!(matches!(
            store.retrieve_evidenced(&scope, "", 11, 4),
            Err(Error::Paused)
        ));
    }

    #[test]
    fn retrieval_uses_creation_time_for_legacy_rows_and_excludes_expired_text() {
        let mut store = Store::in_memory().unwrap();
        for (key, time, expires) in [
            ("legacy", 1, None),
            ("current", 2, None),
            ("expired", 3, Some(4)),
        ] {
            let review = store
                .propose(Change::Put {
                    scope: Scope::Global,
                    key: key.into(),
                    value: key.into(),
                    source_event_id: "review".into(),
                    expected_revision: None,
                    expires_at: expires,
                })
                .unwrap();
            let approved = store.approve(review.id, &review.digest).unwrap();
            store.commit(approved, time).unwrap();
        }
        // Old databases did not retain update times. No migration is needed.
        store.db.execute("DELETE FROM entry_updates", []).unwrap();
        let entries = store.retrieve(&Scope::Global, "", 4, 4).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.key.as_str())
                .collect::<Vec<_>>(),
            ["current", "legacy"]
        );
    }

    #[test]
    fn management_scope_discovery_is_bounded_paginated_and_paused_safe() {
        let mut s = Store::in_memory().unwrap();
        save(&mut s, put(Scope::Project("z".into()), "z"));
        save(&mut s, put(Scope::Project("a".into()), "a"));
        save(&mut s, put(Scope::Global, "g"));
        s.set_paused(true).unwrap();
        let (first, cursor) = s.list_scopes(None, 2).unwrap();
        assert_eq!(first, vec![Scope::Global, Scope::Project("a".into())]);
        assert_eq!(cursor.as_deref(), Some("project:a"));
        let (last, end) = s.list_scopes(cursor.as_deref(), 2).unwrap();
        assert_eq!(last, vec![Scope::Project("z".into())]);
        assert!(end.is_none());
        assert!(s.list_scopes(None, 0).is_err());
        assert!(s.list_scopes(None, 101).is_err());
        assert!(s.list_scopes(Some("project:"), 2).is_err());
        assert!(s.retrieve(&Scope::Global, "", 20, 1).is_err());
    }
    fn save(s: &mut Store, c: Change) {
        let p = s.propose(c).unwrap();
        let a = s.approve(p.id, &p.digest).unwrap();
        s.commit(a, 10).unwrap();
    }
    fn suggested(refs: &[&str]) -> Provenance {
        Provenance {
            origin: Origin::EvaSuggestion,
            kind: Kind::Preference,
            source_refs: refs.iter().map(|r| r.to_string()).collect(),
        }
    }
    fn private_dir() -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!(
            "eva-memory-v1-{}-{}",
            std::process::id(),
            STORE_ID.load(std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }
    #[test]
    fn schema_one_file_migrates_in_place_and_keeps_every_entry() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir();
        let path = dir.join("memory.sqlite");
        {
            // Exactly the schema-1 layout an earlier coordinator wrote.
            let db = Connection::open(&path).unwrap();
            db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value INTEGER NOT NULL);
              INSERT INTO settings VALUES('schema',1),('generation',7),('paused',0);
              CREATE TABLE entries(id INTEGER PRIMARY KEY,scope TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,source TEXT NOT NULL,revision INTEGER NOT NULL,created INTEGER NOT NULL,expires INTEGER,UNIQUE(scope,key));
              CREATE TABLE derived(entry_id INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,value TEXT NOT NULL);
              INSERT INTO entries VALUES(3,'global','tone','short replies','user-ev',2,5,NULL);").unwrap();
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let s = Store::open(&path).unwrap();
        let got = s.retrieve_evidenced(&Scope::Global, "", 10, 4).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].0.id, got[0].0.revision), (3, 2));
        assert_eq!(got[0].0.value, "short replies");
        assert_eq!(got[0].1, Provenance::default());
        let schema: i64 =
            s.db.query_row("SELECT value FROM settings WHERE key='schema'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!((schema, s.generation), (2, 7));
        drop(s);
        // Reopening a migrated store is a no-op.
        assert_eq!(
            Store::open(&path)
                .unwrap()
                .list(&Scope::Global, 10, 4)
                .unwrap()
                .len(),
            1
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn unknown_future_schema_fails_closed() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY,value INTEGER NOT NULL);
            INSERT INTO settings VALUES('schema',3),('generation',0),('paused',0);",
        )
        .unwrap();
        assert!(matches!(
            Store::from_connection(db),
            Err(Error::Invalid("unsupported memory schema"))
        ));
    }
    #[test]
    fn procedures_are_review_bound_and_preserve_existing_memory_on_reopen() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "eva-procedure-review-{}-{}",
            std::process::id(),
            STORE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("procedure.sqlite");
        let mut store = Store::open(&path).unwrap();
        let scope = Scope::Project("procedure-project".into());
        let change = put(
            scope.clone(),
            "Run the reviewed checks, inspect results, then publish",
        );
        let provenance = Provenance {
            origin: Origin::User,
            kind: Kind::Procedure,
            source_refs: vec![],
        };
        let mut comparison = Store::in_memory().unwrap();
        let note = comparison.propose(change.clone()).unwrap();
        let review = store.propose_with(change, provenance.clone()).unwrap();
        assert_ne!(
            note.digest, review.digest,
            "the reviewed kind is digest-bound"
        );
        assert!(store
            .retrieve_evidenced(&scope, "", 10, 4)
            .unwrap()
            .is_empty());
        assert!(store.approve(review.id, &note.digest).is_err());
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.commit(approved, 10).unwrap();
        save(&mut store, put(Scope::Global, "Existing note"));
        drop(store);
        let store = Store::open(&path).unwrap();
        let entries = store.retrieve_evidenced(&scope, "", 20, 4).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1, provenance);
        assert_eq!(
            store
                .entry_metadata(&entries[0].0)
                .unwrap()
                .unwrap()
                .provenance
                .kind,
            Kind::Procedure
        );
        let legacy = store.retrieve_evidenced(&Scope::Global, "", 20, 4).unwrap();
        assert_eq!(legacy[0].0.value, "Existing note");
        assert_eq!(legacy[0].1, Provenance::default());
        assert!(store
            .retrieve_evidenced(&Scope::Project("other-project".into()), "", 20, 4)
            .unwrap()
            .is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn provenance_is_reviewed_stored_and_replaced_by_a_correction() {
        let mut s = Store::in_memory().unwrap();
        let plain = s.propose(put(Scope::Global, "notify on failures")).unwrap();
        let cited = s
            .propose_with(
                put(Scope::Global, "notify on failures"),
                suggested(&["evt:task:b:3:failed"]),
            )
            .unwrap();
        assert_ne!(plain.digest, cited.digest, "the digest covers provenance");
        s.cancel(plain.id);
        let a = s.approve(cited.id, &cited.digest).unwrap();
        s.commit(a, 10).unwrap();
        let [(entry, prov)] = &s.retrieve_evidenced(&Scope::Global, "", 10, 4).unwrap()[..] else {
            panic!("one entry")
        };
        assert_eq!(prov, &suggested(&["evt:task:b:3:failed"]));
        // The user corrects it: same key, CAS on the revision, new provenance.
        let fix = Change::Put {
            scope: Scope::Global,
            key: entry.key.clone(),
            value: "only notify when done".into(),
            source_event_id: "explicit-user-2".into(),
            expected_revision: Some(entry.revision),
            expires_at: None,
        };
        save(&mut s, fix.clone());
        let [(entry2, prov2)] = &s.retrieve_evidenced(&Scope::Global, "", 10, 4).unwrap()[..]
        else {
            panic!("still one entry")
        };
        assert_eq!((entry2.id, entry2.revision), (entry.id, 2));
        assert_eq!(entry2.value, "only notify when done");
        assert_eq!(prov2, &Provenance::default());
        // A second correction against the stale revision conflicts.
        let p = s.propose(fix).unwrap();
        let a = s.approve(p.id, &p.digest).unwrap();
        assert!(matches!(s.commit(a, 11), Err(Error::Conflict)));
    }

    #[test]
    fn last_update_tracks_the_exact_revision_without_inventing_legacy_times() {
        let mut s = Store::in_memory().unwrap();
        save(&mut s, put(Scope::Global, "original"));
        let original = s.list(&Scope::Global, 10, 1).unwrap().remove(0);
        assert_eq!(
            s.entry_metadata(&original).unwrap().unwrap().updated_at,
            Some(10)
        );

        let correction = Change::Put {
            scope: Scope::Global,
            key: original.key.clone(),
            value: "corrected".into(),
            source_event_id: "explicit-correction".into(),
            expected_revision: Some(original.revision),
            expires_at: Some(60),
        };
        let review = s.propose(correction).unwrap();
        let approved = s.approve(review.id, &review.digest).unwrap();
        s.commit(approved, 20).unwrap();
        let corrected = s.get(original.id).unwrap().unwrap();
        assert_eq!(
            (
                corrected.created_at,
                corrected.revision,
                corrected.expires_at
            ),
            (10, 2, Some(60))
        );
        assert!(s.entry_metadata(&original).unwrap().is_none());
        assert_eq!(
            s.entry_metadata(&corrected).unwrap().unwrap().updated_at,
            Some(20)
        );

        // A schema-2 writer without the new metadata increments only the entry revision.
        s.db.execute("UPDATE entries SET revision=3 WHERE id=?1", [original.id])
            .unwrap();
        let legacy_corrected = s.get(original.id).unwrap().unwrap();
        assert_eq!(
            s.entry_metadata(&legacy_corrected)
                .unwrap()
                .unwrap()
                .updated_at,
            None
        );
        assert_eq!(
            s.db.execute("DELETE FROM entries WHERE id=?1", [original.id])
                .unwrap(),
            1
        );
        assert!(s.entry_metadata(&legacy_corrected).unwrap().is_none());
        assert_eq!(
            s.db.query_row("SELECT COUNT(*) FROM entry_updates", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn provenance_bounds_and_non_put_changes() {
        let mut s = Store::in_memory().unwrap();
        assert!(s
            .propose_with(put(Scope::Global, "x"), suggested(&["evt bad"]))
            .is_err());
        assert!(s
            .propose_with(
                put(Scope::Global, "x"),
                suggested(&["e"; MAX_SOURCE_REFS + 1])
            )
            .is_err());
        assert!(s
            .propose_with(
                Change::Clear {
                    scope: Scope::Global
                },
                suggested(&[])
            )
            .is_err());
        s.set_paused(true).unwrap();
        assert!(matches!(
            s.retrieve_evidenced(&Scope::Global, "", 1, 1),
            Err(Error::Paused)
        ));
    }
    #[test]
    fn proposals_are_not_memory() {
        let mut s = Store::in_memory().unwrap();
        let p = s.propose(put(Scope::Global, "quiet")).unwrap();
        assert!(s.list(&Scope::Global, 10, 10).unwrap().is_empty());
        assert!(s.approve(p.id, "different").is_err());
        let a = s.approve(p.id, &p.digest).unwrap();
        s.commit(a, 10).unwrap();
        assert_eq!(s.list(&Scope::Global, 10, 10).unwrap()[0].value, "quiet");
    }
    #[test]
    fn exact_scope_isolation() {
        let mut s = Store::in_memory().unwrap();
        save(&mut s, put(Scope::Project("a".into()), "A"));
        save(&mut s, put(Scope::Task("a".into()), "task"));
        save(&mut s, put(Scope::Global, "global"));
        assert_eq!(
            s.list(&Scope::Project("a".into()), 10, 10).unwrap().len(),
            1
        );
        assert!(s
            .list(&Scope::Project("b".into()), 10, 10)
            .unwrap()
            .is_empty());
    }
    #[test]
    fn stale_and_cross_store_approval_rejected() {
        let mut a = Store::in_memory().unwrap();
        let mut b = Store::in_memory().unwrap();
        let p = a.propose(put(Scope::Global, "x")).unwrap();
        let token = a.approve(p.id, &p.digest).unwrap();
        assert!(b.commit(token, 10).is_err());
        let p = a.propose(put(Scope::Global, "x")).unwrap();
        let token = a.approve(p.id, &p.digest).unwrap();
        a.set_paused(true).unwrap();
        a.set_paused(false).unwrap();
        assert!(a.commit(token, 10).is_err());
    }
    #[test]
    fn edits_require_matching_revision() {
        let mut s = Store::in_memory().unwrap();
        save(&mut s, put(Scope::Global, "first"));
        let p = s.propose(put(Scope::Global, "overwrite")).unwrap();
        let a = s.approve(p.id, &p.digest).unwrap();
        assert!(matches!(s.commit(a, 10), Err(Error::Conflict)));
        let mut c = put(Scope::Global, "second");
        if let Change::Put {
            expected_revision, ..
        } = &mut c
        {
            *expected_revision = Some(1)
        }
        save(&mut s, c);
        assert_eq!(s.list(&Scope::Global, 10, 10).unwrap()[0].revision, 2);
    }
    #[test]
    fn delete_clears_derived() {
        let mut s = Store::in_memory().unwrap();
        save(&mut s, put(Scope::Global, "x"));
        let e = s.list(&Scope::Global, 10, 10).unwrap().remove(0);
        s.db.execute("INSERT INTO derived VALUES(?1,'cached')", [e.id])
            .unwrap();
        save(
            &mut s,
            Change::Delete {
                id: e.id,
                expected_revision: e.revision,
            },
        );
        assert_eq!(
            s.db.query_row("SELECT COUNT(*) FROM derived", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    #[test]
    fn expired_hidden_and_pause_retrieval() {
        let mut s = Store::in_memory().unwrap();
        let mut c = put(Scope::Global, "x");
        if let Change::Put { expires_at, .. } = &mut c {
            *expires_at = Some(11)
        }
        save(&mut s, c);
        assert!(s.list(&Scope::Global, 11, 10).unwrap().is_empty());
        s.set_paused(true).unwrap();
        assert!(matches!(
            s.retrieve(&Scope::Global, "", 10, 10),
            Err(Error::Paused)
        ));
        assert_eq!(s.list(&Scope::Global, 10, 10).unwrap().len(), 1);
    }
    #[test]
    fn db_failure_never_commits() {
        let mut s = Store::in_memory().unwrap();
        let p = s.propose(put(Scope::Global, "x")).unwrap();
        let a = s.approve(p.id, &p.digest).unwrap();
        s.db.execute_batch("PRAGMA query_only=ON").unwrap();
        assert!(s.commit(a, 10).is_err());
        s.db.execute_batch("PRAGMA query_only=OFF").unwrap();
        assert!(s.list(&Scope::Global, 10, 10).unwrap().is_empty());
    }

    #[test]
    fn literal_search_is_scoped_and_bounded() {
        let mut s = Store::in_memory().unwrap();
        save(
            &mut s,
            put(Scope::Project("a".into()), "Quiet work; 用户偏好"),
        );
        assert_eq!(
            s.search(&Scope::Project("a".into()), "quiet", 10, 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            s.search(&Scope::Project("a".into()), "用户", 10, 10)
                .unwrap()
                .len(),
            1
        );
        assert!(s
            .search(&Scope::Global, "quiet", 10, 10)
            .unwrap()
            .is_empty());
        assert!(s
            .search(&Scope::Project("a".into()), "%", 10, 10)
            .unwrap()
            .is_empty());
        assert!(s.search(&Scope::Global, &"x".repeat(257), 10, 10).is_err());
    }
    #[test]
    fn persistent_reopen_and_cross_connection_conflicts() {
        use std::os::unix::fs::DirBuilderExt;
        let id = STORE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("eva-memory-test-{}-{id}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        let file = path.join("memory.sqlite");
        let mut first = Store::open(&file).unwrap();
        let mut stale = Store::open(&file).unwrap();
        save(&mut first, put(Scope::Global, "durable"));
        assert!(matches!(stale.set_paused(true), Err(Error::Conflict)));
        drop(first);
        drop(stale);
        let mut next = Store::open(&file).unwrap();
        assert_eq!(
            next.list(&Scope::Global, 10, 10).unwrap()[0].value,
            "durable"
        );
        let scope = Scope::Global;
        let mut observer = Store::open(&file).unwrap();
        let prepared = observer.propose(put(scope.clone(), "prepared")).unwrap();
        let approved = observer.approve(prepared.id, &prepared.digest).unwrap();
        let review = observer.propose(put(scope.clone(), "pending")).unwrap();
        assert_eq!(observer.retrieve(&scope, "", 10, 10).unwrap().len(), 1);

        next.set_paused(true).unwrap();
        assert!(matches!(
            observer.retrieve(&scope, "", 10, 10),
            Err(Error::Paused)
        ));
        assert!(observer.paused());
        assert_eq!(observer.list(&scope, 10, 10).unwrap()[0].value, "durable");
        assert!(matches!(
            observer.propose(put(scope.clone(), "while paused")),
            Err(Error::Paused)
        ));
        assert!(matches!(
            observer.approve(review.id, &review.digest),
            Err(Error::StaleReview)
        ));
        assert!(matches!(observer.commit(approved, 10), Err(Error::Paused)));
        assert!(Store::open(&file).unwrap().paused());

        next.set_paused(false).unwrap();
        assert!(!observer.paused());
        assert_eq!(
            observer.retrieve(&scope, "", 10, 10).unwrap()[0].value,
            "durable"
        );
        drop(next);
        drop(observer);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn paging_includes_all_records_and_expired_management() {
        let mut s = Store::in_memory().unwrap();
        for i in 0..7 {
            let mut c = put(Scope::Global, "entry");
            if let Change::Put {
                key, expires_at, ..
            } = &mut c
            {
                *key = format!("item{i}");
                *expires_at = Some(11)
            }
            save(&mut s, c);
        }
        assert!(s.list(&Scope::Global, 12, 100).unwrap().is_empty());
        let mut ids = vec![];
        let mut cursor = None;
        loop {
            let page = s
                .list_page(&Scope::Global, "", 12, 2, cursor, true)
                .unwrap();
            ids.extend(page.entries.into_iter().map(|e| e.id));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(ids.len(), 7);
        assert!(ids.windows(2).all(|w| w[0] > w[1]));
        s.set_paused(true).unwrap();
        let e = s.get(ids[0]).unwrap().unwrap();
        save(
            &mut s,
            Change::Delete {
                id: e.id,
                expected_revision: e.revision,
            },
        );
        assert!(s.get(e.id).unwrap().is_none());
        assert!(s.propose(put(Scope::Global, "new")).is_err());
    }
    #[test]
    fn protocol_style_opaque_ids_are_preserved() {
        let mut s = Store::in_memory().unwrap();
        let scope = Scope::Task("ember:session-1:block-2".into());
        save(&mut s, put(scope.clone(), "task fact"));
        assert_eq!(s.list(&scope, 10, 1).unwrap().len(), 1);
        assert!(s
            .list(&Scope::Project("ember:session-1:block-2".into()), 10, 1)
            .unwrap()
            .is_empty());
    }
}
