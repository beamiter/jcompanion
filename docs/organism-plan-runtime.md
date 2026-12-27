# Explicit dependency plans in the coordinator

The coordinator uses `jagent::planning::TaskPlan` to validate task dependencies. The workspace `Cargo.toml` and `Cargo.lock` pin one Git revision of `jagent` for both the coordinator and `companion-openai`.

## IPC flow

The framed protocol supports these explicit requests from a host that negotiated cognition proposals and delegation.

1. `plan_create` carries the exact current `context` and a version-1 `plan_json` string. The coordinator persists the plan and returns `plan_result` with a stable `plan_id`.
2. `plan_read` carries `context` and `plan_id`. Its `plan_view` reply contains the graph and node status projected from current operation evidence.
3. `plan_select` carries `context`, `plan_id`, `node_id`, and the `proposal_id` and `digest` of an existing, reviewed Agent handoff proposal. It selects that exact proposal for the ready node. The host then sends its ordinary `cognition_proposal_approve` for the same proposal and digest. Selection alone creates no operation.
4. `plan_view` supplies `retirement_digest` when all bound operations have exact settled evidence. `plan_retire` carries the current `context`, `plan_id` and that digest. The digest covers the plan, current context, bindings and terminal owner proof. Retirement removes that plan and its selected pending proposals, releases its terminal-proof pins, and makes its slot available for another plan. Unstarted plans can also be explicitly retired. A changed review or any live, unknown or missing bound operation refuses retirement.

A minimal graph uses this shape.

```json
{"schema_version":1,"tasks":[{"id":"build","role":"coding","description":"Build the selected project","dependencies":[]},{"id":"verify","role":"testing","description":"Verify the build","dependencies":["build"]}]}
```

The current IPC budget accepts up to 32 nodes and 16 KiB of graph JSON. The private profile can retain 16 plans. These are resource bounds for this transport integration. The shared planning library exposes its broader independent bounds.

## Prepare a task draft from a ready node

An admitted desktop that negotiates `PlanNodePreparationV1` can prepare the selected ready node directly from its detailed plan review. `PlanPrepareNode` carries the full current context, plan and node IDs, a request ID and the review's evidence digest. The coordinator builds the preview from the saved task and verified prerequisite receipts. This also works in a new project before it has any task observations.

`PlanNodePreparationResult` returns the exact composer title and goal with a connection-owned selection receipt. Preparation reads local plan state and keeps its receipt private to the plan workflow. A separate `PlanApproveSelected` rechecks current scope, plan control, evidence and node readiness before sending one handoff. The desktop then opens the existing task composer, where task creation and start remain explicit.

Replaying the same preparation request returns the same live receipt. A successful approval consumes it. Replacing the selection, changing scope, transferring plan control or losing the connection requires a fresh review and preparation.

Newly approved prepared handoffs persist a goal-proof requirement before delivery. The coordinator reads the exact saved goal digest together with task status and validation from the authoritative Workspace host. A node completes when Workspace proves the saved goal matches the approved goal and reports both task completion and passed validation. A revised task can finish in Workspace while the original plan node stays unresolved. When the Workspace host only supports older status queries, the plan waits for goal evidence.

At startup the coordinator also checks earlier bindings in active plans. It restores the goal-proof requirement when the stored operation digest exactly matches the historical prepared handoff text reconstructed from the plan and its prerequisite receipts. The original receipt is retained for audit. Workspace must confirm the saved goal and passed completion before the node supplies credit again. Descendants with existing bindings withhold plan credit while that prerequisite is unresolved. Prepared origins whose historical input cannot be reconstructed need separate review.

An admitted desktop that negotiates `PlanPreparedGoalEvidenceV1` receives prepared goal verdicts in its detailed proof pages. Each entry contains only the displayed node ID, operation ID and one of `awaiting`, `matched` or `mismatch`. Review displays the saved goal result alongside the existing node state. The result is scoped to the exact plan evidence and changes when Workspace supplies new evidence. Matching a saved goal is one requirement for completion. Task completion and passed validation retain their existing authority. Older desktops receive the original proof page shape.

## Execution evidence and recovery

The coordinator also reads status-only jsh validation provenance through the same-UID Workspace socket. `InspectEvaHandoffWithValidationFindings` carries the approved operation's origin host, project and revision. A bounded receipt identifies that operation, the Workspace validation operation, the server-assigned validation run, attempt, timestamps, elapsed duration and exit code. Workspace supplies the exact task and runtime incarnation around this receipt. The coordinator can also read receipts from `InspectEvaHandoffWithShellValidation` and task status from the legacy query.

