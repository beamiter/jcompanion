# Eva on five terminals

The Eva work card plays eight short local performances. Each one uses the
selected skin and ends automatically. **Close** or **Esc** returns to the
window early. The stage does not read the terminal, send a message, change
task state, save a preference or require a model call.

| Control | Host key | What Eva does | Duration |
| --- | --- | --- | --- |
| Happy dance | `happy` | Travels across the stage to the music | 4.8 s |
| Angry stomp | `angry` | Stomps three times with a burst of dust | 4 s |
| Quiet | `quiet` | Sits by the water and blinks twice | 4.5 s |
| Sleep | `sleepy` | Curls up under the moon | 5.6 s |
| Firefly chase | `curious` | Watches a moving light and reaches for it | 4.8 s |
| Send love | `affectionate` | Stretches up as hearts drift past | 4 s |
| Star shower | `surprised` | Reaches for falling stars | 4.8 s |
| Peekaboo | `shy` | Peeks both ways between curtains | 4 s |

Full motion includes travel. Calm holds the actor in place and changes poses
and scenery at a slower pace. Quiet or nighttime preferences cap Full at Calm.
Static and system reduced motion keep one still image until expiry. A
reduction during playback takes effect on the current scene. Switching to
Static freezes the last visible pose. Raising motion again applies to the next
performance. Neither operation resets the clock.

The full stage uses 72 columns and 27 rows of printable ASCII. When the
available space would shrink the estimated font below 11 logical pixels,
the scene switches to 44 columns and 20 rows. The smaller compositions
keep the entire actor in view with shorter travel, and the Close control
has its own space. Resizing preserves the current beat and the original
end time. The high-contrast path uses white on black where enabled.

## Resident body

The coordinator selects the real pose. Full motion uses one uninterrupted
neutral idle clip locally. Two breaths, two blinks, a glance in each
direction and a skin-specific gesture occupy 2.27 seconds of a 16-second
loop. During the short gesture the cat moves its tail, the fox flicks its
ears, the robot pulses its antenna and the ghost ripples its hem. The
cursor, beetle, night cat and stardust have their own accents. Night runs
at half speed.
A glance leaves the idle label and each skin's mouth intact. It has no
target marker. Command activity, review, failure, speech, input and sleep
follow the existing coordinator priorities.

With a matching coordinator, Calm holds an eight-second local idle.
The eyes close at 5.2 seconds and reopen 240 ms later. Night doubles these
times. Only those two changes request a wake each period. The face keeps
the same mouth, the accessible label stays steady, and Stardust's separate
particle timer is off. Static and reduced motion request no idle wake.
Real work or explicit gestures can interrupt the hold. After two minutes
of inactivity the coordinator still selects sleep.

