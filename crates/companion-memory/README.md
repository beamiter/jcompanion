# Explicit scoped memory

This crate stores only reviewed structured entries. It does not inspect terminal
output, files, credentials, old application profiles or a network endpoint.

## Review contract

1. The daemon receives an explicit request or a model *proposal* and validates its
   originating connection, context revision and exact requested scope.
2. `Store::propose` returns a bounded in-memory review, with a SHA-256 digest of
   the exact change and generation. Nothing has been persisted yet.
3. The UI displays the scope, target and proposed change. It keeps the
   digest for approval. Expiry, rename and kind reviews identify the target
   by metadata and show both the existing and proposed deadline, key or kind.
   Only a real user approval action may call `approve`. It returns a private,
   single-use value.
4. `commit` checks the originating store, generation and record revision inside
   a SQLite transaction. Only a successful transaction means "remembered".

The API is a trust boundary between application components, not protection from
malicious code running inside the daemon or another malicious same-UID process.
Do not expose `approve` as a model-callable tool. Bind UI review IDs to the source
connection and original context; an ID/digest supplied by the model is not consent.

## Scope and management

`Global`, `Project(id)` and `Task(id)` are disjoint. Retrieval does not silently
union global or other-project entries. IDs are opaque validated identifiers,
not directories to open. `retrieve` is the model-read entry point and refuses
when paused; a separate current context grant is still required at the daemon.

Explicit management uses `get`, `list`, `search`, or `list_page`. Pausing memory
does not prevent the user from inspecting or deleting it. `list_page` supports
expired entries and a stable descending-ID cursor, so all entries remain
reachable. Search treats user input as literal text, never SQL/FTS syntax.
SQLite case folding here covers ASCII; other Unicode matches exactly.

For a previously listed entry, `entry_metadata` matches all stored entry
fields in the same statement that reads provenance and confidence. SQLite
may reuse a deleted ID for another entry at revision 1. A changed key,
body, source event, creation time or deadline returns `None` even if the
scope, ID and revision still match.

`index_page` lists metadata. `search_index_page` adds matched fields.
With `SearchOptions::default()`, the store skips excerpt construction.
Set `include_excerpt` to true to request excerpts. Both methods apply
kind and expiry filters before the page limit of 1–20 entries.
The pause state, entries, revision-specific
metadata and matching lookahead share one SQLite snapshot. A caller can
continue with the same scope and filters and the returned `next_before_id`.
The cursor excludes that ID.

`duplicate_page` checks a specific entry ID and revision in one explicit
scope. A missing entry, a different scope or a changed revision returns
`Error::Conflict`. The target stays separate from the results, even when
there are no matches. Both the target and the other entries contain only
management metadata. The view remains available while retrieval is paused.

SQLite compares the stored bodies byte for byte. Case, whitespace and
Unicode normalization differences matter. Keys, kinds, confidence and
expiry do not affect equality. Expired targets and matches are included.
No similarity score, digest or separate duplicate index is stored.

Request 1–20 matches in descending ID order. Pass `next_before_id` back
with the same scope, target ID and revision to continue strictly below
that ID. Each call rechecks the target, pause state, visible matches and
one matching lookahead in a single read transaction. SQLite filters
before the limit and the store borrows each selected body for validation.
This read never edits, merges or deletes entries.

A search must contain non-whitespace text and fit in 256 UTF-8 bytes.
Leading and trailing spaces are significant. `index::literal_match` keeps
the original spelling of the first body match and up to 32 Unicode
characters on either side. A key-only hit shows the first 64 body
characters. An ellipsis marks each omitted end. The store borrows the
body to build the excerpt and returns no source ID or evidence references.
Treat excerpts as private because a short value can fit in full.

`index_stats` counts one scope using the same SQLite snapshot for entries
and the pause flag. It returns five rows in a fixed order, including zero
counts for missing kinds. The order is `note`, `preference`,
`project_knowledge`, `experience`, `procedure`.

Times are Unix milliseconds. A deadline at or before `now` is expired.
Entries without deadlines stay active. The `expiring_soon` count is part
of `active` and covers deadlines strictly after `now` and through
`now + 604800000` (seven days). `next_expiry_at` is the earliest future
deadline even if it falls outside that window. It is absent if none remain.

