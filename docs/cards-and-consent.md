# Dialogue, memory and explicit context cards

The daemon now connects the local coordination protocol to the reviewed SQLite store and bounded Responses worker. GUI adapters own real text/review controls; no text is sent to a PTY. Protocol type declarations are authoritative.

## Context registration
A native GUI publishes `ContextObserved` from its actual pane/project/task/revision. An independent companion card can use `pane_id=companion-card` with no task/project. The host ID must match the bound connection. Dialogue and memory review operations require the exact current ContextRef, not merely the same host. Context change invalidates pending memory approvals and selected-text consent. Replies always carry original context. Late generation is labeled `generated_for_previous_context` and must remain in its original source card; it is never permission to attach content to the newly active pane/project.

## Explicit selection

The shared native host checks each incoming selection review against the
current pane, task, project and revision, as well as the latest capture's
source, timestamp and text. It keeps a digest for that comparison while
waiting. Starting a replacement capture retires the previous review.
Workspace upload progress and reviews must match the active packet.
Switching panes discards queued review text. A completed dialogue reply
still belongs to its original card, even when the pane changed after the
reply entered the queue. Starting a new turn clears the previous source
preview and progress.

`ContextAccessRequested` includes only user-selected text <=4096 bytes, source_event_id and Unix captured_at_ms (at most5min old). It is local review data, not a provider call. The daemon returns `ContextAccessReview` containing a random consent_id. UI shows the exact text/source/scope and only a deliberate approve action sends `ContextAccessGranted`. A subsequent DialogueStart may include that exact SelectionEvidence once, within60s, in the same current context. A guessed consent string, changed text, expired review or changed context is rejected. No filesystem, scrollback, clipboard, screenshot or raw-audio collector exists.

One-time approval covers the question and any bounded read-only tool rounds it needs. The selected text, question, answer, tool results and encrypted reasoning stay out of later requests. Hosts that negotiate `conversation_context_v1` can send `ConversationSelectionGrant` for the exact current review when the user chooses to reuse those materials. The daemon keeps the evidence in memory for 30 minutes in the original conversation and exact context revision. A new capture, changed context, lock, lost desktop observer, pause, clear or revocation ends that grant and cancels any in-flight turn that depends on it.

Open a failed Block's menu in Anvil, Forge, Ember or Frost and choose **Analyze failure with Eva**. The preview presents the command, exit status and a bounded excerpt of the retained output. In Aether, choose **Review failed command output** in the work card to see the output excerpt. The review contains up to 4096 UTF-8 bytes. The reviewed text goes to Eva only when the user sends it in the originating pane's context.

## Dialogue
The shared host keeps only the newest unread progress update for a turn.
When the answer arrives it replaces that update. Starting a new conversation
or clearing the current one routes earlier answers to their original cards
even in the same pane and revision. This includes answers waiting to be displayed.
After cancellation the host suppresses pending updates for that turn and
keeps the actual outcome, including an answer already completed. A successful
conversation move or import also retires unread answers from the previous
conversation. A subsequent turn can still display its own progress and answer.

DialogueStart carries explicit user text <=8192 bytes. A missing or invalid private `PROFILE/provider.json` leaves the work card in local mode. Enabled config rejects duplicate and unknown fields and checks the file owner and mode. The worker resolves credentials when dispatching an enabled provider request. The provider adapter README lists the exact configuration. The [implementation record](evidence/eva-plan-2026-11-30.md) includes the real connection, usage, and dialogue results.

One text request is in-flight at a time. Context and source peer are retained in the turn ledger; reconnect does not replay old turns. Cancel requests remain pending until the bounded worker exits. `generated` and `DialogueDisplayed` are separate; generation never implies task success or actual audio playback. Model gesture/intent proposals do not execute actions or override behavior. A memory proposal is shown as **pending review, not saved**, and cannot invoke memory approval.

With `conversation_context_v1`, each connection keeps up to 32 working conversations keyed by pane, task and project. Returning to a scope on the same connection selects its existing conversation. A new turn can include up to six completed user and assistant pairs from the last eight hours, capped at 8 KiB after JSON encoding. Historical replies never become current evidence for tool or task decisions. Turns that carry independently authorized memory stay local to the dialogue card, and opaque reasoning is sent only inside one tool loop. Earlier turns are trimmed when the full request reaches its size limit.

Hosts with `conversation_compaction_v1` retain up to 64 source references per working conversation. Eva can include excerpts of up to 16 additional exchanges in the same model request, limited to 4 KiB after encoding. The excerpts preserve original wording and identify truncated or omitted exchanges. Eva checks the original scope, age and applicable selection consent each time. Pausing suppresses both forms of history, and clearing the conversation removes their sources. Compaction takes no additional model request.

`ConversationControl` inspects, starts, pauses, resumes or clears this working context and revokes selection reuse. The coordinator's `ConversationContext` receipt names the conversation and lists the history turn IDs included in the provider request. Clearing working context preserves the separate read-only dialogue history. Selection grants end when the connection closes. Hosts without this feature keep one-question requests.

Open **Earlier exchanges used** under **Conversation and sources** to read the exact user and Eva messages included in the latest request. The preview clears on a new turn, a context or conversation change, or when the desktop locks or loses its observer. Revoking or expiring a selection grant also clears the preview. The separate local history browser remains the place to inspect older turns.

### Continuing in another window

Open **Continue in another window** in Eva's work card. Create a one-use code in the source window, then paste it in an empty working conversation in the destination. Both windows must use the same explicit project ID or the same task ID with an approved task share and matching project. The code ties the move to the actual source conversation. A conversation without a project or task can continue across a reconnect of the same admitted host, incarnation, surface and pane.

