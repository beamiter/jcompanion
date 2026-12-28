//! Local explicitly reviewed memory. No file scanning, automatic import or network.
//! The host must call `approve` only from its real review UI, never model output.
pub mod index;
use memchr::memmem::Finder;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::Path};

pub const MAX_VALUE_BYTES: usize = 8192;
pub const MAX_ENTRIES: i64 = 4096;
pub const MAX_SOURCE_REFS: usize = 8;
pub const SCHEMA: i64 = 2;
const MAX_LITERAL_BYTES: usize = 256;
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
    fn validate(&self) -> Result<()> {
        match self {
            Self::Global => Ok(()),
            Self::Project(id) | Self::Task(id) if identifier(id) => Ok(()),
            _ => Err(Error::Invalid("scope")),
        }
    }
    fn key(&self) -> Result<String> {
        self.validate()?;
        Ok(match self {
            Self::Global => "global".into(),
            Self::Project(id) => format!("project:{id}"),
            Self::Task(id) => format!("task:{id}"),
        })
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
    pub confidence: Option<Confidence>,
}

/// One local candidate with the two components of its relevance score.
/// The coordinator needs the full entry for sizing. Keep its text and
/// provenance local when presenting a preview to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplainedEntry {
    pub entry: Entry,
    pub metadata: EntryMetadata,
    pub term_hits: usize,
    pub phrase_hits: usize,
}

/// An explicit user assessment of this exact entry revision.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Confidence {
    pub permille: u16,
    pub assessed_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half_life_ms: Option<u64>,
}
impl Confidence {
    /// Halve the retrieval weight for each complete, explicitly chosen interval.
    /// A future assessment has zero elapsed age after a wall-clock correction.
    pub fn effective_permille(&self, now: u64) -> u16 {
        let periods = self
            .half_life_ms
            .and_then(|half_life| now.saturating_sub(self.assessed_at).checked_div(half_life))
            .unwrap_or(0)
            .min(16) as u32;
        self.permille.checked_shr(periods).unwrap_or(0)
    }
}

fn decode_confidence(
    permille: Option<i64>,
    assessed: Option<i64>,
    half_life: Option<i64>,
) -> Result<Option<Confidence>> {
    match (permille, assessed, half_life) {
        (None, None, None) => Ok(None),
        (Some(value @ 0..=1000), Some(assessed), half_life)
            if assessed >= 0 && half_life.is_none_or(|value| value > 0) =>
        {
            Ok(Some(Confidence {
                permille: value as u16,
                assessed_at: assessed as u64,
                half_life_ms: half_life.map(|value| value as u64),
            }))
        }
        _ => Err(Error::Invalid("memory confidence")),
    }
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

    fn read(&mut self, origin: &str, kind: &str, refs: &str) -> Result<()> {
        self.origin = match origin {
            "user" => Origin::User,
            "eva_suggestion" => Origin::EvaSuggestion,
            _ => return Err(Error::Invalid("memory origin")),
        };
        self.kind = match kind {
            "note" => Kind::Note,
            "preference" => Kind::Preference,
            "project_knowledge" => Kind::ProjectKnowledge,
            "experience" => Kind::Experience,
            "procedure" => Kind::Procedure,
            _ => return Err(Error::Invalid("memory kind")),
        };
        // Reuse the vector and its strings while scanning discarded records.
        // Keep from_str's rejection of trailing JSON and invalid identifiers.
        if refs == "[]" {
            self.source_refs.clear();
        } else {
            let mut decoder = serde_json::Deserializer::from_str(refs);
            Vec::<String>::deserialize_in_place(&mut decoder, &mut self.source_refs)
                .and_then(|()| decoder.end())
                .map_err(|_| Error::Invalid("memory source refs"))?;
            if !self.valid() {
                return Err(Error::Invalid("memory source refs"));
            }
        }
        Ok(())
    }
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
    SetConfidence {
        id: i64,
        expected_revision: u64,
        confidence_permille: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        half_life_ms: Option<u64>,
    },
    SetExpiry {
        id: i64,
        expected_revision: u64,
        /// Unix milliseconds. Removing a deadline requires an explicit null.
        #[serde(deserialize_with = "Option::deserialize")]
        expires_at: Option<u64>,
    },
    Rename {
        id: i64,
        expected_revision: u64,
        new_key: String,
    },
    SetKind {
        id: i64,
        expected_revision: u64,
        expected_kind: Kind,
        new_kind: Kind,
    },
    Clear {
        scope: Scope,
    },
}
impl Change {
    fn allowed_while_paused(&self) -> bool {
        matches!(self, Self::Delete { .. } | Self::Clear { .. })
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub id: u64,
    pub digest: String,
    pub change: Change,
    pub generation: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<Entry>,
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
    let paused = db
        .prepare_cached("SELECT value FROM settings WHERE key='paused'")?
        .query_row([], |r| r.get::<_, i64>(0))?;
    match paused {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::Invalid("corrupt memory settings")),
    }
}

// Only a new database may default to unpaused. Never replace a missing
// pause setting with zero when opening an existing store.
fn existing_settings(db: &Connection) -> Result<Option<(i64, i64)>> {
    let empty: bool = db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)",
        [],
        |row| row.get(0),
    )?;
    if empty {
        return Ok(None);
    }
    let setting = |key: &str| {
        db.query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
            row.get::<_, i64>(0)
        })
    };
    let schema = setting("schema")?;
    if !matches!(schema, 1 | SCHEMA) {
        return Err(Error::Invalid("unsupported memory schema"));
    }
    let generation = setting("generation")?;
    if generation < 0 {
        return Err(Error::Invalid("corrupt memory settings"));
    }
    database_paused(db)?;
    Ok(Some((schema, generation)))
}

fn check_rename(db: &Connection, entry: &Entry, new_key: &str) -> Result<()> {
    if entry.key == new_key {
        return Err(Error::Invalid("unchanged memory key"));
    }
    let taken: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM entries WHERE scope=?1 AND key=?2)",
        params![entry.scope.key()?, new_key],
        |row| row.get(0),
    )?;
    if taken {
        return Err(Error::Conflict);
    }
    Ok(())
}