The summary query selects only kind and expiry. It never decodes entry
keys, bodies, source IDs or evidence. It checks the selected fields and
the pause setting, so a successful summary does not verify stored text.
Invalid scopes, unknown kinds, invalid timestamps, a corrupt pause setting
or more than 4,096 rows in the requested scope cause an error. No partial
counts are returned.

`expiring_page` returns up to 20 metadata entries for one scope and an
optional kind. Set a page size of 1–20. Only deadlines strictly after
`now` and at or before `before_or_at` qualify. An upper bound at or before
`now` yields an empty page with the current pause state. All timestamps
are Unix milliseconds in the range 0 through SQLite's signed integer
maximum.

Entries are ordered by earliest deadline, then smallest ID. Start with
`after = None` and continue with `next_after`, keeping the scope, kind
and upper bound fixed. The cursor excludes the last returned pair
`(expires_at, id)` and appears only if another matching entry exists.
Its ID must be positive and its deadline cannot exceed the upper bound.
New pages see a fresh snapshot. Advancing `now` skips newly expired rows
and deleting the cursor entry does not prevent continuation.

SQLite ranks only timestamps and IDs in the requested scope. The store
checks the selected entries and one matching lookahead using the same
validation as `index_page`. Bodies, source IDs and evidence stay local.

Scope discovery, page and metadata lookups, pause checks and retrieval reuse
prepared statements. Each call binds the scope and other parameters again,
so later pages see edits and deletions. After the first scope page, SQLite
seeks past the cursor in the scope index. A cursor still works after the
last entry in that scope has been deleted.
The page query checks one extra matching row to establish the continuation
cursor. That row must pass the same validation as the entries on the page.

For literal body searches, the store registers a direct-only SQLite function
on its own connection. It reuses a `memchr` searcher for the bound query
during the scan. Queries without ASCII letters search the original bytes.
Other queries use a bounded buffer to fold ASCII, with overlap for oversized
records. SQLite still filters by scope and expiry before returning results.
Only matching rows are decoded, preserving the original handling of malformed
text. No search index, user-defined function or query text is saved in the
database. Schema objects such as views cannot invoke the function.

Literal retrieval and questions with no scoring terms rank IDs and small
metadata fields after applying scope, expiry and any literal filter. The
same SQL statement then loads each selected entry by ID. This keeps long
values and source references out of the sort while preserving one snapshot
for the pause flag, revision, text and assessment.

For a dialogue question, `retrieve_relevant_assessed` scores distinct whole
words and adjacent CJK character pairs in the key and value. A question with
just one Han character, such as “猫？”, searches for that character. Longer
questions still use pairs. The scorer skips common question words such as
“how”, “如何” and “请问”. A long question keeps eight opening terms and eight
more from the end. A term counts once even if it appears in both fields.

The daemon uses each granted scope once, in order of first appearance, even
if a client repeats a scope in its request. The store scans the unexpired entries
of the granted scope in one SQLite snapshot and retains only the top results.
During the scan, the scorer borrows each row's text from SQLite. It validates
the full entry, provenance, and confidence even when the row will be discarded.
For longer fields, `simdutf8` accelerates UTF-8 validation on supported CPUs.
Malformed text goes through the standard validator to preserve the SQLite
column number and precise UTF-8 error.
Only candidates entering the current top results need owned text. A replacement
can reuse the outgoing entry's string buffers. Source identifiers are decoded
into reusable storage and replaced for each row. All scratch space belongs to
one query.

Each matching term scores one point. Adjacent terms earn one extra point
when joined in both the question and the same memory field. For example,
“窗口渲染” earns more than scattered pairs. A question that separates
“窗口 渲染” or “Rust 编译” with spaces, tabs or full-width spaces also
rewards “窗口渲染” or “Rust编译” in the same order.
For ASCII names like `EVA_COMPANION_SOCKET`, `companion-memory`,
`Cargo.toml`, `task:build` and `std::env`, the bonus requires the same
connector between the two terms. Separate words still score individually.
Each new term can link to its immediate predecessor, so
“cargo test cargo build” rewards both commands. At most 15 such pairs are
checked. Repeating a phrase adds no points. Confidence, review time and ID
break ties in that order.
If nothing matches, the same confidence and recency order supplies a fallback.
Literal search keeps all words, including those skipped for questions.

