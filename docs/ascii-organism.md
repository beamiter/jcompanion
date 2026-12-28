# Eva on five terminals

The shared Eva renderer provides twelve short local performances. Each one uses the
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
| Paper plane | `paper_plane` | Follows a folded plane across the sky | 6 s |
| Rain shelter | `rain_shelter` | Shelters under an umbrella as raindrops splash | 5.6 s |
| Moon boat | `moon_boat` | Drifts past a crescent moon with a lantern and a shooting star | 6.4 s |
| Snow day | `snow_day` | Blinks as a snowflake lands on the head or antenna and scatters | 6 s |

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

## Changing the shared appearance

In a connected Aether window, choose **Ask Eva** and open **Shared appearance**.
Pick one of eight skins and Full, Calm or Static. **Use current** discards the
local choice. **Apply to all terminals** sends the choice to the coordinator
and waits for its update. The confirmed setting follows Eva between windows.
Applying a choice exits the night overlay and preserves Quiet. The card keeps
its text draft and never sends it as part of this change.

In Anvil and Forge the work card follows the workspace rail. Expressions
fill two equal columns. The controls use the system palette while desktop
high contrast is active. The **High contrast ASCII** option for the
character remains independent.

## Walking Eva with the mouse

In Anvil, Forge, Ember and Frost, open **Eva**, check **Follow mouse** and
close the card. In Aether, toggle **Follow mouse** in the footer. Move the
pointer over the local terminal without pressing a button. Eva follows a
short distance behind and stops beside the pointer. Move out of the pane
or turn the option off to restore the usual placement.

Eva normally leaves a gap of 14 logical pixels. In a narrow pane Eva can
settle below or above the pointer. If space is tight, the gap can shrink.
Small movements near the middle of the pane keep Eva on the same side.
Following pauses when every possible position would touch the pointer.
Move the pointer or enlarge the pane to resume.

This switch starts off in each window. **Follow me** still controls
residence across windows. The host moves the authorized body without
adding a second character or taking clicks. Full adds a small bounce,
Calm follows without bouncing, and Static or reduced motion updates the
position directly. During a chase, extra repaints reuse the current frame.
The next frame uses the latest pointer position after 16 ms in Full or
32 ms in Calm. Resizing and switching to Static take effect immediately.
Once Eva catches up, only ordinary resident animation can request another
animation frame. Pointer coordinates stay in the GUI.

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

The 40 × 22, 16 × 6 and 9 × 4 grids share the same clock and task facts.
Each skin has its own compact and miniature outlines. On the 9 × 4 grid
the longest marker fits across the top, leaving three rows for the
portrait. The eyes still close, glance or look up for review. Resizing
preserves the current gesture. Only the visible body requests animation
wakes. A newly admitted body starts a fresh clock.

- Anvil and Forge measure the layouts with Pango, use bold strokes on
  the smallest grid and keep the captioned or plain sketch as a final
  fallback. They check the selected text at its actual size. A safe
  anchor can survive a transition from active work to review or an
  outcome, including the wait for confirmation. A new exclusion, a
  recall or a lost grant can change the placement.
- Ember measures the glyphs at the current scale and tries all three
  grids before falling back to a clipped text label. If no safe label
  fits, the region is unavailable.
- Frost keeps 260 logical pixels of height for navigation controls and
  the list. It selects a 240 × 242, 120 × 121 or 88 × 62 slot when possible.
- Aether keeps a 70-pixel native footer. At a window width of 720 logical
  pixels or more it uses a 152-pixel slot. At 480–719 pixels it uses an
  88-pixel slot. Below 480 it parks the body. Existing surface retirement
  requirements still apply.

## Reading the task marker

Anvil, Forge, Ember, Frost and Aether show the marker inside the same
body when the coordinator supplies a task observation for its current
owner. The accessible description names the same state.