// Install only the metadata selected for this revision. Old writers may
// leave stale sidecars behind, so never promote them by entry ID alone.
fn write_revision_metadata(
    db: &Connection,
    id: i64,
    revision: i64,
    updated: Option<i64>,
    confidence: Option<Confidence>,
) -> Result<()> {
    if let Some(updated) = updated {
        db.execute(
            "INSERT INTO entry_updates(entry_id,revision,updated) VALUES(?1,?2,?3)
             ON CONFLICT(entry_id) DO UPDATE SET revision=excluded.revision, updated=excluded.updated",
            params![id, revision, updated],
        )?;
    } else {
        db.execute("DELETE FROM entry_updates WHERE entry_id=?1", [id])?;
    }
    db.execute("DELETE FROM entry_confidence WHERE entry_id=?1", [id])?;
    db.execute("DELETE FROM entry_confidence_decay WHERE entry_id=?1", [id])?;
    if let Some(confidence) = confidence {
        db.execute(
            "INSERT INTO entry_confidence(entry_id,revision,permille,assessed) VALUES(?1,?2,?3,?4)",
            params![
                id,
                revision,
                confidence.permille,
                confidence.assessed_at as i64
            ],
        )?;
        if let Some(half_life) = confidence.half_life_ms {
            db.execute(
                "INSERT INTO entry_confidence_decay(entry_id,revision,half_life_ms) VALUES(?1,?2,?3)",
                params![id, revision, half_life as i64],
            )?;
        }
    }
    Ok(())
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
    fn from_connection(mut db: Connection) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_millis(250))?;
        // Only direct queries can invoke this connection-local predicate.
        db.create_scalar_function(
            "memory_literal",
            2,
            FunctionFlags::SQLITE_UTF8
                | FunctionFlags::SQLITE_DETERMINISTIC
                | FunctionFlags::SQLITE_DIRECTONLY,
            memory_literal,
        )?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON; PRAGMA synchronous=FULL;",
        )?;
        // A WAL conversion must happen outside the migration transaction.
        // Check the version before changing a persistent mode, and never
        // start migrating if another reader prevents conversion.
        let mode: String = db.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        if mode != "delete" && mode != "memory" {
            existing_settings(&db)?;
            let mode: String = db.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
            if mode != "delete" {
                return Err(Error::Invalid("memory journal mode"));
            }
        }
        // Serialize first open and upgrades. Recheck inside the write lock.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (schema, generation) = if let Some(settings) = existing_settings(&tx)? {
            settings
        } else {
            tx.execute_batch(
                "CREATE TABLE settings(key TEXT PRIMARY KEY,value INTEGER NOT NULL);
                 INSERT INTO settings VALUES('schema',1),('generation',0),('paused',0);
                 CREATE TABLE entries(id INTEGER PRIMARY KEY,scope TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,source TEXT NOT NULL,revision INTEGER NOT NULL,created INTEGER NOT NULL,expires INTEGER,UNIQUE(scope,key));",
            )?;
            (1, 0)
        };
        if schema == 1 {
            // Keep the version bump, indexes and sidecars in one transaction.
            tx.execute_batch(
                "ALTER TABLE entries ADD COLUMN origin TEXT NOT NULL DEFAULT 'user';
                 ALTER TABLE entries ADD COLUMN kind TEXT NOT NULL DEFAULT 'note';
                 ALTER TABLE entries ADD COLUMN source_refs TEXT NOT NULL DEFAULT '[]';
                 UPDATE settings SET value=2 WHERE key='schema';",
            )?;
        }
        // A management page can seek directly into one scope in ID order.
        // The unique (scope, key) index would require sorting the matches.
        // For deadline pages the implicit rowid suffix is the ID tie-breaker.
        // Omit permanent entries and keep bodies out of both indexes.
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS entries_scope_id ON entries(scope,id);
             CREATE INDEX IF NOT EXISTS entries_scope_expiry
                 ON entries(scope,expires) WHERE expires IS NOT NULL;",
        )?;
        // Keep schema-2 entries readable by older clients and coordinators.
        // A matching revision is required so an older writer cannot leave a stale date.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS derived(
                 entry_id INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS entry_updates(
                 entry_id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                 revision INTEGER NOT NULL,
                 updated INTEGER NOT NULL
             );",
        )?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS entry_confidence_decay(
            entry_id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
            revision INTEGER NOT NULL, half_life_ms INTEGER NOT NULL CHECK(half_life_ms>0)
        );",
        )?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS entry_confidence(
                 entry_id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                 revision INTEGER NOT NULL,
                 permille INTEGER NOT NULL CHECK(permille BETWEEN 0 AND 1000),
                 assessed INTEGER NOT NULL CHECK(assessed>=0)
             );",
        )?;
        tx.commit()?;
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
        if tx.execute(
            "UPDATE settings SET value=?1 WHERE key='paused' AND value IN (0,1)",
            [paused as i64],
        )? != 1
        {
            return Err(Error::Invalid("corrupt memory settings"));
        }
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
        if !change.allowed_while_paused() && database_paused(&self.db)? {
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
            Change::SetConfidence {
                id,
                expected_revision,
                confidence_permille,
                half_life_ms,
            } if *id <= 0
                || *expected_revision == 0
                || *expected_revision >= i64::MAX as u64
                || confidence_permille.is_some_and(|value| value > 1000)
                || half_life_ms.is_some_and(|value| value == 0 || value > i64::MAX as u64)
                || (half_life_ms.is_some() && confidence_permille.is_none()) =>
            {
                return Err(Error::Invalid("memory confidence target"));
            }
            Change::SetExpiry {
                id,
                expected_revision,
                expires_at,
            } if *id <= 0
                || *expected_revision == 0
                || *expected_revision >= i64::MAX as u64
                || expires_at.is_some_and(|t| t == 0 || t > i64::MAX as u64) =>
            {
                return Err(Error::Invalid("memory expiry target"));
            }
            Change::Rename {
                id,
                expected_revision,
                new_key,
            } if *id <= 0
                || *expected_revision == 0
                || *expected_revision >= i64::MAX as u64
                || !identifier(new_key) =>
            {
                return Err(Error::Invalid("memory rename target"));
            }
            Change::SetKind {
                id,
                expected_revision,
                ..
            } if *id <= 0 || *expected_revision == 0 || *expected_revision >= i64::MAX as u64 => {
                return Err(Error::Invalid("memory kind target"));
            }
            Change::Clear { scope } => {
                scope.key()?;
            }
            _ => {}
        }
        let target = match &change {
            Change::SetConfidence {
                id,
                expected_revision,
                ..
            }
            | Change::SetExpiry {
                id,
                expected_revision,
                ..
            }
            | Change::Rename {
                id,
                expected_revision,
                ..
            }
            | Change::SetKind {
                id,
                expected_revision,
                ..
            } => {
                let entry = self.get(*id)?.ok_or(Error::Conflict)?;
                if entry.revision != *expected_revision {
                    return Err(Error::Conflict);
                }
                if matches!(&change, Change::SetExpiry { expires_at, .. } if *expires_at == entry.expires_at)
                {
                    return Err(Error::Invalid("unchanged memory expiry"));
                }
                if let Change::Rename { new_key, .. } = &change {
                    check_rename(&self.db, &entry, new_key)?;
                }
                if let Change::SetKind {
                    expected_kind,
                    new_kind,
                    ..
                } = &change
                {
                    let metadata = self.entry_metadata(&entry)?.ok_or(Error::Conflict)?;
                    if metadata.provenance.kind != *expected_kind {
                        return Err(Error::Conflict);
                    }
                    if expected_kind == new_kind {
                        return Err(Error::Invalid("unchanged memory kind"));
                    }
                }
                Some(entry)
            }
            _ => None,
        };
        self.next = self
            .next
            .checked_add(1)
            .ok_or(Error::Invalid("review id exhausted"))?;
        // Default provenance keeps the original digest shape.
        let bytes = if target.is_some() {
            let tag = match change {
                Change::SetExpiry { .. } => "expiry_target",
                Change::Rename { .. } => "rename_target",
                Change::SetKind { .. } => "kind_target",
                _ => "confidence_target",
            };
            serde_json::to_vec(&(self.next, self.generation, &change, tag, &target))
        } else if provenance == Provenance::default() {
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
            target,
        };
        self.pending.insert(review.id, review.clone());
        self.provenance.insert(review.id, provenance);
        Ok(review)
    }
    /// Caller must bind this UI action to the presented exact scope and digest.
    /// No model-facing endpoint is allowed to call this method automatically.
    pub fn approve(&mut self, id: u64, digest: &str) -> Result<Approved> {
        let r = self.pending.get(&id).ok_or(Error::StaleReview)?;
        if (!r.change.allowed_while_paused() && database_paused(&self.db)?)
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
    // The original entry was compared inside this transaction. Retain only
    // the assessment bound to its current revision when editing key, kind or expiry.
    fn edit_metadata(
        tx: &rusqlite::Transaction<'_>,
        target: Option<&Entry>,
        now: u64,
        update: impl FnOnce(&Entry) -> Result<usize>,
    ) -> Result<()> {
        let target = target.ok_or(Error::StaleReview)?;
        let metadata = Self::entry_metadata_at(tx, target)?.ok_or(Error::Conflict)?;
        if update(target)? != 1 {
            return Err(Error::Conflict);
        }
        tx.execute("DELETE FROM derived WHERE entry_id=?1", [target.id])?;
        write_revision_metadata(
            tx,
            target.id,
            target.revision as i64 + 1,
            Some(now as i64),
            metadata.confidence,
        )
    }

    pub fn commit(&mut self, approved: Approved, now: u64) -> Result<()> {
        let tx = self.db.transaction()?;
        if !approved.review.change.allowed_while_paused() && database_paused(&tx)? {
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
        if let Some(expected) = &approved.review.target {
            let current = tx.query_row("SELECT id,scope,key,value,source,revision,created,expires FROM entries WHERE id=?1",
                                       [expected.id], decode_row).optional()?;
            if current.as_ref() != Some(expected) {
                return Err(Error::Conflict);
            }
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
                write_revision_metadata(&tx, id, revision, Some(now as i64), None)?;
            }
            Change::SetExpiry { expires_at, .. } => {
                if expires_at.is_some_and(|t| t <= now) {
                    return Err(Error::Invalid("expired proposal"));
                }
                Self::edit_metadata(&tx, approved.review.target.as_ref(), now, |target| {
                    Ok(tx.execute(
                        "UPDATE entries SET expires=?1,revision=revision+1 WHERE id=?2 AND revision=?3",
                        params![expires_at.map(|at| at as i64), target.id, target.revision as i64],
                    )?)
                })?;
            }
            Change::Rename { new_key, .. } => {
                Self::edit_metadata(&tx, approved.review.target.as_ref(), now, |target| {
                    // Another writer may have occupied the key after review.
                    check_rename(&tx, target, &new_key)?;
                    Ok(tx.execute(
                        "UPDATE entries SET key=?1,revision=revision+1 WHERE id=?2 AND revision=?3",
                        params![new_key, target.id, target.revision as i64],
                    )?)
                })?;
            }
            Change::SetKind {
                expected_kind,
                new_kind,
                ..
            } => {
                Self::edit_metadata(&tx, approved.review.target.as_ref(), now, |target| {
                    // Kind is stored separately from the reviewed Entry.
                    Ok(tx.execute(
                        "UPDATE entries SET kind=?1,revision=revision+1 WHERE id=?2 AND revision=?3 AND kind=?4",
                        params![kind_str(new_kind), target.id, target.revision as i64, kind_str(expected_kind)],
                    )?)
                })?;
            }
            Change::SetConfidence {
                id,
                expected_revision,
                confidence_permille,
                half_life_ms,
            } => {
                let updated: Option<i64> = tx.query_row(
                    "SELECT COALESCE(u.updated,CASE WHEN e.revision=1 THEN e.created END)
                     FROM entries e LEFT JOIN entry_updates u ON u.entry_id=e.id AND u.revision=e.revision
                     WHERE e.id=?1 AND e.revision=?2",
                    params![id, expected_revision as i64], |row| row.get(0),
                ).optional()?.flatten();
                if tx.execute(
                    "UPDATE entries SET revision=revision+1 WHERE id=?1 AND revision=?2",
                    params![id, expected_revision as i64],
                )? != 1
                {
                    return Err(Error::Conflict);
                }
                tx.execute("DELETE FROM derived WHERE entry_id=?1", [id])?;
                let confidence = confidence_permille.map(|permille| Confidence {
                    permille,
                    assessed_at: now,
                    half_life_ms,
                });
                write_revision_metadata(
                    &tx,
                    id,
                    expected_revision as i64 + 1,
                    updated,
                    confidence,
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
        Ok(self
            .retrieve_assessed(scope, query, now, limit)?
            .into_iter()
            .map(|(entry, metadata)| (entry, metadata.provenance))
            .collect())
    }

    /// Confidence and provenance share the value's revision and SQLite snapshot.
    /// Unknown confidence has neutral retrieval weight 500; equal weights keep
    /// the established reviewed-body recency and stable ID ordering.
    pub fn retrieve_assessed(
        &self,
        scope: &Scope,
        query: &str,
        now: u64,
        limit: usize,
    ) -> Result<Vec<(Entry, EntryMetadata)>> {
        self.retrieve_assessed_rows(scope, query, now, limit, None)
            .map(Ranked::entries)
    }

    /// Select question-relevant memories from one bounded scope snapshot.
    /// Matching terms and phrases take priority, then confidence and reviewed-body recency.
    /// A question with no matching terms retains the established retrieval order.
    pub fn retrieve_relevant_assessed(
        &self,
        scope: &Scope,
        question: &str,
        now: u64,
        limit: usize,
    ) -> Result<Vec<(Entry, EntryMetadata)>> {
        self.question_rows(scope, question, now, limit)
            .map(Ranked::entries)
    }

    /// Return the same selection as `retrieve_relevant_assessed` with the
    /// term and phrase counts from that scan. Fallback rows have zero hits.
    pub fn explain_relevant(
        &self,
        scope: &Scope,
        question: &str,
        now: u64,
        limit: usize,
    ) -> Result<Vec<ExplainedEntry>> {
        let rows = self.question_rows::<(Entry, EntryMetadata)>(scope, question, now, limit)?;
        Ok(rows
            .into_iter()
            .map(|row| ExplainedEntry {
                entry: row.item.0,
                metadata: row.item.1,
                term_hits: row.term_hits,
                phrase_hits: row.phrase_hits,
            })
            .collect())
    }

    fn question_rows<T: RecallRow>(
        &self,
        scope: &Scope,
        question: &str,
        now: u64,
        limit: usize,
    ) -> Result<Vec<Ranked<T>>> {
        if question.len() > MAX_VALUE_BYTES
            || question.contains('\0')
            || now > i64::MAX as u64
            || limit == 0
            || limit > 100
        {
            return Err(Error::Invalid("retrieval bounds"));
        }
        let terms = question_terms(question);
        self.retrieve_assessed_rows(scope, question, now, limit, Some(&terms))
    }

    fn retrieve_assessed_rows<T: RecallRow>(
        &self,
        scope: &Scope,
        query: &str,
        now: u64,
        limit: usize,
        terms: Option<&[String]>,
    ) -> Result<Vec<Ranked<T>>> {
        // The pause decision and the rows must come from the same SQLite snapshot.
        let tx = self.db.unchecked_transaction()?;
        if database_paused(&tx)? {
            return Err(Error::Paused);
        }
        let query_bound = if terms.is_some() {
            MAX_VALUE_BYTES
        } else {
            MAX_LITERAL_BYTES
        };
        if query.len() > query_bound
            || query.contains('\0')
            || now > i64::MAX as u64
            || limit == 0
            || limit > 100
        {
            return Err(Error::Invalid("retrieval bounds"));
        }
        const BODY: &str = "e.id,e.scope,e.key,e.value,e.source,e.revision,e.created,e.expires,
                            e.origin,e.kind,e.source_refs";
        const ASSESSMENT: &str = "u.updated,c.permille,c.assessed,d.half_life_ms,
                    CASE WHEN c.permille IS NULL THEN 500
                      WHEN d.half_life_ms IS NULL OR ?2<=c.assessed THEN c.permille
                      ELSE c.permille >> MIN(16,(?2-c.assessed)/d.half_life_ms) END AS weight,
                    COALESCE(u.updated,e.created) AS recency
             FROM entries e LEFT JOIN entry_updates u
               ON u.entry_id=e.id AND u.revision=e.revision
             LEFT JOIN entry_confidence c ON c.entry_id=e.id AND c.revision=e.revision
             LEFT JOIN entry_confidence_decay d ON d.entry_id=e.id AND d.revision=e.revision
             WHERE e.scope=?1 AND (e.expires IS NULL OR e.expires>?2)";
        let scope_key = scope.key()?;
        let mut statement;
        let mut rows = if terms.is_some_and(|terms| !terms.is_empty()) {
            // Score every question candidate, streaming directly from the scope index.
            statement = tx.prepare_cached(&format!("SELECT {BODY}, {ASSESSMENT} LIMIT ?3"))?;
            statement.query(params![scope_key, now as i64, MAX_ENTRIES])?
        } else {
            // Sort only IDs and small revision-bound metadata. Load the selected
            // bodies by primary key in the same statement and SQLite snapshot.
            statement = tx.prepare_cached(&format!(
                "SELECT {BODY}, r.updated,r.permille,r.assessed,r.half_life_ms,r.weight,r.recency
                 FROM (SELECT e.id, {ASSESSMENT}
                       AND (?3='' OR instr(lower(e.key),lower(?3))>0 OR memory_literal(CAST(e.value AS TEXT),?3))
                       ORDER BY weight DESC,recency DESC,e.id DESC LIMIT ?4) r
                 JOIN entries e ON e.id=r.id
                 ORDER BY r.weight DESC,r.recency DESC,r.id DESC"
            ))?;
            let literal_query = if terms.is_some() { "" } else { query };
            statement.query(params![scope_key, now as i64, literal_query, limit as i64])?
        };
        let phrases = terms.map_or_else(Vec::new, |terms| question_phrases(query, terms));
        // One buffer for the entire scan, only if the query has non-CJK words.
        let mut scratch = terms.and_then(FoldedFields::for_terms);
        let terms = terms.map(prepare_terms);
        let mut matched = false;
        let mut ranked: Vec<Ranked<T>> = Vec::with_capacity(limit);
        let mut provenance = Provenance::default();
        while let Some(row) = rows.next()? {
            // Score borrowed SQLite text. Even discarded rows must pass
            // every existing record and metadata check before moving on.
            if row_text(row, 1)? != scope_key {
                return Err(Error::Invalid("scope"));
            }
            let entry = EntryFields::read(row)?;
            entry.validate()?;
            let timestamp = row
                .get::<_, Option<i64>>(11)?
                .or_else(|| (entry.revision == 1).then_some(entry.created_at as i64));
            provenance.read(row_text(row, 8)?, row_text(row, 9)?, row_text(row, 10)?)?;
            let updated_at = timestamp
                .map(u64::try_from)
                .transpose()
                .map_err(|_| Error::Invalid("memory timestamp"))?;
            let confidence = decode_confidence(row.get(12)?, row.get(13)?, row.get(14)?)?;
            let (term_hits, phrase_hits) = terms.as_deref().map_or((0, 0), |terms| {
                memory_relevance(terms, &phrases, entry.key, entry.value, scratch.as_mut())
            });
            let score = term_hits + phrase_hits;
            if matched && score == 0 {
                continue;
            }
            if !matched && score > 0 {
                // Once any memory matches, discard all unrelated fallback rows.
                ranked.clear();
                matched = true;
            }
            let weight: i64 = row.get(15)?;
            let recency: i64 = row.get(16)?;
            let rank = (score, weight, recency, entry.id);
            let at = ranked.partition_point(|previous| previous.rank > rank);
            if at < limit {
                let evicted =
                    (ranked.len() == limit).then(|| ranked.pop().expect("positive limit").item);
                let item = T::select(
                    entry,
                    scope,
                    &mut provenance,
                    updated_at,
                    confidence,
                    evicted,
                );
                ranked.insert(
                    at,
                    Ranked {
                        rank,
                        item,
                        term_hits,
                        phrase_hits,
                    },
                );
            }
        }
        Ok(ranked)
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
        if query.len() > MAX_LITERAL_BYTES
            || query.contains('\0')
            || now > i64::MAX as u64
            || limit == 0
            || limit > 100
            || before_id.is_some_and(|id| id <= 0)
        {
            return Err(Error::Invalid("retrieval bounds"));
        }
        let key = scope.key()?;
        // A positive exclusive cursor has an exact inclusive predecessor.
        // Keep the index range usable even on the first page, including MAX.
        let upper_id = before_id.map_or(i64::MAX, |id| id - 1);
        // The gateway advances one row per request. Reuse the statement,
        // rebinding every parameter (including scope and cursor) each time.
        let mut stmt = self.db.prepare_cached(
            "SELECT id,scope,key,value,source,revision,created,expires FROM entries
             WHERE scope=?1 AND id<=?5 AND (?3=1 OR expires IS NULL OR expires>?2)
               AND (?4='' OR instr(lower(key),lower(?4))>0 OR memory_literal(CAST(value AS TEXT),?4))
             ORDER BY id DESC LIMIT ?6",
        )?;
        let raw = stmt
            .query_map(
                params![
                    key,
                    now as i64,
                    include_expired as i64,
                    query,
                    upper_id,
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
            scope.validate()?;
            Ok(scope)
        }
        if limit == 0 || limit > 100 {
            return Err(Error::Invalid("scope page bounds"));
        }
        // Keep the continuation query an index range. An optional-cursor
        // OR in the WHERE clause forces a scan from the first scope each time.
        let mut stmt;
        let mut rows = if let Some(cursor) = after {
            decode(cursor)?;
            stmt = self.db.prepare_cached(
                "SELECT DISTINCT scope FROM entries WHERE scope > ?1 ORDER BY scope LIMIT ?2",
            )?;
            stmt.query(params![cursor, (limit + 1) as i64])?
        } else {
            stmt = self
                .db
                .prepare_cached("SELECT DISTINCT scope FROM entries ORDER BY scope LIMIT ?1")?;
            stmt.query([(limit + 1) as i64])?
        };
        let mut scopes = Vec::with_capacity(limit);
        while let Some(row) = rows.next()? {
            let key = row_text(row, 0)?;
            if scopes.len() == limit {
                let next = scopes.last().map(Scope::key).transpose()?;
                return Ok((scopes, next));
            }
            scopes.push(decode(key)?);
        }
        Ok((scopes, None))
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
        Self::entry_metadata_at(&self.db, entry)
    }

    fn entry_metadata_at(db: &Connection, entry: &Entry) -> Result<Option<EntryMetadata>> {
        if entry.id <= 0
            || entry.revision == 0
            || entry.revision > i64::MAX as u64
            || entry.created_at > i64::MAX as u64
            || entry.expires_at.is_some_and(|t| t > i64::MAX as u64)
        {
            return Err(Error::Invalid("memory identity"));
        }
        // Deleting the newest row can free its ID for a new revision 1.
        // Match all persisted entry fields in the statement reading its metadata.
        let mut statement = db.prepare_cached(
            "SELECT e.origin,e.kind,e.source_refs,e.created,u.updated,c.permille,c.assessed,d.half_life_ms FROM entries e
             LEFT JOIN entry_updates u ON u.entry_id=e.id AND u.revision=e.revision
             LEFT JOIN entry_confidence c ON c.entry_id=e.id AND c.revision=e.revision
             LEFT JOIN entry_confidence_decay d ON d.entry_id=e.id AND d.revision=e.revision
             WHERE e.id=?1 AND e.scope=?2 AND e.revision=?3
               AND e.key=?4 AND e.source=?5 AND e.created=?6 AND e.expires IS ?7 AND e.value=?8",
        )?;
        let row = statement
            .query_row(
                params![
                    entry.id,
                    entry.scope.key()?,
                    entry.revision as i64,
                    entry.key,
                    entry.source_event_id,
                    entry.created_at as i64,
                    entry.expires_at.map(|t| t as i64),
                    entry.value
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((origin, kind, refs, created, updated, confidence, assessed, half_life)) = row
        else {
            return Ok(None);
        };
        let timestamp = updated.or_else(|| (entry.revision == 1).then_some(created));
        let updated_at = timestamp
            .map(u64::try_from)
            .transpose()
            .map_err(|_| Error::Invalid("memory timestamp"))?;
        let mut provenance = Provenance::default();
        provenance.read(&origin, &kind, &refs)?;
        Ok(Some(EntryMetadata {
            provenance,
            updated_at,
            confidence: decode_confidence(confidence, assessed, half_life)?,
        }))
    }
}

// SQLite's built-in lower() folds only ASCII. A valid UTF-8 query cannot
// start on a continuation byte, so a byte search has the same hit set as
// instr(lower(value), lower(query)). Leave decoding to the selected rows,
// including the lookahead row used to decide if another page exists.
fn memory_literal(ctx: &Context<'_>) -> rusqlite::Result<bool> {
    // SQLite scopes auxiliary data to this statement and bound argument.
    let pattern = ctx.get_or_create_aux(1, |arg| {
        arg.as_bytes().map(|query| {
            let fold_ascii = query.iter().any(u8::is_ascii_alphabetic);
            let finder = Finder::new(&query.to_ascii_lowercase()).into_owned();
            (finder, fold_ascii)
        })
    })?;
    let (finder, fold_ascii) = pattern.as_ref();
    let rusqlite::types::ValueRef::Text(mut text) = ctx.get_raw(0) else {
        return Ok(false); // CAST(... AS TEXT) returned NULL.
    };
    if !fold_ascii {
        return Ok(finder.find(text).is_some());
    }
    if finder.needle().len() > MAX_LITERAL_BYTES {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let mut scratch = [0; MAX_VALUE_BYTES];
    loop {
        let n = text.len().min(scratch.len());
        scratch[..n].copy_from_slice(&text[..n]);
        scratch[..n].make_ascii_lowercase();
        if finder.find(&scratch[..n]).is_some() {
            return Ok(true);
        }
        if n == text.len() {
            return Ok(false);
        }
        // Oversized corrupt rows still need accurate filtering before
        // validation. Overlap blocks to retain matches across the split.
        text = &text[n - (finder.needle().len() - 1)..];
    }
}

fn row_text<'a>(row: &'a rusqlite::Row<'_>, i: usize) -> rusqlite::Result<&'a str> {
    let field = row.get_ref(i)?;
    // Borrow SQLite's text for this row and keep Row::get's error categories.
    if let rusqlite::types::ValueRef::Text(bytes) = field {
        // Full-scope recall validates up to 32 MiB of UTF-8. Use the fast
        // validator for complete blocks, falling back to std for the exact
        // error offset and length on malformed SQLite text.
        if (64..=MAX_VALUE_BYTES).contains(&bytes.len()) {
            if let Ok(text) = simdutf8::basic::from_utf8(bytes) {
                return Ok(text);
            }
        }
        std::str::from_utf8(bytes).map_err(|e| rusqlite::Error::Utf8Error(i, e))
    } else {
        Err(rusqlite::Error::InvalidColumnType(
            i,
            row.as_ref().column_name(i)?.into(),
            field.data_type(),
        ))
    }
}
fn decode_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    let key = row_text(r, 1)?;
    let scope = if key == "global" {
        Scope::Global
    } else if let Some(id) = key.strip_prefix("project:") {
        Scope::Project(id.into())
    } else if let Some(id) = key.strip_prefix("task:") {
        Scope::Task(id.into())
    } else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    Ok(EntryFields::read(r)?.into_entry(scope))
}

/// The text of one row can be borrowed until SQLite advances the cursor.
struct EntryFields<'a> {
    id: i64,
    key: &'a str,
    value: &'a str,
    source_event_id: &'a str,
    revision: u64,
    created_at: u64,
    expires_at: Option<u64>,
}

impl<'a> EntryFields<'a> {
    fn read(row: &'a rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            key: row_text(row, 2)?,
            value: row_text(row, 3)?,
            source_event_id: row_text(row, 4)?,
            revision: row.get::<_, i64>(5)? as u64,
            created_at: row.get::<_, i64>(6)? as u64,
            expires_at: row.get::<_, Option<i64>>(7)?.map(|v| v as u64),
        })
    }

    fn validate(&self) -> Result<()> {
        if self.id <= 0
            || self.created_at > i64::MAX as u64
            || self.expires_at.is_some_and(|t| t > i64::MAX as u64)
            || self.revision == 0
            || self.revision > i64::MAX as u64
            || !identifier(self.key)
            || !identifier(self.source_event_id)
            || self.value.is_empty()
            || self.value.len() > MAX_VALUE_BYTES
            || memchr::memchr(0, self.value.as_bytes()).is_some()
        {
            return Err(Error::Invalid("corrupt memory record"));
        }
        Ok(())
    }

    fn into_entry(self, scope: Scope) -> Entry {
        Entry {
            id: self.id,
            scope,
            key: self.key.into(),
            value: self.value.into(),
            source_event_id: self.source_event_id.into(),
            consent_status: "confirmed".into(),
            revision: self.revision,
            created_at: self.created_at,
            expires_at: self.expires_at,
        }
    }

    fn copy_into(self, entry: &mut Entry) {
        entry.id = self.id;
        self.key.clone_into(&mut entry.key);
        self.value.clone_into(&mut entry.value);
        self.source_event_id.clone_into(&mut entry.source_event_id);
        entry.revision = self.revision;
        entry.created_at = self.created_at;
        entry.expires_at = self.expires_at;
    }
}

// Only the sum counts toward rank. The split must never break a tie.
struct Ranked<T> {
    rank: (usize, i64, i64, i64),
    item: T,
    term_hits: usize,
    phrase_hits: usize,
}

impl<T> Ranked<T> {
    fn entries(rows: Vec<Self>) -> Vec<T> {
        rows.into_iter().map(|row| row.item).collect()
    }
}

// The same scan and rank decide both model retrieval and local preview.
// Copy only the requested fields, reusing strings from an evicted result.
trait RecallRow: Sized {
    fn select(
        entry: EntryFields<'_>,
        scope: &Scope,
        provenance: &mut Provenance,
        updated_at: Option<u64>,
        confidence: Option<Confidence>,
        evicted: Option<Self>,
    ) -> Self;
}

impl RecallRow for (Entry, EntryMetadata) {
    fn select(
        entry: EntryFields<'_>,
        scope: &Scope,
        provenance: &mut Provenance,
        updated_at: Option<u64>,
        confidence: Option<Confidence>,
        evicted: Option<Self>,
    ) -> Self {
        let (entry, spare) = if let Some((mut old, metadata)) = evicted {
            entry.copy_into(&mut old);
            (old, metadata.provenance)
        } else {
            (entry.into_entry(scope.clone()), Provenance::default())
        };
        let metadata = EntryMetadata {
            provenance: std::mem::replace(provenance, spare),
            updated_at,
            confidence,
        };
        (entry, metadata)
    }
}

fn validate_entry(e: Entry) -> Result<Entry> {
    e.scope.validate()?;
    EntryFields {
        id: e.id,
        key: &e.key,
        value: &e.value,
        source_event_id: &e.source_event_id,
        revision: e.revision,
        created_at: e.created_at,
        expires_at: e.expires_at,
    }
    .validate()?;
    Ok(e)
}

const MAX_QUESTION_TERMS: usize = 16;

// Keep question work bounded independently of the number of approved memories.
// Whole Unicode words avoid matching e.g. "cat" inside "catch". Adjacent CJK
// characters provide useful terms without requiring a dictionary or model call.
fn question_terms(question: &str) -> Vec<String> {
    // A single Han character can be the entire subject ("猫？"). Keep
    // requiring pairs within longer questions to avoid matching particles.
    let subject = question.trim_matches(|c: char| !c.is_alphanumeric());
    if subject.starts_with(han_character) && subject.chars().nth(1).is_none() {
        return vec![subject.to_owned()];
    }
    let normalized = question.to_lowercase();
    let mut terms = Vec::new();
    for word in normalized.split(|character: char| !character.is_alphanumeric()) {
        let mut previous_cjk = None;
        let mut alphabetic = String::new();
        for character in word.chars().chain(std::iter::once(' ')) {
            if cjk_character(character) {
                if !alphabetic.is_empty() {
                    add_question_term(&mut terms, std::mem::take(&mut alphabetic));
                }
                if let Some(previous) = previous_cjk {
                    add_question_term(&mut terms, format!("{previous}{character}"));
                }
                previous_cjk = Some(character);
            } else {
                previous_cjk = None;
                if character.is_alphanumeric() {
                    alphabetic.push(character);
                } else if !alphabetic.is_empty() {
                    add_question_term(&mut terms, std::mem::take(&mut alphabetic));
                }
            }
        }
    }
    terms
}

fn add_question_term(terms: &mut Vec<String>, term: String) {
    if term.chars().count() < 2
        || term.len() > 128
        || matches!(
            term.as_str(),
            "a" | "an"
                | "and"
                | "are"
                | "as"
                | "at"
                | "be"
                | "by"
                | "can"
                | "do"
                | "for"
                | "from"
                | "how"
                | "in"
                | "is"
                | "it"
                | "of"
                | "on"
                | "or"
                | "should"
                | "that"
                | "the"
                | "this"
                | "to"
                | "was"
                | "we"
                | "what"
                | "when"
                | "where"
                | "which"
                | "with"
                | "you"
                | "your"
                | "请问"
                | "怎么"
                | "如何"
                | "什么"
                | "哪些"
                | "能否"
                | "是否"
                | "帮我"
                | "一下"
                | "可以"
                | "我们"
        )
        || terms.contains(&term)
    {
        return;
    }
    // A long preamble can exhaust the budget before the actual question.
    // Keep the opening context and a sliding window of new terms at the end.
    if terms.len() == MAX_QUESTION_TERMS {
        terms.remove(MAX_QUESTION_TERMS / 2);
    }
    terms.push(term);
}

fn han_character(character: char) -> bool {
    matches!(character as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff
        | 0x20000..=0x2fa1f | 0x30000..=0x323af)
}

fn cjk_character(character: char) -> bool {
    han_character(character) || matches!(character as u32, 0x3040..=0x30ff | 0xac00..=0xd7af)
}

fn word_boundary(c: char) -> bool {
    !c.is_alphanumeric() || cjk_character(c)
}

enum Term<'a> {
    Cjk(Finder<'a>),
    Word(Finder<'a>),
}

fn prepare_terms(terms: &[String]) -> Vec<Term<'_>> {
    // Build a searcher once per question term, then reuse across all rows.
    terms
        .iter()
        .map(|term| {
            let finder = Finder::new(term);
            if term.starts_with(cjk_character) {
                Term::Cjk(finder)
            } else {
                Term::Word(finder)
            }
        })
        .collect()
}

fn word_start(text: &str, word: &Finder<'_>) -> Option<usize> {
    // Nonempty UTF-8 needles always start and end at character boundaries.
    // Check the surrounding characters on the first scan, including when
    // the first occurrence is inside a longer word.
    word.find_iter(text.as_bytes()).find(|&start| {
        text[..start].chars().next_back().is_none_or(word_boundary)
            && text[start + word.needle().len()..]
                .chars()
                .next()
                .is_none_or(word_boundary)
    })
}

const PHRASE_SPACES: [char; 3] = [' ', '\t', '\u{3000}'];

// Check from the right so the last pair in 哈哈哈Rust can overlap the first.
fn precedes(before: &str, first: &str, right_cjk: bool) -> bool {
    let left = before.trim_end_matches(PHRASE_SPACES);
    let Some(prefix) = left.strip_suffix(first) else {
        return false;
    };
    if first.starts_with(cjk_character) {
        return true;
    }
    // Allow Rust编译 and Rust 编译, but keep Latin words separate.
    (right_cjk || left.len() < before.len()) && prefix.chars().next_back().is_none_or(word_boundary)
}

enum Phrase<'a> {
    Triple(String),
    Identifier(String),
    Neighbors(&'a str, &'a str),
}

impl Phrase<'_> {
    fn matches(&self, text: &str) -> bool {
        match self {
            Self::Triple(subject) => text.contains(subject),
            Self::Identifier(name) => word_start(text, &Finder::new(name)).is_some(),
            Self::Neighbors(first, second) => {
                let cjk_head = second.chars().next().filter(|&c| cjk_character(c));
                if let Some(head) = cjk_head.filter(|_| first.starts_with(cjk_character)) {
                    // The second pair in "嘻哈 哈哈" may start inside another
                    // occurrence in "嘻哈哈哈". Check overlapping starts too.
                    return text.match_indices(head).any(|(start, _)| {
                        text[start..].starts_with(*second) && precedes(&text[..start], first, true)
                    });
                }
                let right_cjk = cjk_head.is_some();
                text.match_indices(*second).any(|(start, _)| {
                    (right_cjk
                        || text[start + second.len()..]
                            .chars()
                            .next()
                            .is_none_or(word_boundary))
                        && precedes(&text[..start], first, right_cjk)
                })
            }
        }
    }
}

fn question_phrases<'a>(question: &str, terms: &'a [String]) -> Vec<(usize, usize, Phrase<'a>)> {
    if terms.len() < 2 {
        return Vec::new();
    }
    // Each new term has at most one predecessor (15 links). Inspect its actual
    // first occurrence so "cargo test cargo build" preserves both cargo pairs.
    let normalized = question.to_lowercase();
    terms
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(j, right)| {
            let right_cjk = right.starts_with(cjk_character);
            let start = if right_cjk {
                normalized.find(right)?
            } else {
                word_start(&normalized, &Finder::new(right))?
            };
            let before = &normalized[..start];
            // A connector written in an identifier must also appear in the
            // memory. Do not join across sentence gaps or mixed scripts.
            let stem = before.trim_end_matches(['_', '-', '.', ':']);
            let connector = &before[stem.len()..];
            terms[..j].iter().enumerate().find_map(|(i, left)| {
                let phrase = if right_cjk
                    && left.starts_with(cjk_character)
                    && !before.ends_with(PHRASE_SPACES)
                {
                    // Consecutive CJK pairs share their middle character.
                    let suffix = right.strip_prefix(left.chars().next_back()?)?;
                    let first = left.chars().next()?;
                    if !before.ends_with(first) {
                        return None;
                    }
                    Phrase::Triple(format!("{left}{suffix}"))
                } else if matches!(connector, "_" | "-" | "." | ":" | "::")
                    && left.is_ascii()
                    && right.is_ascii()
                    && stem
                        .strip_suffix(left)?
                        .chars()
                        .next_back()
                        .is_none_or(word_boundary)
                {
                    Phrase::Identifier(format!("{left}{connector}{right}"))
                } else if precedes(before, left, right_cjk) {
                    Phrase::Neighbors(left, right)
                } else {
                    return None;
                };
                Some((i, j, phrase))
            })
        })
        .collect()
}

