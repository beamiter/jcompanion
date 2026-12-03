# Reviewed project materials

Hosts that negotiate `WorkspaceContextV1` can send a saved project material packet to Eva for one explicit question. The packet contains the selected Workspace conversation and revision, its project, authored goal and progress fields, and up to 16 materials. Each material carries its kind, label, text, truncation flag and optional source conversation, event and revision. The total visible text and labels have a 64 KiB budget.

The host reads the selected packet and verifies its source anchors through its Workspace owner. It presents the exact packet and its coverage to the user. The coordinator validates the packet shape and current project binding. The host must revalidate the selected Workspace packet revision and source revisions before submitting approval, since the coordinator receives the admitted host's supplied material rather than reading repository files itself.

Conversation and source identities preserve the Workspace owner's exact values, including source-qualified JSON tuples, paths and Unicode. Their bounds are 32 KiB for a conversation identity, 512 bytes for an event identity and 256 bytes for a source revision, with nonempty values and no NUL. These checks apply only to Workspace material provenance. Other protocol identities keep their existing limits and character rules.

## Upload and review

The existing IPC frame limit remains 64 KiB. Serialize one `WorkspaceContextPacket` as UTF-8 JSON, compute its SHA-256 over the serialized bytes, and send `WorkspaceContextBegin` with the exact current `ContextRef`, a fresh packet ID, source conversation, packet revision, serialized byte count and digest. The serialized packet is bounded to 512 KiB to accommodate escaped JSON.

The authority returns `WorkspaceContextProgress` with next index 0 and received bytes 0. Send sequential `WorkspaceContextChunk` requests of at most 4096 UTF-8 bytes, cutting only at character boundaries. Wait for the matching context, packet ID, next index and cumulative received-byte reply before sending the next chunk. The shared host adapter exposes these replies through `take_context_access()` and capability status through `gate.workspace_context_supported()`.

Send `WorkspaceContextReview` after the final acknowledged chunk. `WorkspaceContextReview` replies with the exact context, packet ID, source conversation, packet revision, digest, random review ID, material count and text-byte count. Compare every field with the locally previewed packet before making approval available. Beginning another upload replaces the previous upload and review. `WorkspaceContextCancel` with the original context and packet ID immediately discards a dismissed preview.

Native adapters can use `companion_host::workspace_review::Review` to serialize,
chunk and acknowledge the exact packet, then validate the coordinator's review
and produce a single submit request. Each adapter still owns selection and
source revalidation through its actual Workspace host before sending.

The user submits through `DialogueStartWorkspace` with question text, exact context, packet ID, review ID and digest. This consumes the review once before the ordinary Provider admission and budget checks. A failed or unknown request requires a fresh review, after checking the existing turn outcome. There is no automatic Provider dispatch during upload or preview.

Uploads expire after 60 seconds, and the coordinator tick discards their retained bytes even when the connected host remains idle. A changed context, desktop lock or observer loss, withdrawal, disconnect, invalid chunk or mismatched review invalidates pending access. A later unlocked observer cannot revive a previously reviewed packet. The packet's project must match the current nonempty project. The source conversation and packet revision must match the upload declaration.

## Provider and history

The request carries the packet in a separate user-role `untrusted_workspace_context` data block with its reviewed context, digest and provenance. Decision-v2 snapshots expose `workspace:MATERIAL_ID` evidence references. Materials remain untrusted user data and do not grant execution, memory writes or tool permissions.

Valid reviewed packets have a separate 1 MiB encoded Provider-request ceiling, including tool-loop continuation. Legacy input, selection, reply and IPC ceilings retain their existing values. Normal configured Provider budgets still apply to the complete request. Material bodies remain session-local and are excluded from later reusable conversation context and durable dialogue metadata.

## Verification

The normal framed-IPC fixture exercises a full-budget packet, escape-heavy material, no Provider dispatch during preview, one accepted submission, replay refusal, exact user-role provenance, project/revision/digest mismatch and context/desktop-lock invalidation. It uses a local simulated Provider.

```sh
cargo test --locked --workspace --all-targets
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --locked --bin jcompaniond
XDG_SESSION_ID=eva-fault-test python3 tests/workspace_context_contracts.py \
  --binary target/debug/jcompaniond --report /tmp/workspace-context-ipc.json
```
