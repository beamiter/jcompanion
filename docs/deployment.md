# Deployment and diagnostics

This is source-preview integration, not hardware acceptance. Protocol version: **1**.
All hosts and the daemon must use a compatible release snapshot. Do not combine
an old independent pet with shared mode. Cargo fetches exact Git revisions from
published manifests; a sibling checkout is not required in a pinned release.

## Build and run

```sh
git clone https://github.com/beamiter/jcompanion.git
cd jcompanion
# Select the exact reviewed release commit, not a moving branch, for deployment.
cargo test --workspace --locked
cargo build --release --locked -p jcompaniond
install -d -m 755 "$HOME/.local/bin"
install -m 755 target/release/jcompaniond "$HOME/.local/bin/jcompaniond"
umask 077
mkdir -p "$HOME/.local/state/jcompanion-eva"
chmod 700 "$HOME/.local/state/jcompanion-eva"
# Run from the selected graphical session; XDG_SESSION_ID must be set.
"$HOME/.local/bin/jcompaniond" "$HOME/.local/state/jcompanion-eva"
```

The manual commands above do not install/enable a service or configure a provider.
JWM startup uses a private profile and coordinator log in the XDG state directory,
passes a narrow environment including the session bus address and the trusted desktop executable,
and resolves credentials in the daemon. Existing served sockets are reused across JWM restarts.
An explicit `EVA_COMPANION_SOCKET` stays externally managed; SSH sessions never
auto-start the coordinator. After a completed graphical logout, JWM can rebind a retired profile
to the new session and restore its identity after the new desktop observer authenticates.
Profiles with possible old bodies stay bound for recovery. Keep existing settings and private profile data when upgrading. For
custom XDG state paths pass the actual private profile explicitly. Provider
configuration is described in [companion-openai](../crates/companion-openai/README.md).
No key belongs in version control, frontend config, diagnostics or command arguments.

Current Anvil, Forge, Ember and Frost enable Shared Eva by default. JWM starts or reuses
`jcompaniond` when its graphical-session loop starts; terminals only connect. Install
the coordinator beside JWM, in `~/.local/bin`, or on `PATH` (the JWM installer now
installs a pinned coordinator by default). Set `[behavior] eva_companion_enabled = false`
in JWM to disable automatic startup and set the root `eva_companion_enabled = false`
in any frontend to disable Shared Eva there. Both settings take effect on restart.
`EVA_COMPANION_MODE=shared` remains an explicit frontend override. The default socket is
`$XDG_RUNTIME_DIR/jcompanion/eva.sock`; a custom `EVA_COMPANION_SOCKET` must match
in daemon and all clients and have an owned, private parent. The daemon refuses
cross-session peers. Existing JWM Eva voice installation is separate; this daemon
is not a replacement microphone or speech service.

## Optional user service (manual review only)

`packaging/jcompanion.service` is a **template**, not installed or enabled by any
script. It assumes the standard home-local paths above and one graphical session.
Review those paths, copy it to `~/.config/systemd/user/`, then from that session
import only the required session variables and explicitly start it:

```sh
systemctl --user import-environment XDG_SESSION_ID XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS
systemctl --user daemon-reload
systemctl --user start jcompanion.service
```

Never import the full shell environment or provider secrets. Do not enable this
unit for login-wide or multiple-session startup: a user manager can outlive a
specific graphical session. Stop it before changing sessions. The template has no
automatic restart or enable target, so persisted recovery uncertainty is visible.

## Diagnosis

Run the following from the local graphical session using the same environment
and profile as the coordinator. Use `jcompaniond --help` to list other commands.

```sh
PROFILE="${XDG_STATE_HOME:-$HOME/.local/state}/jcompanion-eva"
jcompaniond --doctor "$PROFILE"
```