`preview_relevant(scope, question, now, limit)` returns the same entries in
the same order as `retrieve_relevant_assessed` for one scope and snapshot.
`RecallPreview::matched` is true when at least one active entry scores a
positive match. Empty results, questions without scoring terms and fallback
results all set it to false. The storage API accepts up to 8,192 UTF-8
bytes without NUL and a limit from 1 to 100. A paused store returns
`Error::Paused`. An entry expiring at `now` is already excluded.

Preview scores borrowed text locally and retains only `IndexEntry` metadata,
including keys. It returns no bodies, excerpts, source event IDs or evidence
references. The read saves no question and grants no model access. A later
turn can see different results after a review, expiry or confidence decay.

`explain_relevant(scope, question, now, limit)` adds `term_hits` and
`phrase_hits` to each selected entry and its revision metadata. Their sum
is the relevance score used during that same scan. Equal scores still
use confidence, recency and ID, regardless of how the points split.
Both counts are zero for every fallback row. An empty scope yields no rows.

The coordinator uses the full local entries to measure encoded context
size. Keep bodies, source IDs and evidence inside the coordinator. Use
`preview_relevant` for a metadata-only view when sizing is unnecessary.

A CJK-only question scans the original values. When the other terms are
ASCII words, recall folds ASCII in a single reusable buffer. The two
Unicode exceptions `İ` and `K` trigger full lowercase conversion, as do
non-ASCII words that require it. The scorer prepares a `memchr` substring
searcher for each term once per question. It checks the Unicode boundaries
of each word occurrence as it scans, continuing past partial matches such
as “rust” inside “trust”. The searchers and buffer live for one query and
add no stored index.

Updates and deletes require a matching revision. All changes advance the store
generation and invalidate outstanding reviews. Deletion and edits clear local
derived rows. Clearing is reviewed and scoped; deleting global preferences does
not silently delete task/project entries. Existing application memories are not
automatically imported or modified.

## Provenance (schema 2)

Schema 2 adds per-entry provenance: origin (`user`, or `eva_suggestion` for an
entry Eva proposed and the user approved), kind (`note`, `preference`,
`project_knowledge`, `experience`, `procedure`) and up to 8 cited evidence identifiers.
`propose_with` covers provenance in the review digest; `propose` keeps the
original digest shape. `retrieve_evidenced` returns entries with provenance
under the same paused/expiry/scope rules as `retrieve`. A schema-1 database is
migrated in place by one additive transaction (existing entries become user
notes without sources); a failure leaves it at schema 1. An older coordinator
refuses schema 2 rather than guessing ("unsupported memory schema"), so rolling
back the binary disables memory instead of corrupting it. The wire
`MemoryEntry` keeps its original fields. Hosts can request provenance through
`MemoryManagementMetadataV1`.

## Reviewed kind changes

`Change::SetKind { id, expected_revision, expected_kind, new_kind }` changes
one entry's classification through `propose`, `approve` and `commit`. Read the
current kind from `entry_metadata` for the exact revision. Both kinds are
required and must differ. The digest binds them to the complete original
entry. The store checks the original kind at proposal and again inside
the commit transaction. A mismatch returns `Error::Conflict`, even when
another writer left the revision unchanged.

The ID, scope, key, body, creation time, deadline, origin, source event
and evidence stay intact. Confidence retains its assessment time and decay
policy. The revision and generation advance, the update time changes and
derived rows are cleared. Kind filters and counts reflect the new kind.
Expired entries remain expired. Pausing memory blocks kind changes and
invalidates pending reviews. The database stays at schema 2.

## Reviewed key changes

`Change::Rename { id, expected_revision, new_key }` changes the key of one
entry. Use `propose`, `approve` and `commit` with the current revision.
Keys are case-sensitive and allow 1–128 ASCII letters, digits, underscores,
hyphens, periods or colons. The new key must differ from the current one.
A key already used in the same scope causes `Error::Conflict`, even when
its entry is expired. The same key in another scope is allowed.

The review digest covers the complete original entry and the proposed key.
Commit verifies the original entry and checks the key again inside the
transaction. The ID stays fixed, the revision and generation advance, the
update time changes and derived rows are cleared. Searches use the new key.
The body, deadline, creation time, provenance and evidence stay intact.
The original confidence, assessment time and decay policy follow the new
revision. Renaming an expired entry leaves it expired. Pausing memory
blocks renames and invalidates outstanding reviews.

## Reviewed expiry changes