The five-minute code remains valid after the source connection closes. An accepted code moves the conversation's ID and eligible user and assistant exchanges to the destination. The source can start a fresh conversation and read its original local history. A new source turn, changed scope or selection approval, explicit revocation, desktop lock or coordinator restart invalidates the code. Selection grants, turns using one-time or reusable selections, independently authorized memory, tool results and opaque reasoning remain outside the move. The receiving host acquires conversation context only. Existing task execution and approval rights remain bound to their owners.

After a successful move, choose **This pane** and **Load** in the destination's history panel to read the imported exchanges. Hosts that negotiate `transferred_dialogue_history_v1` show those live messages with their original host and pane labels. This view follows the current working conversation. Locking the desktop hides history. After unlocking the same connection, use **Load** to see it again. Task, project and voice history keep their existing scopes.

The host tracks pending imports, exports and revocations for the exact
pane. A failed attempt or a revoked outgoing code cannot hide a successful
import. If you export a fresh code immediately after an import, the host
can deliver the code to the Copy action and the move to the next refresh.

Protocol v1 transfer replies have no individual request IDs. After clearing
or changing a conversation, a pending import in the same context may need
to finish before you can transfer again. If prompted, wait a moment and
try again. Paste the import code again yourself. The host does not retain
or automatically retry submitted codes. You can still revoke an outgoing
code while waiting.

### Models and connection

Hosts that negotiate `provider_controls_v1` show the configured model roles,
estimated Standard rates, remaining local budget and credential status. Quick
and Deep are per-turn choices. The saved Local, On demand, or Limited
suggestions mode is shared across the profile.

A local check sends nothing to the provider. The live test sends a fixed
probe and reserves up to one cent against the profile budget. The card
accepts one check at a time, including while the host queues the request.
If the check cannot be queued, reconnect before trying again.

The card preserves amounts down to one millionth of a dollar. Unknown usage
means the local budget already counts the full reservation for a completed
attempt. To see how much is still pending, use `jcompaniond --usage PROFILE`.
Actual charges depend on the provider's bill.

## Save a new memory

Run `jcompaniond --memory-add --scope global|project:ID|task:ID` in the
coordinator's desktop session. Use `--socket PATH` to select the local
socket. The default kind is `note`. Other `--kind` choices are
`preference`, `project_knowledge`, `experience` and `procedure`.

1. Enter a key of 1–128 ASCII letters, digits or `_-.:` and a single
   nonblank line. Linux terminals can silently truncate long lines, so
   the CLI accepts up to 4,094 UTF-8 bytes there. Pipes allow up to
   8,192 bytes. Leading and trailing spaces in the value are preserved.
   Keep the terminal and its logs private.
   The key and value stay out of the command line.
2. For a project or task, confirm the management scope with `y`. This
   authorizes the local review on this connection only.
3. Check the scope, kind, key and full value on stderr. To save, enter
   the six characters displayed for this review. Enter alone cancels.
   A pasted extra line containing `y` cannot approve the write.

By default, a successful addition prints only the status and kind on stdout,
for example `{"kind":"preference","status":"committed"}`. Cancellation prints
no receipt. A new entry has user origin and revision 1. By default it
has no expiry. If the
same scope already contains that key, even an expired entry, the write
fails. A desktop lock during review, paused memory or a changed store can
also stop the write. If the outcome is unknown, check `--memory-list`
before retrying. Saving does not grant model retrieval or send a model
request. Future retrieval is subject to the usual scope permissions.

## Correct a saved memory

Use `--memory-list` to find the ID and revision. Run
`jcompaniond --memory-edit ID --scope global|project:ID|task:ID --revision N`.
It takes the same optional socket, kind, multi-line and expiry settings as
`--memory-add`. A correction cannot change the key or move the entry.

1. Confirm project or task management when requested. Check the key,
   revision and metadata. Confirm again with `y` to display the current
   value on stderr. No full value is printed before this review.
2. Type a complete replacement. The kind defaults to the existing kind.
   The previous absolute expiry stays in effect unless you change it.
   To renew an expired entry, set `--expires-in` explicitly.
3. Review the proposed value, scope, kind and expiry. Enter the displayed
   six-character code to save. An empty answer cancels. A successful
   edit prints the ID, new revision, kind, status and any expiry on
   stdout. The receipt contains no key or value.

A correction marks the entry as user-authored, replaces its source event
and clears old evidence references, derived data, confidence and decay.
An unchanged replacement with the same kind and expiry settings is rejected.
The CLI verifies the selected record again after the prompt. Reusing a
deleted ID and revision cannot substitute a different record. Another
commit after the proposal invalidates the review. If a review expires
or the record changes, refresh the list before preparing another edit.

### Multi-line input and expiry

For either command, add `--multiline` to enter several lines. Preserve
blank lines and spaces, use a line containing only `.` to finish, and
double the first dot of a line that starts with one. For example, input
`..` for a line containing a literal period. The delimiter is excluded.
Line breaks between lines count as one byte each, including when the
input uses CRLF. The complete saved value must contain a non-whitespace
character and fit in 8,192 UTF-8 bytes. Each input line on a Linux
terminal is limited to 4,094 bytes. EOF before the delimiter cancels
the write with an error.

Use `--expires-in` with one positive whole number and one unit
(`45s`, `30m`, `2h`, `7d`). A day is 24 hours. The CLI fixes the deadline
when preparing the final review. Both the review and receipt give
`expires_at` in Unix milliseconds. A deadline that passes during review
prevents the write. `--expires-in never` explicitly removes an expiry.
Expired entries remain available for management but stop participating
in retrieval. Expiry does not delete the stored value.

