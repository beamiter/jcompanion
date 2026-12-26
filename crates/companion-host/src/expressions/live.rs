//! Idle beats are purely visual. The host still owns visibility, motion and pose.
use crate::atlas::{self, Frame, Layer, Mood, Motion, Pose, Request, Skin};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Beat {
    Rest,
    Breathe,
    Blink,
    Left,
    Right,
    Gesture,
    Settle,
}

impl Beat {
    pub(super) fn gaze(self) -> Option<char> {
        match self {
            Self::Blink => Some('-'),
            Self::Left => Some('<'),
            Self::Right => Some('>'),
            _ => None,
        }
    }
}

// Long holds interspersed with two breaths, blinks and a pair of glances.
// Keep the first breath of the original atlas. No polling between beats.
const IDLE: &[(u64, Beat)] = &[
    (1800, Beat::Rest),
    (210, Beat::Breathe),
    (2390, Beat::Rest),
    (160, Beat::Blink),
    (3440, Beat::Rest),
    (560, Beat::Left),
    (410, Beat::Rest),
    (500, Beat::Right),
    (2530, Beat::Rest),
    (210, Beat::Breathe),
    (1150, Beat::Rest),
    (240, Beat::Gesture),
    (240, Beat::Settle),
    (2010, Beat::Rest),
    (150, Beat::Blink),
];

/// Sample a resident body. A transient glance must not add the target marker
/// of a real LookAt pose, change the accessible label or restart a work clip.
pub fn sample_live(mut request: Request) -> Option<Frame> {
    if !request.visible {
        return None;
    }
    if !animated_idle(request) || request.motion == Motion::Static {
        return atlas::sample(request);
    }
    if request.motion == Motion::Calm {
        // The daemon supplies discrete Calm gestures. In between, only
        // Stardust's particles actually change in the atlas's Calm idle.
        if request.skin != Skin::Stardust {
            request.motion = Motion::Static;
        }
        return atlas::sample(request);
    }
    let (beat, remaining, scale) = idle_beat(request);
    request.elapsed_ms = if matches!(beat, Beat::Breathe) {
        Pose::Idle.durations()[0] * scale
    } else {
        0
    };
    let mut frame = atlas::sample(request)?;
    if let Some(gaze) = beat.gaze() {
        set_eyes(&mut frame, gaze);
    } else if matches!(beat, Beat::Gesture | Beat::Settle) {
        gesture(&mut frame, request.skin, beat == Beat::Gesture);
    }
    // Galley caches key on the visual index, including both glances.
    frame.frame_index = beat as usize;
    frame.next_frame_in_ms = Some(remaining);
    Some(frame)
}

pub(super) fn idle_beat(request: Request) -> (Beat, u64, u64) {
    let scale = if request.skin == Skin::Night { 2 } else { 1 };
    let cycle = IDLE.iter().map(|(ms, _)| ms).sum::<u64>() * scale;
    let mut t = request.elapsed_ms % cycle;
    for &(length, beat) in IDLE {
        let duration = length * scale;
        if t >= duration {
            t -= duration;
            continue;
        }
        return (beat, duration - t, scale);
    }
    unreachable!("idle cycle is the sum of positive beat lengths")
}

/// Two follow-through poses for each skin. Move only the tip of a limb or
/// an accent on the neutral silhouette. Never touch the face or work badge.
fn gesture(frame: &mut Frame, skin: Skin, peak: bool) {
    use atlas::{Cell, Ink, Layer};
    let mut shift = |row: usize, start: usize, end: usize, right: bool| {
        let line = &mut frame.cells[row * frame.width..][..frame.width];
        let (blank, source) = if right {
            (end, start)
        } else {
            (start - 1, end - 1)
        };
        debug_assert_eq!(line[blank].glyph, ' ');
        if right {
            line[start..=end].rotate_right(1);
        } else {
            line[start - 1..end].rotate_left(1);
        }
        debug_assert_eq!(line[source].glyph, ' ');
    };
    match skin {
        Skin::Cat => {
            shift(8, 30, 34, true);
            if peak {
                shift(9, 29, 34, true);
            }
        }
        Skin::Fox => {
            shift(5, 8, 10, true);
            if peak {
                shift(5, 21, 23, false);
            }
        }
        Skin::Robot => {
            let light = &mut frame.cells[5 * frame.width + 16];
            light.glyph = if peak { '*' } else { '+' };
            light.ink = Ink::Effect;
        }
        Skin::Ghost => {
            // A ripple travels across the scalloped hem.
            for x in if peak { [11, 17] } else { [14, 20] } {
                frame.cells.swap(15 * frame.width + x, 14 * frame.width + x);
            }
        }
        Skin::Cursor => {
            let idx = 11 * frame.width + if peak { 23 } else { 25 };
            frame.cells[idx] = Cell {
                glyph: if peak { '*' } else { '.' },
                ink: Ink::Effect,
                layer: Layer::Effect,
            };
        }
        Skin::Beetle => {
            // Both antenna tips lift, one settling a beat after the other.
            frame.cells.swap(6 * frame.width + 8, 5 * frame.width + 8);
            if peak {
                frame.cells.swap(6 * frame.width + 24, 5 * frame.width + 24);
            }
        }
        Skin::Night => {
            shift(8, 29, 34, false);
            if peak {
                shift(9, 28, 35, false);
            }
        }
        Skin::Stardust => {
            let idx = if peak {
                3 * frame.width + 16
            } else {
                4 * frame.width + 19
            };
            frame.cells[idx] = Cell {
                glyph: '*',
                ink: Ink::Effect,
                layer: Layer::Effect,
            };
            frame.cells[5 * frame.width + 16].glyph = if peak { '.' } else { '*' };
        }
    }
}

