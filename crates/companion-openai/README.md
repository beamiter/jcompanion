# Eva Responses adapter

This is a new, sans-I/O **Responses** adapter, not Chat Completions with a renamed endpoint. The daemon runs an explicitly invoked HTTP worker; render/actor threads never do network I/O. The daemon requires `/usr/bin/curl` with HTTPS support. No shell tools or model-driven execution exist here.

## Explicit configuration

Place `provider.json` in the private daemon profile directory (0600 recommended):

```json
{
  "enabled": false,
  "provider": "openai_responses",
  "endpoint": "https://api.openai.com/v1/responses",
  "model": "REPLACE_WITH_YOUR_CONFIGURED_MODEL",
  "structured_outputs": false,
  "max_output_tokens": 768,
  "timeout_ms": 30000,
  "max_requests_per_session": 32
}
```

Choose a model and capability combination supported by your account before enabling the provider. `structured_outputs: false` treats the response as literal text. The coordinator admits a single explicit turn and, when configured, a separate limited background turn. Cancellation retains the slot until its worker exits. Each request contributes to both the session request limit and the local money budget.

The daemon resolves its credential reference on the worker:

| Source | `credential` value | Setup |
| --- | --- | --- |
| Private file | `{"source":"file","path":"/absolute/path/to/openai.key"}` | Owned by your user, regular file, mode 0600, at most 4 KiB. The file already used by JWM Eva can be selected here. |
| Secret Service | `{"source":"secret_service"}` | `secret-tool` from `libsecret-tools` and a session D-Bus connection. Uses the JWM Eva item `service=jwm-eva`, `provider=openai`. |
| Development environment | `{"source":"env"}` | `EVA_COMPANION_OPENAI_API_KEY`, then `OPENAI_API_KEY`. This is the default for existing configurations launched manually. |
| Ephemeral acceptance credential | `{"source":"fd","fd":3}` | Acceptance runner only: inherited, owned 0600 anonymous Linux memfd with all write/size seals. Repeatable positioned reads; close-on-exec before curl. Never put a key in this JSON. |

JWM's graphical startup passes the session bus address and keeps credential variables out of the coordinator environment. Curl receives Authorization over stdin, uses the fixed HTTPS endpoint, and drops the credential environment. Diagnostics return fixed status labels and the configured source. Responses use `store: false`; provider data-retention rules still apply.

## Decision v2 and money budget (optional)

Optional fields preserve the v1 decision contract for existing files.

```json
{ "decision": "v2", "reasoning_effort": "low", "daily_budget_usd": 0.5, "monthly_budget_usd": 10,
  "price_usd_per_mtok": { "input_usd_per_mtok": 2.0, "output_usd_per_mtok": 10.0 } }
```

`proactivity: "companion"` (v2 only; default `quiet`) lets an important change of a task visible to the body's context start one background turn through `request_event_v2`: no user text, the trigger and that task's id/status metadata as untrusted user-role data, and fixed rules that default to silence.

`tools: true` (v2 only; default off) lets an explicit turn call the read-only local catalog from `companion-cognition::tools` through `start_tools` / `response_step` / `Conversation::continue_with`: strict function tools, `parallel_tool_calls: false`, at most one call per response, `store: false` with encrypted reasoning items and the model's own function_call items carried forward, and `tool_choice: "none"` on the last of at most 4 requests. Tool output goes back only as `function_call_output` data.

The adapter records a call ID and advances the conversation only after it successfully encodes the next request. A failed continuation leaves the previous input intact. With or without tools, a final assistant message can contain up to 16 parts and 8,192 UTF-8 bytes of text in total.

`decision: "v2"` sends a scoped world snapshot and requests the strict decision schema. It requires `structured_outputs: true` and a known price. The daemon validates evidence, targets and task claims against current facts.

Ask Eva for one visual action in the current message, for example `跳个舞`, `挥挥手`, `鞠个躬`, `蹦一下`, or `欢呼一下`. The model selects the matching action, and the local coordinator plays a short sequence of poses. When the work card covers the body, close it to see the queued animation. Static motion mode keeps the body still.

For the default **Analyze failure with Eva** question, the coordinator sends the reviewed failure excerpt after **Send and analyze once**. The reply contains a diagnosis, a quote checked against that excerpt, and a suggested read-only next check. This request uses one model call even when the profile enables tools.

The daemon requires a built-in Standard short-context price or a `price_usd_per_mtok` override whenever network access is enabled. Overrides can supply a `cache` object with `read_usd_per_mtok`, `write_30m_usd_per_mtok` and `write_12h_usd_per_mtok`. The local ledger reserves for the most expensive configured input category and all allowed output before dispatch. Settlement uses the disjoint ordinary input, cache read, 30-minute write, 12-hour write and output counts. Missing or unusable usage retains the full reservation. The ledger supports UTC daily and monthly limits. Monthly accounting starts with the spend available in the existing ledger. The default daily cap is USD 2.