`Change::SetExpiry { id, expected_revision, expires_at }` changes one
entry's deadline through `propose`, `approve` and `commit`. A deadline is
an absolute Unix timestamp in milliseconds. It must still be strictly in
the future at commit. Use `None` to remove a deadline. When deserializing
this storage change, that requires an explicit JSON null. Omitting the
field is invalid. The IPC request uses the dedicated `MemoryExpiry` type
with an explicit `Never` choice.

An expired entry can become active again. An unchanged deadline is
rejected and pausing memory blocks expiry changes. The store includes
the complete original entry in `Review::target` and binds it to the review
digest. At commit it verifies that entry again, so a replacement with the
same ID and revision but a different body cannot inherit the approval.
Keep this internal review private. The coordinator sends only the
management metadata, proposed deadline and approval information for this
operation.

The transaction advances the entry revision and store generation, records
the update time and clears derived rows. It preserves creation time, scope,
key, body, provenance, source ID and evidence. Only the confidence and decay
policy belonging to the reviewed revision carry forward. The original
assessment time stays fixed, so extending a deadline never restarts decay.
The database stays at schema 2.

## Reviewed confidence

An entry can carry an explicit user assessment from 0 to 1000 permille. The
existing propose, review and approve flow binds the target entry revision and
the exact assessment. `MemoryConfidenceV1` negotiates the `SetConfidence`
change and optional confidence metadata. Legacy metadata frames keep their
existing serialized fields.

```sh
jcompaniond --memory-confidence 42 --scope project:my-project --value 750 \
  --half-life-ms 2592000000 \
  --socket /path/to/the/local/eva.sock
```

The CLI connects through the authenticated host IPC. It reviews management
access when needed, displays the exact entry and change with terminal-safe
Unicode escaping, and asks for approval. Use `--value unknown` to clear an
assessment. Cancelling preserves the stored entry. Global, project and task
scopes use the existing management permission flow.

Confidence and its assessment timestamp are stored beside the exact entry
revision. A confidence edit advances that revision and preserves the recorded
update time. The review contains the exact target body, and commit checks
that body again. A body correction clears its prior assessment and derived
state. An older schema-2 writer's revision change makes any older assessment
ineligible for retrieval. The additive sidecar keeps the database at schema 2.

Literal retrieval sorts confidence weight first, then the most recent body,
key, kind or expiry update time and stable ID. Unknown confidence has neutral weight
500 and remains unknown in metadata. The confidence weight never changes
expiry or scope.
Management pagination keeps its stable descending-ID cursor. Consented text
contexts carry the optional user assessment. Retrieval consent and pause keep
their existing authority.

`--half-life-ms` opts into an explicitly reviewed decay interval. The effective
retrieval weight halves after each complete interval from the assessment time.
A base weight of 900 becomes 450 after one interval and 225 after two. The
stored assessment stays at 900. Context and management metadata carry both the
chosen interval and current effective weight. A future timestamp has zero
elapsed age, and integer shifts bound very old weights at zero. Omitting the
interval keeps a fixed weight. Clearing confidence removes its decay policy.
Expiry is checked before ranking. Older schema-2 writers keep their original
data format, and stale revision-bound decay sidecars are ignored.

## Storage and limits

The database requires an existing private non-symlink directory and private
regular file, uses foreign keys, secure-delete, DELETE journal and FULL
synchronization. SQLite busy waits are bounded to 250 ms. No extensions load.
Same-UID path races are not a strong sandbox guarantee.

Only an empty database receives default settings. Opening an existing
store requires its schema version, generation and pause setting. A lost
pause setting cannot silently resume retrieval. Setting pause also
requires the existing row to contain a valid flag.

First open, migration from schema 1, index creation and metadata table
creation share one write transaction. A late error rolls the entire schema
change back. For files using WAL, the store checks settings before changing
the journal mode. If a reader prevents the switch to DELETE mode, the
upgrade has not started. SQLite handles the journal mode separately, so
a successful switch can persist even if a later schema change fails.

Limits: 4,096 entries, 8,192 UTF-8 bytes per value, 32 pending reviews, 256-byte
literal search query and 100 entries per internal page. IPC must additionally
bound the **serialized** response size (JSON escaping may expand values), not
merely count entries, and return an accurate cursor when shortening a page.

An entry's confirmed consent status means it passed this review path, not that
the stored proposition is objectively true. Source event, revision and expiry
remain visible. There is no automatic cloud persistence, vector database or
claim of revoking data already sent to a provider. Raw original material is not
silently retained as a memory.

