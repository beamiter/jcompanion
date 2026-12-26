//! Window-local motion for the *existing* resident. Only the stationary play
//! area is a geometry offer. Pointer samples never enter the transport.
use crate::{atlas::Motion, Rect};
use std::time::{Duration, Instant};

const GAP: f64 = 14.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Right,
    Left,
    Below,
    Above,
}

impl Side {
    // Each clearance is the largest pointer gap possible on that side after
    // fitting the whole body. Prefer horizontal space, but avoid flipping back
    // at the same boundary. In a tight box prefer the largest remaining gap.
    fn choose(previous: Option<Self>, room: [(Self, f64); 4]) -> Option<Self> {
        let current = room
            .iter()
            .find_map(|&(side, space)| (Some(side) == previous).then_some(space))
            .unwrap_or_default();
        if current >= GAP {
            return room.into_iter().find_map(|(side, space)| {
                (Some(side) == previous || space >= GAP + 24.).then_some(side)
            });
        }
        let mut best = None;
        let mut largest = 0.;
        for (side, space) in room {
            if space > largest {
                best = Some(side);
                largest = space;
            }
            if space >= GAP {
                break;
            }
        }
        // Apply the same tolerance across the preferred-gap threshold.
        // A nudge from 13.9 to 14.1 must not move the body an entire width.
        if current > 0. && largest - current < 4. {
            previous
        } else {
            best
        }
    }
}

#[derive(Debug)]
struct Frame {
    // Interpolate from the fractional position before rounding and bounce.
    position: (f64, f64),
    at: Instant,
    area: Rect,
    motion: Motion,
    side: Side,
    painted: Rect,
}

#[derive(Default, Debug)]
pub struct MouseFollow {
    enabled: bool,
    pointer: Option<(f64, f64)>,
    last: Option<Frame>,
    stride: f64,
    deadline: Option<Instant>,
}