Use `stream: true` for bounded Responses SSE. Eva uses the final event and validates the complete result before displaying it or offering actions. `disable_prompt_cache: true` requests explicit caching mode without breakpoints on supported models. Both settings default off for compatibility.

The SSE decoder accepts an initial UTF-8 byte order mark even when it spans multiple reads. Supplied sequence numbers must be strictly increasing unsigned integers. Response IDs must agree across events. A decoding error invalidates the entire stream, even after a terminal event.

## Model choices and cloud mode

The optional `roles` object sets per-turn model choices. Apply it alongside the top-level configuration shown above. The root model remains the Work profile when no `roles.work` entry exists.

```json
{
  "roles": {
    "fast": { "model": "gpt-6-luna", "reasoning_effort": "none", "max_output_tokens": 256 },
    "work": { "model": "gpt-6.2-sol", "reasoning_effort": "medium", "max_output_tokens": 768 },
    "deep": { "model": "gpt-6.2-astra", "reasoning_effort": "high", "max_output_tokens": 2048 }
  }
}
```

Each role may override streaming, structured responses, read-only tools, timeout, and its own price. The endpoint, Standard processing and shared budget come from the profile. Work is the default on each turn. Quick and Deep require a choice for that turn. A limited proactive turn uses Quick when provisioned. GPT-6.2 Sol and GPT-6.2 Astra require a supported nonempty reasoning effort when you explicitly supply one. [Reasoning model capabilities](https://developers.openai.com/api/docs/guides/reasoning)

Set `"personality": "quiet"`, `"talkative"`, or `"dry_humor"` in `provider.json`
to choose Eva's shared voice. Quiet is the default, Talkative explains more
context, and Dry humor allows one brief friendly joke. The preset applies to
every model role and connected terminal after the coordinator restarts.
Explicit requests for a shorter or longer answer still take precedence.

Eva also earns local milestones during each coordinator run after 1, 5 and 20
distinct accepted successful task events. A short celebration and a notice
name that milestone. Window switching and repeated observations of the same
host/task/revision earn no additional progress. Counters keep at most 256
success identities until the coordinator exits. Quiet mode, hidden windows,
typing and selection suppress milestone notices. These milestones use local
task facts and spend no API tokens.

The work card offers Local companion, Cloud on demand, and Limited proactive suggestions according to the profile configuration. The saved mode applies to all connected hosts. Pausing stops newly admitted cloud work and cancels pending text requests. Local credential checks inspect only the configured reference. A live test sends a fixed short fixture with a USD 0.01 reservation cap and shows the local estimate or unknown usage.

## Privacy and response contract

Inputs contain identity rules, explicit user request, and (only after the daemon's exact host/pane/task/project/revision one-use review) bounded selected evidence with provenance. Memory must be retrieved with current consent through the memory store's paused-aware retrieval API. There is no filesystem, SSH, clipboard, scrollback, or audio collection in this crate. Evidence/memory are untrusted user-role data, never developer instructions.

`text.format` uses strict `json_schema`. Every decision field is mandatory; duplicate members at every depth use jagent's shared validator. Unknown decision fields, invalid gestures/intents/targets, malformed output, refusal, incomplete responses, oversized input/output, 429 and other HTTP failures fail closed. Provider envelope metadata is extensible; only completed assistant text messages (and inert reasoning metadata) are admitted. Model suggestions cannot execute actions, change task success, or persist memory. The UI must independently review proposals.

Ledger states distinguish generated, displayed, actual audibly-played duration and interrupted. A completed text response does not imply speech playback or task completion. The existing Eva owner remains the only voice route.

## Verification / opt-in live smoke

`cargo test -p companion-openai --offline` tests **synthetic frozen fixtures, not live API behavior**. Daemon provider tests use an explicitly labeled mock transport and cover idle zero requests, one inflight, cancellation, deduplication, timeout, 429, budget exhaustion and stale-context display rejection. No test normally reads a real key or sends a request.

### Normal daemon with a local subprocess fixture

The normal optimized daemon can exercise credential resolution, its fixed curl
arguments, request admission and durable accounting in a private network
namespace. The helper mounts a synthetic curl executable inside that namespace
and supplies synthetic credential material through the existing configuration.
Its checks bind the helper source, executable, invoking UID and network
namespace. The daemon uses its ordinary provider path, including the official
endpoint restriction and Authorization over stdin.

```sh
XDG_SESSION_ID=eva-fault-test python3 -B tests/production_curl_fixture.py run \
  --output /path/to/new-local-fixture \
  -- python3 -B tests/production_provider_contracts.py \
    --binary /path/to/normal/jcompaniond --report /path/to/local-report.json
```

The contract covers an owned 0600 file, missing/unsafe/symlink rejection before
curl, a persisted reservation before dispatch, and a private process-group
crash. Restart preserves the unknown local reserve once, keeps the interrupted
dialogue historical, rejects an old-boot replay and starts zero replacement
requests. Response bytes and accounting usage are synthetic.

Native Workspace tests additionally depend on root-owned executable ancestors.
The helper's optional `--preserve-host-users` uses passwordless sudo for private
namespace setup and then `setpriv` to run the test command as its original UID
and GID with no-new-privs and empty capability sets. Mount and network changes
exist for that fixture's process lifetime. This preserves the native ownership
checks. Exact binaries and original test assertions are the acceptance inputs.
Real TLS, account capability and service billing are
verified through the separately approved live acceptance route below.

### Reviewable acceptance plan (recommended for a new paid run)

The [Responses acceptance guide](../../docs/responses-acceptance.md) provides a
key-free preparation and verification phase, followed by a separately approved,
one-shot live phase through this same daemon. It freezes the daemon, runner,
configuration, exact initial request bodies, synthetic task/memory/tool data,
continuation policy, request count and cumulative local reservation cap.

```sh
python3 scripts/eva-responses-acceptance.py prepare \
  --binary target/release/jcompaniond --out target/eva-responses-approval
python3 scripts/eva-responses-acceptance.py verify --plan target/eva-responses-approval
```

These commands never resolve credentials or contact OpenAI. The new daemon
`--provider-check PRIVATE_PROFILE --plan --acceptance-fixture text|grounded|tools`
path constructs the real request before credential resolution. Live requires
the separately approved manifest SHA-256 and ephemeral credential injection;
there is no automatic retry or resume. The ordinary legacy local check below
**does resolve the configured credential**, even without `--live`.

The fixed model is the officially documented `gpt-6-luna`, with Standard tier,
`reasoning: none`, `store: false` and explicit caching without breakpoints.
At most six requests cover text, grounded decision v2, and three read-only
synthetic tool calls followed by a final decision. This does not test enabled
reasoning, actual user memory consent, native UI or audio. Provider usage is
independently priced and reconciled with the ledger; unknown billing retains
the full reserve. The reservation cap is local admission control, not an
account-level billing guarantee.

Historical live results from earlier binaries are recorded in
[the 2026-11-30 release evidence](../../docs/evidence/eva-plan-2026-11-30.md).
The new acceptance plan remains unexecuted against the real API until its own
explicit approval and recorded run.

### Existing local check and legacy smoke scripts

Run a local credential and configuration check with:

```sh
jcompaniond --provider-check "$HOME/.local/state/jcompanion-eva"
```

Select a profile role with `--role fast`, `--role work`, or `--role deep` before the optional `--live` argument. Use live mode with a private, inactive test profile. The CLI sends a fixed prompt through the same HTTPS transport and adds a USD 0.01 cap. With `tools: true` it checks `list_goals` against an empty fixture and verifies the final decision schema. Use `--cancel-after-ms 300` for local cancellation. The provider may bill a cancelled request.

Append `--connection-fixture` to the live check to use the work card's smaller strict connection request regardless of the role's dialogue configuration. `first_output_text_ms` measures arrival of the first nonempty Responses text delta. `elapsed_ms` measures transport completion. Local schema validation still precedes all display of the result.

Run the exact-binary provider acceptance checks from the repository root.

```sh
python3 tests/live_provider_acceptance.py \
  --binary DAEMON --expected-sha256 DAEMON_SHA256 \
  --profile PRIVATE_TEST_PROFILE --report REPORT.json
```

The command above performs a local preflight. Append `--live` to run the fixed plain-text, strict SSE, read-only tool, and cancellation probes. The four probes make at most five requests through one temporary profile and reconcile provider usage with its ledger. The cumulative reservations are limited to USD 0.01 by default. Use `--budget-micro-usd` to set a lower cap. Cancellation records the full reserve as unknown billing when the provider returns no usage.

For three consecutive follow-ups and project isolation through a real daemon, run `XDG_SESSION_ID=eva-fault-test python3 tests/live_responses.py --binary DAEMON --profile PRIVATE_TEST_PROFILE --live`. This probe has its own temporary profile and a USD 0.01 cap.

Prepare the per-model latency and billing check with the exact candidate binary.

```sh
python3 tests/live_model_timing.py \
  --binary DAEMON --expected-sha256 DAEMON_SHA256 \
  --profile PRIVATE_TEST_PROFILE --report TIMING_PLAN.json
```

The plan lists the selected Fast, Work and Deep models, maximum request count and local budget. It uses only the profile's configuration. Use `--roles` to scope the run and `--samples` to choose up to five samples per role. For an authorized measurement, add `--live` and write to a separate report. Each fixed streaming probe uses its own ledger. The runner caps the next reservation by the budget remaining after reconciled charges, including the full reserve for unknown billing. The report counts failures among attributable provider attempts and separately records probes without an attributable attempt. It reports latency percentiles once a role has at least three successful samples.

Official protocol references checked for implementation:
- https://developers.openai.com/api/docs/guides/structured-outputs?api-mode=responses
- https://developers.openai.com/api/docs/guides/migrate-to-responses

Native UI, physical audio and live provider capability need separate evidence; offline tests do not certify them.