struct FoldedFields {
    scratch: String,
    ascii_words: bool,
}

impl FoldedFields {
    fn for_terms(terms: &[String]) -> Option<Self> {
        let mut words = terms
            .iter()
            .filter(|term| !term.starts_with(cjk_character))
            .peekable();
        words.peek()?;
        Some(Self {
            scratch: String::new(),
            ascii_words: words.all(|word| word.is_ascii()),
        })
    }

    fn text(&mut self, key: &str, value: &str) -> &str {
        // Keys are ASCII. A newline keeps phrases from crossing field boundaries.
        let scratch = &mut self.scratch;
        scratch.clear();
        scratch.push_str(key);
        scratch.push('\n');
        // For ASCII words mixed with uncased CJK terms only two non-ASCII
        // letters can add an ASCII character or alter a word boundary when
        // lowercased. Check those two without decoding every code point.
        let ascii_suffices = if self.ascii_words {
            !value.contains('İ') && !value.contains('K')
        } else {
            value.is_ascii()
                || value
                    .chars()
                    .all(|c| c.is_ascii() || cjk_character(c) || c.to_lowercase().eq([c]))
        };
        if ascii_suffices {
            scratch.push_str(value);
            scratch.make_ascii_lowercase();
        } else {
            // Preserve expansions and contextual Greek sigma.
            scratch.make_ascii_lowercase();
            scratch.push_str(&value.to_lowercase());
        }
        scratch
    }
}