## Local memory search

Run `jcompaniond --memory-scopes` to see which scopes contain entries,
including expired ones. It requests one page of names through
`MemoryScopes`. It never requests a scope grant, entry contents or model
access. The JSON array `scopes` holds up to 16 distinct names in ascending
order. Pass any one of them to `--scope`. To continue, pass the non-null
`next_after` string to `--memory-scopes --after`. A null cursor ends the
list. All local memory reads accept `--socket PATH` and stop on desktop
lock or loss of the desktop observer. Keep scope names private.

Add `--zh` to `--memory-scopes`, `--memory-list`, `--memory-search` or
`--memory-expiring` for Chinese results and the next page argument. To
prevent a fallback to full records, Chinese list and search require
`memory_index_v1` and `memory_search_v1` respectively. Both output formats
validate the whole page before displaying any result. Search excerpts
escape terminal control characters. Add `--no-excerpt` to keep value text
out of the search reply. Matching keys and field names remain visible.

### Preview recall for a question

Run `jcompaniond --memory-preview --scope global|project:ID|task:ID`.
After the coordinator accepts `memory_preview_v1`, confirm a project or task
scope and enter the question on one line. Global scope skips confirmation.
Use at most 8192 UTF-8 bytes through stdin or 4094 bytes at a Linux terminal.
The terminal may echo your input. The CLI reads no question from arguments.

The JSON report shows `scope`, `as_of_ms`, `selection` and up to four unexpired
`entries` in recall order. Use `--zh` for a Chinese summary. A `matched` result
only lists hits. With no hits, `fallback` lists the strongest candidates by
effective confidence, recency and ID. An `empty` result has no candidates.
The coordinator checks keys and bodies locally. Only metadata crosses back
to the client. Keys and scope names may still be sensitive.

The preview stores no question and makes no model request. Both
`model_retrieval_granted` and `context_budget_applied` are false.
Dialogue needs its own scope grants and checks the 4096-byte memory
budget across scopes. Paused memory blocks previews. An old coordinator
requires an upgrade before the CLI will prompt for a question.

#### Understand the matches and check the size limit

Add `--explain` to the preview command. Each entry gains a `reason` object
with `term_hits`, `phrase_hits`, `v1_bytes` and `v2_bytes`. Adding the two
hit counts gives the relevance score. A fallback has zero hits. The CLI
never prints matched words or excerpts. Byte counts can disclose approximate
text lengths, so treat this report as private.

The `budget` object gives the sums for this scope, `limit_bytes` (4096),
`v1_fits` and `v2_fits`. Check the column matching your provider's
`decision` setting. v1 counts the serialized memory entries including
JSON escapes. v2 counts the UTF-8 text of each `key: value`. These are
separate memory limits for the respective routes. Neither measures the
whole request or tokens. `context_budget_applied` stays false because
an oversized candidate is still visible in the preview.

For several scopes, preview the same question in each and add that route's
bytes across distinct scopes. Changes in content, expiry or confidence can
change the result between reads. If the total exceeds 4096, the work card
asks you to select fewer memory sources or clear the selection and resend.
The saved records stay intact.

### Count memories by kind

Run `jcompaniond --memory-stats --scope global|project:ID|task:ID` for
one scope. Project and task scopes require a management review. The CLI
prints JSON by default. Use `--zh` for a Chinese summary. The coordinator
must support `memory_stats_v1`. The CLI never fetches entries as a fallback.

`total` is the sum of `active` and `expired`. The active count includes
entries with no deadline and all `expiring_soon` entries. The latter have
deadlines strictly after `as_of_ms` and within seven 24-hour periods.
`by_kind` includes all five kinds even when a count is zero.
`next_expiry_at` is the earliest future deadline in Unix milliseconds,
or null if there is none. The reply excludes keys, values and evidence.
Statistics remain available while recall is paused and confer no model
access. Scope names, counts and deadlines may still be private.

### Review upcoming deadlines

Run `jcompaniond --memory-expiring --scope global|project:ID|task:ID`
to see the keys due within seven days. Set `--days 1..365` for a different
number of 24-hour periods. Limit the results with `--kind` as for a list.
Each page contains up to eight entries by default, adjustable with
`--limit 1..20`. The coordinator returns index metadata only, ordered
by increasing expiry and then increasing ID. It excludes entries without
deadlines and entries already expired at the time of the request.

The Chinese view shows UTC deadlines with millisecond precision and
rounds the remaining interval up to the next minute. Opening a database
creates an index over scope and expiry for entries with deadlines. The
index uses the existing row ID to order ties and excludes entry values.
The file can grow on first open. Schema 2 and the stored entries stay
compatible with the previous coordinator.

If `next_after` is a string, pass it as `--after` in place of `--days`.
Keep the same scope and kind filter. The cursor includes the scope name,
kind filter, cutoff and last position. Keep it private. Each page is a
fresh read with the original cutoff. New edits can move items between
pages. Restart the query to review changes. A null cursor ends the list.

Each project or task page requires a fresh scope review. This read works
while recall is paused and grants no model access. It never changes an
expiry. A coordinator without `memory_expiring_v1` needs an upgrade.

### Change a memory kind

To fix a category without replacing the text, choose one entry from
`--memory-list` and use its current ID and revision.

```sh
jcompaniond --memory-set-kind 12 --scope project:alpha --revision 3 --kind experience
```