The operation ledger retains the latest authenticated shell receipt for live and settled task bindings, including proofs pinned by plans. An authenticated typed finding can supplement the same receipt. Exact replay preserves the ledger bytes. A greater attempt can replace the previous receipt and finding. The ledger rejects conflicting evidence for the same attempt and stale task reports.

The task runtime's validation and explicit task acceptance continue to determine operation completion and dependency readiness. A privacy projection can keep validation inconclusive while the separate shell receipt retains its observed exit code. The receipt contains status metadata and leaves command text, output and Provider dispatch under their existing authority.

`plan_runtime::Store` binds the selected node to the operation created by the existing approved handoff path, with its exact originating context. The normal task composer, task start, per-command approvals and task validation retain their existing authority. An unrelated proposal in the same context fails the selection check before operation dispatch.

A durable `plans-handoff.json` marker binds the original operation ID, executor context, argument digest and before/after plan-book digests. The coordinator reserves an authorized operation, persists the plan binding and ledger retention pin, then durably removes the marker. Only then does it record dispatch and send the handoff. On startup a matching marker with a ledger entry proves delivery was never attempted. Recovery retains the original operation as cancelled, restores its plan binding and leaves dependent work blocked. A matching marker without a ledger entry or plan update is discarded and the node stays ready for explicit approval. Inconsistent evidence leaves the plan store unavailable. Finish recovery before downgrading to a version that does not read the marker.

An approved plan handoff gives the native task composer the selected node's role and authored task description, followed by the reviewed proposal. The coordinator records the digest of that delivered goal. If it exceeds the handoff text limit or contains an unsupported control character, approval returns `plan_handoff_goal_invalid` before persisting an operation. Shorten or revise the authored node and review the new combination before execution.

When there is room in the goal, the handoff for a dependent node includes each verified direct prerequisite's node ID, operation ID, executor, task ID and report revision. These fields come from the current plan projection, which must still match the selected evidence digest on the reviewed route. Root nodes keep their existing goal. A large prerequisite list can appear as a count and digest. If the authored goal leaves too little room for the digest, the detailed plan review supplies the full receipts. Shell commands, output and later validation receipts stay in their existing stores and sharing flows.

Before recording an operation, the coordinator checks whether the plan book can fit the exact new owner binding. A `plan_store_full` result leaves the saved plans readable and leaves the node available for a later approved retry after capacity is released.

A node completes only when the existing operation ledger has verified success and its receipt's executor and task reference match the bound host and created task. A failed, cancelled, disconnected, missing or unknown operation leaves dependent work blocked. A restart preserves node bindings and recovers dispatched operations as unknown. Selecting a bound node again cannot duplicate execution. Plan-bound operations are pinned in the same authoritative operation ledger before delivery. When the ordinary 128-record history retires a pinned terminal operation, its exact operation, executor binding and receipt move into a separate archive. That archive has a 512-proof bound matching the maximum 16 plans of 32 nodes. Ordinary history can continue retiring settled operations at that bound. Unsettled and unknown operations stay in the active ledger. Archived receipts remain immutable, with matching replays deduplicated and conflicting reports refused.

An identical terminal report from the bound executor is a no-op even after a coordinator restart. The ledger and reviewed plan digests stay stable across that replay. A changed typed validation result with the same receipt still updates the active proof. Conflicting receipts or task identities are refused. Legacy records without typed detail adopt it on the next compatible report. Startup also uses exact durable terminal evidence to repair an active watch whose update failed after the ledger commit.

The operation file reads schemas 1 through 10. It writes schema 10 for recognized historical prepared handoffs with a recovered goal digest, schema 9 for other prepared handoffs with a goal-proof requirement, schema 8 when the approved repair journal contains records, schema 7 for project validation history, schema 6 for a retained typed validation finding, schema 5 for shell validation receipts, schema 4 for typed terminal detail, and schema 3 otherwise. On upgrade, the coordinator pins existing exact plan-to-operation associations before processing new requests. Restart keeps archived terminal proof and never redelivers it. Missing, mismatched or corrupt proof grants no completion. Downgrade requires state compatible with the older daemon's supported schemas.

The plan book reads schemas 1 through 6. It writes schema 2 until the first control transfer, schema 3 after transfer, schema 4 when it stores a retained report grant, and schema 5 when it stores an active recovery code digest. Explicit retirement first persists an authorization marker alongside removal of the active plan. Only then may the ledger release the reviewed terminal pins. The final plan write clears that marker. Startup finishes a durable marker whether a crash happened before or after proof release. It never releases unresolved owner evidence. A completed retirement leaves normal bounded operation history available until its ordinary retirement, while removing the plan's separate archived proof. Retired plan identities remain unavailable for execution, including on request replay. Earlier plan-book readers require a compatible migration before downgrade.