struct EyePair {
    positions: [usize; 2],
    open: [char; 2],
}

impl EyePair {
    fn find(row: &[atlas::Cell], start: usize) -> Option<Self> {
        let face = |cell: &atlas::Cell| cell.layer == Layer::Face;
        let columns = [row.iter().position(face)?, row.iter().rposition(face)?];
        Some(Self {
            positions: columns.map(|x| start + x),
            open: columns.map(|x| row[x].glyph),
        })
    }

    // Round eyes have an upper pixel which disappears as the lids close.
    fn paint(&self, cells: &mut [atlas::Cell], gaze: Option<char>) -> bool {
        let glyphs = match gaze {
            None => self.open,
            Some(_) if self.open[0] == '#' => [' '; 2],
            Some(glyph) => [glyph; 2],
        };
        let mut changed = false;
        for (i, glyph) in self.positions.into_iter().zip(glyphs) {
            changed |= cells[i].glyph != glyph;
            cells[i].glyph = glyph;
        }
        changed
    }
}

/// Keep the skin's own mouth and silhouette.
pub(super) fn set_eyes(frame: &mut Frame, glyph: char) {
    for row in frame.cells.chunks_exact_mut(frame.width) {
        if let Some(pair) = EyePair::find(row, 0) {
            pair.paint(row, Some(glyph));
        }
    }
}

/// The same action clock and work facts can be presented at three
/// resolutions. A grid change must never grant, retire or move a body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyGrid {
    Full,
    Compact,
    Mini,
}

impl BodyGrid {
    pub const ALL: [Self; 3] = [Self::Full, Self::Compact, Self::Mini];

    pub const fn dimensions(self) -> (usize, usize) {
        match self {
            Self::Full => (atlas::WIDTH, atlas::HEIGHT),
            Self::Compact => (super::COMPACT_COLS, super::COMPACT_ROWS),
            Self::Mini => (super::MINI_COLS, super::MINI_ROWS),
        }
    }

    fn legacy(compact: bool) -> Self {
        if compact {
            Self::Compact
        } else {
            Self::Full
        }
    }
}

pub fn sample_body(
    request: Request,
    work: Option<crate::TaskStatus>,
    compact: bool,
    local_calm_idle: bool,
) -> Option<Frame> {
    sample_grid(request, work, BodyGrid::legacy(compact), local_calm_idle)
}

/// Sample an owned resident at the active size. Only a negotiated neutral
/// Calm idle moves its blink onto the local clock. Explicit poses, including
/// an authored Blink in a Wave, always keep their own timing and label.
pub fn sample_grid(
    mut request: Request,
    work: Option<crate::TaskStatus>,
    grid: BodyGrid,
    local_calm_idle: bool,
) -> Option<Frame> {
    let renderer = match grid {
        BodyGrid::Full => super::sample_resident,
        BodyGrid::Compact => super::sample_compact,
        BodyGrid::Mini => super::sample_mini,
    };
    if !local_calm_idle || request.motion != Motion::Calm || !animated_idle(request) {
        return renderer(request, work);
    }
    // Leave the body, its mouth, and the accessible idle label in place.
    let (closed, remaining) = calm_blink(request);
    request.motion = Motion::Static;
    let mut frame = renderer(request, work)?;
    if closed {
        set_eyes(&mut frame, '-');
        frame.frame_index = 1;
    }
    frame.next_frame_in_ms = Some(remaining);
    Some(frame)
}