Choose `note`, `preference`, `project_knowledge`, `experience` or `procedure`.
Confirm the project or task scope, then check the key, `entry.kind` and
`new_kind`. Press Enter to cancel or enter the six-character code to save.
The CLI receives only metadata. The receipt gives the ID, new revision and
kind. If the receipt is lost, check the list before attempting another edit.

The body, origin, evidence, expiry and confidence assessment stay intact.
The new category affects filters and counts, and the updated time may affect
recall order. An expired entry stays expired. Categorizing text as a procedure
does not run it or grant model access. This operation requires
`memory_set_kind_v1` and unpaused memory. The coordinator rejects an
unchanged kind and withdraws the review on lock or context loss.

### Rename a memory key

Find the current ID and revision with `--memory-list`. For example, to
correct a key in project `alpha`, substitute the values from its row.

```sh
jcompaniond --memory-rename 12 --scope project:alpha --revision 3
```

Confirm the project or task scope, then type the new key on standard input.
Use 1 to 128 ASCII letters, digits or characters from `_-.:`. Check the old
and new keys in the metadata review. Press Enter to cancel or enter the
six-character code to save. The CLI receives no body or evidence. The
receipt gives the ID and new revision. If it is lost, refresh the list.

Renaming preserves the ID, body, kind, origin, evidence, deadline and
confidence assessment, including the original assessment time. An expired
record stays expired. The new key and update time can affect search and
recall order. The command grants no model access. It requires
`memory_rename_v1` and unpaused memory. A key already in use in the same
scope cannot be overwritten. A lock or intervening edit invalidates the
review.

### Change an expiry

Use `jcompaniond --memory-set-expiry ID --revision N --scope SCOPE --expires-in 7d`
with one current ID and revision. Project and task scopes need a separate
management review. Check the key, the previous deadline in `entry.expires_at`
and the proposed `new_expires_at`. The CLI receives metadata only. Enter the
six-character code to confirm or press Enter to cancel.

Durations replace the current deadline and start when preparing the review.
Use a positive integer followed by `s`, `m`, `h` or `d`. Use `never` to remove
a deadline. A renewed entry becomes eligible for existing retrieval grants
again. This command grants no new access. It preserves the body, evidence,
origin, kind, confidence and original assessment time. The update time and
revision advance, which can affect recency ranking. The JSON receipt includes
the new revision and absolute expiry in Unix milliseconds, or null for no expiry.

Writes require `memory_set_expiry_v1` and unpaused memory. Stale reviews,
unchanged deadlines and deadlines that pass before saving are rejected.
If a receipt is lost, check the current revision before trying again.

### Browse by key

Run `jcompaniond --memory-list --scope global|project:ID|task:ID` to list
entries without entering a phrase. Project and task scopes require a
management review. With `memory_index_v1`, the coordinator sends one page
of metadata without any values, evidence references or source IDs. The CLI prints
keys, IDs, revisions, creation, update and expiry times, expiry status,
kind, origin and available confidence metadata. Timestamps are Unix
milliseconds. Missing data may be null. The result has the same scope,
pause flag, descending ID cursor and limit options as a search.

Use `--status active` for entries with a future expiry or no deadline and
`--status expired` for entries whose deadline has passed. Omit the option
to include both. Combine it with `--kind note|preference|project_knowledge|experience|procedure`.
Keep the same filters on subsequent pages. Expiry is evaluated at each request.
Active entries remain subject to all pause and retrieval consent rules.

If an older coordinator rejects the new feature during admission, an
unfiltered list can still use the original one-record requests. In that
case the CLI receives the full record locally and prints only the metadata.
Filtered lists require the updated coordinator and never broaden the request.

### Find exact duplicates

Use the ID and revision from the same list row to look for other entries
with the same body in that scope.

```sh
jcompaniond --memory-duplicates 12 --scope project:alpha --revision 3
```

The coordinator compares stored bytes, including case, whitespace, line
breaks and Unicode spelling. It sends metadata for the target and matches
without the body, excerpts, source IDs, evidence or a content hash. The keys
and the fact that two records match can still be private. Matches can have
different kinds, deadlines, origins and confidence. Check these before
deciding whether to keep each copy.

The command is read-only, works during a pause and grants no model access.
Each project or task page requires scope confirmation. Use `--zh` for a
Chinese summary, `--limit` for 1 to 20 matches (default 8) and
`--before-id` with the returned `next_before_id` to continue. Check the
target on every page, especially after deletion and ID reuse. An older
coordinator needs an upgrade. There is no fallback to full records.

### Delete one memory

Run `jcompaniond --memory-delete ID --scope global|project:ID|task:ID --revision N`.
Both numbers are required. Check them against a fresh list. Project and task
scopes require a separate management confirmation. Check the key, creation
time, scope, ID and revision on standard error. The review keeps the value
private. Use `--memory-show` separately if you need to read it first.

Enter the displayed six-character code to delete permanently. Press Enter
to cancel. The CLI rechecks the entry after confirmation and the coordinator
checks the store generation at commit. A lock, an intervening write or a
replacement under the same ID invalidates the review. The command works for
expired entries and while retrieval is paused. It leaves the pause setting
unchanged and grants no model access.

Only a `committed` receipt on standard output confirms deletion. It includes
the deleted ID and revision. If the connection fails, check a fresh list
before retrying because IDs can be reused. Deletion clears the local entry
and its derived records. It cannot recall content already sent to a provider.

### Inspect one value

Upgrade the running coordinator as well as the CLI. Earlier coordinators
can miss a withdrawal if lock and unlock arrive in the same socket read.
The updated coordinator processes each transition before the next frame.