The command prints a redacted JSON snapshot with schema version 1. Use
`jcompaniond --doctor "$PROFILE" --zh` for a Chinese summary of the same
checks with the same exit codes. The command checks the
directory, checkpoint, staging file, session binding, Unix socket location and
optional provider configuration. It reads no memory or dialogue database,
resolves no credentials, takes no profile lock and, by default, makes no connection.
It can run while a coordinator holds the lock. It prints no paths, session IDs,
tokens, display names or provider values.

- Exit 1 indicates a usage error or a failed local check. See `errors` for remedies.
- Exit 0 allows informational `notes`. A fresh profile can have a missing journal
  and no socket. An absent provider is the normal `offline` default.
  The doctor checks file metadata for optional memory, dialogue, usage,
  provider preference and task stores. A warning means the related feature
  may be unavailable. This check leaves their contents unread.
- A missing lock is normal before first launch. Existing profile, runtime and
  socket locks must be regular files owned by the current user with mode 0600
  and a single link. The same rule applies to `residence.next`. The diagnostic
  never takes the locks. Startup verifies the opened files against their
  directory entries. Checkpoint writes recheck the profile lock before staging
  and after syncing. Never replace a lock file under a running coordinator.
- `socket_source` uses the same order as startup, override then runtime then
  profile. A `private` socket is owned by the current user, has mode 0600
  and has one link.
  A stale socket can still pass this check. Use the optional handshake below
  to verify a running instance.
- When set, `EVA_COMPANION_DESKTOP_EXE` must resolve from an absolute path
  as it does at startup. The doctor warns if the target is not a regular
  file this user can execute. It never runs that file.
- For `socket: path_conflict`, clear the override on both ends or choose a
  separate name such as `eva.sock` in a private directory. The coordinator
  replaces the last extension with `.lock` to derive its socket lock.
  A socket named `eva.lock` would conflict with itself. Inside the profile,
  `profile.sock` would collide with `profile.lock`, and journal names such
  as `residence.json`, `plans-handoff.json` and `plans-handoff.next` are reserved
  even before their first write.
- `phase` and `possible_body` reflect the last checkpoint. They cannot establish
  what is on screen. A `recovery_blocked` phase requires [recovery](recovery.md).
  The diagnostic never clears a grant or changes state.

### Optional local handshake

After startup, run `jcompaniond --doctor "$PROFILE" --probe` in the same
graphical session. Add `--zh` for Chinese output. After local checks pass,
the probe connects to the selected private Unix socket, sends one
`OperatorHello` with the session ID and checks the returned session and
boot ID against the checkpoint. It sends no subsequent requests, registers
no host and contacts no model. Only this option adds `probe` to JSON.

| `probe` | Meaning |
| --- | --- |
| `matched` | The local coordinator answered for this session and recorded boot. This says nothing about display or model availability. |
| `unchecked` | A local prerequisite failed. Resolve the errors before retrying. |
| `missing_checkpoint` or `missing_socket` | Check the profile and daemon startup. No connection was attempted. |
| `busy` | The local listener queue is full. Wait and retry. |
| `unavailable` | Connection failed. Check for a stopped coordinator or a stale socket. |
| `timeout` | The handshake did not complete within one second. Check load and retry. |
| `handshake_failed` | Check the session and coordinator version. No valid operator confirmation arrived. |
| `boot_mismatch` | Check the socket override and profile. Retry if the coordinator restarted during inspection. |

With `--probe`, only `matched` exits 0. The response is a point-in-time
check under the same-UID assumptions of the [local protocol](protocol-v1.md).

### Local text budget

```sh
jcompaniond --usage "$PROFILE"
jcompaniond --usage "$PROFILE" --zh
```

This reads the current `provider.json` settings and the last saved
`usage-ledger.json` in an owned 0700 profile. It takes no coordinator lock,
writes nothing, resolves no credentials and sends no requests. It never
performs crash recovery. Output omits model names, prompts, request IDs
and paths. Use the provider's bill for actual charges.