fn animated_idle(request: Request) -> bool {
    request.pose == Pose::Idle && request.mood == Mood::Neutral && !request.reduced_motion
}

// Night runs at half speed. No separate particle timer for Stardust.
fn calm_blink(request: Request) -> (bool, u64) {
    let scale = if request.skin == Skin::Night { 2 } else { 1 };
    let cycle = 8_000 * scale;
    let close = 5_200 * scale;
    let open = close + 240 * scale;
    let t = request.elapsed_ms % cycle;
    if t < close {
        (false, close - t)
    } else if t < open {
        (true, open - t)
    } else {
        (false, cycle + close - t)
    }
}

// Cache only the neutral pupils and optional upper pixels. The first sample
// may already be a glance, so wait for an open rest before saving glyphs.
struct IdleEyes {
    rows: [Option<EyePair>; 2],
}

impl IdleEyes {
    fn capture(frame: &Frame) -> Option<Self> {
        if frame.frame_index != 0 {
            return None;
        }
        let mut rows = frame
            .cells
            .chunks_exact(frame.width)
            .enumerate()
            .filter_map(|(y, row)| EyePair::find(row, y * frame.width));
        let eyes = Self {
            rows: [Some(rows.next()?), rows.next()],
        };
        // A future portrait with more face rows can use the ordinary renderer.
        rows.next().is_none().then_some(eyes)
    }
}

fn update_idle_eyes(
    frame: &mut Frame,
    eyes: &mut Option<IdleEyes>,
    request: Request,
    local_calm_idle: bool,
) -> Option<bool> {
    if !animated_idle(request) {
        return None;
    }
    let (index, gaze, remaining) = match request.motion {
        Motion::Calm if local_calm_idle => {
            let (closed, remaining) = calm_blink(request);
            (usize::from(closed), closed.then_some('-'), remaining)
        }
        Motion::Full => {
            let (beat, remaining, _) = idle_beat(request);
            let gaze = beat.gaze();
            if beat != Beat::Rest && gaze.is_none() {
                return None;
            }
            (beat as usize, gaze, remaining)
        }
        _ => return None,
    };
    if eyes.is_none() {
        *eyes = IdleEyes::capture(frame);
    }
    let mut changed = false;
    for pair in eyes.as_ref()?.rows.iter().flatten() {
        changed |= pair.paint(&mut frame.cells, gaze);
    }
    frame.frame_index = index;
    frame.next_frame_in_ms = Some(remaining);
    Some(changed)
}

// Listen and Speak have four timed beats alternating between two drawings
// on all three grids. Keep only the differing cells from the first switch,
// including a floating Ghost's outline and Stardust's seeded particles.
fn update_voice(
    frame: &mut Frame,
    changes: &mut Vec<(usize, atlas::Cell)>,
    request: Request,
    grid: BodyGrid,
) -> Option<bool> {
    // Voice uses the same clock at every size. A skipped pair of beats
    // still advances the index and deadline without touching the drawing.
    let (index, next) = super::compact::pose_phase(request);
    let switch = index % 2 != frame.frame_index % 2;
    if switch {
        if changes.is_empty() {
            // Voice poses have neither a task badge nor a local idle blink.
            let other = sample_grid(request, None, grid, false)?;
            for (i, (old, new)) in frame.cells.iter().zip(other.cells).enumerate() {
                if *old != new {
                    changes.push((i, new));
                }
            }
        }
        for (i, cell) in changes.iter_mut() {
            std::mem::swap(&mut frame.cells[*i], cell);
        }
    }
    frame.frame_index = index;
    frame.next_frame_in_ms = next;
    Some(switch && !changes.is_empty())
}

/// One frame per live body for hosts that repaint on unrelated terminal traffic.
/// Hosts still check residence and placement before every presentation.
#[derive(Default)]
pub struct LiveBody {
    current: Option<(Request, Option<crate::TaskStatus>, Frame)>,
    eyes: Option<IdleEyes>,
    voice_changes: Vec<(usize, atlas::Cell)>,
    glyph_revision: u64,
    local_calm_idle: bool,
}

impl LiveBody {
    pub fn clear(&mut self) {
        self.eyes = None;
        self.voice_changes = Vec::new();
        if self.current.take().is_some() {
            self.glyph_revision = self.glyph_revision.wrapping_add(1);
        }
    }

    /// Invalidate a shaped body only when the grid, ink or skin changes.
    /// Label-only and deadline-only updates retain the same glyph layout.
    pub fn glyph_revision(&self) -> u64 {
        self.glyph_revision
    }