Run `jcompaniond --memory-show ID --scope global|project:ID|task:ID`.
Pass `--revision N` from a list or search to reject a version mismatch.
IDs can be reused after deletion. Check the scope, key, creation time and
revision shown in the prompt. A project or task requires an initial scope
review. Every scope, including global, then asks for a separate `y`
before printing the full value. Declining leaves standard output empty.

The command re-reads that ID on the same connection after confirmation.
If the entry differs, disappears or the desktop locks during review, it
prints no value. On success, `entry.value` contains the complete text.
Evidence references and source event IDs are excluded. Prompts use
standard error. Treat both streams as private. These reads grant no
model access and remain available while retrieval is paused.

### Search for a phrase

Run `jcompaniond --memory-search --scope global|project:ID|task:ID` in
the running coordinator's local session. Choose just one scope.
Enter the query on the first line
of standard input to keep it out of the command line. It must contain
non-whitespace text and fit in 256 UTF-8 bytes. Search is literal across
keys and values with ASCII case folding. Percent signs and underscores
have no wildcard meaning.

For project and task scopes, review the named management scope and type
`y` on the next line to continue. Cancellation produces no results.
The grant lasts for this connection. It gives no model access. The
command works while retrieval is paused and marks expired entries.

Prompts go to standard error. Standard output contains one JSON report
with the scope, pause state, entries and `next_before_id`. Each entry
includes its key, matched fields and available metadata. By default an
excerpt shows up to 32 characters on either side of the first value match
or the first 64 characters for a key-only match. This can reveal an entire
short value. Use `--no-excerpt` to search both fields while keeping value
text out of the reply and terminal. Keys and match flags are still private.

Use `--status active|expired` and `--kind` as for the list command. Filters
apply before pagination. The coordinator needs `memory_search_v1` for
either filter or `--no-excerpt`. An older coordinator can still handle
ordinary search. In that case the local CLI receives complete records
and computes the excerpts. No filtered or excerpt-free request falls back.

Pages use descending IDs. The default limit is eight and
`--limit` accepts 1 to 20. Repeat the search with the same query and
`--before-id` set to the returned cursor until it is null. Each invocation
reads the current state, so intervening edits may change results.

## Dialogue history
History is a read-only page, never fetched until the user presses Load. A modern host includes `withdrawal_resume_v1` followed by `dialogue_history_v1` in its ordered feature list. The coordinator echoes the accepted list. A coordinator that predates history rejects the extended hello with `invalid_schema`. The host then reconnects with the base feature and shows "Update the Eva coordinator." Hosts that did not negotiate history never receive history replies.

`DialogueHistory{request_id>0, context, scope, before}` must carry the host's exact current ContextRef. Scopes: `context` (same host/pane/task/project), `task` (same task within the same project, any host that legitimately holds that task), `project` (same project, any host) and `voice` (voice turns only). Task/project scopes need that identity in the current context; a host cannot name another project. Pages are newest first, at most 8 entries and 48 KiB of entries, below one frame. `before` is an opaque SHA-256 cursor of the last entry; an unknown cursor returns `history_cursor_stale` rather than a guessed position. The host view keeps at most 32 entries.

The coordinator computes each cursor on first use and keeps it only in
memory with its journal row. A page stops after finding enough visible
rows to decide whether there is a next page. Every request checks scope,
transfer eligibility and text visibility again. Reusing a turn ID after
a restart produces a distinct cursor. Updates write the full metadata
snapshot atomically. A failure before rename leaves the previous file in
place. On a write error the journal restores the changed row in memory and
the ledger disables further use. If directory sync fails after rename,
durability remains unknown until recovery.

Text is session-only. Entries from an earlier coordinator session show `earlier_session` and metadata only. Voice entries never carry transcripts; they show raw generated/confirmed-played sample counters (no sample rate or duration is inferred) and counts of recorded tool calls and latest operation receipts, where unsettled operations stay unknown and unsubmitted steps are not implied. A turn that used reviewed terminal text shows its dialogue text only to the exact original context; elsewhere it is `withheld_outside_origin`. Selection evidence and consent IDs are never part of a page.

While the desktop is locked or its state unknown (including a lost observer), requests return `desktop_locked_or_unknown`, and each negotiated host receives `DialogueHistoryWithdrawn` and clears its page. Context or scope changes, disconnect and malformed or out-of-scope pages also clear the view. History never restores audio, execution rights, consent or model context.

## Spoken reply review
Saving what Eva said is an explicit, reviewed memory write that starts in a terminal. Hosts negotiate `voice_text_v1` (ordered after `dialogue_history_v1`); Eva negotiates dialogue version 3. Older coordinators reject either; hosts then drop one feature level and Eva falls back to version 2, and nothing is retained.

The coordinator never holds voice text. It tells a version-3 Eva whether retention is allowed (`voice_text_retention`): only while memory is not paused and the desktop is unlocked and known. Eva keeps, in memory only, at most 4 generated replies for 10 minutes, plus the provider caption of the request when `input_transcription` is explicitly on. Pause, lock, unknown desktop, disconnect and an explicit forget drop everything.

In the shared native host, a pane, task or revision change retires pending
spoken reply reviews and removes old memory pages and review text. Locking
also clears pending review status. An explicit request to forget all retained
speech can still finish while locked. If that connection drops before its
reply, the host reports the outcome as unconfirmed.

`VoiceTextReview{request_id, context, scope}` needs the host's exact current
context, an unlocked desktop, unpaused memory and an allowed scope. The user
must choose Global explicitly. The coordinator asks the connected Eva for its
newest turn with a recorded reply in this coordinator session. Only an exact
match to a `ReplyGenerated` digest for that turn can become a `MemoryPropose`
on the requesting host connection.