## Candidate checks

```sh
cargo test --locked -p jcompaniond plan_runtime::tests
cargo build --locked -p jcompaniond
XDG_SESSION_ID=eva-fault-test python3 tests/plan_runtime_contracts.py \
  --binary target/debug/jcompaniond --report /tmp/plan-runtime-ipc.json
```

The focused tests exercise dependency readiness, exact receipts, stale scope, persistence failures, crash recovery, unrelated proposal rejection and real framed IPC. Provider replies and host task reports in the IPC fixture are synthetic. Existing daemon Clippy findings require the baseline `too_many_arguments` and `items_after_test_module` allowances for a strict candidate check.

The Workspace progression fixture runs the coordinator, standalone Workspace host and jsh with local fixture Providers. It executes a reviewed Build, starts Verify from the accepted Git commit, and checks the exact prerequisite receipt in Verify's handoff. It retains a failed jsh validation attempt across coordinator restart. An explicit fixture correction, validation retry and acceptance complete the same Verify task and operation. The next review node stays undispatched. Run `python3 tests/plan_workspace_progression.py --help` for the exact binary, checksum and output arguments.

Run the fixture with `--prepared-handoffs` to start from a project without task observations. It checks the prepared goal at approval, when Workspace saves the draft, and in the local fixture Provider's first launch prompt. Pair it with `--reviewed-repair-application --verified-plan-report` to cover the accepted Build, reviewed repair and Close report in one run.

The `tests/prepared_goal_credit_contracts.py` fixture tests edited and matching goals through real Workspace and jsh, using local fixture Providers. With `--workspace-legacy`, it also checks that a status-only Workspace defers credit and that a proof-capable Workspace can settle the same completed task after replacement. With `--daemon-legacy`, it creates historical prepared operations on the previous coordinator and upgrades the same stored plan for reverification.

## Official local operator commands

The installed `jcompaniond` binary provides the operator entry points. Save the exact selected project context returned by the originating plan view in a JSON file. Its host, pane, task, project and revision identify the reviewed scope.

```json
{"host_id":"forge-main","pane_id":"pane-a","task_id":null,"project_id":"project-alpha","revision":7}
```

Review that plan through the normal local service.

```sh
jcompaniond --plan-review PLAN_ID --context /path/to/plan-context.json
```

The command uses `EVA_COMPANION_SOCKET`, then `$XDG_RUNTIME_DIR/jcompanion/eva.sock`. `--socket PATH` explicitly selects a private local socket. The same-UID operator connection supports plan inspection, bounded proof reads, report sealing and retrieval, and exact reviewed retirement.

Stdout contains one review JSON value with the selected context, graph, node state, operation identity, original task binding, owner report revision and executor receipt. Unicode display escapes preserve valid JSON and decode to the original text. Proof pages carry the same observed `evidence_digest` throughout the review. This read-only version also covers unresolved owner facts. `retirement_digest` is present only when the authority can retire the plan.

For a quick status check, request a JSON summary, or show only blocked nodes in Chinese.

```sh
jcompaniond --plan-review PLAN_ID --context /path/to/plan-context.json --summary
jcompaniond --plan-review PLAN_ID --context /path/to/plan-context.json --state blocked --zh
```

Both `--state` and `--zh` imply `--summary`. Select one state from `ready`, `blocked`, `in_flight`, `completed`, `failed`, `cancelled` or `unknown`. The CLI validates the complete review before filtering. In summary JSON, `counts` and `total` describe the whole plan. `shown` counts the rows in `nodes` matching `state_filter` (null for all states). An empty match succeeds with zero rows. Each row includes the node ID, state and `waiting_for`, a list of its unfinished direct dependencies and their states, even when a dependency falls outside the filter.

Use `--trace NODE_ID` in place of `--state STATE` to inspect one task across
the fully reviewed plan. Add `--zh` for a Chinese path listing.

```sh
jcompaniond --plan-review PLAN_ID --context /path/to/plan-context.json --trace build
```

Trace JSON contains `plan_id`, `target` (node ID and state), `blockers` and
`affected`. Each result has `node_id`, `state` and a `path` of node IDs. Every
path runs from a blocked task towards an unfinished prerequisite. If
`test` waits for `build` and `build` waits for `fetch`, tracing `build` shows
`["build","fetch"]` under `blockers` and `["test","build"]` under `affected`.