## Verification

Run `cargo test -p companion-memory` and
`cargo clippy -p companion-memory --all-targets -- -D warnings` from the workspace.
Tests cover scope isolation, proposals versus committed memory, exact digest
approval, stale/cross-store approval, record CAS, DB-write failure, expiry,
pause, literal keyword search, persistent reopening, concurrent-generation
conflicts, deletion of derived records, pagination of expired records,
confidence ranking, decay boundaries and future timestamps, body-revision
invalidation and schema-2 compatibility. Literal filtering is checked against
SQLite's `instr(lower(value),lower(query))`, including embedded NULs, binary
values and oversized rows. Tests also exercise both trusted schema settings.
Search page tests cover combined filters, literal wildcard characters,
multibyte excerpts, JSON escaping and corrupt matching lookahead rows.
Summary tests cover empty and paused scopes, expiry boundaries through
SQLite's maximum integer timestamp, invalid inputs and the capacity limit.
Deadline pagination tests cover ties, kind filters, expired and deleted
cursor entries, paused read-only access and corrupt lookahead rows.
Duplicate checks cover exact Unicode and whitespace comparisons, scope
and revision conflicts, expired entries, matching lookahead validation and
pagination through 4,096 entries with maximum-size bodies.
Expiry review tests cover reactivation, explicit removal, deadline
boundaries, reused IDs, stale approvals, preservation of assessed confidence
and decay, stale sidecars and transaction rollback on a write failure.
Rename tests cover key validation, same-scope conflicts during review or
commit, cross-scope names, ID reuse, expired entries and preserved metadata.
Kind tests cover digest binding, conflicting writes without a revision
change, ID reuse, pause, cancellation, expiry, evidence and decay.
Preview tests check retrieval order and every returned field across scan
directions, decay, expiry, scope boundaries, fallback and corrupt rows.
These are database/API tests, not native UI or live model validation.

`tests/memory_confidence_contracts.py` exercises normal framed daemon IPC and
the actual CLI, including unnegotiated clients, corrections, cancellation,
restart, project isolation and retrieval revocation.

### Measuring full-scope recall

```sh
cargo run --locked --release -p companion-memory --example recall_bench
cargo run --locked --release -p companion-memory --example recall_bench -- --cited
cargo run --locked --release -p companion-memory --example recall_bench -- --scopes
```

The first two commands create a fresh in-memory project with 4,096 synthetic
entries. The default case uses 8,084 bytes of bilingual filler per entry.
The `--cited` case uses 94 bytes of filler, a unique suffix, and eight
distinct evidence identifiers per entry. Only the oldest entry includes
the target phrase. Five questions and two literal requests run nine times
each with a result limit of four. The `Recent` request has an empty filter
and `Literal` matches all rows by body text. The example checks all returned
IDs and, for cited entries, their suffixes and evidence identifiers.

The `--scopes` run puts each of the 4,096 entries in a distinct project.
It walks all scope pages nine times, using the daemon's page size of 16 and
checking every name and continuation cursor. Each mode reports median wall
time excluding setup, insertion and result checks. Compare the same example
on the same machine under a similar workload. No real profile is opened.

### Measuring scope statistics and upcoming deadlines

```sh
cargo run --locked --release -p companion-memory --example stats_benchmark
cargo run --locked --release -p companion-memory --example stats_benchmark -- --expiring
```

Both modes use in-memory stores with 4,096 synthetic entries each and
96-byte or 8,190-byte values. Each store contains all five kinds, with
deadlines at the expiry and seven-day boundaries, just beyond the window,
or absent.

The default run compares counting 205 metadata pages (up to 20 entries
each) with one `index_stats` call. It checks all counts and the next expiry.
With `--expiring`, the baseline reads 154 pages of active entries, selects
the 1,024 deadlines in the next seven days and sorts them. The example
compares the first 20 results against a single `expiring_page` call,
checking each timestamp, ID and the continuation cursor. This comparison
measures the first page only.

After warming both paths, the example alternates their order over 21 pairs.
It checks each result and its pause state outside the timer.
Median wall times exclude setup and result checks. This measures storage
calls only, without daemon IPC or CLI startup.

Dependency API: <https://docs.rs/rusqlite/0.41.1/rusqlite/>.