Each review shows the source `voice:<activation>:<turn>` and whether the
request was transcribed. The digest verifies Eva's reply only. It does not
verify the provider caption. The coordinator refuses values over 8192 bytes
without truncating them. Saving requires approval of the exact review.

New entries use `voice-reply-<reply digest prefix>-<turn digest prefix>`.
Each prefix is 16 hex digits of SHA-256. The turn digest covers the JSON pair
`[activation, turn]`. Two turns with the same reply can keep distinct captions.
Retrying the same reply on the same turn keeps the same key even if the
caption changes or disappears. Approval cannot overwrite an existing entry in
that scope. Earlier entries keep their original keys.

`VoiceTextForget` asks Eva to drop retained text. Only one request runs at a
time. The host checks both the request ID and the action before reporting
success from `Reply::VoiceText{request_id, status}`. A five-second timeout or
an unexpected answer leaves forgetting unconfirmed.

## Proactive notices
Off by default. With provider `decision: "v2"` and `proactivity: "companion"`, a new failed, needs-review or succeeded task receipt goes through the cognition wake filter (`companion-cognition::trigger`): quiet setting, unlocked and known desktop, background budget below 80% of the day, the body's host negotiated notices and its current context can see that task (same explicit project, or the exact current task), same cause not seen within 30 minutes (4 hours after a dismissal), at most 2 per hour. Typing, a voice lease or another request in flight defers it; a deferred fact older than 5 minutes or superseded by a newer revision is dropped. Duplicate receipts never wake anything.

A passing fact starts one background request in its own slot, so an explicit question or voice preflight is never blocked by it. It records nothing in dialogue history, reserves on the background budget lane and counts toward `max_requests_per_session`. Its decision passes the same commit check as an explicit turn (evidence, targets, success/failure claims, generation, policy, context). Silence, rejection and provider faults show nothing; a committed gesture may move the body. Otherwise the body's host receives `CognitionNotice{notice}` for its exact current context: text, a "why" explanation, cited evidence IDs and, at most, a label for an offer that was **not** executed.

Hosts negotiate `cognition_notice_v1` after `voice_text_v1`. Older coordinators reject the longer list and hosts drop one level, as for history. A host drops invalid notices and notices for another project or pane, clears them on project change, disconnect and `CognitionNoticeWithdrawn` (sent on lock or unknown desktop), keeps at most 4, and sends `CognitionNoticeDisplayed` once only after it actually showed the text. `CognitionNoticeDismissed` from the receiving host quiets that cause for 4 hours. Neither acknowledgement grants anything. Notices are session-only.

When a window begins withdrawal or loses its valid pane context, the host immediately clears visible notices and pending proposals. It waits for a valid context on an admitted window before showing new ones. A cancelled withdrawal on the same connection preserves display acknowledgements. On desktop lock, the host can clear notices as soon as it receives the history withdrawal, even if the notice withdrawal arrives later. The pane stays registered for unlock.

With `proactivity_controls_v1`, **Focus for two hours** suppresses proactive suggestions across the current daemon session. **Pause suggestions for this task** applies to the currently observed, authorized task for up to two hours. Both can be ended early. Repeating either action keeps its original deadline. The daemon discards queued suggestions, cancels matching background work and withdraws matching proactive notices already sent to supporting hosts. Explicit dialogue and requested local finish receipts continue. The temporary settings survive host reconnect and screen lock within the same daemon session. Restarting the daemon clears them. The saved cloud mode still controls long-term provider access.

## Agent handoffs
Hosts that can open their own agent task composer negotiate `cognition_delegation_v1` after `cognition_proposal_v1` (companion-host `SharedHost::from_env_delegating`; plain `from_env` stops one feature short, so such hosts never receive handoffs). All four terminals (anvil, ember, frost, forge) do.

A committed explicit-dialogue decision whose offer is `offer_agent_task` becomes a `CognitionProposal` with `AgentTask{title, goal}` for a delegation host (for any other host the offer stays labelled text). The goal is the model's summary, its visible utterance and the cited evidence IDs, plus a note that no terminal output is attached. Approval is the ordinary exact-digest proposal approval. It records an `agent.handoff` operation bound to that host (and its project) in `operations.json` as dispatched — no goal text is stored — creates a 7-day watch goal on that operation, and sends `AgentHandoff{operation_id, context, title, goal}` to the host.

The host opens its **existing** task composer prefilled. The user edits the title and goal, chooses repository, provider and validation, and creates the task; starting the agent and every approval inside it remain the task panel's own actions. The host reports `AgentHandoffReceipt`: `composer_opened`, `composer_closed` (operation cancelled, watch stopped), `unavailable{reason}` (e.g. agent tasks disabled; failed), or `task_created{agent_task_id}` (running). It then sends `AgentTaskStatus{state, validation}` from its task runtime on every change, and again after re-admission. Only the bound host may report, only for the task it created, and only with legal transitions (a cancelled handoff cannot become a task; a finished one stays finished). States map to world facts on the operation's task ref: working/waiting → running, ready for review → needs review (still not done), completed → succeeded, failed → failed. **Completion counts as verified success only when the task's validation passed.** The watch goal turns ready-for-review, failure or completion into a local notice. After a coordinator restart the operation is `unknown` until that same host reports again; a host that restarted has lost the link, so the operation stays unknown rather than being guessed.

A window can have several handoffs. Each native task ID belongs to one
handoff. Once a task is created, closing its editor cannot cancel it or
replace its result. A later archive event can clear a notice while the
host keeps the settled outcome for reconnects.