fn memory_relevance(
    terms: &[Term<'_>],
    phrases: &[(usize, usize, Phrase<'_>)],
    key: &str,
    value: &str,
    scratch: Option<&mut FoldedFields>,
) -> (usize, usize) {
    // Search for the bounded set of distinct terms directly. Avoid building a
    // dictionary of every word in every row, even for a CJK-only question.
    let text = scratch.map_or(value, |buf| buf.text(key, value));
    let mut matched = [false; MAX_QUESTION_TERMS];
    let mut term_hits = 0;
    for (i, term) in terms.iter().enumerate() {
        matched[i] = match term {
            // Keys are ASCII identifiers. CJK terms need no folding.
            Term::Cjk(finder) => finder.find(value.as_bytes()).is_some(),
            Term::Word(finder) => word_start(text, finder).is_some(),
        };
        term_hits += usize::from(matched[i]);
    }
    // Only scan again for phrases whose two component terms both matched.
    let mut phrase_hits = 0;
    for (i, j, phrase) in phrases {
        if matched[*i] && matched[*j] && phrase.matches(text) {
            phrase_hits += 1;
        }
    }
    (term_hits, phrase_hits)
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

    fn commit_change(store: &mut Store, change: Change, now: u64) {
        let review = store.propose(change).unwrap();
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.commit(approved, now).unwrap();
    }

    #[test]
    fn explanations_count_distinct_terms_and_phrase_bonuses_in_the_same_field() {
        let mut store = Store::in_memory().unwrap();
        let words = (0..16)
            .map(|n| format!("topic{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let value =
            format!("release packaging, cargo test cargo build, 窗口渲染, 猫，Rust编译, {words}");
        let mut change = put(Scope::Global, &value);
        if let Change::Put { key, .. } = &mut change {
            *key = "build_socket".into();
        }
        commit_change(&mut store, change, 1);
        for (question, expected) in [
            ("release packaging release packaging", (2, 1)),
            ("cargo test cargo build", (3, 2)),
            ("Build_Socket", (2, 1)),
            ("build-socket", (2, 0)),
            ("socket release", (2, 0)), // Adjacent across key and body.
            ("窗口渲染", (3, 2)),
            ("窗口 渲染", (2, 1)),
            ("猫？", (1, 0)),
            ("Rust 编译", (2, 1)),
            (&words, (16, 15)),
            ("unrelated", (0, 0)),
            ("how", (0, 0)),
        ] {
            let rows = store
                .explain_relevant(&Scope::Global, question, 2, 4)
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                (rows[0].term_hits, rows[0].phrase_hits),
                expected,
                "{question}"
            );
        }
    }

    #[test]
    fn explanation_split_never_breaks_a_tie_or_changes_the_selected_revision() {
        let store = Store::in_memory().unwrap();
        let scope = Scope::Project("x".into());
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created,expires) VALUES
             (1,'project:x','first','release packaging','s1',2,1,NULL),
             (2,'project:x','second','deployment packaging release','s2',1,2,NULL),
             (3,'project:x','third','release packaging deployment','s3',1,3,NULL),
             (4,'project:x','expired','release packaging deployment','s4',1,4,10),
             (5,'task:x','foreign','release packaging deployment','s5',1,5,NULL);
             INSERT INTO entry_confidence VALUES(1,2,900,5);
             INSERT INTO entry_confidence_decay VALUES(1,2,10);",
            )
            .unwrap();
        let changes = store.db.total_changes();
        let question = "release packaging deployment";
        for reverse in [false, true] {
            store
                .db
                .pragma_update(None, "reverse_unordered_selects", reverse)
                .unwrap();
            for (now, second) in [(10, (1, 2, 1)), (15, (2, 3, 0))] {
                let explained = store.explain_relevant(&scope, question, now, 2).unwrap();
                assert_eq!(
                    explained
                        .iter()
                        .map(|r| (r.entry.id, r.term_hits, r.phrase_hits))
                        .collect::<Vec<_>>(),
                    [(3, 3, 2), second]
                );
                assert_eq!(
                    explained
                        .into_iter()
                        .map(|r| (r.entry, r.metadata))
                        .collect::<Vec<_>>(),
                    store
                        .retrieve_relevant_assessed(&scope, question, now, 2)
                        .unwrap()
                );
            }
        }
        assert_eq!(store.db.total_changes(), changes);
    }

    #[test]
    fn relevant_retrieval_prefers_older_question_matches_without_unrelated_fillers() {
        let mut store = Store::in_memory().unwrap();
        let scope = Scope::Project("alpha".into());
        for (index, value) in [
            "Run the release packaging checks before deployment.",
            "The package cache should remain local.",
            "Prefer a dark terminal theme.",
            "The terminal font is monospace.",
            "Keep the compositor window border thin.",
            "Use a compact notification list.",
        ]
        .into_iter()
        .enumerate()
        {
            let mut change = put(scope.clone(), value);
            if let Change::Put { key, .. } = &mut change {
                *key = format!("entry-{index}");
            }
            commit_change(&mut store, change, index as u64 + 1);
        }
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 6,
                expected_revision: 1,
                confidence_permille: Some(1000),
                half_life_ms: None,
            },
            10,
        );
        let rows = store
            .retrieve_relevant_assessed(&scope, "How should I verify release packaging?", 20, 4)
            .unwrap();
        assert_eq!(
            rows.iter().map(|(entry, _)| entry.id).collect::<Vec<_>>(),
            vec![1]
        );
        assert_eq!(rows[0].1.updated_at, Some(1));
        assert_eq!(
            store.retrieve_assessed(&scope, "", 20, 1).unwrap()[0].0.id,
            6
        );
        // Literal search keeps substring semantics independently of question ranking.
        assert_eq!(
            store.retrieve_assessed(&scope, "package", 20, 4).unwrap()[0]
                .0
                .id,
            2
        );
        let fallback = store
            .retrieve_relevant_assessed(&scope, "Unrecorded aquarium details?", 20, 4)
            .unwrap();
        assert_eq!(
            fallback,
            store.retrieve_assessed(&scope, "", 20, 4).unwrap()
        );
        assert_eq!(
            store
                .retrieve_relevant_assessed(&scope, "How should we do this?", 20, 4)
                .unwrap(),
            fallback
        );
    }

    #[test]
    fn reused_search_text_matches_full_unicode_lowercase_and_clears_older_rows() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "seed"), 1);
        let mut entry = store.get(1).unwrap().unwrap();
        entry.key = "Build-FLAGS".into();
        let mut scratch = FoldedFields::for_terms(&question_terms("café")).unwrap();
        for value in [
            "Rust编译缓存；Cargo TEST。",
            "ΚΌΣΜΟΣ CAFÉ ẞ İ K",
            "abc",
            "中文、かな、한국어。🔧 FULL",
            "aΣ bΣa",
        ] {
            entry.value = value.into();
            assert_eq!(
                scratch.text(&entry.key, &entry.value),
                format!("{}\n{}", entry.key, value).to_lowercase()
            );
        }
    }

    #[test]
    fn ascii_word_shortcut_preserves_non_ascii_boundaries_and_cjk() {
        // Keep the shortcut in sync with the Unicode tables of the toolchain.
        // Full-string lowercase may also choose final sigma, a non-CJK letter
        // with the same word-boundary behavior as either of the other sigmas.
        for c in ('\u{80}'..=char::MAX).filter(|c| !matches!(c, 'İ' | 'K')) {
            let mut folded = c.to_lowercase();
            let lower = folded.next().unwrap();
            assert!(folded.next().is_none() && !lower.is_ascii(), "{c:?}");
            if c != lower {
                assert!(!cjk_character(lower) && !cjk_character(c), "{c:?}");
                assert_eq!(word_boundary(c), word_boundary(lower), "{c:?}");
            }
        }
    }

    #[test]
    fn mixed_question_scoring_agrees_with_full_lowercase_in_long_notes() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "seed"), 1);
        let mut entry = store.get(1).unwrap().unwrap();
        entry.key = "Build-FLAGS".into();
        let terms = question_terms("build-flags Rust 编译 kit ai code");
        let phrases = question_phrases("build-flags Rust 编译 kit ai code", &terms);
        let mut fast = FoldedFields::for_terms(&terms).unwrap();
        assert!(fast.ascii_words);
        assert!(FoldedFields::for_terms(&question_terms("中文问题")).is_none());
        let mut full = FoldedFields::for_terms(&question_terms("café")).unwrap();
        let terms = prepare_terms(&terms);
        for value in [
            "RUST编译 KIT",
            "编译 Aİcode",
            "ΚΌΣΜΟΣRust 编译 KITÄ",
            "RUSTING TRUST Rust　编译 Aİ",
            "RUSTING TRUST Rust　编译",
            "Kitten Σcode",
            "中文、かな、한국어。🔧 FULL",
        ] {
            entry.value = format!("{} {value}", "测试内容 ".repeat(60));
            assert_eq!(
                memory_relevance(&terms, &phrases, &entry.key, &entry.value, Some(&mut fast)),
                memory_relevance(&terms, &phrases, &entry.key, &entry.value, Some(&mut full)),
                "{value}"
            );
        }
    }

    #[test]
    fn prepared_search_finds_late_words_after_partial_matches_and_preserves_phrase_order() {
        let mut store = Store::in_memory().unwrap();
        let prefix = "RUSTING TRUST CAFÉINE préCAFÉ ".repeat(180);
        for (i, tail) in ["CAFÉ Rust编译", "编译 Rust CAFÉ", "caféine trust"]
            .into_iter()
            .enumerate()
        {
            let mut change = put(Scope::Global, &format!("{prefix}{tail}"));
            if let Change::Put { key, .. } = &mut change {
                *key = format!("note-{i}");
            }
            commit_change(&mut store, change, i as u64 + 1);
        }
        let rows = store
            .retrieve_relevant_assessed(&Scope::Global, "café Rust 编译", 10, 4)
            .unwrap();
        // The newest row has only substring hits. The oldest has both links.
        assert_eq!(rows.iter().map(|(e, _)| e.id).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn invalid_long_sqlite_text_reports_the_exact_utf8_error_or_nul_rejection() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "seed"), 1);
        let replace = |bytes: &[u8]| {
            store
                .db
                .execute("UPDATE entries SET value=CAST(?1 AS TEXT)", [bytes])
                .unwrap();
            store.retrieve_relevant_assessed(&Scope::Global, "Rust 编译", 2, 1)
        };
        for (prefix, tail) in [
            (63, &[0xf0, 0x9f, 0x90, b'x'][..]),
            (64, &[0xed, 0xa0, 0x80]),
            (MAX_VALUE_BYTES - 2, &[0xe6, 0xb5]),
        ] {
            let mut bytes = vec![b'a'; prefix];
            bytes.extend_from_slice(tail);
            let expected = std::str::from_utf8(&bytes).unwrap_err();
            assert!(matches!(
                replace(&bytes),
                Err(Error::Database(rusqlite::Error::Utf8Error(3, actual))) if actual == expected
            ));
        }
        let mut bytes = vec![b'a'; MAX_VALUE_BYTES];
        bytes[MAX_VALUE_BYTES - 1] = 0;
        assert!(matches!(
            replace(&bytes),
            Err(Error::Invalid("corrupt memory record"))
        ));
    }

    #[test]
    fn invalid_provenance_in_a_nonmatching_row_still_blocks_retrieval() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "Rust 编译"), 1);
        let mut other = put(Scope::Global, "unrelated");
        if let Change::Put { key, .. } = &mut other {
            *key = "other".into();
        }
        commit_change(&mut store, other, 2);
        store
            .db
            .execute("UPDATE entries SET source_refs=x'5B5D' WHERE id=2", [])
            .unwrap();
        assert!(matches!(
            store.retrieve_relevant_assessed(&Scope::Global, "Rust 编译", 3, 1),
            Err(Error::Database(rusqlite::Error::InvalidColumnType(
                10,
                _,
                _
            )))
        ));
        store
            .db
            .execute("UPDATE entries SET source_refs='[] []' WHERE id=2", [])
            .unwrap();
        assert!(matches!(
            store.retrieve_relevant_assessed(&Scope::Global, "Rust 编译", 3, 1),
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
            store.retrieve_relevant_assessed(&Scope::Global, "Rust 编译", 3, 1),
            Err(Error::Database(rusqlite::Error::Utf8Error(3, _)))
        ));
    }

    #[test]
    fn replacing_ranked_rows_preserves_the_exact_reviewed_record_and_sources() {
        let mut store = Store::in_memory().unwrap();
        let scope = Scope::Project("build".into());
        for n in 1..=30 {
            let body = if n % 3 == 0 {
                "unrelated"
            } else {
                "Rust 编译"
            };
            let change = Change::Put {
                scope: scope.clone(),
                key: format!("note-{n:02}"),
                value: format!("{body} {n} {}", "文本".repeat(30 - n)),
                source_event_id: format!("source-{n}"),
                expected_revision: None,
                expires_at: (n % 2 == 0).then_some(100 + n as u64),
            };
            let provenance = Provenance {
                origin: if n % 2 == 0 {
                    Origin::User
                } else {
                    Origin::EvaSuggestion
                },
                kind: if n % 2 == 0 {
                    Kind::Note
                } else {
                    Kind::Procedure
                },
                source_refs: (0..n % (MAX_SOURCE_REFS + 1))
                    .map(|i| format!("evidence-{n}:{i}"))
                    .collect(),
            };
            let review = store.propose_with(change, provenance).unwrap();
            let approved = store.approve(review.id, &review.digest).unwrap();
            store.commit(approved, n as u64).unwrap();
            if n % 2 == 0 {
                commit_change(
                    &mut store,
                    Change::SetConfidence {
                        id: n as i64,
                        expected_revision: 1,
                        confidence_permille: Some(500),
                        half_life_ms: Some(1000),
                    },
                    n as u64,
                );
            }
        }
        // Exercise repeated eviction, falling back to a different record,
        // and the same outcomes when SQLite scans in the opposite order.
        for reverse in [false, true] {
            store
                .db
                .pragma_update(None, "reverse_unordered_selects", reverse)
                .unwrap();
            for (question, expected) in [
                ("Rust 编译", [29, 28, 26, 25]),
                ("absent", [30, 29, 28, 27]),
            ] {
                let rows = store
                    .retrieve_relevant_assessed(&scope, question, 50, 4)
                    .unwrap();
                assert_eq!(rows.len(), expected.len());
                for ((entry, metadata), id) in rows.into_iter().zip(expected) {
                    assert_eq!(entry, store.get(id).unwrap().unwrap());
                    assert_eq!(metadata, store.entry_metadata(&entry).unwrap().unwrap());
                }
            }
        }
    }

    #[test]
    fn source_buffer_reuse_checks_json_boundaries_and_replaces_every_reference() {
        let mut provenance = Provenance::default();
        for (json, expected) in [
            (r#"["a", "b", "c"]"#, vec!["a", "b", "c"]),
            (r#"["evt\u003Atest"] "#, vec!["evt:test"]),
            ("[]", vec![]),
            (r#"["new"]"#, vec!["new"]),
            ("[ ]", vec![]),
        ] {
            provenance.read("user", "note", json).unwrap();
            assert_eq!(provenance.source_refs, expected);
        }
        for json in [
            r#"["ok"] []"#,
            r#"["invalid id"]"#,
            "[null]",
            r#"["a","b","c","d","e","f","g","h","i"]"#,
        ] {
            assert!(matches!(
                provenance.read("user", "note", json),
                Err(Error::Invalid("memory source refs")),
            ));
        }
    }

    #[test]
    fn relevant_retrieval_matches_unicode_words_and_cjk_without_substring_words() {
        let mut store = Store::in_memory().unwrap();
        for (index, value) in [
            "发布验证步骤先运行构建，再检查部署结果。",
            "Use the CAFÉ terminal profile for Rust编译.",
            "Always catch errors before returning.",
            "The cat sleeps.",
        ]
        .into_iter()
        .enumerate()
        {
            let mut change = put(Scope::Global, value);
            if let Change::Put { key, .. } = &mut change {
                *key = format!("unicode-{index}");
            }
            commit_change(&mut store, change, index as u64 + 1);
        }
        for (question, expected) in [
            ("如何完成发布验证和部署？", 1),
            ("café", 2),
            ("RUST", 2),
            ("cat", 4),
        ] {
            let rows = store
                .retrieve_relevant_assessed(&Scope::Global, question, 10, 4)
                .unwrap();
            assert_eq!(rows.len(), 1, "{question}");
            assert_eq!(rows[0].0.id, expected, "{question}");
        }
        let terms = question_terms(&"different words repeated ".repeat(1000));
        assert!(terms.len() <= 16);
        assert!(!terms.contains(&"how".into()));
    }

    #[test]
    fn a_single_han_question_can_find_an_older_note_without_matching_particles_in_prose() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "猫喜欢纸箱。"), 1);
        let mut newer = put(Scope::Global, "狗的玩具。");
        if let Change::Put { key, .. } = &mut newer {
            *key = "other".into();
        }
        commit_change(&mut store, newer, 2);
        for question in ["猫", "  “猫”？"] {
            let rows = store
                .retrieve_relevant_assessed(&Scope::Global, question, 3, 2)
                .unwrap();
            assert_eq!(rows.iter().map(|r| r.0.id).collect::<Vec<_>>(), [1]);
        }
        assert_eq!(question_terms("𠮷!"), ["𠮷"]);
        assert_eq!(question_terms("Rust 的 SDK"), ["rust", "sdk"]);
        assert!(question_terms("a?").is_empty());
    }

    #[test]
    fn long_questions_keep_the_subject_and_filter_common_chinese_question_words() {
        let mut store = Store::in_memory().unwrap();
        for (index, value) in [
            "窗口渲染延迟需要真实回执。",
            "如何配置字体？请问管理员。",
            "怎么打开主题面板？",
        ]
        .into_iter()
        .enumerate()
        {
            let mut change = put(Scope::Global, value);
            if let Change::Put { key, .. } = &mut change {
                *key = format!("note-{index}");
            }
            commit_change(&mut store, change, index as u64 + 1);
        }
        let question =
            "请问，在近期准备提交的桌面应用性能测试报告中，我们应该如何测量窗口渲染延迟？";
        let rows = store
            .retrieve_relevant_assessed(&Scope::Global, question, 10, 4)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0.id, 1);
        let terms = question_terms(question);
        assert_eq!(terms.len(), 16);
        assert!(terms.contains(&"近期".into()));
        assert!(terms.contains(&"延迟".into()));
        assert!(question_terms("请问，如何，怎么，什么？").is_empty());
        // Retrieving as literal text still includes question words.
        assert_eq!(
            store.search(&Scope::Global, "请问", 10, 4).unwrap()[0].id,
            2
        );
    }

    #[test]
    fn a_chinese_subject_outranks_scattered_pairs_and_keeps_confidence_ties() {
        let mut store = Store::in_memory().unwrap();
        for (index, value) in [
            "按帧统计窗口渲染延迟。",
            "窗口渲染延迟也可以分组统计。",
            "测量、量窗、窗口、口渲、渲染、染延、延迟。",
        ]
        .into_iter()
        .enumerate()
        {
            let mut change = put(Scope::Global, value);
            if let Change::Put { key, .. } = &mut change {
                *key = format!("report-{index}");
            }
            commit_change(&mut store, change, index as u64 + 1);
        }
        for (id, weight) in [(1, 700), (3, 1000)] {
            commit_change(
                &mut store,
                Change::SetConfidence {
                    id,
                    expected_revision: 1,
                    confidence_permille: Some(weight),
                    half_life_ms: None,
                },
                5,
            );
        }
        let ids = |question| {
            store
                .retrieve_relevant_assessed(&Scope::Global, question, 10, 4)
                .unwrap()
                .into_iter()
                .map(|(entry, _)| entry.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("如何测量窗口渲染延迟？"), [1, 2, 3]);
        assert_eq!(ids("窗口"), [3, 1, 2]);
    }

    #[test]
    fn phrase_links_respect_gaps_whole_words_and_the_term_budget() {
        for question in ["Rust and Cargo", "编译，Rust", "Cargo\ntest"] {
            assert!(question_phrases(question, &question_terms(question)).is_empty());
        }
        let query = "Cargo test cargo test";
        let terms = question_terms(query);
        let phrases = question_phrases(query, &terms);
        assert_eq!(phrases.len(), 1);
        assert!(phrases[0].2.matches("run cargo  test now"));
        for text in ["cargo testbench", "mycargo test", "cargotest", "test cargo"] {
            assert!(!phrases[0].2.matches(text));
        }

        let long = "aa bb cc dd ee ff gg hh ii jj kk ll mm nn oo pp qq rr ss";
        let terms = question_terms(long);
        // The two eight-term windows keep seven links each, with no bridge.
        assert_eq!(question_phrases(long, &terms).len(), 14);
    }

    #[test]
    fn dialogue_recognizes_identifier_connectors_in_keys_and_prose() {
        let mut store = Store::in_memory().unwrap();
        for (key, value) in [
            (
                "EVA_COMPANION_SOCKET",
                "在 companion-memory 中查看 Cargo.toml。",
            ),
            (
                "other",
                "eva companion socket, companion_memory, Cargo:toml",
            ),
            (
                "split",
                "Socket for Eva companion. Memory companion uses TOML with Cargo.",
            ),
        ] {
            let mut change = put(Scope::Global, value);
            if let Change::Put { key: target, .. } = &mut change {
                *target = key.into();
            }
            commit_change(&mut store, change, 1);
        }
        for question in [
            "请问，eva_companion_socket？",
            "companion-memory",
            "Where is CARGO.TOML?",
        ] {
            let rows = store
                .retrieve_relevant_assessed(&Scope::Global, question, 10, 4)
                .unwrap();
            assert_eq!(rows[0].0.id, 1, "{question}");
            assert_eq!(rows.len(), 3); // Separate term matches remain eligible.
        }
        for query in [
            "cargo.toml",
            "companion-host",
            "eva_socket",
            "std::env",
            "task:build",
        ] {
            let terms = question_terms(query);
            let phrases = question_phrases(query, &terms);
            assert_eq!(phrases.len(), 1);
            assert!(phrases[0].2.matches(&format!("Use {query}.")));
            assert!(!phrases[0].2.matches(&format!("my{query}")));
            assert!(!phrases[0].2.matches(&format!("{query}x")));
        }
        for query in [
            "cargo. Toml",
            "rust: 编译",
            "rust.编译",
            "cargo--test",
            "cargo/test",
        ] {
            assert!(
                question_phrases(query, &question_terms(query)).is_empty(),
                "{query}"
            );
        }
    }

    #[test]
    fn segmented_cjk_queries_reward_compact_or_spaced_neighbors_only() {
        for query in ["窗口 渲染", "窗口　渲染", "窗口\t渲染"] {
            let terms = question_terms(query);
            let phrases = question_phrases(query, &terms);
            assert_eq!(phrases.len(), 1);
            for text in ["窗口渲染", "窗口   渲染", "窗口　渲染效果"] {
                assert!(phrases[0].2.matches(text));
            }
            for text in ["渲染窗口", "窗口。渲染", "窗口\n渲染", "窗口的渲染"] {
                assert!(!phrases[0].2.matches(text));
            }
        }
        let query = "哈哈 哈哈声";
        let terms = question_terms(query);
        // Repeated pairs still count just once.
        assert_eq!(question_phrases(query, &terms).len(), 1);
        let query = "嘻哈 哈哈";
        let terms = question_terms(query);
        let phrases = question_phrases(query, &terms);
        assert!(!phrases[0].2.matches("嘻哈哈"));
        assert!(phrases[0].2.matches("嘻哈哈哈"));
    }

    #[test]
    fn repeated_words_and_overlapping_pairs_keep_their_actual_neighbor() {
        let mut store = Store::in_memory().unwrap();
        for (key, value) in [
            ("build", "Run cargo build."),
            ("scattered", "Run build via cargo."),
            ("joined", "哈哈哈Rust"),
            ("split", "Rust：哈哈哈"),
        ] {
            let mut change = put(Scope::Global, value);
            if let Change::Put { key: target, .. } = &mut change {
                *target = key.into();
            }
            commit_change(&mut store, change, 1);
        }
        for (question, expected) in [("cargo test cargo build", 1), ("哈哈哈Rust", 3)] {
            let rows = store
                .retrieve_relevant_assessed(&Scope::Global, question, 2, 1)
                .unwrap();
            assert_eq!(rows[0].0.id, expected);
        }
    }

    #[test]
    fn mixed_phrases_respect_token_boundaries_order_and_field_separation() {
        let mut store = Store::in_memory().unwrap();
        for (key, value) in [
            ("compact", "清理 Rust编译缓存。"),
            ("spaced", "默认保留 RUST 编译缓存。"),
            ("backwards", "编译缓存；Rust 版本。"),
            ("suffix", "Trust编译缓存。Rust 工具链。"),
            ("rust", "编译缓存"),
        ] {
            let mut change = put(Scope::Global, value);
            if let Change::Put { key: target, .. } = &mut change {
                *target = key.into();
            }
            commit_change(&mut store, change, 1);
        }
        for question in ["Rust 编译缓存？", "如何管理Rust编译缓存？"] {
            let rows = store
                .retrieve_relevant_assessed(&Scope::Global, question, 10, 2)
                .unwrap();
            assert_eq!(rows.iter().map(|r| r.0.id).collect::<Vec<_>>(), [2, 1]);
        }
    }

    #[test]
    fn relevant_retrieval_counts_distinct_words_across_key_and_value_once() {
        let mut store = Store::in_memory().unwrap();
        for (key, value) in [
            ("build-steps", "Rebuild twice, then run the BUILD脚本."),
            ("script", "Rebuild BUILD build build"),
            ("builder", "rebuild builder"),
            ("other", "脚 本"),
        ] {
            let mut change = put(Scope::Global, value);
            if let Change::Put { key: target, .. } = &mut change {
                *target = key.to_string();
            }
            commit_change(&mut store, change, 1);
        }
        let rows = store
            .retrieve_relevant_assessed(&Scope::Global, "build脚本 build", 10, 4)
            .unwrap();
        assert_eq!(rows.iter().map(|r| r.0.id).collect::<Vec<_>>(), [1, 2]);
        // Same score, confidence and review time. Higher ID wins a one-row limit.
        let tied = store
            .retrieve_relevant_assessed(&Scope::Global, "build", 10, 1)
            .unwrap();
        assert_eq!(tied[0].0.id, 2);
    }

    #[test]
    fn relevant_retrieval_preserves_scope_expiry_pause_and_confidence_ties() {
        let mut store = Store::in_memory().unwrap();
        let scope = Scope::Project("alpha".into());
        for (index, target) in [
            scope.clone(),
            scope.clone(),
            Scope::Project("beta".into()),
            scope.clone(),
        ]
        .into_iter()
        .enumerate()
        {
            let mut change = put(target, "Deployment procedure");
            if let Change::Put {
                key, expires_at, ..
            } = &mut change
            {
                *key = format!("procedure-{index}");
                *expires_at = (index == 3).then_some(20);
            }
            commit_change(&mut store, change, index as u64 + 1);
        }
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 1,
                expected_revision: 1,
                confidence_permille: Some(1000),
                half_life_ms: Some(100),
            },
            10,
        );
        let rows = store
            .retrieve_relevant_assessed(&scope, "deployment", 20, 4)
            .unwrap();
        assert_eq!(
            rows.iter().map(|(entry, _)| entry.id).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(rows[0].1.confidence.as_ref().unwrap().permille, 1000);
        for now in [20, 110, 210] {
            // Every row matches, or no row matches. Both paths must agree
            // with SQLite ordering across a decayed-confidence tie.
            let best = store.retrieve_assessed(&scope, "", now, 1).unwrap();
            for question in ["deployment", "zebrafish"] {
                assert_eq!(
                    store
                        .retrieve_relevant_assessed(&scope, question, now, 1)
                        .unwrap(),
                    best
                );
            }
        }
        assert_eq!(
            store
                .retrieve_relevant_assessed(&scope, "deployment", 210, 1)
                .unwrap()[0]
                .0
                .id,
            2
        );
        for (question, now, limit) in [
            ("bad\0question".to_owned(), 20, 4),
            ("x".repeat(8193), 20, 4),
            ("deployment".into(), u64::MAX, 4),
            ("deployment".into(), 20, 0),
        ] {
            assert!(matches!(
                store.retrieve_relevant_assessed(&scope, &question, now, limit),
                Err(Error::Invalid(_))
            ));
            assert!(matches!(
                store.explain_relevant(&scope, &question, now, limit),
                Err(Error::Invalid(_))
            ));
        }
        store.set_paused(true).unwrap();
        assert!(matches!(
            store.retrieve_relevant_assessed(&scope, "deployment", 20, 4),
            Err(Error::Paused)
        ));
        assert!(matches!(
            store.explain_relevant(&scope, "deployment", 20, 4),
            Err(Error::Paused)
        ));
    }

    #[test]
    fn relevant_retrieval_scans_full_bounded_scope_and_finds_the_oldest_entry() {
        let store = Store::in_memory().unwrap();
        let body = "irrelevant ".repeat(MAX_VALUE_BYTES / 11);
        let tx = store.db.unchecked_transaction().unwrap();
        {
            let mut insert = tx.prepare("INSERT INTO entries(scope,key,value,source,revision,created,expires) VALUES('global',?1,?2,'fixture',1,?3,NULL)").unwrap();
            for index in 0..MAX_ENTRIES {
                let value = if index == 0 {
                    "Oldest zebrafish procedure"
                } else {
                    &body
                };
                insert
                    .execute(params![format!("entry-{index}"), value, index + 1])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
        let rows = store
            .retrieve_relevant_assessed(&Scope::Global, "zebrafish", 5000, 4)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0.id, 1);
        let preview = store
            .preview_relevant(&Scope::Global, "zebrafish", 5000, 4)
            .unwrap();
        assert!(preview.matched);
        assert_eq!(preview.entries.len(), 1);
        assert_eq!(preview.entries[0].id, rows[0].0.id);
        let explained = store
            .explain_relevant(&Scope::Global, "zebrafish", 5000, 4)
            .unwrap();
        assert_eq!(explained.len(), 1);
        assert_eq!(explained[0].entry, rows[0].0);
        assert_eq!((explained[0].term_hits, explained[0].phrase_hits), (1, 0));
    }

    fn rename(revision: u64, new_key: &str) -> Change {
        Change::Rename {
            id: 1,
            expected_revision: revision,
            new_key: new_key.into(),
        }
    }

    fn expired_assessed_store() -> (Store, Scope) {
        let mut store = Store::in_memory().unwrap();
        let scope = Scope::Project("alpha".into());
        let review = store
            .propose_with(
                put(scope.clone(), "retained body"),
                suggested(&["evt:a", "evt:b"]),
            )
            .unwrap();
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.commit(approved, 10).unwrap();
        commit_change(&mut store, expiry(1, Some(25)), 12);
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 1,
                expected_revision: 2,
                confidence_permille: Some(920),
                half_life_ms: Some(10),
            },
            15,
        );
        store
            .db
            .execute("INSERT INTO derived VALUES (1,'cache')", [])
            .unwrap();
        (store, scope)
    }

    #[test]
    fn rename_keeps_an_expired_target_expired_and_preserves_revision_metadata() {
        let (mut store, scope) = expired_assessed_store();
        let original = store.get(1).unwrap().unwrap();
        let mut expected_metadata = store.entry_metadata(&original).unwrap().unwrap();
        let review = store.propose(rename(3, "renamed.key")).unwrap();
        assert_eq!(review.target.as_ref(), Some(&original));
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.commit(approved, 35).unwrap();
        assert!(store.entry_metadata(&original).unwrap().is_none());
        let mut expected = original;
        expected.revision = 4;
        expected.key = "renamed.key".into();
        let current = store.get(1).unwrap().unwrap();
        assert_eq!(current, expected);
        expected_metadata.updated_at = Some(35);
        let metadata = store.entry_metadata(&current).unwrap().unwrap();
        assert_eq!(metadata, expected_metadata);
        assert_eq!(metadata.confidence.unwrap().effective_permille(35), 230);
        assert!(store.retrieve(&scope, "", 35, 1).unwrap().is_empty());
        assert_eq!(
            store
                .index_page(&scope, 35, None, 1, None, Some(true))
                .unwrap()
                .entries[0]
                .key,
            "renamed.key"
        );
        assert_eq!(store.db.execute("DELETE FROM derived", []).unwrap(), 0);
    }

    #[test]
    fn rename_checks_collisions_at_review_and_commit_and_only_in_the_target_scope() {
        let mut store = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "first"));
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created,expires) VALUES
             (2,'global','taken','second','s',1,1,2),
             (3,'project:x','other','third','s',1,1,NULL);",
            )
            .unwrap();
        assert!(matches!(
            store.propose(rename(1, "taken")),
            Err(Error::Conflict)
        ));
        let review = store.propose(rename(1, "late")).unwrap();
        let approved = store.approve(review.id, &review.digest).unwrap();
        // An older writer occupies the reviewed name without bumping generation.
        store
            .db
            .execute("UPDATE entries SET key='late' WHERE id=2", [])
            .unwrap();
        let other = store.get(2).unwrap();
        assert!(matches!(store.commit(approved, 20), Err(Error::Conflict)));
        assert_eq!(store.get(1).unwrap(), review.target);
        assert_eq!(store.get(2).unwrap(), other);
        assert_eq!(store.generation, review.generation);
        let foreign = store.get(3).unwrap();
        commit_change(&mut store, rename(1, "other"), 30);
        assert_eq!(store.get(3).unwrap(), foreign);
        assert!(store
            .search(&Scope::Global, "preference", 31, 1)
            .unwrap()
            .is_empty());
        assert_eq!(
            store.search(&Scope::Global, "other", 31, 1).unwrap()[0].id,
            1
        );
        commit_change(&mut store, rename(2, "Other"), 32);
        assert_eq!(store.get(1).unwrap().unwrap().key, "Other");
    }

    #[test]
    fn rename_rejects_invalid_targets_keys_and_provenance() {
        let mut store = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "original"));
        for key in [
            "preference",
            "",
            "two words",
            "a/b",
            "中文",
            "line\nbreak",
            &"x".repeat(129),
        ] {
            assert!(matches!(
                store.propose(rename(1, key)),
                Err(Error::Invalid(_))
            ));
        }
        for revision in [0, i64::MAX as u64, u64::MAX] {
            assert!(matches!(
                store.propose(rename(revision, "fresh")),
                Err(Error::Invalid(_))
            ));
        }
        assert!(matches!(
            store.propose(rename(2, "fresh")),
            Err(Error::Conflict)
        ));
        assert!(store
            .propose_with(rename(1, "fresh"), suggested(&[]))
            .is_err());
        let mut wire = serde_json::to_value(rename(1, "fresh")).unwrap();
        assert_eq!(wire["operation"], "rename");
        wire["id"] = serde_json::json!(0);
        assert!(store
            .propose(serde_json::from_value(wire.clone()).unwrap())
            .is_err());
        wire.as_object_mut().unwrap().remove("new_key");
        assert!(serde_json::from_value::<Change>(wire).is_err());
        let longest = "x".repeat(128);
        commit_change(&mut store, rename(1, &longest), 30);
        assert_eq!(store.get(1).unwrap().unwrap().key, longest);
    }

    #[test]
    fn rename_binds_the_new_key_and_original_entry_even_after_id_reuse() {
        let mut store = Store::in_memory().unwrap();
        let mut other = Store::in_memory().unwrap();
        for s in [&mut store, &mut other] {
            save(s, put(Scope::Global, "original"));
        }
        let review = store.propose(rename(1, "new")).unwrap();
        let different = other.propose(rename(1, "changed")).unwrap();
        assert_eq!(
            (review.id, review.generation),
            (different.id, different.generation)
        );
        assert_ne!(review.digest, different.digest);
        assert!(matches!(
            store.approve(review.id, &different.digest),
            Err(Error::StaleReview)
        ));
        let approved = store.approve(review.id, &review.digest).unwrap();
        store
            .db
            .execute_batch(
                "DELETE FROM entries WHERE id=1;
             INSERT INTO entries(id,scope,key,value,source,revision,created)
             VALUES(1,'global','preference','replacement','explicit-user-1',1,10);",
            )
            .unwrap();
        let replacement = store.get(1).unwrap();
        assert!(matches!(store.commit(approved, 20), Err(Error::Conflict)));
        assert_eq!(store.get(1).unwrap(), replacement);
    }

    #[test]
    fn rename_respects_cancellation_pause_and_generation_invalidation() {
        let mut store = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "original"));
        let cancelled = store.propose(rename(1, "new")).unwrap();
        store.cancel(cancelled.id);
        assert!(matches!(
            store.approve(cancelled.id, &cancelled.digest),
            Err(Error::StaleReview)
        ));
        let review = store.propose(rename(1, "new")).unwrap();
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.set_paused(true).unwrap();
        assert!(matches!(
            store.propose(rename(1, "new")),
            Err(Error::Paused)
        ));
        assert!(matches!(store.commit(approved, 20), Err(Error::Paused)));
        store.set_paused(false).unwrap();
        assert_eq!(store.get(1).unwrap(), review.target);
        let old = store.propose(rename(1, "old")).unwrap();
        let stale = store.approve(old.id, &old.digest).unwrap();
        commit_change(&mut store, rename(1, "current"), 30);
        assert!(matches!(store.commit(stale, 31), Err(Error::StaleReview)));
        assert_eq!(store.get(1).unwrap().unwrap().key, "current");
    }

    fn set_kind(revision: u64, expected_kind: Kind, new_kind: Kind) -> Change {
        Change::SetKind {
            id: 1,
            expected_revision: revision,
            expected_kind,
            new_kind,
        }
    }

    #[test]
    fn kind_change_preserves_expiry_evidence_and_original_decay_clock() {
        let (mut store, scope) = expired_assessed_store();
        let mut original = store.get(1).unwrap().unwrap();
        let mut expected = store.entry_metadata(&original).unwrap().unwrap();
        let review = store
            .propose(set_kind(3, Kind::Preference, Kind::ProjectKnowledge))
            .unwrap();
        assert_eq!(review.target.as_ref(), Some(&original));
        assert_eq!(
            store.entry_metadata(&original).unwrap().as_ref(),
            Some(&expected)
        );
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.commit(approved, 35).unwrap();
        assert_eq!(store.generation, review.generation + 1);
        assert!(store.entry_metadata(&original).unwrap().is_none());
        original.revision += 1;
        expected.provenance.kind = Kind::ProjectKnowledge;
        expected.updated_at = Some(35);
        assert_eq!(store.get(1).unwrap().as_ref(), Some(&original));
        let current = store.entry_metadata(&original).unwrap().unwrap();
        assert_eq!(current, expected);
        assert_eq!(current.confidence.unwrap().effective_permille(35), 230);
        assert!(store.retrieve(&scope, "", 35, 1).unwrap().is_empty());
        let stats = store.index_stats(&scope, 35).unwrap();
        for row in stats.by_kind {
            assert_eq!(row.expired, u64::from(row.kind == Kind::ProjectKnowledge));
        }
        assert_eq!(store.db.execute("DELETE FROM derived", []).unwrap(), 0);
    }

    #[test]
    fn kind_change_requires_a_valid_target_and_two_distinct_explicit_kinds() {
        let mut store = Store::in_memory().unwrap();
        let change = set_kind(1, Kind::Note, Kind::Experience);
        assert!(matches!(
            store.propose(change.clone()),
            Err(Error::Conflict)
        ));
        save(&mut store, put(Scope::Global, "original"));
        for revision in [0, i64::MAX as u64, u64::MAX] {
            assert!(matches!(
                store.propose(set_kind(revision, Kind::Note, Kind::Experience)),
                Err(Error::Invalid(_))
            ));
        }
        assert!(matches!(
            store.propose(set_kind(1, Kind::Note, Kind::Note)),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            store.propose(set_kind(2, Kind::Note, Kind::Experience)),
            Err(Error::Conflict)
        ));
        assert!(matches!(
            store.propose(set_kind(1, Kind::Preference, Kind::Experience)),
            Err(Error::Conflict)
        ));
        assert!(store.propose_with(change.clone(), suggested(&[])).is_err());
        let mut wire = serde_json::to_value(change).unwrap();
        assert_eq!(wire["operation"], "set_kind");
        for field in ["expected_kind", "new_kind"] {
            let mut missing = wire.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<Change>(missing).is_err());
        }
        wire["id"] = serde_json::json!(0);
        assert!(matches!(
            store.propose(serde_json::from_value(wire).unwrap()),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn kind_review_binds_both_kinds_and_rechecks_them_against_external_writes() {
        let review_for = |from, to| {
            let mut store = Store::in_memory().unwrap();
            save(&mut store, put(Scope::Global, "original"));
            store
                .db
                .execute("UPDATE entries SET kind=?1", [kind_str(from)])
                .unwrap();
            let review = store.propose(set_kind(1, from, to)).unwrap();
            (store, review)
        };
        let (mut store, review) = review_for(Kind::Note, Kind::Procedure);
        for other in [
            review_for(Kind::Preference, Kind::Procedure).1,
            review_for(Kind::Note, Kind::Experience).1,
        ] {
            assert_eq!(review.target, other.target);
            assert_eq!((review.id, review.generation), (other.id, other.generation));
            assert_ne!(review.digest, other.digest);
            assert!(matches!(
                store.approve(review.id, &other.digest),
                Err(Error::StaleReview)
            ));
        }
        // Kind is outside Entry. An older writer can change it without changing revision.
        let approved = store.approve(review.id, &review.digest).unwrap();
        store
            .db
            .execute("UPDATE entries SET kind='experience'", [])
            .unwrap();
        assert!(matches!(store.commit(approved, 20), Err(Error::Conflict)));
        assert_eq!(store.get(1).unwrap(), review.target);
        assert_eq!(store.generation, review.generation);
        let next = store
            .propose(set_kind(1, Kind::Experience, Kind::Procedure))
            .unwrap();
        let approved = store.approve(next.id, &next.digest).unwrap();
        store
            .db
            .execute_batch(
                "DELETE FROM entries WHERE id=1;
             INSERT INTO entries(id,scope,key,value,source,revision,created,kind)
             VALUES(1,'global','preference','replacement','explicit-user-1',1,10,'experience');",
            )
            .unwrap();
        let replacement = store.get(1).unwrap().unwrap();
        assert!(matches!(store.commit(approved, 21), Err(Error::Conflict)));
        assert_eq!(store.get(1).unwrap().unwrap(), replacement);
        assert_eq!(
            store
                .entry_metadata(&replacement)
                .unwrap()
                .unwrap()
                .provenance
                .kind,
            Kind::Experience
        );
    }

    #[test]
    fn kind_change_respects_cancellation_pause_and_generation() {
        let mut store = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "original"));
        let change = set_kind(1, Kind::Note, Kind::Procedure);
        let cancelled = store.propose(change.clone()).unwrap();
        store.cancel(cancelled.id);
        assert!(matches!(
            store.approve(cancelled.id, &cancelled.digest),
            Err(Error::StaleReview)
        ));
        let review = store.propose(change.clone()).unwrap();
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.set_paused(true).unwrap();
        assert!(matches!(store.propose(change.clone()), Err(Error::Paused)));
        assert!(matches!(store.commit(approved, 20), Err(Error::Paused)));
        store.set_paused(false).unwrap();
        let old = store.propose(change.clone()).unwrap();
        let stale = store.approve(old.id, &old.digest).unwrap();
        commit_change(&mut store, change, 30);
        assert!(matches!(store.commit(stale, 31), Err(Error::StaleReview)));
        let rows = store.retrieve_evidenced(&Scope::Global, "", 31, 1).unwrap();
        assert_eq!(rows[0].1.kind, Kind::Procedure);
        assert_eq!(rows[0].0.revision, 2);
    }

    fn expiry(revision: u64, at: Option<u64>) -> Change {
        Change::SetExpiry {
            id: 1,
            expected_revision: revision,
            expires_at: at,
        }
    }

    fn approve_expiry(store: &mut Store, revision: u64, at: Option<u64>) -> Approved {
        let review = store.propose(expiry(revision, at)).unwrap();
        store.approve(review.id, &review.digest).unwrap()
    }

    #[test]
    fn expiry_review_restores_an_expired_entry_without_resetting_its_assessment() {
        let mut store = Store::in_memory().unwrap();
        let scope = Scope::Project("alpha".into());
        let mut change = put(scope.clone(), "reviewed body");
        if let Change::Put { expires_at, .. } = &mut change {
            *expires_at = Some(20);
        }
        let provenance = suggested(&["evt:1", "evt:2"]);
        let review = store.propose_with(change, provenance.clone()).unwrap();
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.commit(approved, 10).unwrap();
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 1,
                expected_revision: 1,
                confidence_permille: Some(900),
                half_life_ms: Some(10),
            },
            12,
        );
        store
            .db
            .execute("INSERT INTO derived VALUES(1,'cached')", [])
            .unwrap();
        let original = store.get(1).unwrap().unwrap();
        let before = store.entry_metadata(&original).unwrap().unwrap();
        assert!(store.retrieve(&scope, "", 20, 1).unwrap().is_empty());
        let review = store.propose(expiry(2, Some(50))).unwrap();
        assert_eq!(review.target.as_ref(), Some(&original));
        assert_eq!(store.get(1).unwrap().as_ref(), Some(&original));
        assert!(matches!(
            store.approve(review.id, "wrong"),
            Err(Error::StaleReview)
        ));
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.commit(approved, 22).unwrap();
        assert!(store.entry_metadata(&original).unwrap().is_none());
        let (restored, metadata) = store
            .retrieve_assessed(&scope, "", 22, 1)
            .unwrap()
            .remove(0);
        let mut expected = original;
        expected.revision = 3;
        expected.expires_at = Some(50);
        assert_eq!(restored, expected);
        assert_eq!(metadata.provenance, provenance);
        assert_eq!(metadata.updated_at, Some(22));
        assert_eq!(metadata.confidence, before.confidence);
        assert_eq!(
            metadata.confidence.as_ref().unwrap().effective_permille(22),
            450
        );
        assert_eq!(
            store
                .db
                .query_row("SELECT count(*) FROM derived", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .expiring_page(&scope, 22, 50, None, 1, None)
                .unwrap()
                .entries[0]
                .revision,
            3
        );
        assert!(store.propose(expiry(3, Some(50))).is_err());
        commit_change(&mut store, expiry(3, Some(30)), 25);
        assert!(store.retrieve(&scope, "", 30, 1).unwrap().is_empty());
        commit_change(&mut store, expiry(4, None), 32);
        let (permanent, metadata) = store
            .retrieve_assessed(&scope, "", 100, 1)
            .unwrap()
            .remove(0);
        expected.revision = 5;
        expected.expires_at = None;
        assert_eq!(permanent, expected);
        assert_eq!(metadata.provenance, provenance);
        assert_eq!(metadata.updated_at, Some(32));
        assert_eq!(metadata.confidence, before.confidence);
        assert_eq!(store.index_stats(&scope, 100).unwrap().next_expiry_at, None);
    }

    #[test]
    fn expiry_requires_an_explicit_change_and_future_deadline_at_commit() {
        let mut store = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "original"));
        let mut wire = serde_json::to_value(expiry(1, None)).unwrap();
        assert_eq!(wire["operation"], "set_expiry");
        assert!(matches!(
            serde_json::from_value::<Change>(wire.clone()).unwrap(),
            Change::SetExpiry {
                expires_at: None,
                ..
            }
        ));
        wire.as_object_mut().unwrap().remove("expires_at");
        assert!(serde_json::from_value::<Change>(wire).is_err());
        let max = i64::MAX as u64;
        for invalid in [
            expiry(1, None),
            expiry(0, Some(20)),
            expiry(max, Some(20)),
            expiry(1, Some(0)),
            expiry(1, Some(max + 1)),
            Change::SetExpiry {
                id: 0,
                expected_revision: 1,
                expires_at: Some(20),
            },
        ] {
            assert!(matches!(store.propose(invalid), Err(Error::Invalid(_))));
        }
        assert!(matches!(
            store.propose(expiry(2, Some(20))),
            Err(Error::Conflict)
        ));
        assert!(store
            .propose_with(expiry(1, Some(20)), suggested(&[]))
            .is_err());
        let original = store.get(1).unwrap();
        let generation = store.generation;
        for now in [20, 21] {
            let approved = approve_expiry(&mut store, 1, Some(20));
            assert!(matches!(
                store.commit(approved, now),
                Err(Error::Invalid("expired proposal"))
            ));
            assert_eq!(store.get(1).unwrap(), original);
            assert_eq!(store.generation, generation);
        }
        commit_change(&mut store, expiry(1, Some(max)), max - 1);
        assert_eq!(store.get(1).unwrap().unwrap().expires_at, Some(max));
    }

    #[test]
    fn expiry_binds_the_exact_target_even_if_an_id_and_revision_are_reused() {
        let mut store = Store::in_memory().unwrap();
        let mut other = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "original"));
        save(&mut other, put(Scope::Global, "replacement"));
        let original = store.propose(expiry(1, Some(90))).unwrap();
        let replacement = other.propose(expiry(1, Some(90))).unwrap();
        assert_eq!(
            (original.id, original.generation),
            (replacement.id, replacement.generation)
        );
        assert_ne!(original.digest, replacement.digest);
        assert!(matches!(
            store.approve(original.id, &replacement.digest),
            Err(Error::StaleReview)
        ));
        let approved = store.approve(original.id, &original.digest).unwrap();
        // Simulate a nonconforming writer bypassing the store generation.
        store
            .db
            .execute_batch(
                "DELETE FROM entries WHERE id=1;
             INSERT INTO entries(id,scope,key,value,source,revision,created)
             VALUES(1,'global','preference','replacement','explicit-user-1',1,10);",
            )
            .unwrap();
        assert_eq!(store.get(1).unwrap(), replacement.target);
        assert!(matches!(store.commit(approved, 20), Err(Error::Conflict)));
        assert_eq!(store.get(1).unwrap(), replacement.target);
        let crossed = other.approve(replacement.id, &replacement.digest).unwrap();
        assert!(matches!(store.commit(crossed, 20), Err(Error::StaleReview)));
    }

    #[test]
    fn pause_and_generation_changes_invalidate_expiry_reviews_and_approvals() {
        let mut store = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "original"));
        let pending = store.propose(expiry(1, Some(30))).unwrap();
        let approved = approve_expiry(&mut store, 1, Some(40));
        let stale = approve_expiry(&mut store, 1, Some(50));
        store.set_paused(true).unwrap();
        assert!(matches!(
            store.propose(expiry(1, Some(40))),
            Err(Error::Paused)
        ));
        assert!(matches!(
            store.approve(pending.id, &pending.digest),
            Err(Error::StaleReview)
        ));
        assert!(matches!(store.commit(approved, 20), Err(Error::Paused)));
        store.set_paused(false).unwrap();
        assert!(matches!(store.commit(stale, 20), Err(Error::StaleReview)));
        let stale = approve_expiry(&mut store, 1, Some(40));
        commit_change(&mut store, expiry(1, Some(30)), 20);
        assert!(matches!(store.commit(stale, 21), Err(Error::StaleReview)));
        assert_eq!(store.get(1).unwrap().unwrap().expires_at, Some(30));
    }

    #[test]
    fn expiry_cannot_restore_stale_confidence_or_decay_from_another_revision() {
        let mut store = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "original"));
        // A legacy writer changed the body without updating either sidecar.
        store
            .db
            .execute_batch(
                "INSERT INTO entry_confidence VALUES(1,1,700,10);
             INSERT INTO entry_confidence_decay VALUES(1,1,30);
             UPDATE entries SET value='legacy edit', revision=2;",
            )
            .unwrap();
        commit_change(&mut store, expiry(2, Some(40)), 20);
        let (entry, metadata) = store
            .retrieve_assessed(&Scope::Global, "", 20, 1)
            .unwrap()
            .remove(0);
        assert_eq!(entry.value, "legacy edit");
        assert_eq!(metadata.confidence, None);
        assert_eq!(metadata.updated_at, Some(20));
        // Even stale values tagged with the next revision must not become current.
        store
            .db
            .execute_batch(
                "INSERT INTO entry_confidence VALUES(1,4,700,10);
             INSERT INTO entry_confidence_decay VALUES(1,4,30);",
            )
            .unwrap();
        commit_change(&mut store, expiry(3, None), 21);
        assert_eq!(
            store
                .entry_metadata(&store.get(1).unwrap().unwrap())
                .unwrap()
                .unwrap()
                .confidence,
            None
        );
    }

    #[test]
    fn expiry_metadata_failure_rolls_back_the_entire_change() {
        let mut store = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "original"));
        store
            .db
            .execute_batch(
                "INSERT INTO derived VALUES(1,'cache');
             INSERT INTO entry_confidence VALUES(1,1,840,11);
             INSERT INTO entry_confidence_decay VALUES(1,1,30);
             CREATE TRIGGER fail_decay BEFORE INSERT ON entry_confidence_decay
             BEGIN SELECT RAISE(ABORT,'fixture'); END;",
            )
            .unwrap();
        let before = store.get(1).unwrap().unwrap();
        let metadata = store.entry_metadata(&before).unwrap();
        let generation = store.generation;
        let approved = approve_expiry(&mut store, 1, Some(90));
        assert!(matches!(
            store.commit(approved, 20),
            Err(Error::Database(_))
        ));
        assert_eq!(store.generation, generation);
        assert_eq!(store.get(1).unwrap().unwrap(), before);
        assert_eq!(store.entry_metadata(&before).unwrap(), metadata);
        assert_eq!(
            store
                .db
                .query_row("SELECT count(*) FROM derived", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        store.db.execute_batch("DROP TRIGGER fail_decay").unwrap();
        commit_change(&mut store, expiry(1, Some(90)), 21);
    }

    #[test]
    fn reviewed_confidence_changes_ranking_without_relabeling_body_age() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "original"), 10);
        let mut later = put(Scope::Global, "newer note");
        if let Change::Put { key, .. } = &mut later {
            *key = "other".into();
        }
        commit_change(&mut store, later, 20);
        let original = store.get(1).unwrap().unwrap();
        let review = store
            .propose(Change::SetConfidence {
                id: original.id,
                expected_revision: original.revision,
                confidence_permille: Some(900),
                half_life_ms: None,
            })
            .unwrap();
        assert!(matches!(
            store.approve(review.id, &"0".repeat(64)),
            Err(Error::StaleReview)
        ));
        let approved = store.approve(review.id, &review.digest).unwrap();
        store.commit(approved, 30).unwrap();
        let (entry, metadata) = store
            .retrieve_assessed(&Scope::Global, "", 40, 1)
            .unwrap()
            .remove(0);
        assert_eq!(entry.id, original.id);
        assert_eq!((entry.value.as_str(), entry.revision), ("original", 2));
        assert_eq!(metadata.updated_at, Some(10));
        assert_eq!(
            metadata.confidence,
            Some(Confidence {
                permille: 900,
                assessed_at: 30,
                half_life_ms: None,
            })
        );
        assert_eq!(
            store
                .list_page(&Scope::Global, "", 40, 2, None, true)
                .unwrap()
                .entries[0]
                .id,
            2
        );
        assert!(matches!(
            store.propose(Change::SetConfidence {
                id: original.id,
                expected_revision: 1,
                confidence_permille: Some(1000),
                half_life_ms: None,
            }),
            Err(Error::Conflict)
        ));
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: entry.id,
                expected_revision: entry.revision,
                confidence_permille: Some(0),
                half_life_ms: None,
            },
            42,
        );
        assert_eq!(store.retrieve(&Scope::Global, "", 43, 1).unwrap()[0].id, 2);
    }

    #[test]
    fn body_corrections_and_older_writers_retire_previous_confidence() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "first body"), 10);
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 1,
                expected_revision: 1,
                confidence_permille: Some(950),
                half_life_ms: None,
            },
            20,
        );
        let mut correction = put(Scope::Global, "corrected body");
        if let Change::Put {
            expected_revision, ..
        } = &mut correction
        {
            *expected_revision = Some(2);
        }
        commit_change(&mut store, correction, 30);
        let (entry, metadata) = store
            .retrieve_assessed(&Scope::Global, "", 40, 1)
            .unwrap()
            .remove(0);
        assert_eq!(entry.revision, 3);
        assert_eq!(entry.value, "corrected body");
        assert!(metadata.confidence.is_none());
        assert_eq!(metadata.updated_at, Some(30));
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 1,
                expected_revision: 3,
                confidence_permille: Some(1000),
                half_life_ms: None,
            },
            50,
        );
        store
            .db
            .execute(
                "UPDATE entries SET value='older writer body',revision=revision+1 WHERE id=1",
                [],
            )
            .unwrap();
        let (entry, metadata) = store
            .retrieve_assessed(&Scope::Global, "", 60, 1)
            .unwrap()
            .remove(0);
        assert_eq!(entry.revision, 5);
        assert_eq!(entry.value, "older writer body");
        assert!(metadata.confidence.is_none());
        assert!(metadata.updated_at.is_none());
        assert_eq!(
            store.entry_metadata(&entry).unwrap().unwrap().confidence,
            None
        );
    }

    #[test]
    fn confidence_keeps_expiry_scope_pause_and_schema_two_compatibility() {
        let mut store = Store::in_memory().unwrap();
        let mut expiring = put(Scope::Project("alpha".into()), "temporary knowledge");
        if let Change::Put { expires_at, .. } = &mut expiring {
            *expires_at = Some(100);
        }
        commit_change(&mut store, expiring, 10);
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 1,
                expected_revision: 1,
                confidence_permille: Some(1000),
                half_life_ms: None,
            },
            20,
        );
        assert!(store
            .retrieve_assessed(&Scope::Project("beta".into()), "", 30, 4)
            .unwrap()
            .is_empty());
        assert!(store
            .retrieve_assessed(&Scope::Project("alpha".into()), "", 100, 4)
            .unwrap()
            .is_empty());
        assert_eq!(
            store
                .db
                .query_row("SELECT value FROM settings WHERE key='schema'", [], |r| r
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
            2
        );
        assert!(store
            .propose(Change::SetConfidence {
                id: 1,
                expected_revision: 2,
                confidence_permille: Some(1001),
                half_life_ms: None,
            })
            .is_err());
        store.set_paused(true).unwrap();
        assert!(matches!(
            store.propose(Change::SetConfidence {
                id: 1,
                expected_revision: 2,
                confidence_permille: None,
                half_life_ms: None,
            }),
            Err(Error::Paused)
        ));
        assert!(matches!(
            store.retrieve_assessed(&Scope::Project("alpha".into()), "", 30, 4),
            Err(Error::Paused)
        ));
        assert_eq!(
            store
                .entry_metadata(&store.get(1).unwrap().unwrap())
                .unwrap()
                .unwrap()
                .confidence
                .unwrap()
                .permille,
            1000
        );
    }

    #[test]
    fn confidence_review_binds_the_body_across_reuse_and_nonconforming_writer_changes() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "first body"), 10);
        let old = store.get(1).unwrap().unwrap();
        commit_change(
            &mut store,
            Change::Delete {
                id: 1,
                expected_revision: 1,
            },
            20,
        );
        commit_change(&mut store, put(Scope::Global, "replacement body"), 30);
        let review = store
            .propose(Change::SetConfidence {
                id: 1,
                expected_revision: 1,
                confidence_permille: Some(900),
                half_life_ms: None,
            })
            .unwrap();
        let target = review.target.as_ref().unwrap();
        assert_eq!(target.id, old.id);
        assert_eq!(target.revision, old.revision);
        assert_ne!(target.value, old.value);
        let approved = store.approve(review.id, &review.digest).unwrap();
        store
            .db
            .execute(
                "UPDATE entries SET value='changed outside the review' WHERE id=1",
                [],
            )
            .unwrap();
        assert!(matches!(store.commit(approved, 40), Err(Error::Conflict)));
        assert!(store
            .entry_metadata(&store.get(1).unwrap().unwrap())
            .unwrap()
            .unwrap()
            .confidence
            .is_none());
    }

    #[test]
    fn reviewed_half_life_matches_sql_ranking_at_boundaries_and_future_times() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "aging knowledge"), 10);
        let mut later = put(Scope::Global, "neutral newer knowledge");
        if let Change::Put { key, .. } = &mut later {
            *key = "later".into();
        }
        commit_change(&mut store, later, 30);
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 1,
                expected_revision: 1,
                confidence_permille: Some(1000),
                half_life_ms: Some(100),
            },
            50,
        );
        let confidence = store
            .entry_metadata(&store.get(1).unwrap().unwrap())
            .unwrap()
            .unwrap()
            .confidence
            .unwrap();
        for (now, weight, first) in [
            (0, 1000, 1),
            (49, 1000, 1),
            (50, 1000, 1),
            (149, 1000, 1),
            (150, 500, 2),
            (250, 250, 2),
            (i64::MAX as u64, 0, 2),
        ] {
            assert_eq!(confidence.effective_permille(now), weight, "now={now}");
            assert_eq!(
                store.retrieve_assessed(&Scope::Global, "", now, 2).unwrap()[0]
                    .0
                    .id,
                first,
                "now={now}"
            );
        }
        assert_eq!(confidence.effective_permille(u64::MAX), 0);
        let current = store.get(1).unwrap().unwrap();
        assert_eq!(current.value, "aging knowledge");
        assert_eq!(
            store.entry_metadata(&current).unwrap().unwrap().updated_at,
            Some(10)
        );
        store
            .db
            .execute("UPDATE entries SET revision=revision+1 WHERE id=1", [])
            .unwrap();
        assert!(store
            .entry_metadata(&store.get(1).unwrap().unwrap())
            .unwrap()
            .unwrap()
            .confidence
            .is_none());
        assert_eq!(store.retrieve(&Scope::Global, "", 150, 1).unwrap()[0].id, 2);
    }

    #[test]
    fn half_life_is_reviewed_bounded_and_optional_for_existing_assessments() {
        let mut store = Store::in_memory().unwrap();
        commit_change(&mut store, put(Scope::Global, "existing assessment"), 10);
        for (score, half_life) in [
            (Some(900), Some(0)),
            (Some(900), Some(i64::MAX as u64 + 1)),
            (None, Some(10)),
        ] {
            assert!(store
                .propose(Change::SetConfidence {
                    id: 1,
                    expected_revision: 1,
                    confidence_permille: score,
                    half_life_ms: half_life
                })
                .is_err());
        }
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 1,
                expected_revision: 1,
                confidence_permille: Some(900),
                half_life_ms: None,
            },
            20,
        );
        store
            .db
            .execute("DROP TABLE entry_confidence_decay", [])
            .unwrap();
        let mut store = Store::from_connection(store.db).unwrap();
        let confidence = store
            .entry_metadata(&store.get(1).unwrap().unwrap())
            .unwrap()
            .unwrap()
            .confidence
            .unwrap();
        assert!(confidence.half_life_ms.is_none());
        assert_eq!(confidence.effective_permille(u64::MAX), 900);
        commit_change(
            &mut store,
            Change::SetConfidence {
                id: 1,
                expected_revision: 2,
                confidence_permille: Some(900),
                half_life_ms: Some(100),
            },
            30,
        );
        let mut correction = put(Scope::Global, "corrected assessment body");
        if let Change::Put {
            expected_revision, ..
        } = &mut correction
        {
            *expected_revision = Some(3);
        }
        commit_change(&mut store, correction, 40);
        assert_eq!(
            store
                .db
                .query_row("SELECT COUNT(*) FROM entry_confidence_decay", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert!(store
            .entry_metadata(&store.get(1).unwrap().unwrap())
            .unwrap()
            .unwrap()
            .confidence
            .is_none());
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
    fn ranked_reads_filter_before_limiting_and_rebind_the_entire_query() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created,expires) VALUES
             (1,'global','first','Build 一','a',2,1,100),
             (2,'global','BUILD','by key','b',1,4,NULL),
             (3,'global','third','build 三','c',1,4,NULL),
             (4,'global','other','unrelated','d',1,9,NULL),
             (5,'task:x','other','build 五','e',1,10,NULL);
             INSERT INTO entry_updates VALUES(1,2,5);
             INSERT INTO entry_confidence VALUES(1,2,900,10),(3,1,500,8),(4,1,999,9);
             INSERT INTO entry_confidence_decay VALUES(1,2,10);
             UPDATE entries SET source_refs='[\"evt:first\"]' WHERE id=1;",
            )
            .unwrap();
        for (scope, query, now, limit, expected) in [
            (Scope::Global, "build", 10, 2, vec![1, 3]),
            (Scope::Global, "三", 10, 1, vec![3]),
            (Scope::Global, "BUILD", 20, 3, vec![3, 2, 1]),
            (Scope::Global, "", 100, 4, vec![4, 3, 2]),
            (Scope::Task("x".into()), "build", 10, 1, vec![5]),
        ] {
            let rows = store.retrieve_assessed(&scope, query, now, limit).unwrap();
            assert_eq!(
                rows.iter().map(|(entry, _)| entry.id).collect::<Vec<_>>(),
                expected
            );
            for (entry, metadata) in rows {
                assert_eq!(entry, store.get(entry.id).unwrap().unwrap());
                assert_eq!(metadata, store.entry_metadata(&entry).unwrap().unwrap());
            }
        }
        // A question consisting only of stop words uses the same ranked
        // read as an empty literal query. It must forget the previous filter.
        assert_eq!(
            store
                .retrieve_relevant_assessed(&Scope::Global, "how", 10, 2)
                .unwrap(),
            store.retrieve_assessed(&Scope::Global, "", 10, 2).unwrap()
        );
        store
            .db
            .execute("UPDATE entries SET source_refs='bad' WHERE id=2", [])
            .unwrap();
        assert!(store
            .retrieve_assessed(&Scope::Global, "build", 10, 2)
            .is_ok());
        assert!(matches!(
            store.retrieve_assessed(&Scope::Global, "build", 10, 3),
            Err(Error::Invalid("memory source refs"))
        ));
    }

    #[test]
    fn scope_pages_seek_past_duplicates_and_deleted_cursor_keys() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(scope,key,value,source,revision,created,expires) VALUES
             ('project:b','one','a','user',1,1,NULL),
             ('project:b','two','a','user',1,1,2),
             ('project:b:child','one','a','user',1,1,2),
             ('task:b','one','a','user',1,1,NULL);",
            )
            .unwrap();
        let (first, cursor) = store.list_scopes(None, 1).unwrap();
        assert_eq!(first, [Scope::Project("b".into())]);
        assert_eq!(cursor.as_deref(), Some("project:b"));
        store
            .db
            .execute("DELETE FROM entries WHERE scope='project:b'", [])
            .unwrap();
        let (second, cursor) = store.list_scopes(cursor.as_deref(), 1).unwrap();
        assert_eq!(second, [Scope::Project("b:child".into())]);
        assert_eq!(cursor.as_deref(), Some("project:b:child"));
        let (third, end) = store.list_scopes(cursor.as_deref(), 1).unwrap();
        assert_eq!(third, [Scope::Task("b".into())]);
        assert!(end.is_none());
        assert_eq!(
            store.list_scopes(Some("task:b"), 2).unwrap(),
            (vec![], None)
        );
        // The first page must still see malformed empty scope names.
        store
            .db
            .execute("UPDATE entries SET scope='' WHERE scope='task:b'", [])
            .unwrap();
        assert!(matches!(
            store.list_scopes(None, 1),
            Err(Error::Invalid("scope cursor"))
        ));
    }

    #[test]
    fn scope_pages_check_the_lookahead_text_before_returning_a_cursor() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(scope,key,value,source,revision,created) VALUES
             ('global','one','a','user',1,1),
             ('project:a','one','a','user',1,1),
             (CAST(x'FF' AS TEXT),'one','a','user',1,1);",
            )
            .unwrap();
        let (_, cursor) = store.list_scopes(None, 1).unwrap();
        assert_eq!(cursor.as_deref(), Some("global"));
        assert!(matches!(
            store.list_scopes(cursor.as_deref(), 1),
            Err(Error::Database(rusqlite::Error::Utf8Error(0, _)))
        ));
        assert!(matches!(
            store.list_scopes(None, 2),
            Err(Error::Database(rusqlite::Error::Utf8Error(0, _)))
        ));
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
            STORE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }
    fn legacy_database(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        {
            // Exactly the schema-1 layout an earlier coordinator wrote.
            let db = Connection::open(path).unwrap();
            db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value INTEGER NOT NULL);
              INSERT INTO settings VALUES('schema',1),('generation',7),('paused',0);
              CREATE TABLE entries(id INTEGER PRIMARY KEY,scope TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,source TEXT NOT NULL,revision INTEGER NOT NULL,created INTEGER NOT NULL,expires INTEGER,UNIQUE(scope,key));
              CREATE TABLE derived(entry_id INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,value TEXT NOT NULL);
              INSERT INTO entries VALUES(3,'global','tone','short replies','user-ev',2,5,NULL);").unwrap();
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[test]
    fn schema_one_file_migrates_in_place_and_keeps_every_entry() {
        let dir = private_dir();
        let path = dir.join("memory.sqlite");
        legacy_database(&path);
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
        let dir = private_dir();
        let path = dir.join("memory.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY,value INTEGER NOT NULL);
            INSERT INTO settings VALUES('schema',3);",
        )
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            Store::from_connection(db),
            Err(Error::Invalid("unsupported memory schema"))
        ));
        assert!(std::fs::read(&path).unwrap() == before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_settings_do_not_restore_retrieval_on_reopen() {
        for key in ["paused", "generation", "schema"] {
            let mut store = Store::in_memory().unwrap();
            save(&mut store, put(Scope::Global, "paused note"));
            store.set_paused(true).unwrap();
            store
                .db
                .execute("DELETE FROM settings WHERE key=?1", [key])
                .unwrap();
            assert!(Store::from_connection(store.db).is_err(), "missing {key}");
        }
    }

    #[test]
    fn lost_pause_setting_cannot_acknowledge_a_change_or_advance_generation() {
        let mut store = Store::in_memory().unwrap();
        store
            .db
            .execute("DELETE FROM settings WHERE key='paused'", [])
            .unwrap();
        assert!(store.set_paused(false).is_err());
        assert!(store.paused());
        assert_eq!(store.generation, 0);
        let generation: i64 = store
            .db
            .query_row(
                "SELECT value FROM settings WHERE key='generation'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(generation, 0);
    }

    #[test]
    fn late_index_error_rolls_back_the_whole_schema_upgrade() {
        let dir = private_dir();
        let path = dir.join("memory.sqlite");
        legacy_database(&path);
        let db = Connection::open(&path).unwrap();
        db.execute("CREATE TABLE entries_scope_expiry(dummy INTEGER)", [])
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(Store::from_connection(db).is_err());
        assert!(std::fs::read(&path).unwrap() == before);
        Connection::open(&path)
            .unwrap()
            .execute("DROP TABLE entries_scope_expiry", [])
            .unwrap();
        let store = Store::open(&path).unwrap();
        assert_eq!(store.get(3).unwrap().unwrap().value, "short replies");
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn metadata_does_not_follow_a_reused_row_id_into_another_note() {
        let dir = private_dir();
        let path = dir.join("memory.sqlite");
        let mut writer = Store::open(&path).unwrap();
        save(&mut writer, put(Scope::Global, "first note"));
        let reader = Store::open(&path).unwrap();
        let listed = reader.get(1).unwrap().unwrap();
        save(
            &mut writer,
            Change::Delete {
                id: listed.id,
                expected_revision: listed.revision,
            },
        );
        let review = writer
            .propose_with(
                put(Scope::Global, "second note"),
                suggested(&["evt:second"]),
            )
            .unwrap();
        let approved = writer.approve(review.id, &review.digest).unwrap();
        writer.commit(approved, listed.created_at).unwrap();
        let current = reader.get(listed.id).unwrap().unwrap();
        assert_eq!(
            (current.revision, &current.key),
            (listed.revision, &listed.key)
        );
        assert!(reader.entry_metadata(&listed).unwrap().is_none());
        assert_eq!(
            reader.entry_metadata(&current).unwrap().unwrap().provenance,
            suggested(&["evt:second"])
        );
        drop((reader, writer));
        std::fs::remove_dir_all(dir).unwrap();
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
    fn literal_filter_agrees_with_sqlite_for_unicode_binary_and_oversized_values() {
        use rusqlite::types::Value;
        let store = Store::in_memory().unwrap();
        let mut stmt = store
            .db
            .prepare(
                "SELECT coalesce(instr(lower(?1),lower(?2))>0,0),
                        memory_literal(CAST(?1 AS TEXT),?2)",
            )
            .unwrap();
        let longest = "a".repeat(MAX_LITERAL_BYTES);
        let oversized = format!(
            "{}Rust编译{}",
            "x".repeat(MAX_VALUE_BYTES - 2),
            longest.to_ascii_uppercase()
        );
        for value in [
            Value::Text("Aİcode KIT café 中文𠮷 %_ RuST\0after".into()),
            Value::Blob(b"\xff\x80\x00rUsT\xff".to_vec()),
            Value::Text(oversized),
            Value::Integer(1234),
            Value::Real(-5.25),
            Value::Null,
        ] {
            for query in [
                "rust",
                "Rust编译",
                "编译",
                "é",
                "É",
                "KIT",
                "Kit",
                "Aİ",
                "𠮷",
                "%_",
                "AFTER",
                "123",
                ".25",
                &longest,
            ] {
                let (sql, actual): (bool, bool) = stmt
                    .query_row(params![value, query], |row| Ok((row.get(0)?, row.get(1)?)))
                    .unwrap();
                assert_eq!(actual, sql, "{query:?}");
            }
        }
    }

    #[test]
    fn literal_pages_validate_matching_lookahead_but_skip_unrelated_corruption() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created) VALUES
             (1,'global','bad',CAST(x'FF0052757374' AS TEXT),'user',1,1),
             (2,'global','good','Rust 编译','user',1,2);",
            )
            .unwrap();
        let page = |query| store.list_page(&Scope::Global, query, 3, 1, None, true);
        assert_eq!(page("编译").unwrap().next_cursor, None);
        assert!(matches!(
            page("RUST"),
            Err(Error::Database(rusqlite::Error::Utf8Error(3, _)))
        ));
        store
            .db
            .execute("UPDATE entries SET value=x'52757374' WHERE id=1", [])
            .unwrap();
        assert!(matches!(
            page("rust"),
            Err(Error::Database(rusqlite::Error::InvalidColumnType(3, _, _)))
        ));
        assert_eq!(page("编译").unwrap().entries[0].id, 2);
        store
            .db
            .execute("UPDATE entries SET value='other' WHERE id=1", [])
            .unwrap();
        assert_eq!(page("rust").unwrap().next_cursor, None);
        assert_eq!(page("OTHER").unwrap().entries[0].id, 1);
    }

    #[test]
    fn literal_filter_is_available_only_to_direct_statements() {
        let mut store = Store::in_memory().unwrap();
        save(&mut store, put(Scope::Global, "Rust 编译"));
        store
            .db
            .execute_batch(
                "CREATE VIEW indirect_search AS SELECT memory_literal(value,'rust') FROM entries;",
            )
            .unwrap();
        for trusted in [true, false] {
            store
                .db
                .pragma_update(None, "trusted_schema", trusted)
                .unwrap();
            assert!(store.db.prepare("SELECT * FROM indirect_search").is_err());
            assert_eq!(store.search(&Scope::Global, "RUST", 3, 1).unwrap().len(), 1);
        }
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
    fn schema_two_adds_page_indexes_without_rewriting_reviewed_memory() {
        let mut original = Store::in_memory().unwrap();
        save(&mut original, put(Scope::Global, "existing note"));
        save(&mut original, expiry(1, Some(50)));
        original.set_paused(true).unwrap();
        let entry = original.get(1).unwrap().unwrap();
        let generation = original.generation;
        // Simulate a schema-2 file from before indexed management paging.
        original
            .db
            .execute_batch("DROP INDEX entries_scope_id; DROP INDEX entries_scope_expiry;")
            .unwrap();
        let store = Store::from_connection(original.db).unwrap();
        let columns = |name: &str| {
            store
                .db
                .prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
                .unwrap()
                .query_map([name], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert_eq!(columns("entries_scope_id"), ["scope", "id"]);
        assert_eq!(columns("entries_scope_expiry"), ["scope", "expires"]);
        assert_eq!(store.generation, generation);
        assert!(store.paused());
        let page = store
            .expiring_page(&Scope::Global, 10, 50, None, 1, None)
            .unwrap();
        assert!(page.paused);
        assert_eq!(page.entries[0].id, entry.id);
        assert_eq!(page.entries[0].revision, entry.revision);
        assert_eq!(store.list(&Scope::Global, 10, 1).unwrap(), [entry]);
    }

    #[test]
    fn page_cursor_is_exclusive_across_id_extremes_gaps_and_filtered_rows() {
        let store = Store::in_memory().unwrap();
        store
            .db
            .execute_batch(
                "INSERT INTO entries(id,scope,key,value,source,revision,created,expires) VALUES
              (1,'global','old','match%','user',1,1,NULL),
              (2,'project:elsewhere','other','match%','user',1,1,NULL),
              (3,'global','expired','match%','user',1,1,10),
              (4,'global','skip','matchX','user',1,1,NULL),
              (5,'global','middle','MATCH%','user',1,1,NULL),
              (9223372036854775807,'global','new','Match%','user',1,1,NULL);",
            )
            .unwrap();
        let page = |before, expired| {
            let page = store
                .list_page(&Scope::Global, "match%", 10, 1, before, expired)
                .unwrap();
            (
                page.entries
                    .into_iter()
                    .map(|row| row.id)
                    .collect::<Vec<_>>(),
                page.next_cursor,
            )
        };
        assert_eq!(page(None, false), (vec![i64::MAX], Some(i64::MAX)));
        assert_eq!(page(Some(i64::MAX), false), (vec![5], Some(5)));
        assert_eq!(page(Some(6), false), (vec![5], Some(5)));
        assert_eq!(page(Some(5), false), (vec![1], None));
        assert_eq!(page(Some(5), true), (vec![3], Some(3)));
        assert_eq!(page(Some(3), true), (vec![1], None));
        assert_eq!(page(Some(1), true), (vec![], None));
        for id in [0, i64::MIN] {
            assert!(matches!(
                store.list_page(&Scope::Global, "", 10, 1, Some(id), true),
                Err(Error::Invalid("retrieval bounds"))
            ));
        }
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