| Marker | Meaning | Behavior |
| --- | --- | --- |
| `[RUN ...]` | The active task is running | Dots cycle slowly in Full. Calm and Static use `[RUN >]`. |
| `[REVIEW?]` | The task needs human review | Faces forward with wide eyes. The large portrait adds a review sheet. |
| `[FAIL !]` | The task reported failure | The rain settles after 3.6 s, or 7.2 s with the Night skin. The marker and guard pose stay. |
| `[OK +]` | The task reported success | Appears during the original short celebration only. |

The dots give no estimate of progress. A missing outcome, an idle glance,
and a manually requested cheer carry no task marker. Changing pane, project,
task, or residence invalidates the old binding. A conflicting local fact
clears the old marker immediately. A new marker waits for the matching
coordinator observation. See the
[negotiation rules](protocol-v1.md#resident-task-hints) for mixed versions.
The offline preview separates these examples from the expression picker.

## Rendering and verification

The host passes elapsed monotonic time, task hint, grid choice and the
accepted local clock policy to `sample_grid` or `LiveBody::update_grid`.
The two-size `sample_body` and `LiveBody::update_body` wrappers remain available.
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
cache holds one frame regardless of the number of window repaints. The
latest actor silhouette can be reused across scene motion and grid changes
until its pose or eyes change. A frame computes its color runs on the first
call to `rows` and checks the source text before reusing them. Closing
a performance releases its caches.

From the coordinator repository, run the tests and generate the offline
preview. Open the resulting HTML in a browser to switch skin, expression and
motion, pause, seek or replay. The preview uses frames from the Rust
renderer. The offline file stores each distinct colored text run, row and
grid once. The file stores run padding as counts and shares five-row strips
between grids. The browser restores the lookup tables on load.
Each timestamp points directly to the grids for its layouts,
so seeking backwards needs no replay or external assets. Four tabs expose six resident states, four task sequences,
eight short motions and twelve full-window expressions. The task examples feed scripted
facts into the same scheduler used by the coordinator every 100 ms. Select
a step to inspect the transition to review, a new task after failure, a
missing result or a temporary voice interruption. Static mode leaves the
timeline under manual control. No audio is captured or played. Switch
between automatic, wide and compact layouts during playback. The resident
tracks also offer a miniature layout. Focus the artwork to use Space for playback and the arrow keys for
frame stepping. The buttons on either side of Play also step through frames. The speed
selector ranges from 0.5× to 2×. Changing speed preserves the playback position.
The loop button normally repeats the current clip. Moving the page to the
background holds the current frame until the page is visible again.

Choose **专注观看** or focus the artwork and press **F** to fill the browser
window with the player. This hides the editor and keeps the playback
controls. The automatic layout adapts to the extra space. A manually
selected size stays selected. **退出专注**, **F** on the artwork or **Esc**
returns to the editor without restarting playback. During a selection
preview, the first **Esc** leaves the expanded view. A second **Esc**
ends the preview and restores the saved position.

### Save or restore an editing session

Open **工程文件** at the top of the page. Playback pauses while the dialog
is open. **保存当前工程** downloads `eva-project.json`. It records the tab,
scene, position within that scene, both selection marks, skin, motion,
layout, contrast, speed and loop setting. It includes saved favorites
with their names and times. Check the names before sharing the file.
The active program and the last custom playlist are stored separately.
An unfinished playlist draft can be saved in **节目单**. Nothing is
saved to browser storage.

Choose **打开工程** to inspect the file. Check the scene, time, settings,
favorites and both lists before choosing **恢复工程**. This replaces the current
session, so save the current one first if you need it. Restoration always
pauses on the source timeline. A project saved during a selection preview
opens at the displayed position with the marks intact. **返回** or Esc
closes the dialog without applying the file and resumes any previous
playback. Finish or cancel an animation export before opening a project.

The player accepts UTF-8 JSON files up to 4 KiB. Without favorites it
writes the original `eva-project/v1` format. With favorites it writes
`eva-project/v2`, which adds a `favorites` array of one to eight objects.
Each has exactly three fields, `name`, `fromMs` and `untilMs`. Both versions
open in this player. Older players require v1. Opening a v1 project clears
any current favorites. Positions are integer milliseconds at 1×. Marks refer
to the entire program when present. A blank endpoint stays blank.
Invalid files leave the current session intact. With system reduced motion
enabled, only Static projects can be restored. Select a scene again to save
a static version of a pose frozen by a system setting change.

### Play a program

Select **连播全部** to play each expression once, starting with the selected
one and wrapping around the list. At 1×, all twelve take 60.5 seconds.

For a shorter program, open **节目单**. Select one or more expressions in
the order you want. Each can appear once. Move entries up or down, remove
them or select all remaining scenes. The header shows the duration at 1×.
Choose **开始连播** to start at the first selected scene. Reopen the editor
to revise the last custom order. The page keeps it in memory until reload.
**取消** or Esc discards edits and resumes the previous playback state.
Selecting an expression outside the active program ends continuous playback.

To reuse a draft on another device, choose **保存节目单** in the editor.
The browser downloads `eva-playlist.json` with just the expressions and
their order. No draft is saved automatically or sent over the network.
Open **节目单** and choose **导入节目单** to load the file. A valid file
replaces the draft for review. Choose **开始连播** to play it with the
current skin and playback settings. An invalid file leaves the draft intact.

The file must be a UTF-8 `.json` file of at most 4 KiB. If the browser
reports a media type, it must be `application/json`. The first item is the
format version. The second lists one to twelve distinct host keys from the
table above. This example plays four scenes in 21.6 seconds at 1×.

```json
["eva-playlist/v1",["moon_boat","surprised","curious","sleepy"]]
```

Loop repeats the current program. Use the previous and next scene buttons or Page Up and Page Down with focus
on the stage to skip a scene. The menu between **上一段** and **下一段**
jumps directly to a scene in the current order. During a selection preview,
only scenes that overlap the selection are available. Jumping back to the
first one starts at the selection boundary. A skip while paused stays paused. **结束连播**
keeps the current clip and position. Changing tabs or enabling static motion
exits the program. The upper scrubber moves within the current clip.
Drag **全程** to pause anywhere in the program, including
across scene boundaries. The program clock shows the position at 1× speed.

### Export frames and selections

High contrast changes only colors. **单帧 TXT** saves the grid with spaces and line
breaks intact. **单帧 PNG** exports a fixed-cell image of the current layout and
palette. **导出动图** (labeled **导出本段动图** during continuous playback)
saves the current clip from its first frame. **导出整场动图** saves every
scene in the active program in order, starting with its first scene even
when paused in another scene.
Both produce an animated PNG with the `.png` extension. Changes to the
preview during export leave the captured skin, motion, layout, colors, speed
and loop setting intact. The encoder merges identical consecutive grids,
redraws only changed rows when the background stays the same and encodes
the smallest rectangle containing the changed pixels. Transparent pixels retain
unchanged areas while erased glyphs restore the opaque background.

Open **选段导出** below the timeline to preview or save part of an expression,
resident state, gesture or task. During a program, use **全程** to choose
an interval across scenes. The times are measured from the beginning of
the program at 1×. Otherwise they refer to the current clip at 1×.

1. Seek to the first frame you want and choose **设为起点**. Seek to the
   end and choose **设为终点**. Marking a position pauses playback.
   In the regular view, focus the artwork and press **I** and **O** to
   set the same marks. During a program, **选中本段** sets both marks to
   the exact boundaries of the current scene and keeps your position.
2. For finer control, type seconds to three decimal places. A blank start
   uses the beginning and a blank end uses the full duration. Set at
   least one endpoint. The end must follow the start.
3. To move both marks together, drag the **平移选段** band or tap outside
   it on the track to center the selection there. Ticks mark scene boundaries
   in a program. Watch the times in the heading while dragging. Release
   to apply the change or press Esc to cancel it.
   The arrow buttons move by 100 milliseconds by default. Choose 1, 10
   or 100 milliseconds or 1 second in the menu between them. With the
   band focused, use the arrow keys for that same step, Page Up or Page
   Down to move forward or back one second, and Home or End to align
   with the beginning or end of the timeline.
4. **分镜导航** appears under the export buttons when the marks form a
   valid selection. Click or tap a thumbnail to pause at its exact
   timestamp and return focus to the stage. For keyboard navigation,
   Tab to a thumbnail, use Left, Right, Home or End to focus another,
   then press Enter or Space to jump. Moving focus alone keeps playback
   unchanged. Select **分镜导航** to collapse or expand the thumbnails.
5. Choose **预览选段** to play just the selected interval. The upper
   scrubber now measures time from the start of the selection. **全程**
   still shows your position in the full program. Change the speed or
   turn on looping to repeat the selection. With focus on the stage,
   Space pauses and resumes, the arrow keys step between frames and
   Home and End jump to the first and last selected frames.
   You can still jump to a thumbnail during a preview. Esc returns to
   the position you had before starting the preview.
6. Choose **选段分镜 PNG** to download a single image with up to six
   frames, or **导出选段动图** to download an APNG of the selected skin.
   APNG export requires a change of frame in the current layout and
   browser support for compression. The storyboard and preview work
   without either.
   The regular clip, program and eight-skin buttons keep their full ranges.

**平移选段** preserves the exact source duration across scene boundaries
and at any playback speed. The selection stops at either edge of the
timeline, even when looping. A move fills in both times, including a
previously blank endpoint. Undo restores the blank. A full-length
selection has no room to move, so its movement controls are disabled.

#### Keep several selections on the same timeline

Expand **选段收藏** in **选段导出**. Enter an optional name and press
Enter or **收藏当前**. Leave the name blank to use a numbered label.
The list holds up to eight distinct ranges. Each saves both times at
1×, using the start or end of the timeline for a blank field. Names
must be unique and fit the input's 24 UTF-16 code units.

Outside **连播收藏** and **挑选收藏**, click or tap a name to restore both marks. With the name focused, press
Enter or Space. Playback stays at the current position. Restoring different
marks during a preview ends it and pauses on the displayed frame.
**撤销** reverses the change in one step. Use **预览选段** to play
the restored range or choose an export button to save it.

The highlighted range matches the current selection. To rename it, enter
a new name and choose **重命名**. The × beside a name removes that entry
and leaves the current marks intact. **清除选段** clears the marks and keeps
the list. Adding, renaming and removing entries leave mark history alone.

To trim an existing favorite, restore it, adjust either mark and choose
**更新收藏**. Pick the entry you want to change. Compare the old and new
first frames, source times and durations. Choose **确认更新** to replace
both times in one step, keeping the name and position. **取消** or Esc
leaves the list untouched. Updating also works with eight entries.
An empty, invalid or already saved range cannot replace another favorite.
Exit **连播收藏** or finish arranging before editing a range.

Favorites stay available across scenes in the same program. Changing
timelines, starting another program, switching to static motion or
closing the page clears them. Save the project first to keep them.
The playlist and image downloads exclude favorite names.

#### Arrange favorites and recover edits

Choose **整理收藏** to see a numbered list with the first frame of
each range. Use the up and down buttons to move an entry one place.
With a row button focused, **Alt+↑** or **Alt+↓** moves the entry and
keeps focus with it. Choose **按起点排序** to put the whole list in source
time order. When two ranges begin together, the shorter one comes first.
Choose **完成整理** to return to the name field.

Changes take effect immediately. Playback, project files and new
**导出收藏动图** downloads use the displayed order. An export already
in progress keeps the order it captured, even while paused. During
**连播收藏** the list is for navigation. Exit the preview to resume editing.

Use **撤销收藏** and **重做收藏** to reverse or reapply up to 50 changes,
including additions, range updates, renames, removals and moves. Sorting the entire
list counts as one change. You can undo removing the last entry.
With focus on a list button, the collection heading or the arrangement
controls, use **Ctrl+Z** and **Ctrl+Shift+Z** or **Ctrl+Y**. On a Mac use
**⌘Z** and **⌘⇧Z**. The name field keeps its own text shortcuts. The
stage shortcuts still control the separate selection history.

Saving a project keeps the current list in order. Neither undo history
is saved. Restoring a project, changing timelines or switching to static
motion clears both histories.

#### Play or export a subset

Choose **挑选收藏** after finishing any arrangement. Tap a thumbnail or
focus its button and press Space or Enter. **全选** checks every entry
and **清空选择** clears the checks. You start with nothing checked and
all four output buttons disabled. The count and duration reflect only
the checked ranges.

**连播所选**, **所选分镜 PNG** and **导出所选动图** use list order,
even if you check the last range first. Preview navigation skips unchecked
entries. Leaving preview or cancelling an export keeps your checks.
Choose **退出挑选** to return to the complete list and edit it again.

Picking leaves both undo histories intact. **工程文件** → **保存当前工程**
still saves every favorite. Restoring a project, changing timelines or
switching to static motion clears the checks.

#### Save the checked favorites as a separate project

Choose **另存所选工程** to download `eva-selected-project.json`. The copy
contains the checked favorites in list order, including their names and
exact source times. Check the names before sharing. The full source
timeline, custom playlist, appearance and playback settings travel with
the copy so the ranges stay editable.

Open the copy in **工程文件**, review the list and choose **恢复工程**.
The player pauses at the first checked range with its start and end
marked, even if you saved while previewing a later range. For example,
checking entries 4 and 2 creates a project with entries 2 and 4 and
opens at the start of entry 2. Choose **连播收藏** to play both.
Downloading the copy leaves your original playhead, marks, favorites,
checks and undo history intact.

#### Play or export all favorites in order

With at least one favorite, choose **连播收藏** in **选段收藏**. Each
range plays in list order, even if it starts earlier than the previous
one. Gaps are skipped and overlapping material plays once per range.
There is no need to set new marks. The current selection and its undo
history stay intact.

The upper scrubber spans the combined duration at 1×. Drag it to pause
anywhere in the sequence. In a program, **全程** still displays the
original source position. For example, with favorites covering
4.000–9.600 and 7.000–11.900 seconds, the combined duration is 10.500
seconds. At 5.600 seconds on the upper scrubber the second favorite
begins, and **全程** moves back to 7.000 seconds.

- **上一条**, **下一条** and the menu between them jump to the start
  of a favorite. The highlighted name in the list follows playback.
  Tap any name to jump. A paused sequence stays paused when you jump.
- With the artwork focused, press Space to pause or resume, Page Up
  or Page Down to switch favorites, and Home or End to reach the ends
  of the sequence. The left and right arrows step across frame and
  favorite boundaries. Speed and loop apply to the whole sequence.
- **重播收藏** starts again from the first entry. **退出预览** or Esc
  returns to the original position and pauses. In **专注观看**, press
  Esc once to return to the editor first. Exit the preview to edit
  favorite names or remove entries. Seeking on the source timeline
  outside the current favorite leaves the preview at the requested time.

Choose **导出收藏动图** to save one APNG of the entire list at the current
speed, loop setting, skin, motion, layout and contrast. You can export
without starting playback. This requires compression support and a
change of frame across the combined selection. Adjacent identical frames
can share a hold, including at a join. The filename includes the number
of favorites. The separate clip, program and selection export buttons
keep their usual ranges.

#### Save one image of the favorite list

Choose **收藏分镜 PNG** in **选段收藏** to download a contact sheet of
one to eight favorites in their current order. Every panel shows the
first frame of its range and the built-in scene or task step. The image
and filename omit your favorite names.

- **原片** gives the start and end on the original timeline.
- **连播** gives the start on the combined timeline. The strip above
  the panels marks these positions in order.
- **时长** gives the duration of that range. All times are at 1×,
  regardless of playback speed.

The sheet uses the current skin, motion, layout and contrast. It works
even with no active marks, a one-millisecond favorite or a browser without
animation compression. Saving leaves the playhead, preview and both undo
histories intact. Finish or cancel an animation export before saving a sheet.

#### Preview, export and undo

The selection thumbnails and **选段分镜 PNG** use the same samples. They include the first and
last milliseconds of the selection. The remaining samples are evenly
spaced, rounded to the nearest millisecond. Cuts shorter than six
milliseconds include each millisecond once. A held pose can appear more
than once. Each thumbnail shows its source time at 1× and the scene name
or the current task step. In a program, timestamps start at the beginning
of the first scene. Some scenes may fall between samples. The strip in
the PNG shows where the samples fall.

A pause badge marks the thumbnail that matches the
exact paused time. Jumping between samples preserves the marks, undo
history and any export already in progress.

The PNG uses the current skin, motion, grid and contrast. Saving it keeps
playback and any preview running or paused as they were. It leaves both
marks and the undo history intact. As with selection playback, the button
requires a valid mark and an active motion setting. Use **单帧 PNG** to
save the current picture in Static mode or with system reduced motion.

Without looping, playback stops on the last included frame. **重新预览**
starts the selection again. **退出预览** or Esc returns to the position
before the first preview and pauses there with both marks intact.
During a single-selection preview, Page Up and Page Down on the stage
stay within the selected scenes.
Seeking outside the selection on **全程** or choosing a task step outside
the selection leaves the preview at the requested position. Editing a
mark, moving the selection or choosing **清除选段** ends the preview
and pauses playback at the displayed frame.

Use **撤销** and **重做** in **选段导出** to undo or redo up to 50 mark
edits. With the artwork focused in regular view, use **Ctrl+Z** and
**Ctrl+Shift+Z** or **Ctrl+Y**. On a Mac use **⌘Z** and **⌘⇧Z**.
The time fields keep their own text shortcuts. Press Enter or leave a
field to record the whole edit as one step. Each drag or nudge counts
as one step, as do **选中本段** and **清除选段**.

Undoing during preview pauses at the displayed source frame. A running
export keeps its original selection. A new edit replaces the redo history.
History follows the current timeline across scene changes in a program.
Changing timelines, switching to static motion or restoring a project
clears it. Project files keep the current marks and saved favorites.

The preview and file include the start and stop just before the end. A cut inside
a frame saves only the portion within the selection. For example, start
**连播全部** at **月下泛舟** and select 4.357 to 8.071 seconds. The
3.714-second animation crosses into **初雪** and lasts 1.857 seconds at
2×. Some viewers round very short frame delays. The filename includes
the original start and end in milliseconds.

Seeking and moving between scenes in the same program preserve marks.
Changing the source clip, program or duration, or switching to static
motion, clears them. The open panel provides **暂停选段导出**,
**继续选段导出** and **取消选段导出** while encoding.

During any animation export, use **暂停导出** and **继续导出** to pause
and resume the encoder independently of playback. **取消导出** discards
the unfinished animation, including while paused. These controls follow
the export between the main stage and the comparison window. Only one
animation can export at a time. Enabling reduced motion cancels an active
export. Static clips, layouts with
only one distinct frame and browsers without `CompressionStream` keep the
single-frame exports available. No export captures the surrounding window.

Select **同时看 8 套皮肤** for a side-by-side comparison at the same time.
The comparison shares playback, seek position, contrast and motion controls
with the main stage. Night moves at half speed during resident gestures.
The comparison runs to the longest clip. Shorter clips hold their last frame. Selecting a portrait keeps the current
time up to the end of its clip, including while paused. The failure example
remains on screen for two seconds after the rain settles.

Choose **保存对照图 PNG** in the comparison toolbar to save all eight
portraits at the displayed instant. The 3840-pixel-wide image places four
skins in each row with their Chinese names and marks the selected skin
with **当前**. Its heading identifies the scene, task step when present,
grid size and motion setting. The image keeps the current layout and
contrast, even on a narrow screen. Saving leaves playback running or
paused as it was. Static and reduced-motion previews also support this
export. With a portrait focused, use the arrow keys to step through frames.
Tab to **保存对照图 PNG** and press Enter to download.

Choose **导出对照动图** in the same toolbar to animate all eight skins
in one APNG. This captures the current clip from its first frame, even
if you paused in the middle of a longer program. Set the speed and loop
on the main stage before opening the comparison. The file keeps those
settings along with the layout, motion, contrast and selected skin at the
start of export. You can close the comparison or change scenes during
export. Task headings update with each step.

The comparison animation is 1920 pixels wide and at most 1192 pixels
high. Its timeline includes every skin's frame boundaries. Shorter actions
hold their final pose until the longest one ends. The encoder reuses one
scratch canvas for the portraits and keeps the previous composite for
pixel comparison. It stores compressed changes as it goes. Static mode,
reduced motion and layouts with no movement across the eight skins leave
the still image available.

```sh
cargo test --locked -p companion-core -p companion-host -p eva-character-atlas
cargo test --locked -p companion-host --example eva_stage
cargo build --locked -p jcompaniond
XDG_SESSION_ID=eva-fault-test python3 tests/withdrawal_contracts.py \
  --binary target/debug/jcompaniond --report target/work-pose-ipc.json
cargo run --locked -p companion-host --example eva_stage > eva-stage.html
```

To check the preview at four viewport widths, run
`python3 tests/check_eva_stage.py eva-stage.html` with Google Chrome on
the path, or pass `--browser chromium`. Each size gets a temporary profile.
For environments that block local file URLs, the optional Python Playwright
mode loads the HTML in memory. The second check reloads a downloaded project
and playlist, including favorite order, selection boundaries and reduced motion,
and checks that invalid files and late reads leave edits intact. It also uses
Pillow to verify timing, every composited frame, changed bounds and looping
in the downloaded animations, including partial frame delays and cuts
across scene boundaries and overlapping favorites. The comparison checks verify skin labels
and compare all eight portraits pixel by pixel against their respective
frames in the still and animation. Storyboard checks compare each sampled
grid with the original pixels and verify scene labels, times and very short
cuts across boundaries. For favorites, the checks also cover updating
a range in a full list, picking nonadjacent entries, empty selections,
restoring a subset project at a scene boundary, independent edits,
cancellation, undo, redo, list order,
source and combined times, and exclusion of private names from the image
and filename. The animation checks also cover pausing, resuming,
cancelling and changing settings during export.

```sh
python3 tests/check_eva_stage.py eva-stage.html --playwright --browser chromium
python3 tests/check_eva_exports.py eva-stage.html --browser chromium
```

The release benchmark below measures the Rust scene scheduler and text or
RGB iteration for 288 combinations of skin, expression and motion at each
size. It uses a virtual scene clock, warms up each case once and reports the
median elapsed nanoseconds per cue across five passes. The five-paint case
includes the initial render and four repaints of the held cue. Compare the
same build profile on the same idle machine. The benchmark excludes terminal
layout, GPU work and display refresh.

```sh
cargo run --release --locked -p companion-host --example eva_stage_bench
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
python3 tests/native_windows.py --family --appearance-trip --frame-sync --task-canvas \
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

Use `--appearance-trip` to change Cat / Calm to Fox / Static from Aether
after the first tour. All five windows stay open. The second tour checks
the Fox palette in the previously measured slots, the same host identities,
retirement records and preference revisions, then restores Cat / Calm.
Omit the flag to run the original tour alone. Aether normally opens its
integrated shell automatically. Use `--aether-welcome` for a manual start.

To exercise the two new scenes on a real work card, run this check once
per host. Pass `--shell "$JSH"` for Ember, Frost and Aether. For GTK keep
`jterm_core` next to this checkout for the AT-SPI test helpers.

```sh
python3 tests/native_eva_performances.py --app aether --binary "$AETHER" \
  --wm "$JWM" --daemon "$DAEMON" --shell "$JSH"
```

The fixture enters an unsent draft, checks that the drawings change, exits
Paper plane with Esc and resizes the window during Rain shelter. The test
checks for umbrella and cat pixels at both sizes and waits for the original
expiry. It checks the entire draft before and after both performances.
GTK and WebKit provide the text directly. Ember and Frost use `xclip`
with a fresh marker on the private Xvfb clipboard and a separate visual
check of the prefix.
The fixture also compares the jsh history file before and after.

The Calm check supports all five terminals. It requires Pillow with XCB,
a private display and the default cat at 1×. Once the arrival animation
settles, the test samples the window about every 60 ms. It compares
consecutive crops pixel by pixel, so a repeated bounding box cannot hide
an eyelid change. The closure must change two narrow groups of columns in
the eye region and the next open pose must restore the original pixels in
the body bounds. The reported timestamps are sampling times.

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
If the report includes an appearance tour, keep `appearance.json` beside
it. The same command rechecks its images, settings and six epochs.
Each screenshot precedes the journal read. Intermediate images can show
the old body during a grant or no matching pixels during a transfer.

## Rebuilding a GTK window

Use the compiled Anvil or Forge GTK **test executable** for the clock
fixture. It contains the same host adapter as the terminal. Repeat with
`--host forge="$FORGE_TEST"` for Forge.

```sh
export XDG_SESSION_ID=eva-native-test
for scenario in retired-rebuild unproved-rebuild
do
  python3 tests/native_gtk_clock.py --case "$scenario" \
    --wm "$JWM" --daemon "$DAEMON" --host anvil="$ANVIL_TEST"
done
```

The old surface, second window and replacement occupy three disjoint
regions. The report records the old footprint separately from the live
windows because the compositor can still show a closing animation after
the original surface is destroyed. The fixture checks the original
drawable and any unapproved replacement directly. A fading image never
counts as a retirement receipt. The second window must remain empty when
the old owner lacks clearance. After a confirmed retirement, a rebuilt
surface can present and retire even when its frame counter starts lower.

## Measuring idle CPU

To compare resident and disabled foreground CPU, use the same host binary
in two private displays. Repeat with each of the five hosts. Pass the same
jsh binary as the handoff trial for Ember, Frost and Aether. For Aether
the sampler launches the native process directly. It checks the mapped
window's PID and the private shell at the start and end. Aether's CPU
sample covers the native host process. Separate WebKit processes, jsh
and the GPU are outside the measurement.

```sh
XDG_SESSION_ID=eva-native-test python3 tests/native_eva_idle.py \
  --app frost --binary "$FROST" --wm "$JWM" --daemon "$DAEMON" \
  --shell "$JSH" --seconds 600 --report target/frost-idle.json
```

Repeat with `--enabled-first` and a separate output file to check how
launch order affects the result. Keep both reports, including any run
which missed the target. The sign remains enabled minus disabled.
The four hosts with a legacy organism explicitly disable it in both
sessions. Aether toggles its shared-mode environment setting. The sampler
rejects mismatched builds. It records the allowed CPUs and checks process
identity, CPU affinity and the active owner every second and at completion.
Changes between checks can go undetected. Thirty-second intervals
distinguish early and late cost without inferring a pose from CPU usage.
A short sample cannot pass the ten-minute foreground gate.
Subtract disabled from enabled before rounding and compare the difference
with 0.5 percentage points of one CPU core. The coordinator's CPU usage
is reported separately. Use a separate run for each build configuration.