If the editor closes before a task is created, the host keeps the
operation ID and exact close or unavailable outcome. It retries once
on the next admission to the same companion profile, including when a
window resumes after a withdrawal. No draft text is kept for this retry.
Active handoffs take priority over older editor receipts within the
32-operation limit. This is best-effort recovery in the running host.
A profile change clears the associations without cancelling tasks.
Exiting the host discards the in-memory receipts.

With proactivity enabled, Eva can display a local notice for a newly authenticated failed jsh validation on an approved handoff. Workspace verifies the shell receipt against the validation process and its task binding. The host carrying the active Eva body receives the notice in the handoff’s project or exact task context. After an explicit plan-control transfer is accepted, the current receiving pane can also receive fresh failures from that plan’s proven handoffs. The receiving host negotiates the optional `plan_validation_notices_v1` capability for this exact-pane projection. The coordinator rechecks the original executor, task binding and current control grant. A transferred notice stays with its authorized receiving pane. The originating host retains its existing project or exact-task visibility through standard notices.

Each failed receipt has its original five-minute notification deadline. It can be delivered once to each eligible destination while fresh, subject to the existing quiet settings, focus and task pauses, input and voice holds, request concurrency and rate limits. Delivery tracking for a destination survives a transfer away and back for the same receipt. Changing the recipient scope, losing the transferred control grant or replacing the receipt withdraws the corresponding notice. Starting another validation, archiving or settling the task, and a passing validation receipt also clear its failure notice. Replayed receipts are deduplicated by the operation ledger. This local projection adds no model request.

When Workspace supports the opt-in validation findings query, the same notice can identify compilation failures, failed tests or test regressions. A finding must match the exact shell receipt’s operation, validation operation, run and attempt. Regression notices include the count and earlier passing attempt. Malformed or stale findings leave the verified generic failure available. The validated finding persists with the current receipt in the operation ledger. Recorded project results and their bounded finding metadata also remain available in the schema-7 history journal.

With proactivity enabled, a host that supports project notices can surface dependency conflicts in the selected Mission. Workspace checks the registered repositories against their Cargo lock files and the Mission's explicit required pins. The notice lists the repositories that have a verified conflict. Fixing the inputs, leaving the project, or losing access to the observation withdraws the notice.