The trace follows only current waits. It traverses blocked prerequisites
until it reaches a ready, in-flight, failed, cancelled or unknown node.
The affected list includes both direct and indirect waiting tasks. Each
node appears once with a shortest path. Ties follow dependency order
upstream and plan order downstream. A completed node has two empty lists.
A missing node fails without printing a partial result. The command does
not select, dispatch or retry any task.

Summaries and traces omit task descriptions, operation details, owner proofs and confirmation digests. Node IDs remain visible. For explicit retirement, copy the observed retirement digest from the full review without summary options.

```sh
jcompaniond --plan-retire PLAN_ID --context /path/to/plan-context.json \
  --confirm-digest OBSERVED_RETIREMENT_DIGEST
```

The retirement command first displays current review JSON. It compares the explicit confirmation byte-for-byte with the observed retirement digest, then forwards that digest and the captured context revision unchanged. A changed scope, missing proof, stale digest or unresolved operation requires a fresh operator review. The common `companion_client::plans::PlanController` provides the same review and confirmation flow for host controllers, through explicit `PlanReview` and digest-bound proof pages. Ordinary `PlanRead` retains its legacy reply shape.

Exit status 0 means the review completed, or the authority confirmed `plan_retired`. The retirement result appears separately on stderr as `plan_retired PLAN_ID`, leaving stdout as a single JSON value. Only `--plan-review --zh` selects plain text. Exit status 1 reports rejected input, unavailable evidence, a stale confirmation or an IPC failure. A timeout after sending retirement reports an unknown outcome. Inspect the same plan identity before retrying.

### Seal a verified plan report

Complete and accept every authored node, including any closing node. Run `--plan-review` and use its current `evidence_digest` to seal the report.

```sh
jcompaniond --plan-report PLAN_ID --context /path/to/plan-context.json \
  --confirm-digest OBSERVED_EVIDENCE_DIGEST > plan-report.json
```

The coordinator stores the plan graph, the reviewed context and each accepted node's executor receipt. It includes a matching successful shell validation receipt when the Workspace supplied one. The CLI reads the stored report in bounded pages, verifies its SHA-256 and writes one JSON value. Reports with retained, explicitly approved separate repairs also include a bounded `repairs` list. Each record binds the approved repair operation and approval context to the original plan node, operation, task, source context, reviewed plan/control revision, exact failed shell attempt and any validated typed finding. An optional outcome records only the authenticated repair operation status available when sealing; it does not claim that a patch was applied to the original worktree or that the original task passed because of that repair.

Sealing still requires accepted completion of every original plan node. A successful separate repair cannot substitute for that proof or authorize replay, execution or further repair. Repair-bearing reports use schema 2; reports without repair records retain the byte-compatible schema-1 shape. The stored seal is immutable: later repair observations do not update it, and the existing byte digest and paged retrieval contract remain unchanged. At that authorized, complete seal, one bounded read-only Workspace query may add an `applications` list linking an independently accepted repair to a durable, reviewed application receipt for the original task. It records the exact native application identity, reviewed commit identities, target/source validation attempts and whether Workspace completed the application or explicitly reconciled its exact postimage after interruption. The original task's included final validation, when present, must be a later attempt. These reports use schema 3. No application field is added to schema-1 or schema-2 reports, and retrieval keeps the existing exact byte digest contract.

An absent application entry means evidence was unavailable or unsupported at seal time; it does not prove no repair was applied. Manual cherry-picks, matching Git ancestry, and later successful tests do not establish this Workspace application provenance. The query neither changes Git state nor resolves an interrupted operation, and the resulting report grants no execution or replay authority. Previously sealed reports remain unchanged even if application evidence becomes available later.

Read the archived report again after a daemon restart or plan retirement. Use the same host, pane and project scope. The original sealing scope keeps its archive access. An explicitly accepted current plan controller may also borrow read access while the transferred plan is active and its graph and node bindings match the sealed report. Ordinary retirement ends that borrowed access.

A borrowed read must start at page zero on the same operator connection. Every later page checks the exact requesting context, current control revision and report digest against that connection's cursor. Transfer away, transfer out and back, context substitution, retirement or loss of the matching active plan invalidates continuation. Start a fresh authorized read when appropriate. The operator CLI handles borrowed report pages under the exact transferred plan scope.

```sh
jcompaniond --plan-report-read PLAN_ID --context /path/to/plan-context.json
```

Repeated sealing with the original context and evidence digest yields the same archived report. If sealing times out, read the archived report before deciding whether to repeat the confirmation.

### Retire a plan and keep access to its sealed report

Use the current controller's context to preview the retirement and report together. The command displays the exact context, sealed report SHA-256 and `retention_digest`.

