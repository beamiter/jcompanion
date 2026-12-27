# Coordination protocol 1

## Wire and source binding
Linux Unix-domain SOCK_STREAM, big-endian u32 byte length then UTF-8 JSON. Maximum payload 65536 bytes, max 32 peers, 200 received frames/second/peer. Typed structs reject unknown fields; recursive JSON prevalidation rejects duplicate keys. Rectangles must be finite, positive, bounded, with at most 64 candidates/exclusions. Identifier length <=128 and ASCII alphanumeric/`_-.:` only. Host/session/source sequence/event ID bind a connection. Sequence strictly increases, event ID cannot repeat; connection event registry is bounded to 4096 and requires a new connection upon exhaustion. Reconnect receives a fresh boot binding and full snapshot, not unbounded delta replay.

Envelope: protocol_version, event_id, source_id, source_seq, boot_id, session_id, body. Hello uses empty boot; Accepted supplies current boot. All later envelopes require current boot. A retirement **token** intentionally retains the old grant boot during crash reconciliation. Request enum in `companion-protocol/src/lib.rs` is the executable schema; never parse through a permissive Value-to-struct conversion alone.

Both client and server verify same-UID peer credentials. Server additionally compares the connection process's XDG_SESSION_ID and rejects SSH indicators. Socket 0600, app runtime/profile 0700. These constrain accidental cross-session peers, **not malicious same-UID programs**: a process with the user's authority can imitate metadata or fabricate a claimed renderer acknowledgement. No cryptographic/native trust or OS sandbox isolation is promised.

Roles are explicit Hello (native), CompositorHello (scene, only in persisted scene mode), EvaHello (one observation-only audio owner). Eva cannot request a body. Native hosts cannot acquire a body in compositor-only mode. The role is bound at registration, not inferred from a host-name prefix.

The coordinator accepts up to 32 new connections per event-loop turn before
servicing existing peers and timers. A connection that has never registered a
role gets five seconds to supply its first complete frame. At expiry the
coordinator checks for an already queued frame before dropping an incomplete
connection. Partial bytes do not reset the interval. Registered peers can
remain quiet indefinitely. This timer cannot retire a body or authorize a
replacement.

After registration, only the Eva role uses the voice extension decoder.
Other roles receive an invalid-request error for voice extension frames.
Plan transfers resolve the source and receiver when issuing and claiming an
offer. A transfer still requires the exact admitted peers, current contexts,
task visibility and matching plan evidence.

## Render handoff
1. Request a target after stable focus (200 ms, minimum dwell 2 s) or explicit Recall (bypasses cooldown). Stay Here pins the current body. After its retirement is confirmed, a focused eligible host can place it again in Stay Here mode.
2. Prepare carries next epoch; Prepared means readiness only, **never permission to draw**.
3. State persists old possible body + revoke intent, fsync file, rename, fsync directory before Revoke is enqueued.
4. Host synchronously suppresses drawing/interaction/callbacks, then reports Retired with exact companion/host/incarnation/boot/epoch/surface token and nonzero native presentation serial **only after a body-free frame was genuinely submitted/presented according to its capability**.
5. Reducer accepts exact token proof, durably records replacement possible-body grant, then sends Grant. This order deliberately prefers a missing body over a duplicate.
6. Presented marks activity, but is not retirement proof. Old-token callback/click/animation work must remain invalid.

If the owner disconnects before the coordinator accepts `Prepared`, the
coordinator discards the tentative destination. Once the old body has
retired, focus or a new Recall can start a fresh Prepare. A late reply
for the abandoned epoch cannot complete that handoff. If the disconnect
happens after `Prepared`, the confirmed destination can still receive the
grant for that epoch once exact retirement is proven. Disconnecting an
unrelated host leaves the current body's presentation status unchanged.

The coordinator can commit a grant and lose the connection before the
window reads it. A window using `withdrawal_resume_v1` remembers the last
Prepare it answered. On reconnect, before activation, it can accept a
Revoke for that exact companion, original boot, epoch, host, incarnation
and surface. Only a new body-free frame begun after this Revoke can supply
the retirement proof. The window waits for `RetirementAccepted` before
retrying activation or completing a withdrawal. If a previous retirement
still needs acknowledgement, the window settles it first and then starts
a separate clearance frame for the lost grant. This path never permits
drawing. A new window cannot take over the old window's proof.