impl MouseFollow {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        *self = Self {
            enabled,
            ..Self::default()
        };
    }

    /// Observe motion without grabbing the pointer or requesting input focus.
    pub fn observe(&mut self, pointer: Option<(f64, f64)>) -> bool {
        let pointer = pointer.filter(|(x, y)| self.enabled && x.is_finite() && y.is_finite());
        let changed = self.pointer != pointer;
        self.pointer = pointer;
        if pointer.is_none() {
            self.park();
        }
        changed
    }

    pub fn pointer(&self) -> Option<(f64, f64)> {
        self.pointer
    }

    /// Check before offering a play area, even if residence is still pending.
    pub fn inside(&self, area: Rect) -> bool {
        area.valid()
            && self.pointer.is_some_and(|(x, y)| {
                x >= area.x && x < area.x + area.width && y >= area.y && y < area.y + area.height
            })
    }

    pub fn park(&mut self) {
        self.last = None;
        self.deadline = None;
        self.stride = 0.;
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Paint a compact, pointer-transparent body only after normal host admission.
    /// Coordinates are logical pixels. Return None if no settled position
    /// leaves a gap between the pointer and the body inside the play area.
    pub fn step(
        &mut self,
        now: Instant,
        area: Rect,
        (width, height): (f64, f64),
        motion: Motion,
    ) -> Option<Rect> {
        let (min_x, min_y) = (area.x.ceil(), area.y.ceil());
        let max_x = (area.x + area.width - width).floor();
        let max_y = (area.y + area.height - height).floor();
        if !self.inside(area) || !(width > 0. && height > 0. && min_x <= max_x && min_y <= max_y) {
            self.park();
            return None;
        }
        let (px, py) = self.pointer?;
        let previous = self.last.as_ref().map(|frame| frame.side);
        let Some(side) = Side::choose(
            previous,
            [
                (Side::Right, max_x - px),
                (Side::Left, px - width - min_x),
                (Side::Below, max_y - py),
                (Side::Above, py - height - min_y),
            ],
        ) else {
            // Any position would sit on the pointer. Keep observing in case
            // it moves or a resize makes space, without requesting a wake.
            self.park();
            return None;
        };
        // An unrelated paint or a burst of motion events must not restart
        // the frame clock. The next wake samples the most recent pointer.
        if let Some(frame) = &self.last {
            if self.deadline.is_some_and(|due| now < due)
                && frame.area == area
                && frame.motion == motion
                && (frame.painted.width, frame.painted.height) == (width, height)
            {
                return Some(frame.painted);
            }
        }
        let target_x = match side {
            Side::Right => (px + GAP).ceil(),
            Side::Left => (px - GAP - width).floor(),
            Side::Below | Side::Above => px - width * 0.5,
        }
        .clamp(min_x, max_x);
        let target_y = match side {
            Side::Right | Side::Left => py - height * 0.45,
            Side::Below => (py + GAP).ceil(),
            Side::Above => (py - GAP - height).floor(),
        }
        .clamp(min_y, max_y);
        let mut x = target_x;
        let mut y = target_y;
        let mut lift = 0.;
        let settled = self.deadline.take().is_none();
        if let Some(frame) = &self.last {
            let (old_x, old_y) = frame.position;
            let dt = now.saturating_duration_since(frame.at).as_secs_f64();
            // The first event after a rest starts a fresh chase. Time spent
            // waiting for the user doesn't count as time spent travelling.
            let dt = if settled { dt.min(0.016) } else { dt };
            // Direct positioning for Static/reduced motion. Skip missed beats
            // after suspension instead of replaying the pointer's path.
            if motion != Motion::Static && dt < 0.5 {
                let lag = if motion == Motion::Full { 0.085 } else { 0.125 };
                let remaining = (-dt / lag).exp();
                let dx = (old_x - target_x) * remaining;
                let dy = (old_y - target_y) * remaining;
                let distance = dx.hypot(dy);
                if distance > 0.6 {
                    x = (target_x + dx).clamp(min_x, max_x);
                    y = (target_y + dy).clamp(min_y, max_y);
                    let full = motion == Motion::Full;
                    if full {
                        self.stride = (self.stride + (x - old_x).hypot(y - old_y)) % 52.;
                        lift = 3.
                            * (self.stride * std::f64::consts::PI / 52.).sin()
                            * (distance / 16.).min(1.);
                    }
                    self.deadline = Some(now + Duration::from_millis(if full { 16 } else { 32 }));
                }
            }
        }
        let painted = Rect {
            x: x.round(),
            y: (y - lift).round().max(min_y),
            width,
            height,
        };
        self.last = Some(Frame {
            position: (x, y),
            at: now,
            area,
            motion,
            side,
            painted,
        });
        Some(painted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 10.5,
        y: 20.,
        width: 600.,
        height: 350.,
    };
    const SIZE: (f64, f64) = (88., 62.);

    #[test]
    fn opt_in_chase_settles_and_stops_waking() {
        let mut walk = MouseFollow::default();
        let now = Instant::now();
        assert!(!walk.observe(Some((100., 90.))));
        assert!(!walk.inside(AREA));
        walk.set_enabled(true);
        assert!(walk.observe(Some((100., 90.))));
        let start = walk.step(now, AREA, SIZE, Motion::Full).unwrap();
        assert!(start.x > 100.);
        walk.observe(Some((400., 290.)));
        let mut t = now + Duration::from_millis(16);
        let mut r = walk.step(t, AREA, SIZE, Motion::Full).unwrap();
        assert!(r.x > start.x && r.x < 400. && r.y > start.y);
        while let Some(next) = walk.deadline() {
            assert!(next > t && next < now + Duration::from_secs(1));
            t = next;
            let last = r;
            r = walk.step(t, AREA, SIZE, Motion::Full).unwrap();
            assert!(r.x >= last.x && AREA.contains(r));
        }
        assert_eq!(r.x, 414.);
        walk.observe(Some((120., 70.)));
        let restart = walk
            .step(now + Duration::from_secs(10), AREA, SIZE, Motion::Full)
            .unwrap();
        assert!(restart.x < r.x && restart.x > 134.);
        walk.set_enabled(false);
        assert!(walk.step(t, AREA, SIZE, Motion::Full).is_none());
        assert!(walk.pointer().is_none());
    }

    #[test]
    fn edges_resize_departure_and_reduced_motion() {
        let mut walk = MouseFollow::default();
        walk.set_enabled(true);
        let now = Instant::now();
        walk.observe(Some((610., 369.)));
        let edge = walk.step(now, AREA, SIZE, Motion::Full).unwrap();
        assert!(AREA.contains(edge) && edge.x + edge.width < 610.);
        walk.observe(Some((12., 20.)));
        let small = Rect {
            width: 100.,
            height: 64.,
            ..AREA
        };
        assert!(small.contains(walk.step(now, small, SIZE, Motion::Calm).unwrap()));
        assert!(walk.deadline().is_some());
        assert_eq!(walk.step(now, AREA, SIZE, Motion::Static).unwrap().x, 26.);
        assert!(walk.deadline().is_none());
        assert!(walk.step(now, AREA, (999., 62.), Motion::Full).is_none());
        for p in [Some((9., 20.)), Some((f64::NAN, 40.)), None] {
            walk.observe(p);
            assert!(walk.step(now, AREA, SIZE, Motion::Full).is_none());
            assert!(walk.deadline().is_none());
        }
    }

    #[test]
    fn narrow_pane_uses_vertical_space_and_keeps_the_side_near_a_boundary() {
        let mut walk = MouseFollow::default();
        walk.set_enabled(true);
        let now = Instant::now();
        let area = Rect {
            width: 100.,
            ..AREA
        };
        for (py, below) in [(100.2, true), (300., false), (293., false), (260., true)] {
            walk.observe(Some((60., py)));
            let r = walk.step(now, area, SIZE, Motion::Static).unwrap();
            assert!(area.contains(r));
            if below {
                assert!(r.y >= py + 14.);
            } else {
                assert!(r.y + r.height <= py - 14.);
            }
            assert!(walk.deadline().is_none());
        }
    }

    #[test]
    fn cramped_pane_uses_available_gap_or_parks_until_clear() {
        let mut walk = MouseFollow::default();
        walk.set_enabled(true);
        let now = Instant::now();
        let area = Rect {
            width: 100.,
            height: 64.,
            ..AREA
        };
        for (px, left) in [(106., true), (17., false)] {
            walk.observe(Some((px, 40.)));
            let r = walk.step(now, area, SIZE, Motion::Static).unwrap();
            assert!(area.contains(r));
            assert!(if left { r.x + r.width < px } else { r.x > px });
        }
        walk.observe(Some((60., 40.)));
        assert!(walk.step(now, area, SIZE, Motion::Full).is_none());
        assert!(walk.deadline().is_none());
        // A resize can make room without a new pointer event.
        assert!(walk.step(now, AREA, SIZE, Motion::Full).unwrap().x > 60.);
        assert!(walk.deadline().is_none());
    }

    #[test]
    fn unrelated_paints_do_not_move_a_chase_or_postpone_its_wake() {
        let now = Instant::now();
        for (motion, period) in [(Motion::Full, 16), (Motion::Calm, 32)] {
            let mut walk = MouseFollow::default();
            walk.set_enabled(true);
            walk.observe(Some((80., 90.)));
            walk.step(now, AREA, SIZE, motion).unwrap();
            walk.observe(Some((400., 200.)));
            let t = now + Duration::from_millis(16);
            let chasing = walk.step(t, AREA, SIZE, motion).unwrap();
            let due = t + Duration::from_millis(period);
            for delta in 1..period {
                let frame = walk.step(t + Duration::from_millis(delta), AREA, SIZE, motion);
                assert_eq!(frame, Some(chasing));
                assert_eq!(walk.deadline(), Some(due));
            }
            let next = walk.step(due, AREA, SIZE, motion).unwrap();
            assert!(next.x > chasing.x);
            assert_eq!(walk.step(due, AREA, SIZE, Motion::Static).unwrap().x, 414.);
            assert!(walk.deadline().is_none());
        }
    }

    #[test]
    fn bursts_follow_the_latest_pointer_but_resize_and_departure_apply_immediately() {
        let mut walk = MouseFollow::default();
        walk.set_enabled(true);
        let now = Instant::now();
        walk.observe(Some((80., 90.)));
        walk.step(now, AREA, SIZE, Motion::Full).unwrap();
        walk.observe(Some((400., 200.)));
        let t = now + Duration::from_millis(16);
        let chasing = walk.step(t, AREA, SIZE, Motion::Full).unwrap();
        let due = walk.deadline().unwrap();
        for (ms, x) in [(2, 450.), (3, 25.)] {
            walk.observe(Some((x, 200.)));
            let painted = walk.step(t + Duration::from_millis(ms), AREA, SIZE, Motion::Full);
            assert_eq!(painted, Some(chasing));
            assert_eq!(walk.deadline(), Some(due));
        }
        assert!(walk.step(due, AREA, SIZE, Motion::Full).unwrap().x < chasing.x);
        let resized = Rect {
            width: 105.,
            ..AREA
        };
        assert!(resized.contains(walk.step(due, resized, SIZE, Motion::Full).unwrap()));
        let mini = walk.step(due, resized, (40., 22.), Motion::Full).unwrap();
        assert_eq!((mini.width, mini.height), (40., 22.));
        walk.observe(None);
        assert!(walk.step(due, resized, (40., 22.), Motion::Full).is_none());
        assert!(walk.deadline().is_none());
    }

    #[test]
    fn tight_gaps_ignore_subpixel_jitter_on_either_side() {
        let mut walk = MouseFollow::default();
        walk.set_enabled(true);
        let now = Instant::now();
        let area = Rect {
            x: 0.,
            width: 200.,
            height: 64.,
            ..AREA
        };
        for (px, right) in [(90., true), (100.2, true), (105., false), (99.8, false)] {
            walk.observe(Some((px, 40.)));
            let r = walk.step(now, area, SIZE, Motion::Static).unwrap();
            assert!(if right { r.x > px } else { r.x + r.width < px });
        }
    }

    #[test]
    fn crossing_the_preferred_gap_by_a_fraction_does_not_flip_the_body() {
        let mut walk = MouseFollow::default();
        walk.set_enabled(true);
        let now = Instant::now();
        let area = Rect {
            x: 0.,
            y: 0.,
            width: 204.,
            height: 64.,
        };
        for (px, expected_x) in [
            (101.9, 116.),
            (102.1, 116.),
            (101.9, 116.),
            (107., 5.),
            (101.9, 0.),
            (102.1, 0.),
        ] {
            walk.observe(Some((px, 32.)));
            let r = walk.step(now, area, SIZE, Motion::Static).unwrap();
            assert_eq!(r.x, expected_x, "pointer at {px}");
        }
    }
}