```sh
jcompaniond --plan-retire PLAN_ID --context /path/to/plan-context.json --retain-report
```

Approve that preview by supplying its `retention_digest`. The approval covers the reviewed terminal proof, the current control revision and the sealed report bytes. A transfer, including a transfer away and back, requires a fresh preview.

```sh
jcompaniond --plan-retire PLAN_ID --context /path/to/plan-context.json --retain-report \
  --confirm-digest OBSERVED_RETENTION_DIGEST
```

On `plan_retired_report_retained`, start a fresh `--plan-report-read` from that host, pane and project. The retired controller can read the original sealed bytes after a restart. The original sealing scope remains authorized. The approved retirement releases the plan's terminal proof, and the report grant authorizes reads only.

Use the same context to find the reports you explicitly retained during retirement. The catalog includes the plan ID, report SHA-256 and the label from the first authored task. An unavailable entry identifies a retained grant whose report could not be verified at read time.

```sh
jcompaniond --plan-report-list --context /path/to/plan-context.json
```

The command reads every bounded catalog page and returns one JSON value. The catalog digest binds the requested context and the ordered set of retained grants. Requests for later pages fail if that set changes. Use an available entry's `plan_id` with `--plan-report-read` to retrieve the sealed report.

In the desktop plan card, open **Retained reports**, choose **Load retained reports**, then choose an available report and select **Read retained report**. The desktop verifies the full report digest before displaying the JSON as selectable text.

The admitted desktop connection negotiates `RetainedPlanReportsV1` and requests the report with the digest returned by its catalog. The coordinator checks the current host, pane, project and context revision on every request. The saved grant controls which retired plans appear. Changing context, withdrawing the desktop connection or reconnecting clears displayed report content.

### Review a procedure and reopen its source

After opening a verified report, choose the report procedure review action. Eva prepares an excerpt of the accepted workflow for the current project. Review the text and choose **Remember** to save it with the report's SHA-256 as its source.

In project memory, choose **Open report source** on the saved Procedure. The current pane must hold an available retained grant for the exact digest. Eva verifies the complete report and displays it beside the memory. The source viewer requires report release notifications so it can clear the preview when the grant is released. A new pane can reopen the source after explicitly recovering report access.

### Seal and retain a report from the desktop

A desktop that negotiates `PlanReportRetentionV1` can complete the same reviewed flow in the project plan card.

1. Open the completed plan's detailed review and select **Seal report**.
2. Select **Preview report retention** and review the displayed SHA-256 of the sealed report.
3. Check **Confirm report retention** and select **Retire and retain report**.

The confirmation uses the current pane's preview and is checked again against the current retirement proof and report bytes. A context change, withdrawal or reconnect requires a new preview. After retirement, load **Retained reports** from the pane that approved retention.

### Release retained report access

In **Retained reports**, select the grant and choose **Preview access release**. Review the report SHA-256, check **Confirm release of report access**, then select **Release access**. Unavailable reports can be selected for release. Releasing a grant makes its catalog slot available and clears its displayed report in a connected pane that negotiates release support.

The operator CLI prints a read-only preview with the report SHA-256 and an approval digest. To release the grant, repeat the command with the exact approval digest.

```sh
jcompaniond --plan-report-release PLAN_ID --context /path/to/plan-context.json
jcompaniond --plan-report-release PLAN_ID --context /path/to/plan-context.json \
  --confirm-digest APPROVAL_DIGEST
```

Release removes the retained grant for that host, pane and project. The original sealer can still retrieve the archived report. Any earlier retained report pagination is checked against the updated grant on the next page.

The focused normal-entry test uses a private daemon and synthetic task receipts.

```sh
XDG_SESSION_ID=eva-fault-test python3 tests/plan_operator_contracts.py \
  --binary target/debug/jcompaniond --report /tmp/plan-operator-ipc.json
```

### Recover retained report access after a disconnect

With the report recovery capability, load **Retained reports**, select a report and choose **Create report recovery code**. Save the code privately before closing the window. The coordinator stores its digest and binds the request to the selected report SHA-256 and the current catalog. **Cancel report recovery code** revokes the code. Creating a replacement or releasing report access also invalidates the earlier code.

After the owning window disconnects, open a newly admitted pane in the same Workspace project. Enter the saved code under **Report access recovery** and select **Recover report access**. The coordinator consumes the code and moves the grant to the new scope in one durable update. Load the retained reports in the new pane to find the recovered archive.

Each move advances the report access revision. A scope that receives the grant again must open a fresh catalog and begin a new read. The report SHA-256 and the original sealing scope remain available for verifying the archive. The plan book uses schema 6 for this recovery state.