## Tools (read-only)
Off by default; provider `tools: true` (decision v2) enables them for explicit dialogue turns only (never background turns). The catalog is fixed and local: `get_task_status{task_ref}` (status receipts of a task this turn may already see — same scope rule as the snapshot; no command or output text exists), `search_memory{query, scope}` (literal search, only in a scope the pane's retrieval already allows; paused memory refuses), and `list_goals{}` (visible active goals). There is no shell, file, clipboard or network tool. A call with an unknown name, extra or duplicate argument members, or a target outside this turn runs nothing and returns an error to the model.

Each call is written to `PROFILE/operations.json` as dispatched before it runs and settled with a local receipt afterwards (tool, argument digest, state, call id — never arguments or output). A ledger that cannot be written refuses the call; after a crash, anything still dispatched becomes `unknown` and is never re-run. Evidence a tool returns (task receipts, `mem:<n>` memory entries) is added to the turn's envelope so the final decision may cite it; anything else stays forged. One turn makes at most 4 provider requests; each is reserved and settled separately on the user budget lane and counts toward `max_requests_per_session`. The last request forbids calls; a call anyway ends the turn (`provider_ToolLoop`). Cancel between rounds ends the turn at once. The card shows the tools used, e.g. `使用的工具：get_task_status(task:build) ✓`.

## Proposals and goals
Hosts negotiate `cognition_proposal_v1` after `cognition_notice_v1`. A committed explicit-dialogue decision (decision v2) can produce proposals for its origin host only: a `watch_task` offer, and each memory candidate. `CognitionProposal{proposal}` carries the exact change, the origin context and a digest over (proposal id, context, change). **Nothing is created or saved until** `CognitionProposalApprove{proposal_id, context, digest}` arrives from the same connection with that exact context, which must still be the host's current context, while the desktop is unlocked and known. A changed pane/revision, a wrong digest or another connection yields `proposal_stale`; lock or disconnect drops pending proposals. Background (proactive) turns never create proposals.

A memory proposal is backed by an ordinary memory-store review created at proposal time, bound to the origin connection and context, so any other memory commit or pause invalidates it (`memory_stale_review`). Approval commits through that review. The entry records its provenance: origin `eva_suggestion`, kind (note / preference / project knowledge / experience) and the cited evidence IDs. A candidate may correct an existing entry only by citing its `mem:<n>` evidence from this turn in the same scope; the correction is a revision-checked update of that entry (same key), so a concurrent change conflicts instead of overwriting. History of the replaced value is not kept. `CognitionProposalDecline` cancels the review.

The host checks the exact pane and revision again when the user selects **Watch task**. A stale card or a window in withdrawal cannot submit the request. If the worker queue closes or fills, the host reports the send failure immediately. Closing the window leaves previously approved watches active on the coordinator.

Approval and decline results with a proposal ID can update the status only
for a visible or pending proposal in the current context. Changing panes
or withdrawing the proposals clears pending IDs.

When both sides negotiate `goal_receipts_v1`, the host sends
`WatchTaskReviewed` and `GoalCancelReviewed` with a fresh request ID and
the exact pane context. The coordinator checks that context before it
looks up or changes a watch. Only the most recent direct action can update
the status label, and its `GoalActionResult` must match both the ID and
the context. Switching panes, closing the window, locking the desktop
or reconnecting retires that ID, even when returning to the same task.

An older coordinator still accepts `WatchTask` and `GoalCancel`. Its anonymous
replies cannot distinguish overlapping actions across a pane change or
lock. In that case the host skips status updates until the outstanding
replies have drained. An ambiguous list error can keep those labels hidden
until reconnection. Use the context-bound `Goals` list to check which
watches are active. Neither kind of action receipt modifies that list.

A goal ("tell me when this task finishes") is created by an approved `watch_task` proposal or by the explicit `WatchTask{context}` button for the current context's task (the task registry binding applies). It only lets Eva notice and tell. Goals are persisted in `PROFILE/goals.json` (atomic write; a corrupt or unwritable file disables goals rather than resetting them), survive coordinator restarts, expire after 24 hours, and are evaluated on authenticated receipts from any host that owns the task. A goal is for the current run while it is still going, otherwise the next run; the first failed / needs-review / succeeded receipt at or after that run fulfils it once. The fulfilment notice is built locally — no model call — and goes to the host holding the body whatever its project, because the user asked to be told; if that host cannot show notices it waits. A fulfilled goal suppresses a proactive model turn for the same receipt. `Goals{context, goals}` lists active goals visible to a context (same explicit project or the exact current task) on context change and after any change; `GoalCancel` stops a visible goal; `GoalList` refreshes.

## Memory UI
MemoryList pages exactly one entry, including expired entries for management. This bounds even worst-case JSON escaping under64KiB. Next cursor permits complete browsing; scope/key/value/source/revision/expiry remain visible. Management list/delete/clear works when paused; new puts and model retrieval do not. MemoryPropose produces an exact digest-bound review. MemoryApprove requires the originating connection, unchanged ContextRef, review ID and digest. Commit failure is reported and never called remembered. Delete/clear are also reviewed, not hidden irreversible buttons.

A fresh conversation context starts with memory retrieval disabled. A user can enable saved memories for the current task, current project, or global scope using `MemoryUse`. This grants the selected scopes for up to 30 minutes on the exact context. An empty scope list revokes the grant. A scope change, conversation reset or transfer, lock, expiry, withdrawal, or disconnect also ends it. A changed grant cancels any in-flight dialogue from its origin, and answers that used memory stay out of future turn context. Proactive prompts use local task facts. Authorized memories are passed as untrusted evidence with a 4096-byte limit. If the selected records exceed the limit, the user can narrow the scope. Deletion clears local derived records. The provider handles content it already received under its own data policy.

For a dialogue turn, Eva compares the current question with approved memory in each granted scope. Each scope contributes up to four matches, ranked by matching terms, current confidence and review recency. With no matches in a scope, its highest-confidence and most recently reviewed entries remain available. This selection runs locally before building the provider request.

## Voice preflight
Eva's optional bridge obtains VoiceAcquire before its primary Realtime startup. The exact source/session lease is fsynced before VoicePermit. An in-flight text worker denies acquisition; any persisted voice lease blocks new text starts. VoiceRelease after actual native cleanup clears it; absent lease release is idempotent, a different owner's lease cannot be cleared. IPC loss or daemon restart **does not expire the lease**. The current bridge does not automatically recover a lost cleanup message; manual trusted recovery integration remains required. Existing separately enabled idle/wake sessions are outside this new primary-turn preflight; do not claim retroactive control over them.

Audio observation remains separate: played sample counters are not fabricated playback milliseconds. No microphone or speaker owner is created here.

## Comfort
ProfileName changes only editable display/model identity text, never companion_id. Comfort quiet/night is persisted: quiet filters idle play, night selects night skin; explicit skin selection exits night appearance. Motion full/calm/static is shared. Per-owner real activity drives rest; task identity/revision distinguishes repeated completion facts. These are simulated character behavior, not inferences about the user's feelings or health.

## Archived tasks and sharing
Task namespaces are separately persisted in `task-authority.json` (4096 tasks, at most4 explicitly shared hosts each; bounded8MiB file). A different host cannot silently claim an existing task ID or change its recorded project. Active sharing requires `TaskSharePropose` by the registered owner, a visible exact task/target-host/incarnation review, then digest-bound `TaskShareApprove` while that target still exists. No model suggestion can approve it. A new window is not automatically the old window's task owner.

This does **not** orphan old memories: `TaskScopes` paginates metadata discovery; `MemoryScopeReviewRequested` / `MemoryScopeApprove` grants explicit management access to a selected archived task/project. That grant is connection/current-context bound and permits inspect/edit/delete/clear only. It never enables model retrieval or changes task ownership. Changing context/disconnecting clears it. This lets the user clean up an old task after its original GUI has gone, without automatic takeover.

Persisted memory `created_at` and `expires_at` are **Unix epoch milliseconds**. Residence cooldowns, presentation animation and review deadlines use monotonic time instead. Tests cover reopen and expiry progression in epoch milliseconds.

### Archived scope discovery
`MemoryScopes { after }` lists at most 16 persisted scope names and `next_after`
(canonical `global`, `project:<id>`, or `task:<id>` cursor). Unlike the task
registry's `TaskScopes`, this also finds project-only memories with no registered
task. Expired records remain discoverable for management while memory is paused.
Discovery returns no entry content and grants no management or model access:
foreign archived scopes still require exact current-context scope review/approval.
Locked or unknown observed desktop state blocks discovery.

Task project bindings are not silently reassigned: the registered owner can bind
an initially unassigned task once; changing an existing nonempty project requires
a fresh task context. Frontends may assign a named project to a taskless pane,
or use a fresh host-qualified task on explicit project change. Context revision
must increase, invalidating pending consent/reviews; old memories retain their
original scope and can be managed through the archived-scope review flow.