    pub fn frame(&self) -> Option<&Frame> {
        self.current.as_ref().map(|(_, _, frame)| frame)
    }

    /// Reuse a held frame without allocating cells or rebuilding its label.
    /// The returned flag reports a change to the painted body or its label.
    pub fn update(&mut self, request: Request) -> bool {
        self.update_resident(request, None)
    }

    pub fn update_resident(&mut self, request: Request, work: Option<crate::TaskStatus>) -> bool {
        self.update_body(request, work, false, false)
    }

    pub fn update_compact(&mut self, request: Request, work: Option<crate::TaskStatus>) -> bool {
        self.update_body(request, work, true, false)
    }

    pub fn update_body(
        &mut self,
        request: Request,
        work: Option<crate::TaskStatus>,
        compact: bool,
        local_calm_idle: bool,
    ) -> bool {
        self.update_grid(request, work, BodyGrid::legacy(compact), local_calm_idle)
    }

    /// A resize or a fresh negotiation can change the grid or clock policy
    /// without changing the pose or its age. Invalidate even a static hold.
    pub fn update_grid(
        &mut self,
        request: Request,
        work: Option<crate::TaskStatus>,
        grid: BodyGrid,
        local_calm_idle: bool,
    ) -> bool {
        if !request.visible {
            let changed = self.current.is_some();
            self.clear();
            return changed;
        }
        if let Some((previous, old_work, frame)) = &mut self.current {
            let same_scene = Request {
                elapsed_ms: request.elapsed_ms,
                ..*previous
            } == request;
            if same_scene
                && self.local_calm_idle == local_calm_idle
                && *old_work == work
                && grid.dimensions() == (frame.width, frame.height)
                && request.elapsed_ms >= previous.elapsed_ms
            {
                let elapsed = request.elapsed_ms - previous.elapsed_ms;
                if frame.next_frame_in_ms.is_none_or(|ms| elapsed < ms) {
                    frame.next_frame_in_ms = frame.next_frame_in_ms.map(|ms| ms - elapsed);
                    *previous = request;
                    return false;
                }
                // An acknowledged running task holds the actor completely
                // still, even for Ghost and Stardust. Only the dots tick.
                let in_place = match (request.pose, work) {
                    (Pose::LookAt, Some(crate::TaskStatus::Running)) => {
                        let index = frame.frame_index;
                        super::work::paint_badge(request, crate::TaskStatus::Running, frame);
                        Some(frame.frame_index != index)
                    }
                    (Pose::Listen | Pose::Speak, _) => {
                        update_voice(frame, &mut self.voice_changes, request, grid)
                    }
                    _ => update_idle_eyes(frame, &mut self.eyes, request, local_calm_idle),
                };
                if let Some(changed) = in_place {
                    *previous = request;
                    if changed {
                        self.glyph_revision = self.glyph_revision.wrapping_add(1);
                    }
                    return changed;
                }
            }
        }
        self.local_calm_idle = local_calm_idle;
        let Some(frame) = sample_grid(request, work, grid, local_calm_idle) else {
            let changed = self.current.is_some();
            self.clear();
            return changed;
        };
        let glyphs_changed = self.current.as_ref().is_none_or(|(previous, _, old)| {
            previous.skin != request.skin || old.width != frame.width || old.cells != frame.cells
        });
        let label_changed = self
            .frame()
            .is_none_or(|old| old.accessible_label != frame.accessible_label);
        if glyphs_changed {
            self.glyph_revision = self.glyph_revision.wrapping_add(1);
        }
        self.eyes = None;
        self.voice_changes = Vec::new();
        self.current = Some((request, work, frame));
        glyphs_changed || label_changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_voice_loop(mut request: Request, grid: BodyGrid) {
        let mut body = LiveBody::default();
        let storage = |f: &Frame| (f.cells.as_ptr(), f.accessible_label.as_ptr());
        for _ in 0..2 * request.pose.durations().len() {
            let expected = sample_grid(request, None, grid, false).unwrap();
            let previous = body.frame().map(storage);
            assert!(body.update_grid(request, None, grid, false));
            let frame = body.frame().unwrap();
            assert_eq!(frame, &expected, "{grid:?} {request:?}");
            if let Some(previous) = previous {
                assert_eq!(storage(frame), previous);
            }
            request.elapsed_ms += expected.next_frame_in_ms.unwrap();
        }
    }

    #[test]
    fn voice_loops_reuse_cells_and_match_every_authored_beat() {
        for grid in BodyGrid::ALL {
            for skin in Skin::ALL {
                for pose in [Pose::Listen, Pose::Speak] {
                    let mut request = Request::new(skin, pose);
                    for motion in [Motion::Full, Motion::Calm] {
                        request.motion = motion;
                        for mood in Mood::ALL {
                            request.mood = mood;
                            for direction in [atlas::Direction::Left, atlas::Direction::Right] {
                                request.direction = direction;
                                for seed in 0..4 {
                                    request.seed = seed;
                                    check_voice_loop(request, grid);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn voice_skips_preserve_deadlines_and_reset_on_scene_changes() {
        let mut body = LiveBody::default();
        for grid in BodyGrid::ALL {
            for (skin, pose, motion, reduced_motion, seed) in [
                (Skin::Ghost, Pose::Listen, Motion::Full, false, 0),
                (Skin::Ghost, Pose::Speak, Motion::Full, false, 0),
                (Skin::Stardust, Pose::Speak, Motion::Full, false, 0),
                (Skin::Stardust, Pose::Speak, Motion::Full, false, 1),
                (Skin::Stardust, Pose::Speak, Motion::Full, true, 1),
                (Skin::Night, Pose::Listen, Motion::Static, false, 0),
                (Skin::Night, Pose::Listen, Motion::Calm, false, 0),
            ] {
                let mut request = Request {
                    motion,
                    reduced_motion,
                    seed,
                    ..Request::new(skin, pose)
                };
                for ms in [450, 900, 1800, 1810, 3600, 9100, 0, 450, u64::MAX] {
                    request.elapsed_ms = ms;
                    let expected = sample_grid(request, None, grid, true).unwrap();
                    let revision = body.glyph_revision();
                    let different = body.frame().is_none_or(|old| old.cells != expected.cells);
                    assert_eq!(body.update_grid(request, None, grid, true), different);
                    assert_eq!(body.glyph_revision(), revision + u64::from(different));
                    assert_eq!(body.frame(), Some(&expected), "{grid:?} {request:?}");
                }
            }
        }
        body.clear();
        assert!(body.frame().is_none());
        assert_eq!(body.voice_changes.capacity(), 0);
    }

    #[test]
    fn idle_eye_beats_reuse_storage_and_match_fresh_samples_after_skips() {
        for skin in Skin::ALL {
            let scale = if skin == Skin::Night { 2 } else { 1 };
            for grid in BodyGrid::ALL {
                for (motion, times) in [
                    (
                        Motion::Calm,
                        &[0, 5199, 5200, 5439, 5440, 13200, 21200, 21440][..],
                    ),
                    (
                        Motion::Full,
                        &[
                            2010, 4400, 4560, 8000, 8560, 8970, 9470, 24970, 40970, 41470,
                        ][..],
                    ),
                ] {
                    let mut body = LiveBody::default();
                    let mut request = Request::new(skin, Pose::Idle);
                    request.motion = motion;
                    for &ms in times {
                        request.elapsed_ms = ms * scale;
                        let expected = sample_grid(request, None, grid, true).unwrap();
                        let old = body.frame();
                        let changed = old.is_none_or(|f| f.cells != expected.cells);
                        let storage = |f: &Frame| (f.cells.as_ptr(), f.accessible_label.as_ptr());
                        let previous = old.map(storage);
                        let revision = body.glyph_revision();
                        assert_eq!(body.update_grid(request, None, grid, true), changed);
                        let frame = body.frame().unwrap();
                        assert_eq!(frame, &expected, "{skin:?} {grid:?} {motion:?} at {ms}");
                        assert_eq!(body.glyph_revision(), revision + u64::from(changed));
                        if let Some(previous) = previous {
                            assert_eq!(storage(frame), previous);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn idle_eyes_follow_the_current_frame_across_resizes_and_clock_changes() {
        let mut body = LiveBody::default();
        for grid in BodyGrid::ALL {
            for skin in Skin::ALL {
                let mut request = Request::new(skin, Pose::Idle);
                let scale = if skin == Skin::Night { 2 } else { 1 };
                for (motion, local, times) in [
                    (Motion::Calm, true, &[5200, 5440, 13200][..]),
                    (Motion::Calm, false, &[13200, 13440, 14000][..]),
                    (
                        Motion::Full,
                        false,
                        &[
                            0, 1800, 2010, 4400, 12000, 12210, 13360, 13600, 13840, 15850,
                        ][..],
                    ),
                ] {
                    request.motion = motion;
                    for &ms in times {
                        request.elapsed_ms = ms * scale;
                        body.update_grid(request, None, grid, local);
                        assert_eq!(
                            body.frame(),
                            sample_grid(request, None, grid, local).as_ref()
                        );
                    }
                }
            }
        }
    }
}