## Desktop plan discovery

An admitted desktop host can request `PlanCatalog { context }` for its exact current work-card context, including the observed revision. The successful `PlanCatalog` reply echoes that context and contains at most 16 entries. Failures return `PlanCatalogResult { context, status }`. A forged host, pane, project or stale revision is refused. Discovery remains read-only while the desktop is locked, with creation and retirement retaining their mutation gates.

Each `PlanCatalogEntry` provides the stable plan ID, a bounded label from the first authored description, original creation context, node count, aggregate state, individual state counts, retirement availability and an optional projection diagnostic. Labels contain at most 120 Unicode characters. Counts cover ready, blocked, in-flight, completed, failed, cancelled and unknown nodes. Unknown owner evidence takes precedence in the aggregate state, followed by active execution, failure and cancellation. Fully completed plans report completed. Unstarted plans and plans with ready or blocked work retain those distinct states. An unavailable projection reports unknown with absent counts and a diagnostic. A fresh detailed review supplies any retirement authorization.

The common host adapter re-exports `companion_client::plans` as `companion_host::plan_review`. `PlanController::catalog_request` constructs the scoped request, and `catalog_entries` validates the exact response context and bounded records. `ReviewedPlan` exposes `plan_id()`, `graph()`, `context()`, `nodes()` and `retirement_digest()` for native presentation.

Use the existing delegating-host feature negotiation and check `gate.admits_work_card()`, `gate.proposals_supported()` and `gate.delegation_supported()`. Send the ordinary `ContextObserved` update before plan requests. `SharedHost::take_plan()` supplies catalog, detailed view, proof page and legacy result replies through a bounded queue. Context changes, withdrawal and disconnect clear displayed replies. Pending request-context tags exclude late results, including a previous project's `plan_saved` result. Creation and retirement continue returning the original `PlanResult` statuses `plan_saved` and `plan_retired`.

```sh
XDG_SESSION_ID=eva-fault-test python3 tests/plan_catalog_contracts.py \
  --binary target/debug/jcompaniond --report /tmp/plan-catalog-ipc.json
```

## Plan progress in Eva dialogue

An explicit decision v2 dialogue with local tools enabled can call
`get_plan_progress`. The tool reads plans controlled by the current host, pane
and project. A null `plan_id` selects the only visible plan or returns the
visible summaries. A visible plan ID selects that plan directly.

The detailed view lists node ordinals, roles, states and blocking dependencies.
Readiness comes from the same verified operation receipts as the plan panel.
The tool sends status metadata for this dialogue turn and records the read in
the operation ledger. Plan descriptions and operation payloads stay local.

Eva checks the plan evidence again before a follow-up model request or final
answer. A changed context, control revision or plan projection can invalidate
the turn. Plan progress answers are withheld from conversation reuse. Node
selection and execution continue through the existing approval flow.

## Project validation history in Eva dialogue

An explicit decision v2 dialogue with local tools enabled can call
`get_project_validation_history` with `all`, `passed` or `failed` as its
`outcome`. It reads recorded Eva handoff validations for the current
authenticated host and logical project. Once a plan-control transfer is
accepted, the receiving pane can also read the recorded validations of that
plan's proven handoffs. The coordinator checks the original executor and task
binding for each shared history. The originating host reports execution and
validation results.

Select a visible `plan_id` to focus the query on that plan's handoffs. A null
selector includes the host's project history and the proven handoffs of plans
currently transferred to this pane.

The tool returns up to eight matching attempts per page in recorded
completion-time order, with their exit codes and any verified failure
classification. `passed` selects exit code zero and `failed` selects nonzero
exits. `latest_recorded` identifies the most recent recorded attempt for the
same handoff across all outcomes.

Start with a null `cursor`. When more records are available, pass the returned
`next_cursor` with the same outcome and plan selection. It identifies a
stable view of all the matching records and the pane's current access. Changes
to the records, plan control or dialogue context can require a fresh first page.

The operation ledger keeps a bounded journal of the 128 most recently recorded
authenticated results. Advancing a validation preserves earlier attempts in
that journal. The current receipt still governs repair approvals. Receipts
already present in an older ledger are also available while their handoff
binding is retained.

Eva rechecks the result, plan control and dialogue context before continuing
the model turn or delivering an answer. Transfers and retirement revoke the
previous controlling pane's shared access. A transfer away and back requires a
fresh read even when the same history rows become visible again. New receipts
or changes in retained results can also invalidate the snapshot.
History-derived replies are withheld from conversation reuse.

