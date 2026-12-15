# Recovery and persisted authority

Startup opens the residence, operation, goal, task-authority, plan and dialogue journals with nonblocking, non-symlink file descriptors and validates that each descriptor identifies a regular file before reading it. A FIFO therefore cannot stall recovery. The residence and operation journals also require ownership by the coordinator's user and no group or other access, matching the existing usage and dialogue privacy checks. Invalid residence storage stops startup, and an invalid operation ledger disables dispatch while preserving the existing file for recovery. Existing private journals and operation schemas 1 through 5 retain their compatibility.

`residence.json` is an atomic durable write-ahead checkpoint: persistent companion ID, profile revision, boot, bound session, epochs, mode/appearance, target, possibly visible token, revoke intent and phase. It is validated before every commit and after load, including identifier/counter/phase/token invariants. Profile flock and socket namespace flock remain held for the process lifetime. A new daemon instance rotates its boot identifier, preserves any possibly visible old token, drops speculative targets and enters RecoveryBlocked. It reconciles a returning exact old host/incarnation/surface with Revoke. No PID disappearance, SIGSTOP, heartbeat loss or lease expiry proves pixels absent.

The writer checks the same 64 KiB limit as the reader before opening
`residence.next`. It opens the staging file without following symlinks or
waiting on FIFOs and checks ownership, private permissions, regular file
type and a single link before truncating it. A private partial staging file
can be reused after a crash. An unsafe file blocks the write and leaves the
previous checkpoint intact. Use `jcompaniond --doctor PROFILE` for read-only
checks of both files.

A crash after grant persistence but before actual delivery can leave an uncertain token. A crash after retirement persistence but before the next grant preserves safety. Storage failures terminate before subsequent wire effects. If rename completed but directory sync failed, both possible durable states preserve authority. Corrupt or unsupported journals fail closed and retain their files. Keep the journal whenever old windows or surfaces may exist.

When Linux provides machine and kernel boot IDs, new grants encode profile-scoped fingerprints in the daemon boot identifier carried by each token. On startup with a configured trusted desktop, a different kernel boot on the same machine proves that the old native surface cannot survive. The coordinator retires that exact token, preserves the identity and retired-token ledger, and waits for the authenticated desktop observer before it can grant a new body. This also covers logins that reuse the same session ID after a reboot. A same-kernel restart or a moved profile requires separate proof that the old surface is gone.

## Offline recovery for legacy grants

Use this procedure for a grant whose boot ID is a 32-character lowercase hexadecimal value. First verify that the originating kernel shut down or that the compositor removed the exact native surface. Missing processes, disconnected sockets and elapsed time are insufficient evidence.

Stop the coordinator for the affected profile so the command can acquire its exclusive profile lock. JWM normally uses `~/.local/state/jcompanion-eva`, or `$XDG_STATE_HOME/jcompanion-eva` when configured. Use the actual profile if you run a custom coordinator. Set `PROFILE` to that directory and read `OLD_SESSION`, `OLD_BODY_BOOT_ID` and `OLD_BODY_EPOCH` from `session_id`, `possible_body.boot_id` and `possible_body.epoch` in its private `residence.json`. The grant's boot ID under `possible_body` stays the same even if a newer coordinator has already rotated the journal's top-level `boot_id`.

```sh
jcompaniond --retire-legacy-body "$PROFILE" "$OLD_SESSION" "$OLD_BODY_BOOT_ID" "$OLD_BODY_EPOCH" --confirm-old-body-gone
```

The command records the matching grant in the existing retirement ledger. Restart JWM to start its managed coordinator, or restart an externally managed coordinator through its usual launch path. The profile keeps its identity, appearance and memory, and the coordinator waits for the current desktop observer to authenticate before granting a new body.

## Graphical session changes

On a new graphical login, the trusted JWM parent can rebind an exclusively locked profile after the previous session has settled all body authority. The coordinator preserves the identity and retirement ledger, rotates its boot ID, and waits for the authenticated new desktop observer before restoring presence or sending cloud requests. A possibly visible old body, pending departure, or active profile lock prevents the rebind.

Same-kernel recovery remains blocked if the host instance is gone and no trusted compositor surface-destruction proof integration exists. Close/upgrade legacy independent pets before enabling shared mode; an old client that never spoke this protocol cannot be remotely disabled by it.

Current frontend defaults enable Shared Eva and JWM starts/reuses the coordinator for its graphical session. Explicit configuration can disable either default. No login-wide systemd service or OS policy changes are installed. Compositor-only and compositor-proof requirements are persisted and never silently downgraded by omitted environment flags.
