# Eva Companion coordinator

[中文上手指南](docs/quickstart.zh-CN.md) · [Local diagnostics](docs/deployment.md#diagnosis) · [ASCII stage](docs/ascii-organism.md)

Local Rust coordination foundation for one Eva across GUI hosts. **Enabled by default in the four terminals; started by JWM**. Default offline mode opens no network or audio. Optional explicitly configured Responses requests run in a bounded worker; GUI/renderer processes receive no provider credentials. No arbitrary shell executor exists. Source: https://github.com/beamiter/jcompanion. See [deployment](docs/deployment.md) for installation and diagnostics.

**Before enabling shared mode:** close/disable legacy independent pets and upgrade all open terminal instances. This protocol cannot remotely silence an older pet that never registered. Keep the existing local-only fallback explicitly OFF in shared mode.

```sh
cargo test --workspace
cargo build -p jcompaniond
mkdir -m 700 -p "$HOME/.local/state/jcompanion-eva"
# In the selected graphical session, check the profile before launch.
./target/debug/jcompaniond --doctor "$HOME/.local/state/jcompanion-eva"
./target/debug/jcompaniond "$HOME/.local/state/jcompanion-eva"
# Frontends explicitly opt in:
export EVA_COMPANION_MODE=shared
```

Add `--zh` after the profile path in the doctor command for a Chinese summary.
The default output is redacted JSON. The check runs offline and leaves the
profile unchanged. After startup, use `--doctor PROFILE --probe` to check
that the local socket answers with the session and boot ID recorded in
this profile. Add `--zh` for the same check in Chinese.

Use `jcompaniond --usage PROFILE` for a [local text budget snapshot](docs/deployment.md#local-text-budget).
It counts pending reservations against the daily and monthly limits without
settling them. Add `--zh` for a Chinese summary. The command also works while
the coordinator is running.

To see why a plan is waiting, run
`jcompaniond --plan-review PLAN_ID --context FILE --state blocked`.
The [plan summary](docs/organism-plan-runtime.md) shows each blocked node's
unfinished direct dependencies and totals for the whole plan. Omit the state
and use `--summary` to list every node. To follow a single node through the
plan, replace `--state blocked` with `--trace NODE_ID`. This shows what the node
is waiting for and which tasks depend on it, with one shortest path per result.

With a current terminal host and coordinator, **Watch task** and **Stop
watching** check the original pane before changing a watch. A late reply
from a different pane cannot replace the current status. With older
coordinators, check the [active goals list](docs/cards-and-consent.md)
if an overlapping action has no status message.

The default socket is `$XDG_RUNTIME_DIR/jcompanion/eva.sock`, falling back to
`PROFILE/companion.sock` without a runtime directory. `EVA_COMPANION_SOCKET`
overrides both ends. Use an existing, owned 0700 parent for an override.
The profile must also be an owned 0700 directory without a final symlink.

`EVA_COMPANION_REQUIRE_COMPOSITOR=1` persists the requirement for compositor retirement evidence. Normal native mode allows truthful native body-free presentation submission evidence, **not** guaranteed physical scanout removal. Frozen or disconnected owners always block new grants; no timeout permits a replacement body.

Before compositor-only launch, retire all native bodies with actual presentation evidence; an unknown old body still blocks entry. Set `EVA_COMPANION_DESKTOP_EXE` to the absolute actual JWM executable for the privileged observer/scene role.

`jcompaniond PROFILE --compositor-only` (or `EVA_COMPANION_COMPOSITOR_ONLY=1`) persists scene-only grants. Native hosts become anchor-only. A scene registering retirement `none` may acquire a first body only from an empty recovered journal; it cannot provide retirement evidence afterward. This restricted bootstrap is not proof that a compositor renderer has implemented presentation fences. Mode entry retains/reconciles every previously possible body; it never clears the journal to force progress.

## ASCII Organism

Anvil, Forge, Ember, Frost and Aether share the [resident body and twelve ASCII
performances](docs/ascii-organism.md). With a matching coordinator, the
resident body distinguishes running, awaiting review, failed and successful
tasks. The 40 × 22, 16 × 6 and 9 × 4 bodies keep the same clock across a
resize. In Calm, a paired terminal handles idle blinks locally and respects
reduced motion. Select an expression on the Eva work card
to play it once. Press **Esc** to return early. Generate a standalone preview
of all eight skins and three motion settings with this command. The preview
includes Moon boat and Snow day. Select **连播全部** to watch all twelve
performances from the current selection, or open **节目单** to pick and
reorder a subset. Save the playlist to a local JSON file and import it
later to edit or replay the same selection.

To continue editing after closing the page, open **工程文件** and choose
**保存当前工程**. The local `eva-project.json` file keeps playback position,
in/out marks, playlist and appearance. Choose **打开工程**, review the
summary and press **恢复工程** to resume editing on a paused frame.

The player supports frame
stepping, looping and 0.5× to 2× playback. Scrub across the program or
within a single scene. Save a frame as PNG or plain text, or export a
clip or the chosen program as an animated PNG (APNG). For a shorter
animation, open **选段导出**, mark the start and end on the timeline or
enter seconds to three decimal places, then choose **导出选段动图**.
A selection can cross scene boundaries. Choose **预览选段** to play
just that range. Turn on looping to rehearse the cut. **退出预览** or
**Esc** restores the position where you started the preview.
To move a clip without changing its duration, drag the **平移选段** bar.
For finer adjustments, choose a step and press the left or right arrow
with the bar focused. **Home** and **End** align the clip to either end
of the timeline. A completed drag creates one undo step.
In **分镜导航**, click a thumbnail to pause at that frame. With a thumbnail
focused, use the left and right arrows or **Home** and **End** to move
between frames, then press **Enter** or **Space** to jump to the stage.
Choose **选段分镜 PNG** for a single image with up to six evenly spaced
frames, their original timestamps and scene labels.

Open **选段收藏** and choose **收藏当前** to keep up to eight named ranges
on this timeline. Select a name to restore its marks in one undoable step.
Save the project before changing timelines or closing the page. This player
reads both the original v1 format and v2 projects with saved ranges.
To trim a favorite, adjust the marks, choose **更新收藏** and select
the saved range to replace. Compare the two first frames, times and
durations, then choose **确认更新**. Its name and list position stay
the same. **撤销收藏** reverses that edit, even with eight saved ranges.
Choose **整理收藏** to move a range with the arrow buttons or **Alt+↑/↓**.
**按起点排序** sorts the list by start time. **撤销收藏** and **重做收藏**
keep the last 50 list edits separate from your clip marks.
To preview or export a few ranges, choose **挑选收藏** and check their
thumbnails. **连播所选**, **所选分镜 PNG** and **导出所选动图** use the
list order. **另存所选工程** saves just the checked favorites to
`eva-selected-project.json`. The copy opens paused at the first checked
range and includes the favorite names, source timeline and custom playlist.
Review those details before sharing. **保存当前工程** still saves every
favorite. Choose **退出挑选** to work with all favorites again.
Choose **连播收藏** to play just the saved ranges in list order.
Use **导出收藏动图** to export that sequence as one APNG. Gaps are
skipped and overlapping portions play once for each range that includes them.
For a single image, choose **收藏分镜 PNG**. The sheet shows the first
frame, original interval, duration and playback position of each favorite
at 1× speed. It leaves out user-supplied names.

Choose **专注观看** or press **F** with focus on the stage to hide the editor.
The scene menu jumps to any part of a playlist or the current preview.
In the editor, press **I** and **O** on the stage to mark the start and end,
or choose **选中本段** for the exact boundaries of the current scene.
Choose **撤销** or **重做** to step through the last 50 selection edits.
With focus on the artwork, use **Ctrl+Z** and **Ctrl+Shift+Z** (⌘ on Mac).
Project files retain the marks and favorites. Undo history stays in this session.
When both views are open, **Esc** leaves focus mode first.

Open **同时看 8 套皮肤**
and choose **保存对照图 PNG** to capture the same instant across all eight
skins in one labeled image. Choose **导出对照动图** to save the entire
current clip with all eight skins moving together. You can pause, resume
or cancel the export. Rendering and export happen offline.

```sh
cargo run --locked -p companion-host --example eva_stage > eva-stage.html
```

## Save a local memory

If you see `memory_unavailable`, check for another program holding the
database open. After it releases the file, restart the coordinator.
A missing pause setting or unsupported schema also prevents opening the
store. Keep the original file for recovery. See the
[memory store notes](crates/companion-memory/README.md) for details.

With the coordinator running, try a [reviewed addition](docs/cards-and-consent.md#save-a-new-memory)
in the same desktop session.

```sh
./target/debug/jcompaniond --memory-add --scope project:alpha --kind preference
```

Enter a key such as `answer.style` and a single line such as `Start with the result`
at the two prompts. Confirm the project with `y`. Check the full review on
stderr and type its six-character code to save, or press Enter to cancel.
This command never overwrites a key and grants no model access.

## Find a saved memory

Use the same scope you chose when saving. To find the preference above,
run these commands one at a time. Confirm the project with `y` when
prompted. For the search, enter `answer.style` before confirming.

```sh
./target/debug/jcompaniond --memory-scopes
./target/debug/jcompaniond --memory-list --scope project:alpha --limit 5
./target/debug/jcompaniond --memory-search --scope project:alpha --limit 5
```

The first command lists saved scope names, including `global`, `project:ID`
or `task:ID` when present. The list command shows keys and metadata.
Add `--zh` to any of these commands for Chinese output and paging hints.
The Chinese list and search require a coordinator with metadata paging.
Search prints an excerpt by default. To keep value text out of the
reply, add `--no-excerpt`. For example, search only active preferences
with the following command and enter the phrase at the prompt.

```sh
./target/debug/jcompaniond --memory-search --scope project:alpha --kind preference --status active --no-excerpt
```

To see a full value, replace `12` and `1` with the ID and revision from
the same result.

```sh
./target/debug/jcompaniond --memory-show 12 --scope project:alpha --revision 1
```

Confirm the project, then check the key before approving the full value.
These [local reads](docs/cards-and-consent.md#local-memory-search)
include expired entries and work while model retrieval is paused. Keep
the results private.

## Correct a saved memory

To replace the value, use the same scope, ID and revision you just
checked. For example, to keep a multi-line preference for seven days,
replace `12` and `1` with the current values and run the following command.

```sh
./target/debug/jcompaniond --memory-edit 12 --scope project:alpha --revision 1 --multiline --expires-in 7d
```

Confirm the scope and key separately to see the old text. Enter the new
lines and finish with a line containing only `.`. Check the new text and
expiry, then type the displayed code to save. A correction clears the
previous confidence and evidence. By default it keeps the kind and expiry.
Both `--memory-add` and `--memory-edit` accept [multi-line input and
expiry options](docs/cards-and-consent.md#correct-a-saved-memory).

## Preview what Eva might recall

To check which memories match a question in one scope, run

```sh
./target/debug/jcompaniond --memory-preview --scope project:alpha
```

Confirm the project, then type your question on one line. Add `--zh` for
a Chinese summary. The [local preview](docs/cards-and-consent.md#preview-recall-for-a-question)
shows up to four keys and their metadata in recall order. It flags a
fallback when no question terms match. The preview runs before the
dialogue size check. It makes no model call and grants no model access.

If a reply fails because its memories are too large, add `--explain` to
see how many terms and phrases each candidate matched and how many bytes
it would use. The report measures both v1 and v2 for this scope. Each
route allows 4096 bytes across all selected scopes. Choose fewer memory
sources or clear the selection before sending again.

## Review expired memories

To count records in one scope without displaying any keys or text, run
the following command. Add `--zh` for a Chinese summary.

```sh
./target/debug/jcompaniond --memory-stats --scope project:alpha
```

The report groups active and expired entries by kind. The count due to
expire in the next seven days is included in the active count. Check
`next_expiry_at` for the nearest future deadline in Unix milliseconds.
The coordinator must support [scope statistics](docs/cards-and-consent.md#count-memories-by-kind).

To see which keys expire soon, [review upcoming deadlines](docs/cards-and-consent.md#review-upcoming-deadlines)
in order. The default is seven days. Use `--days` to look further ahead.

```sh
./target/debug/jcompaniond --memory-expiring --scope project:alpha --days 30 --limit 5
```

To continue, replace `--days 30` with `--after` followed by the returned
`next_after` string. Keep the same scope and any `--kind` filter.
Add `--zh` to show exact UTC deadlines, estimated time remaining and
the next page argument. The coordinator creates a partial SQLite index
for entries with deadlines the first time it opens an older memory database.

To [change the kind of a memory](docs/cards-and-consent.md#change-a-memory-kind),
use its current ID and revision. Review the key and both categories before
entering the confirmation code. The text, origin, evidence, confidence
and expiry stay intact.

```sh
./target/debug/jcompaniond --memory-set-kind 12 --scope project:alpha --revision 3 --kind experience
```

To [rename a memory key](docs/cards-and-consent.md#rename-a-memory-key),
use the ID and revision from `--memory-list`. Enter the new key at the
prompt and check both keys before confirming. The body, evidence, expiry
and confidence stay intact. An existing key in that scope blocks the edit.

```sh
./target/debug/jcompaniond --memory-rename 12 --scope project:alpha --revision 3
```

To [change the deadline](docs/cards-and-consent.md#change-an-expiry)
without retyping the value or resetting confidence, substitute the
entry's current ID and revision in this example.

```sh
./target/debug/jcompaniond --memory-set-expiry 12 --scope project:alpha --revision 3 --expires-in 7d
```

Review the key and both deadlines, then enter the displayed code to save.
The seven days start at review time. Use `never` to remove the deadline.
Renewing an expired record makes it eligible for consented retrieval again.

List the expired preferences in a project. Omit `--kind` for all kinds,
or use `--status active` for entries that have not expired.

```sh
./target/debug/jcompaniond --memory-list --scope project:alpha --status expired --kind preference
```

With the updated coordinator the list requests one page of metadata and
receives no values. Use the ID and revision from one row to
[find exact duplicates](docs/cards-and-consent.md#find-exact-duplicates)
in the same scope, including expired entries.

```sh
./target/debug/jcompaniond --memory-duplicates 12 --scope project:alpha --revision 3
```

The coordinator compares the bodies locally. The result includes only
metadata. Add `--zh` for a Chinese summary. This command leaves every
entry intact.

To [delete one entry](docs/cards-and-consent.md#delete-one-memory),
replace both numbers below with the ID and revision you just checked.

```sh
./target/debug/jcompaniond --memory-delete 12 --scope project:alpha --revision 3
```

Check the key and creation time before typing the six-character code.
Press Enter to cancel. Deletion is permanent and works while recall is paused.

## Packages
- `companion-host` and `eva-character-atlas` share the resident renderer, expressions and work cards across hosts.
- `companion-memory` supports [reviewed, scoped recall](crates/companion-memory/README.md), including Chinese phrases with optional spaces, mixed phrases such as “Rust 编译” and code identifiers like `EVA_COMPANION_SOCKET`.
- `companion-protocol`: strict bounded versioned JSON, identities, roles, no arbitrary execution messages.
- `companion-core`: pure staged residence transitions, geometry and virtual-clock behavior.
- `companion-client`: nonblocking bounded Unix transport with batched writes, passive geometry/focus coalescing, peer/path checks.
- `companion-cognition`: pure decision v2 contract, commit check, scoped task-fact world model, behaviour compilation, wake filter, money ledger and operation lifecycle ([cognition v2](docs/cognition-v2.md)).
- `jcompaniond`: exclusive profile/runtime/socket authority, durable write-ahead residence checkpoint, singleton Eva observation role.

See [protocol](docs/protocol-v1.md), [recovery](docs/recovery.md), and [verification](docs/verification.md). The reviewed SQLite memory store and optional Responses worker are connected through explicit cards/consent IPC; see [cards and consent](docs/cards-and-consent.md). Native controls and real API/audio/pixel evidence require their separate validation; this is not a claim of full hardware acceptance.