## Retained plan reports in Eva dialogue

Ask Eva about a retired plan's final validation from the pane holding the
report grant. With decision v2 and local tools enabled, Eva can call
`get_retained_plan_report` with the plan ID and a null cursor. A null ID and
cursor read the sole retained report or return the pane's grant catalog. The
catalog lists up to eight plan IDs and report digests per page. Pass its
`next_cursor` with a null ID to continue. A grant entry identifies a report
to look up. Eva verifies the archived bytes against that grant before
returning a report summary.

The summary gives the report SHA-256, schema version, accepted node count,
and recorded shell-validation count and last completion time. It counts
reviewed repairs, recorded Workspace applications and reconciled postimages
separately. An accepted node with no shell receipt has verified completion
evidence and an unknown shell validation result. Report text, task contents
and command output stay in the archive.

Eva can cite a summary for the current turn after the coordinator rechecks
the bytes, pane context and grant revision. Releasing or recovering the grant
invalidates a citation made under its previous access. Report answers stay
on the local dialogue card and are withheld from later conversation context.

## Reviewed node delegation

A native host obtains a current Agent task suggestion from `ProposalBoard::handoff_proposal`. The shared `PlanSelectionController::begin_selection` combines that exact proposal ID, proposal digest and context with a ready node and the displayed `ReviewedPlan::evidence_digest()`. It creates `PlanSelectReviewed` with a fresh request ID. The coordinator returns `PlanSelectionResult` echoing every selected field, a status and an opaque selection ID for a successful binding.

The controller accepts the positive receipt only for the pending request and its exact source. A separate manual approval calls `approve_selected` with the current context and still-current proposal. The wire request `PlanApproveSelected` carries the observed selection ID and context. The coordinator revalidates the pending proposal, observed plan evidence and node readiness before entering the existing authoritative handoff path. `PlanApprovalResult` identifies the selection and outcome, with the normal `AgentHandoff` opening the task composer after successful approval. Task creation and provider start retain their explicit existing runtime actions.

A replaced or consumed selection cannot be restored by a delayed receipt or reused request ID. Failed reviewed binding keeps the source in the reviewed route until a fresh exact binding or explicit decline. Ordinary approval of that source returns `plan_selection_requires_receipt`. An unrelated standalone Agent task has its own unbound approval while the typed choice remains available. Legacy `PlanSelect` keeps its existing `PlanResult` and approval behavior, including its mismatch result for an unrelated Agent task. Independent Watch and Remember approvals retain their own paths.

```sh
XDG_SESSION_ID=eva-fault-test python3 tests/plan_selection_contracts.py \
  --binary target/debug/jcompaniond --report /tmp/plan-selection-ipc.json
```

## Reviewing a failed plan verification

After reviewing a plan, a delegated host that negotiated `PlanRepairV1` can send `PlanRepairPropose` with the current context, plan ID, bound node ID and detailed review evidence digest. The coordinator uses the latest authenticated nonzero jsh receipt for that bound operation. The proposal displays the failed task, operation, validation run, attempt and exit code. Preparing it leaves the operation ledger and Provider calls untouched.

Hosts with `PlanRepairEvidenceV1` use `PlanRepairProofRead` to show the latest eligible authenticated failure for each node. They keep the same repair snapshot across the review's pages. `PlanRepairProposeReviewed` submits the selected failure stamp from that review. If another authenticated receipt replaces it, Eva asks for a fresh review before preparing a proposal.

The repair preview’s optional `validation_finding` records the authenticated failure kind, bounded count and prior passing attempt for a regression. It belongs to the exact current failed shell receipt. The review stamp covers this finding along with the receipt and plan evidence. Typed enrichment arriving after a preview requires a fresh proposal and approval. A newer generic failure uses the ordinary failure context for that attempt.

The operator approves the repair through the ordinary proposal review. Approval rechecks the exact failure receipt and the current plan projection. A newly observed validation receipt, changed plan control or disconnected review requires a new proposal. A coordinator restart also expires the pending proposal. A successful approval creates a separate Agent task draft with a fresh operation ID. The original failed task and its plan binding retain their authority. Explicit validation and acceptance of the original task determine when its dependents are ready.

With a current Workspace host, run the progression fixture with
`--reviewed-repair-application` to exercise preview and explicit transfer of
the accepted repair into the original Verify worktree. Use
`--reviewed-repair-evidence` to exercise attempt-bound preparation. Add
`--repair-git-refusal` to test a pending receipt after Git refuses the change
and the Workspace host restarts. The cases retain the real jsh validation
receipts and use isolated Provider fixtures.