The [local clock capability](protocol-v1.md#local-calm-idle) is optional.
Older pairs keep coordinator-driven Calm gestures. A legacy coordinator
can also interrupt Full with its own four-second pose changes.

## Fitting the available space

Both the full 40 × 22 and compact 16 × 6 bodies use one face, one clock
and one set of task facts. Each compact skin is drawn directly from its
own ASCII outline. The top row holds the work marker, and resting skins
tuck their heads into their paws or chassis. The active body alone requests
animation wakes. Resizing preserves the current gesture. A newly admitted
visible body starts a fresh clock.

- Anvil and Forge measure both grids and keep the plain sketch as a final
  fallback when even the compact grid would cover protected controls.
  During an uninterrupted task cue, a safe anchor and size survive the
  transition to review or an outcome. Each candidate is remeasured. A
  newly protected input field can force relocation. Recall, loss of the
  owner, or an available visible marker in place of a plain sketch can
  also change the selected placement.
- Ember uses compact glyphs when they fit the safe region, then a clipped
  text label when space is tighter.
- Frost centers the small grid in its 120 × 121 navigation slot.
- Aether uses it in the existing 152 × 70 native slot. Narrow-window
  parking and surface retirement still take priority.

## Reading the task marker

Anvil, Forge, Ember, Frost and Aether show the marker inside the same
body when the coordinator supplies a task observation for its current
owner. The accessible description names the same state.

| Marker | Meaning | Behavior |
| --- | --- | --- |
| `[RUN ...]` | The active task is running | Dots cycle slowly in Full. Calm and Static use `[RUN >]`. |
| `[REVIEW?]` | The task needs human review | Holds still until the observation changes. |
| `[FAIL !]` | The task reported failure | Preserves the guard pose and cloud. |
| `[OK +]` | The task reported success | Appears during the original short celebration only. |

The dots give no estimate of progress. A missing outcome, an idle glance,
and a manually requested cheer carry no task marker. Changing pane, project,
task, or residence invalidates the old binding. See the
[negotiation rules](protocol-v1.md#resident-task-hints) for mixed versions.
The offline preview separates these examples from the expression picker.

## Rendering and verification

The host passes elapsed monotonic time, task hint, grid choice and the
accepted local clock policy to `sample_body` or `LiveBody::update_body`.
The original entry points `sample_resident` and `sample_compact` assume a
coordinator that supplies Calm gestures.
Ember and Frost reuse the previous body during unrelated window updates.
A label change updates the readout without rebuilding an identical glyph layout.
The remaining delay shrinks on a cache hit. A changed request, elapsed-time
rewind or crossed deadline samples again. The host always checks placement
and residence before presentation. The work card's local expression stage
covers the resident body for its lifetime.

`Performance::next_wake` compares pose and scenery parameters before painting.
It skips adjacent samples that resolve to the same cells. A late wake samples
the current scene directly. `StageFrame::rows` yields borrowed text and RGB
runs, including all spacing. Joining those runs recreates the plain text grid.

Each native performance owns one `Playback`. Its `frame_for` method reuses
the current frame while the cue, motion and grid are unchanged. The host
still adjusts its font and placement to the actual content rectangle. The
cache holds one frame regardless of the number of window repaints. Closing
a performance releases it.

From the coordinator repository, run the tests and generate the offline
preview. Open the resulting HTML in a browser to switch skin, expression and
motion, pause, seek or replay. The preview uses both sets of frames from
the Rust renderer. Four tabs expose six resident states, four task sequences,
eight short motions and eight full-window expressions. The task examples feed scripted
facts into the same scheduler used by the coordinator every 100 ms. Select
a step to inspect the transition to review, a new task after failure, a
missing result or a temporary voice interruption. Static mode leaves the
timeline under manual control. No audio is captured or played. Switch
between automatic, wide and compact layouts during playback to compare the same scene at the same
time. Focus the artwork to use Space for playback and the arrow keys for
frame stepping. High contrast changes only colors. **保存当前帧 .txt**
saves the displayed grid with spacing and line breaks intact.

```sh
cargo test --locked -p companion-core -p companion-host -p eva-character-atlas
cargo test --locked -p companion-host --example eva_stage
cargo build --locked -p jcompaniond
XDG_SESSION_ID=eva-fault-test python3 tests/withdrawal_contracts.py \
  --binary target/debug/jcompaniond --report target/work-pose-ipc.json
cargo run --locked -p companion-host --example eva_stage > eva-stage.html
```

Each terminal builds from its own frozen host bundle. Run
`python3 tools/check-host-bundle.py` from each terminal repository after
updating the module and its file hashes. The preview exercises the shared
art and timing. Focus, keyboard routing, resizing and surface retirement
also need native host checks.

## Native command and transfer checks

A shell must report command boundaries and an exit code for the terminal
to show an outcome. For Bash, use the terminal's shell integration. A plain
prompt without that integration may produce no task marker. Typing,
selection, remote surfaces and unavailable placement still take priority.

The fixtures below use private Xvfb displays, session buses, profiles and
shell histories. Provide compiled binaries for the five hosts, JWM, jsh and
the coordinator. The GTK checks also use AT-SPI and the paired shell
integration scripts. Aether uses WebKitWebDriver. Set each path variable to
the executable from the build being reviewed.

```sh
export XDG_SESSION_ID=eva-native-test
python3 tests/native_windows.py --family --frame-sync --task-canvas \
  --wm "$JWM" --daemon "$DAEMON" --shell "$JSH" \
  --host anvil="$ANVIL" --host forge="$FORGE" --host ember="$EMBER" \
  --host frost="$FROST" --host aether="$AETHER"
python3 tests/native_windows.py --freeze-owner --restart-daemon --frame-sync \
  --wm "$JWM" --daemon "$DAEMON" --shell "$JSH" \
  --host frost="$FROST" --host ember="$EMBER"
python3 tests/native_eva_calm.py --app frost --binary "$FROST" \
  --wm "$JWM" --daemon "$DAEMON" --shell "$JSH"
python3 tests/native_eva_resident.py --app anvil --binary "$ANVIL" \
  --wm "$JWM" --daemon "$DAEMON"
python3 tests/native_eva_jsh_resident.py --app frost --binary "$FROST" \
  --wm "$JWM" --daemon "$DAEMON" --shell "$JSH"
```

The Calm check supports all five terminals. It requires Pillow with XCB,
a private display and the default cat at 1×. Once the arrival animation
settles, the test samples the window about every 60 ms. The closure must
change two narrow groups of columns in the eye region and the next open
pose must restore the original pixels in the body bounds. The reported
timestamps describe when frames were sampled, not precise eyelid durations.

Repeat the GTK command check with Forge. Add `--unmarked` for its negative control.
Repeat the jsh check with Ember and Aether. The trials run a finite local
command that exits 7, then one that exits 0. The Bash checks read the
visible body label and retain its window-relative bounds. The jsh trials
compare the shell journal with sampled body ink and exact badge masks for
the fixture's default cat at 1× scale. The five checks are idle, running,
failure, running and success. Each result is sampled once about 650 ms
after exit. The success capture must fit within the celebration. Unknown
glyphs, including a split frame, fail the check and stay in the report.
Different fonts or scale factors need separately reviewed reference masks.
Inspect the saved images as well.

The cross-window fixture keeps window positions fixed during capture to
prevent a reflow from assigning stale pixels to a different window. It
checks the exact prior retirement, the new epoch and identity on transfer,
and the boot change after a coordinator restart. Palette counts describe
the default cat in this test setup. They cannot establish continuous
scanout or validate all physical displays.

To recheck a saved five-host run, keep its PNGs next to the reported
`report.json` file and run `python3 tests/check_native_handoff.py "$REPORT"`.
This checks image hashes, geometry, independent ink counts, the frozen
interval and all six visible presentations against the recorded tokens.
The result lists zero-based indices of verified visits and held samples.
Each screenshot precedes the journal read. Intermediate images can show
the old body during a grant or no matching pixels during a transfer.

To compare resident and disabled foreground CPU, use the same host binary
in two private displays. Repeat with each supported host. Pass the same
shell as the handoff trial for Ember and Frost.

```sh
XDG_SESSION_ID=eva-native-test python3 tests/native_eva_idle.py \
  --app frost --binary "$FROST" --wm "$JWM" --daemon "$DAEMON" \
  --shell "$JSH" --seconds 600 --report target/frost-idle.json
```

Repeat with `--enabled-first` and a separate output file to check how
launch order affects the result. Keep both reports, including any run
which missed the target. The sign remains enabled minus disabled.
Both sessions explicitly disable the legacy local organism. The sampler
rejects mismatched builds and checks the active owner and measured processes every second
and at completion. Changes between checks can go undetected. Thirty-second
intervals distinguish early and late cost without inferring a pose from
CPU usage. A short sample cannot pass the ten-minute foreground gate.
Subtract disabled from enabled before rounding and compare the difference
with 0.5 percentage points of one CPU core. The coordinator's CPU usage
is reported separately. Use a separate run for each build configuration.