The shared native host drops queued dialogue, history, voice and passive
metadata while a new socket awaits admission. During that interval it can
send only activation, withdrawal or resumption controls, retirement proof,
an X11 loss claim or a resync request. After activation, the application
must observe the current pane again before requesting its history or a
spoken reply review. A previous profile's queued text is never a retry.

`NativePresented`: renderer has truthfully reached its native successful body-free presentation/submission boundary. This alone is not compositor scanout/GPU completion under arbitrary freezing. `CompositorPresented`: integration has authoritative compositor retirement evidence; not implemented by merely naming this value. `None`: no evidence; native grants denied. Scene-only clean bootstrap may allow one None body, with no ability to retire it by timeout.

The ordered feature prefixes accepted in `HelloWithFeatures` start at `withdrawal_resume_v1`, followed by `dialogue_history_v1`, `voice_text_v1`, `cognition_notice_v1` and `cognition_proposal_v1`. After the full prefix, hosts can add the optional features `cognition_delegation_v1`, `conversation_context_v1`, `dialogue_progress_v1`, `conversation_transfer_v1`, `provider_controls_v1`, `proactivity_controls_v1`, `conversation_sources_v1`, `x11_loss_v1`, `memory_management_metadata_v1`, `owner_diagnostics_v1` and `wayland_owner_location_v1` in that order. Conversation transfer and conversation sources require conversation context. Wayland owner location requires owner diagnostics. Conversation context adds `ConversationControl`, `ConversationSelectionGrant` and `ConversationContext`. Dialogue progress adds `DialogueProgress` for a host's own active turn. [Dialogue and consent](cards-and-consent.md#dialogue)

With `conversation_sources_v1`, `ConversationContext.used_turns` carries the user and assistant text for each exchange in `used_turn_ids`, in request order after trimming. A status without `turn_id` clears the prior source preview. Lock or desktop observer loss clears it through `DialogueHistoryWithdrawn`. The optional field is omitted for older hosts and requests that included no earlier exchanges.

`conversation_compaction_v1` requires conversation context and conversation sources. It follows `plan_repair_v1` in the host feature order. When negotiated, `ConversationContext.used_compacted_turn_ids` lists the older source exchanges excerpted for the provider, in chronological order. Full exchanges remain in `used_turn_ids` and `used_turns`. An empty set of compacted sources is omitted from the reply.