Use `--prepared-handoffs --parallel-plan-nodes` in the same progression fixture to run two independently approved nodes concurrently. The join becomes ready after both task receipts are separately verified and accepted. The fixture checks the exact prerequisite records in the saved join goal and confirms that coordinator restarts preserve the work without redispatching it.

## Explicit plan-control transfer

A current admitted host pane can export a plan to another authenticated current pane in the same nonempty project. Both WorkCards can remain admitted while the unique native Eva body follows its normal presentation authority. Copy the receiver's exact serialized `ContextRef`, including its current revision, into the source's transfer action.

`PlanTransferExport` carries the source context, stable plan ID, observed detailed-review evidence digest and exact receiver context. A successful `PlanTransferOffer` returns `plan_transfer_offered`, a 32-character lowercase hexadecimal code and a five-minute lifetime. The offer is bound to both live connections and their exact contexts. A new offer for the same plan supersedes the old one. Context changes, disconnect, desktop lock and explicit plan retirement invalidate outstanding offers.

The receiver sends `PlanTransferClaim` with its exact current context and that code. The coordinator checks the intended receiver, verified project scope, source control revision and observed evidence before persisting the new controller. Success returns `plan_transfer_claimed`. The source receives an exact-context `PlanControlTransferred` event. That event uses the bounded plan reply queue independently of pending request order. A claimed code is consumed once, and unused offers expire across coordinator restart.

Control moves independently of execution evidence. Creation origin, node-to-operation bindings, executor task identity and prior report authority retain their original values. Existing operations continue reporting through their original authenticated host. New nodes use the receiver's own reviewed suggestions and task runtime. A source approval that dispatches first changes the evidence and makes a pending claim stale. A claim that commits first invalidates old selections and their approval fallback. The receiver reviews the received plan before explicitly binding and approving its next ready node.

Fresh failed-validation notices follow the same proven handoff scope after a control claim. The single active Eva body can receive the failure in the originating host’s existing scope or in the exact current receiving pane. The receiving host negotiates `plan_validation_notices_v1` to display the transferred notice with exact-pane scope. The coordinator checks the original operation and task binding together with the receiving plan’s control revision. A notice relying on transferred control is withdrawn when that grant changes, when the recipient scope changes, or when its receipt is replaced. Each fresh receipt can reach an eligible destination once within its original five-minute deadline. Delivery tracking survives control moving away and back to that destination. Existing quiet settings, task pauses, concurrency holds and rate limits apply. A passing validation clears its failure notice. The local projection adds no model request. [Dialogue notices](cards-and-consent.md#agent-handoffs)

The catalog preserves immutable `origin` and supplies optional `control` for a transferred plan. Each accepted move increments a durable control revision included in evidence digests. Returning to the original pane retains a new revision, keeping old offers and reviews stale. Proof inspection shows the actual historical operation origins within the same authorized project.

Transferred books write schema 3. Untransferred books retain the schema-2 shape. A retained report grant upgrades either shape to schema 4. Older daemon packages refuse plan books with unsupported schemas while preserving their bytes. An isolated compatibility fixture also reopens a matched pre-transfer schema-2 book and compatible schema-3 operation ledger with its original proof. That fixture performs no new node execution after the backup and establishes no general live-data rollback procedure.

```sh
XDG_SESSION_ID=eva-fault-test python3 tests/plan_transfer_contracts.py \
  --binary target/debug/jcompaniond --report /tmp/plan-transfer-ipc.json
```

## Recover active plan control after a disconnect

With `PlanRecoveryV1`, review the active plan in its owning pane and select **Create recovery code**. Save the code privately before closing the pane. The coordinator persists a digest of the code with the active plan. Creating or cancelling a code requires the current detailed review. Creating another code replaces the previous one.

After the owning host disconnects, enter the saved code in **Plan recovery** from a newly admitted pane in the same Workspace project and select **Recover plan**. The coordinator verifies the project and checks for a connected owner before it consumes the code and advances the plan's control revision in one durable update. Existing node, task and operation identities retain their original execution and reporting origins. Review the recovered plan before approving its next ready node.

Each request and response carries a request ID for the current review or claim. Cancel, successful recovery, ordinary transfer and retirement all invalidate the corresponding saved code. Codes survive coordinator restart while their active plan still has the same controller.

```sh
XDG_SESSION_ID=eva-fault-test python3 tests/plan_recovery_contracts.py \
  --binary target/debug/jcompaniond --report /tmp/plan-recovery-ipc.json
```

The Workspace progression fixture accepts `--recover-plan-control` to run the recovery path with real Workspace and jsh execution evidence.