JSON schema 1 reports integer millionths of a US dollar. The `today` and
`month` windows use UTC. Each `committed_micro_usd` includes settled spend
and outstanding reservations, even across midnight. The command subtracts
that total from the corresponding limit, with a minimum remaining amount of
zero. A missing limit and its balance are both `null`. Each settlement
counted in `unknown_billing_today` already includes the full reservation in
spend. A future ledger date retains recorded amounts and sets `ledger_day_ahead`.

An absent ledger gives `ledger_present: false` and zero spend. A missing
provider configuration gives `offline` and no budget state. `configured` and
`disabled` describe the validated settings on disk. The running coordinator
may have loaded different settings or paused requests. Use `--provider-check`
to check model pricing and credential availability separately. Budget state
reports `normal`, `background_paused` or `exhausted` against the configured
thresholds. An invalid profile, configuration or ledger fails with exit 1.
Preserve the files and check ownership, permissions and format.

### Service troubleshooting

- `systemctl --user status jcompanion.service` / `journalctl --user -u jcompanion.service`:
  inspect locally; redact paths, prompts, IDs and environment before sharing.
- Socket errors: verify same UID, graphical session, matching socket override,
  profile mode 0700, socket mode 0600, and no second daemon/profile owner.
  On Linux, startup probes an existing private socket through `/proc/self/fd`
  while holding its namespace lock. A full listener queue does not block this
  check. Cleanup requires a refused probe and a matching inode on recheck.
  If procfs is unavailable or the file has extra links or unexpected permissions,
  startup leaves the path alone. An interrupted launch can leave the socket
  with the wrong mode. Verify its identity and confirm no owner is running
  before correcting permissions. Keep these directories private.
- No body after crash/disconnect: see [recovery](recovery.md). A missing/frozen
  former owner blocks replacement. **Do not delete residence.json to force a grant.**
- No reply: run `jcompaniond --provider-check PRIVATE_PROFILE` to inspect local configuration, model pricing and credential availability. See [the Responses adapter](../crates/companion-openai/README.md#verification--opt-in-live-smoke) for the fixture-based live probe.
- Run `cargo test --workspace --locked` for deterministic unit coverage. Run
  `tests/fault_processes.py` only in an environment permitting Unix sockets; this
  fixture does not verify real pixels or compositor fences.

To replay the fixed text collaboration scenarios and write JSON evidence:

```sh
cargo build --locked -p jcompaniond
python3 tests/eva_plan_evaluation.py --binary target/debug/jcompaniond \
  --report target/eva-plan-evaluation.json
```

The catalog exercises scoped follow-ups, selection grant revocation, tool
calls, cancellation, budget, memory correction and task recovery against local
fixtures. The report records the exact daemon binary and leaves live API and
native desktop acceptance for their respective probes.

The workspace recovery probe drives two real local services using a fixture
provider. Pass a `jterm-sessiond` built from the updated `jterm_core` checkout.

```sh
XDG_SESSION_ID=eva-fault-test python3 tests/handoff_workspace_recovery.py \
  --binary target/debug/jcompaniond \
  --workspace-binary ../jterm_core/target/debug/jterm-sessiond \
  --report target/eva-workspace-recovery.json
```

It checks GUI loss, coordinator restart, workspace restart and refusal of a
mismatched creator revision. After a workspace crash with no outcome proof,
the operation stays unknown and the provider is not launched again.

Known limits: real multiwindow IPC faults, GPU/scanout, IME, monitor transitions,
and physical audio require separate acceptance runs. Native submission is
not proof of physical scanout removal. General recovery from permanently lost
ownership evidence is intentionally fail-closed, not a completed recovery UI.

Native lifecycle limit (2026-11-01): an additional real X11 WM-restart probe reused the same coordinator PID and reconnected the observer, but the Anvil body stayed awaiting removal proof. Body resumption across WM restart is not accepted by the default-startup checkpoint; the failed raw report is preserved.