`cognition_delegation_v1` adds `AgentHandoff` replies, `AgentHandoffReceipt` and `AgentTaskStatus` reports. [Agent handoffs](cards-and-consent.md#agent-handoffs)

Send reports only after activation or successful withdrawal resumption.
Before task creation, the bound host may repeat the exact `composer_closed`
or `unavailable` outcome on a new admission. An identical final report
does not advance the operation. A successful report has no dedicated
acknowledgement. Once `task_created` binds a task ID, closing the editor
or reporting it unavailable fails with `handoff_task_mismatch`, including
while the operation is `unknown`. Send the matching `AgentTaskStatus`
to report the task's own outcome.

`agent_task_progress_v1` requires delegation and proactivity controls and follows `conversation_compaction_v1` in the host feature order. An `AgentTaskProgress` request identifies the operation, the exact native task, its runtime identity, the event stream epoch and the latest accepted activity sequence. Heartbeats repeat the last sequence while the host can still observe a live working task. The daemon uses its monotonic clock to detect sustained inactivity and revokes a reminder when it observes progress, a workflow state change or loss of observation.

`project_notices_v1` requires proactivity controls and follows `agent_task_progress_v1`. It lets a host display a local project notice through `CognitionNotice`. The legacy `task_ref` field carries the subject `project:<id>`, which must match the notice context's project. Project notices use `report_status` and carry evidence references for the observation.

`terminal_host_notices_v1` follows project notices and requires proactivity controls. A local `CognitionNotice` can carry the subject `host:<id>` with `report_status`. The daemon confirms process exit using the authenticated socket's Linux peer pidfd after an unplanned disconnect. When Linux retains the original process's wait status, the notice can include its terminating signal. A surviving host can see the notice in the same project, or in a personal context for an unprojected source. The retirement protocol requires a separate surface receipt.

`cognition_proposal_v1` adds `CognitionProposal`, `CognitionProposalResult` and `Goals` replies and `CognitionProposalApprove`, `CognitionProposalDecline`, `WatchTask`, `GoalCancel` and `GoalList` requests. [Proposals and goals](cards-and-consent.md#proposals-and-goals)

`cognition_notice_v1` adds display-only `CognitionNotice` and `CognitionNoticeWithdrawn` replies and `CognitionNoticeDisplayed` and `CognitionNoticeDismissed` acknowledgements. [Proactive notices](cards-and-consent.md#proactive-notices)

`proactivity_controls_v1` adds `ProactivityControl` for the exact current `ContextRef`, with `inspect`, `focus_two_hours`, `end_focus`, `pause_task` and `resume_task` actions. `ProactivityState` carries acknowledged focus and task deadlines as optional remaining milliseconds, whether the bound task can be paused, and a typed status. It is also pushed on relevant context, expiry and desktop state changes. `CognitionNoticeRevoked` clears an identified proactive notice; local task finish receipts use a separate ID form. [Temporary suggestion controls](cards-and-consent.md#proactive-notices)

Requests: residency, geometry/focus/input, appearance, presence, content-free task observations, session lock/resume, audio observation, resync. Task status comes from bound source metadata; no command/output/cwd is transported. Appearance skin/motion are whitelist-validated and persisted once for all hosts. Audio speaking requires nonzero actual played counter; connecting/generated samples alone never imply listening/playback. Turn counter regression/replay is rejected, disconnect clears audio posture.

On Linux the client connects nonblocking. A full listen queue returns
`WouldBlock` and the caller can retry with a fresh connection.
After a successful handshake the client batches queued requests, preserving
control order across partial writes. If the outbound queue fills, `poll`
continues delivering inbound replies while unsent requests await writable
capacity. Serialization stops at the frame limit before enqueueing.

Passive geometry/focus are latest-value coalesced client-side before serialization. Retirement/task/control frames are never silently evicted. Queue max128; saturation returns explicit backpressure, and an integration unable to retry must disconnect/hide rather than pretend success. Daemon queue saturation terminates fail-closed with the durable possible body retained. No approval/execution messages exist in this foundational protocol; adding one requires a reviewed bounded control lane, not reusing geometry.

## Explicit desktop observer and healthy close
`DesktopHello` is a separate no-body role. It must originate from the exact executable configured by `EVA_COMPANION_DESKTOP_EXE` (absolute path matched against SO_PEERCRED PID's `/proc/PID/exe`) and the bound graphical session. Only that role may publish SessionLock/Resume; native hosts cannot grant themselves desktop-observer authority. CompositorHello also requires this executable allowlist. This is application provenance, not protection against a malicious same-UID process.

The real JWM observer is independently opt-in (`JWM_COMPANION_OBSERVER=1`, or scene mode) and detects suspend using kernel BOOTTIME versus MONOTONIC offset, not an Instant gap. Once observed, lost desktop status persists as unknown: data/model/voice starts and new residence are blocked until authoritative status returns. Lock cancels text work and withholds late generated text. Before an observer is configured, global lock detection is not claimed; native visibility and actual integration still require testing.

Native lock/Hidden revoke and require retirement. A compositor-only already-authorized current-boot scene may retain **the same token** while locally suppressed by lock or Hidden. It cannot grant another body. Unhide resumes only that retained token; snapshots never grant. Any uncertain disconnect/restart still records a possible body and requires real retirement evidence.

Recall unhides presentation but never unlocks the desktop or waives old removal proof. At most one original-host/incarnation recall is queued while blocked and is canceled on host/context destruction. It prepares only once the old body is proven retired and geometry is safe.

Withdraw marks the source unavailable and cancels speculative placement without setting global Hidden. The old owner must submit a real body-free frame and exact Retired proof before `RetirementAccepted`; `WithdrawalAccepted{host_id,incarnation}` is emitted only when that host has no possible body. Last64 accepted retirement tokens are durable and support idempotent ack replay after an acknowledgement is lost; this is evidence reuse, not timeout inference. Older evicted acknowledgements can conservatively require operator/native evidence handling.

Output backpressure is connection-local. An overfull/malformed/slow peer is disconnected, its possible body remains conservatively in recovery, and healthy peers/authority continue. Revoke/review/result messages are never silently discarded while pretending the connection is healthy. Ordinary operation errors use OperationError; Rejected is reserved for terminal registration/session failures and is followed by teardown.

## Previous window diagnostics

`owner_diagnostics_v1` gives admitted work cards a connection-local view of the wait for the previous body to clear. `OwnerDiagnostics` distinguishes a still-connected window from a disconnected owner and indicates whether the trusted desktop accepts a location lookup. It carries an opaque revision for the current wait. A cleared wait closes its view, including during lock or withdrawal.

The user can send `LocatePreviousOwner` with the current revision. A successful `OwnerLocationResult` contains only the display label and one-based workspace numbers verified by the desktop. The coordinator correlates the lookup with the retained native binding and discards results after expiry or a change to the wait. Location is read-only. The regular clearance proof governs any new placement.

The X11 locator uses the registered JWM x11rb observer on the existing authenticated desktop connection. JWM opts in through the v2 desktop source marker. A v1 observer uses the original clearance protocol. A verified location requires the current window lifetime, the same display server and process generation, and a live retained binding. Backends without a verified surface binding provide the wait diagnostics.

On JWM's native Wayland backend, `wayland_owner_location_v1` pairs the coordinator's two-second challenge with the terminal's mapped `wl_surface` on its toolkit display connection. The authenticated desktop checks the surface's client, process generation and native window lifetime before reporting a binding or location. The Wayland association expires on desktop replacement or a change of owner. Other Wayland backends show the wait diagnostics when native identity is unavailable.

## Resident task hints

A terminal can append `work_pose_v1` to its ordered host feature list. When
accepted, the coordinator can include an optional `work_pose` object on a
`snapshot`. The object carries the owner's exact `ContextRef` and observed
`TaskStatus`. It carries no command text, output, title or instructions.
The original `pose` field stays unchanged. Older clients receive the
original snapshot shape. If an older daemon rejects the feature list before
admission, the existing worker retries the shorter prefix.

The coordinator includes this object only for the admitted, matching
host, incarnation, surface and token while that task actually determines
the selected pose. Both `running` and `needs_review` use `look_at`.
A transition between them produces a new owner snapshot even at the
same residence revision. `failed` requires `guard_failure` and
`succeeded` requires `celebrate_briefly`. All other combinations omit the
hint. A resync rechecks the current context and fact.

The receiving gate requires the negotiated capability, the current grant,
an exact match to the locally observed context including pane and revision,
and the expected pose. It clears the hint on loss of the binding. For the
bound task, a conflicting local observation at the same or a newer local
revision clears the displayed hint immediately, including for an unknown
result. Older local observations are ignored. A delayed snapshot with a
conflicting hint cannot restore that marker. Only an accepted coordinator
snapshot can supply the replacement. A host may retain a safe layout anchor
while waiting. This local check adds no wire fields. A hint does not
authorize a grant, an approval, a handoff, or a task state update.


## Local Calm idle

A host can append `local_calm_idle_v1` to the ordered optional features
after `work_pose_v1` when both are requested. These two features can be
negotiated independently. Only the current owner's accepted capability
selects the neutral Calm idle policy. The coordinator holds `idle` between
authoritative poses. The host schedules the visible closing and reopening
of the eyes on its local monotonic clock. No new message, pose key or
receipt type is introduced.

Task, input, voice, movement, quiet, lock and sleep decisions stay with
the coordinator. Explicit blinks are still separate poses. Disconnect
clears the capability. A client or coordinator that does not negotiate
it uses the original coordinator-driven Calm gesture cadence.

## Local memory index

Append `memory_index_v1` after the earlier options and before
`memory_search_v1` when both are present. It requires `memory_management_metadata_v1`. A host can then
request `MemoryIndex` for its exact current context and one authorized
scope. The existing management-only scope grants and desktop withdrawal
rules also apply here. The request takes an exclusive positive `before_id`
cursor, a `limit` from 1 to 20 and optional `kind` and `expired` filters.
Filters run before pagination. A null filter includes all values.

The reply echoes the context and scope, with descending metadata rows,
`paused` and `next_before_id` from one read snapshot. The cursor is the
last returned ID if another match exists. Rows exclude bodies, source
event IDs and evidence references. Confidence requires `memory_confidence_v1`.
Legacy `MemoryList` messages and replies are unchanged. Neither operation
grants model access.

## Local memory search

Place `memory_search_v1` after `memory_index_v1` and before
`memory_stats_v1` when those options are present. This feature requires
`memory_management_metadata_v1` and works independently of `memory_index_v1`.
`MemorySearch` uses the same context, scope, cursor, filters, limit and
withdrawal rules as `MemoryIndex`. It also requires a literal `query` of
1 to 256 UTF-8 bytes, with some non-whitespace text and no NUL, and an
explicit `include_excerpt` boolean. Matching folds ASCII case only. Both
keys and values are searched before pagination.

The reply echoes the context and scope, with `paused`, `next_before_id`
and descending entries from one snapshot. Each row contains an index
`entry`, `key_match` and `value_match`. At least one flag is true. If
requested, `excerpt` preserves the first matching value text and up to
32 Unicode scalar values on each side, or the first 64 for a key-only hit.
An ellipsis marks each truncated side. Short values can fit in full.
With `include_excerpt: false` the store skips excerpt construction and the
field is absent. The reply excludes the query, source IDs and evidence.
Search grants no model access. An unnegotiated request fails with
`memory_search_not_negotiated`.

## Local memory statistics

Place `memory_stats_v1` after search and before `memory_expiring_v1`
when present. It requires `memory_management_metadata_v1`
and works without the index, search or confidence features. A `MemoryStats`
request names the host's current `context` and one authorized `scope`.
The same management grants and desktop withdrawal rules apply as for
`MemoryIndex`. Unnegotiated requests fail with `memory_stats_not_negotiated`.

The reply echoes the context and scope. A single snapshot supplies
`paused`, `by_kind` and `next_expiry_at`. At the coordinator's `as_of_ms`,
deadlines at or before that time count as `expired`. All other records count
as `active`, including records with no deadline. The `expiring_soon`
subset expires in the next 604,800,000 milliseconds, including the upper
bound. The five rows in order are `note`, `preference`, `project_knowledge`,
`experience` and `procedure`, including rows with zero counts.
`next_expiry_at` gives the earliest future deadline across all five kinds
in Unix milliseconds, or null. No entry identifiers, keys, values or
evidence are returned. No retrieval grant is created.

## Upcoming memory expirations

Place `memory_expiring_v1` before `memory_set_expiry_v1` when both are
present. It requires `memory_management_metadata_v1`.
Index, search, statistics and confidence support are optional. Each
`MemoryExpiring` request requires the current `context` and one authorized
`scope` under the same management and withdrawal rules as `MemoryIndex`.
Unnegotiated requests fail with `memory_expiring_not_negotiated`.

Provide a `limit` of 1–20, an optional `kind` and exactly one `window`.
For the first page, `{"days":7}` selects seven 24-hour periods. Days
range from 1 to 365. Subsequent requests use `{"after":CURSOR}` with
the previous reply's non-null `next_after` object and the same filters.
The cursor contains the original inclusive `until_ms`, the last row's
`expires_at` and its positive `id`. Times are positive Unix milliseconds
within the signed 64-bit range. The cutoff cannot precede the cursor's
expiry or exceed 365 days from the coordinator's current time.

The reply echoes the context and scope and carries `as_of_ms`, `until_ms`,
`paused`, `entries` and `next_after`. Each page reads a fresh snapshot.
Only records with `as_of_ms < expires_at <= until_ms` qualify. Entries use
the `MemoryIndexEntry` shape in strictly ascending `(expires_at, id)` order.
Continue strictly after the cursor even if its row was deleted or expired.
A null cursor means no more matches in this snapshot. A cursor conveys
no permissions. This operation exposes no body or evidence and grants
no retrieval access.

## Reviewed memory expiry changes

Place `memory_set_expiry_v1` before `memory_duplicates_v1` when both
are present. It requires
`memory_management_metadata_v1` and is independent of expiry listing.
Each `MemoryExpiryPropose` must supply the current `context`, one authorized
`scope`, a positive entry `id`, its `expected_revision` and an explicit
`expiry`. Use `{"at":1900000000000}` for an absolute future deadline in Unix
milliseconds or `"never"` to remove a deadline. The timestamp must fit a
signed 64-bit integer. Missing or null expiry is invalid. The ordinary
`MemoryPropose` change set is unchanged. Unnegotiated requests fail with
`memory_set_expiry_not_negotiated`.

`MemoryExpiryReview` echoes the context, scope and expiry and supplies
`as_of_ms`, the original `entry` as a `MemoryIndexEntry`, `review_id` and
`digest`. Confidence data requires `memory_confidence_v1`. No body, source ID
or evidence is transmitted. The coordinator binds the full original entry
to this one review. Show the old and proposed deadlines to the user.
Only after explicit approval send `MemoryApprove` with the same context,
review ID and digest on this connection. Decline with `MemoryCancel`.

The write requires unpaused memory, the original revision and generation,
and a deadline that is still in the future if set. Lock or context loss
withdraws the review. On a matching committed `MemoryResult`, the revision
has advanced by one. The original provenance and confidence assessment
survive the change. Hosts must refresh their metadata after an unknown
outcome and never automatically retry the write.

## Find exact duplicates

Place `memory_duplicates_v1` before `memory_rename_v1` when both are present.
It requires `memory_management_metadata_v1`
and works independently of index and search. Send `MemoryDuplicates` with the
current `context`, one authorized `scope`, a positive `id`, an
`expected_revision` from 1 through 2⁶³ − 1, a `limit` from 1 through 20
and an optional positive, exclusive `before_id`. This request follows the
desktop, context and scope checks for a management list. An unnegotiated
request returns `memory_duplicates_not_negotiated`. Missing targets,
targets in another scope and revision mismatches return `memory_conflict`.

The reply echoes `context` and `scope` and reports `as_of_ms`, `paused`,
`target`, `entries` and `next_before_id`. Both the target and each result
are `MemoryIndexEntry` records. Confidence requires `memory_confidence_v1`.
The coordinator compares the exact UTF-8 bytes of the stored bodies inside
one SQLite snapshot. The target is excluded from the matches. Expired
records and every kind are eligible. Results have descending IDs. For
another page use the last returned ID in `next_before_id`. Null ends the
list. Each page checks the scope and target again. The cursor grants no
access and does not freeze the database between requests.

## Rename a memory key

Place `memory_rename_v1` before `memory_set_kind_v1` when both are present.
It requires `memory_management_metadata_v1`
and is independent of expiry edits and duplicate lookup. Send
`MemoryRenamePropose` with the current `context`, one authorized `scope`,
a positive `id`, `expected_revision` from 1 through 2⁶³ − 2 and `new_key`.
The key contains 1 to 128 ASCII letters, digits or characters from `_-.:`.
An unnegotiated request returns `memory_rename_not_negotiated`. Keeping the
same key returns `memory_unchanged`. An occupied key in this scope, a missing
entry or a scope or revision mismatch returns `memory_conflict` for an
authorized scope. An unauthorized scope is denied before lookup.

`MemoryRenameReview` echoes `context`, `scope` and `new_key`, and supplies
`as_of_ms`, `review_id`, `digest` and the original `entry` as a
`MemoryIndexEntry`. Confidence requires `memory_confidence_v1`. The body,
source ID and evidence stay in the coordinator. Check the target and show
both keys. Use `MemoryCancel` to decline. After explicit approval, send
`MemoryApprove` on this connection with the matching context, review ID
and digest. Lock or context loss withdraws the review.

Commit requires unpaused memory, a matching generation and original entry,
and a free key in this scope. A committed `MemoryResult` advances the
revision by one and refreshes the update time. Expiry, provenance and
confidence remain intact. After an unknown outcome, refresh the list
before considering another write.

## Change a memory kind

Place `memory_set_kind_v1` before `memory_preview_v1` when both are present.
It requires `memory_management_metadata_v1`
and works independently of typed puts, key changes and expiry edits.
Send `MemoryKindPropose` with the current `context`, one authorized `scope`,
a positive `id`, `expected_revision` from 1 through 2⁶³ − 2 and `new_kind`.
The five accepted values are `note`, `preference`, `project_knowledge`,
`experience` and `procedure`. Without negotiation, the coordinator returns
`memory_set_kind_not_negotiated`. A matching current kind returns
`memory_unchanged`. The same scope and conflict checks apply as for renames.

`MemoryKindReview` echoes `context`, `scope` and `new_kind` and supplies
`as_of_ms`, `review_id`, `digest` and the original `entry` as a
`MemoryIndexEntry`. Only hosts with `memory_confidence_v1` receive the
assessment. The original body, source ID and evidence remain local to the
coordinator. Check the target, display `entry.kind` and `new_kind`, then
use the same `MemoryApprove` or `MemoryCancel` flow as for renames.

The review binds both kinds to the original entry. Commit checks the
previous kind again inside the write transaction. Lock or context loss
withdraws the review. A successful commit increments the revision, updates
the modification time and preserves the origin, evidence, confidence and
deadline. Setting `procedure` grants no execution or recall permissions.

## Preview question recall

Place `memory_preview_v1` after `memory_set_kind_v1` when both are present.
It requires `memory_management_metadata_v1`.
Send `MemoryPreview` with the current `context`, one authorized `scope` and
a nonblank `question` of at most 8192 UTF-8 bytes with no NUL. Without
negotiation the coordinator returns `memory_preview_not_negotiated`.
The scope must match the context or have a management grant. Desktop
withdrawal blocks the request and paused memory returns `memory_paused`.

The `MemoryPreview` reply echoes `context` and `scope` and includes `as_of_ms`,
`selection` and up to four active `MemoryIndexEntry` rows in `entries`.
For `matched`, only positive matches appear, ranked by relevance, effective
confidence, recency and ID in descending order. `fallback` uses the last
three criteria when no terms match. `empty` means no active entries.
Only hosts with `memory_confidence_v1` receive assessment details.

The coordinator uses the same per-scope ranking as dialogue before the
combined memory size check. No question, body, excerpt, source ID or
evidence appears in the reply. The operation neither changes `MemoryUse`
grants nor starts a model request.

## Explain recall and measure dialogue memory

Append `memory_preview_explain_v1` last. Both `memory_preview_v1` and
`memory_confidence_v1` must also be negotiated. Send `MemoryPreviewExplain`
with the same `context`, `scope` and `question` fields and limits as
`MemoryPreview`. Without negotiation the coordinator replies with
`memory_preview_explain_not_negotiated`. A regular preview keeps its
existing response shape even on connections that negotiated explanations.

`MemoryPreviewExplained` echoes `context` and `scope` and returns
`as_of_ms`, `selection` and up to four ranked `entries`. Each contains
`entry` (a `MemoryIndexEntry`) and `reason`. `term_hits` counts matching
distinct terms, up to 16. `phrase_hits` counts matched phrase links, up to
15. The sum determines relevance. The split never breaks a tie. A fallback
has zero for both counts. No term text, excerpt, source ID or evidence
is returned.

In each `reason`, `v1_bytes` measures the serialized entry including any
assessment and `v2_bytes` measures the UTF-8 length of `key: value`.
Both sizes come from the same records and time as the counts. For the
active route, sum its sizes once per selected record across distinct
authorized scopes. Exactly 4096 bytes is permitted. A larger total yields
`memory_context_budget_narrow_scope` before dispatch. This check covers
dialogue memory only. The preview still returns all selected candidates
and never makes a provider request or grants model access.
