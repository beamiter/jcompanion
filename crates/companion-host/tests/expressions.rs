use companion_core::behavior::{Facts, Motion as SchedulerMotion, Scheduler};
use companion_host::{
    atlas::{self, Layer, Mood, Motion, Pose, Request, Skin},
    expressions::{sample_live, Expression, Performance, COLS, ROWS},
};
use std::time::Duration;

#[test]
fn full_idle_plays_through_and_keeps_a_stable_identity() {
    for skin in Skin::ALL {
        let mut scheduler = Scheduler::new(7);
        let mut r = Request::new(skin, Pose::Idle);
        r.motion = Motion::Full;
        let first = atlas::sample(r).unwrap();
        let mut states = std::collections::HashMap::new();
        let mut rest = 0;
        let end = if skin == Skin::Night { 32_000 } else { 16_000 };
        while r.elapsed_ms < end {
            let pose = scheduler
                .tick(r.elapsed_ms, &Facts::default(), SchedulerMotion::Full)
                .unwrap();
            assert_eq!(pose.as_str(), r.pose.key());
            let frame = sample_live(r).unwrap();
            assert_eq!(frame.accessible_label, first.accessible_label);
            assert_eq!((frame.width, frame.height), (atlas::WIDTH, atlas::HEIGHT));
            assert!(!frame
                .cells
                .iter()
                .any(|c| c.layer == Layer::Effect && matches!(c.glyph, '<' | '>')));
            let delay = frame.next_frame_in_ms.unwrap();
            assert!(delay > 0);
            if frame.cells == first.cells {
                rest += delay;
            }
            let mut late = r;
            late.elapsed_ms += delay - 1;
            let held = sample_live(late).unwrap();
            assert_eq!(held.cells, frame.cells);
            assert_eq!(held.next_frame_in_ms, Some(1));
            if let Some(previous) = states.insert(frame.frame_index, frame.cells.clone()) {
                assert_eq!(previous, frame.cells);
            }
            r.elapsed_ms += delay;
        }
        assert_eq!(r.elapsed_ms, end);
        assert_eq!(sample_live(r).unwrap().cells, first.cells);
        assert!(rest * 100 >= end * 85);
        assert_eq!(states.len(), 7);
        for (i, cells) in &states {
            assert!(states.iter().all(|(j, other)| i == j || cells != other));
        }
        r.elapsed_ms = u64::MAX;
        let last = sample_live(r).unwrap();
        r.elapsed_ms %= end;
        assert_eq!(sample_live(r).unwrap(), last);
    }
}

#[test]
fn real_actions_and_accessibility_take_precedence() {
    for skin in Skin::ALL {
        for pose in Pose::ALL {
            for motion in [Motion::Full, Motion::Calm, Motion::Static] {
                let mut r = Request::new(skin, pose);
                r.motion = motion;
                r.elapsed_ms = 8_200;
                r.visible = false;
                assert!(sample_live(r).is_none());
                r.visible = true;
                r.reduced_motion = true;
                assert_eq!(sample_live(r), atlas::sample(r));
                assert!(sample_live(r).unwrap().next_frame_in_ms.is_none());
                r.reduced_motion = false;
                if pose != Pose::Idle || motion == Motion::Static {
                    assert_eq!(sample_live(r), atlas::sample(r));
                } else if motion == Motion::Calm {
                    let frame = sample_live(r).unwrap();
                    assert_eq!(frame.cells, atlas::sample(r).unwrap().cells);
                    assert_eq!(frame.next_frame_in_ms.is_some(), skin == Skin::Stardust);
                }
                r.mood = Mood::Tense;
                assert_eq!(sample_live(r), atlas::sample(r));
            }
        }
    }
}

#[test]
fn color_runs_preserve_every_ascii_cell_and_high_contrast() {
    for expression in Expression::ALL {
        for skin in Skin::ALL {
            for contrast in [false, true] {
                let show = Performance::new(expression, skin, Motion::Full, contrast);
                let frame = show.sample(Duration::from_millis(800)).unwrap();
                let mut colors = std::collections::HashSet::new();
                let lines: Vec<String> = frame
                    .rows()
                    .map(|runs| {
                        let mut previous = None;
                        runs.map(|(text, color)| {
                            assert!(!text.is_empty());
                            assert_ne!(previous, Some(color));
                            previous = Some(color);
                            if !text.trim().is_empty() {
                                colors.insert(color);
                            }
                            text
                        })
                        .collect()
                    })
                    .collect();
                assert_eq!(lines.len(), ROWS);
                assert!(lines.iter().all(|l| l.len() == COLS));
                assert_eq!(lines.join("\n"), frame.art);
                if contrast {
                    assert_eq!(frame.background, [0; 3]);
                    assert_eq!(colors, [[255; 3]].into_iter().collect());
                } else {
                    assert!(colors.contains(&frame.foreground));
                    assert!(colors.len() >= 3, "{expression:?} {skin:?}");
                }
            }
        }
    }
}

#[test]
fn deadlines_skip_missed_frames_and_close_exactly() {
    for motion in [Motion::Full, Motion::Calm, Motion::Static] {
        for expression in Expression::ALL {
            let show = Performance::new(expression, Skin::Fox, motion, false);
            let mut at = Duration::ZERO;
            let mut count = 0;
            while let Some(delay) = show.next_wake(at) {
                assert!(delay > Duration::ZERO);
                let last = at + delay - Duration::from_nanos(1);
                assert_eq!(show.next_wake(last), Some(Duration::from_nanos(1)));
                assert_eq!(show.sample(at).unwrap().art, show.sample(last).unwrap().art);
                at += delay;
                count += 1;
            }
            assert_eq!(at, show.duration());
            assert_eq!(show.next_wake(Duration::MAX), None);
            if motion == Motion::Static {
                assert_eq!(count, 1);
            } else if expression == Expression::Quiet {
                assert_eq!(count, 8);
            } else if expression == Expression::Sleepy {
                assert_eq!(count, 10);
            }
        }
    }
}

#[test]
fn schedules_skip_duplicate_pixels_for_every_skin() {
    for skin in Skin::ALL {
        for expression in Expression::ALL {
            for motion in [Motion::Calm, Motion::Full] {
                let show = Performance::new(expression, skin, motion, false);
                let step = show.frame_interval().unwrap();
                let mut at = Duration::ZERO;
                let mut previous = None;
                while let Some(delay) = show.next_wake(at) {
                    let art = show.sample(at).unwrap().art;
                    assert_ne!(
                        Some(&art),
                        previous.as_ref(),
                        "{skin:?} {expression:?} {motion:?} {at:?}"
                    );
                    let mut held = at + step;
                    while held < at + delay {
                        assert_eq!(art, show.sample(held).unwrap().art);
                        assert_eq!(held + show.next_wake(held).unwrap(), at + delay);
                        held += step;
                    }
                    at += delay;
                    previous = Some(art);
                }
            }
        }
    }
}

#[test]
fn terminal_redraws_reuse_the_held_frame_without_sliding_its_deadline() {
    let mut body = companion_host::expressions::LiveBody::default();
    let mut request = Request::new(Skin::Cat, Pose::Idle);
    request.motion = Motion::Full;
    assert!(body.update(request));
    let cells = body.frame().unwrap().cells.as_ptr();
    for t in 1..1800 {
        request.elapsed_ms = t;
        assert!(!body.update(request));
        let f = body.frame().unwrap();
        assert_eq!(f.cells.as_ptr(), cells);
        assert_eq!(f.next_frame_in_ms, Some(1800 - t));
    }
    request.elapsed_ms = 1800;
    assert!(body.update(request));
    for t in [8000, 0, 4400, u64::MAX] {
        request.elapsed_ms = t;
        body.update(request);
        assert_eq!(body.frame(), sample_live(request).as_ref());
    }
    request.skin = Skin::Stardust;
    assert!(body.update(request));
    request.reduced_motion = true;
    body.update(request);
    assert_eq!(body.frame(), sample_live(request).as_ref());
    request.pose = Pose::GuardFailure;
    assert!(body.update(request));
    request.visible = false;
    assert!(body.update(request));
    assert!(!body.update(request));
    assert!(body.frame().is_none());
    request.visible = true;
    assert!(body.update(request));
    body.clear();
    assert!(body.frame().is_none());
}

#[test]
fn adaptive_playback_has_no_missing_or_repeated_beats() {
    use companion_host::expressions::Playback;
    use std::sync::Arc;
    for skin in Skin::ALL {
        for expression in Expression::ALL {
            for motion in [Motion::Full, Motion::Calm, Motion::Static] {
                let show = Playback::new(expression, skin, motion, false);
                let original = Performance::new(expression, skin, motion, false);
                let mut at = Duration::ZERO;
                let mut previous = None;
                while let Some(delay) = show.next_wake(at) {
                    let wide = show.frame_for(at, 800., 480.).unwrap();
                    assert_eq!(wide.art, original.sample(at).unwrap().art);
                    assert_eq!((wide.cols(), wide.height()), (72, 27));
                    let small = show.frame_for(at, 360., 245.).unwrap();
                    assert_eq!((small.cols(), small.height()), (44, 20));
                    assert_eq!(small.background, show.background());
                    assert_eq!(small.art.lines().count(), small.height());
                    assert!(small
                        .art
                        .lines()
                        .all(|s| s.len() == small.cols() && s.is_ascii()));
                    let text: Vec<_> = small
                        .rows()
                        .map(|runs| runs.map(|(s, _)| s).collect::<String>())
                        .collect();
                    assert_eq!(text.join("\n"), small.art);
                    let held = show
                        .frame_for(at + delay - Duration::from_nanos(1), 310., 215.)
                        .unwrap();
                    assert!(Arc::ptr_eq(&small, &held));
                    assert_ne!(
                        Some(&small.art),
                        previous.as_ref(),
                        "{expression:?} {motion:?} {skin:?} {at:?}"
                    );
                    previous = Some(small.art.clone());
                    at += delay;
                }
                assert_eq!(at, original.duration());
                assert!(show.frame_for(at, 320., 200.).is_none());
                assert!(show.frame_for(Duration::MAX, 800., 480.).is_none());
            }
        }
    }
}

#[test]
fn reduced_motion_keeps_the_last_pose_and_exact_close_deadline() {
    use companion_host::expressions::Playback;
    use std::sync::Arc;
    for expression in Expression::ALL {
        let at = Duration::from_millis(1240);
        let play = Playback::new(expression, Skin::Cat, Motion::Full, true);
        let first = play.frame_for(at, 800., 480.).unwrap();
        assert!(play.restrict_motion(Motion::Static));
        assert!(!play.restrict_motion(Motion::Full));
        assert!(!play.restrict_motion(Motion::Calm));
        assert_eq!(play.next_wake(at), Some(play.duration() - at));
        assert_eq!(play.next_wake(play.duration()), None);
        let late = play.duration() - Duration::from_millis(1);
        assert!(Arc::ptr_eq(
            &first,
            &play.frame_for(late, 720., 490.).unwrap()
        ));
        let small = play.frame_for(late, 0., 0.).unwrap();
        assert!(small.rows().flatten().all(|(_, rgb)| rgb == [255; 3]));
        assert_eq!(play.frame_for(late, 720., 490.).unwrap().art, first.art);
        let play = Playback::new(expression, Skin::Fox, Motion::Full, false);
        let calm = Performance::new(expression, Skin::Fox, Motion::Calm, false);
        assert!(play.restrict_motion(Motion::Calm));
        assert!(!play.restrict_motion(Motion::Full));
        assert_eq!(play.next_wake(at), calm.next_wake(at));
        assert_eq!(
            play.frame_for(at, 700., 500.).unwrap().art,
            calm.sample(at).unwrap().art
        );
        let play = Playback::new(expression, Skin::Cat, Motion::Full, false);
        assert!(play.restrict_motion(Motion::Static));
        assert_eq!(play.next_wake(Duration::ZERO), Some(play.duration()));
    }
}

#[test]
fn two_preference_changes_before_a_redraw_freeze_the_last_visible_pose() {
    use companion_host::expressions::Playback;
    use std::sync::Arc;
    let stage = Playback::new(Expression::Happy, Skin::Fox, Motion::Full, false);
    let at = Duration::from_millis(1780);
    let visible = stage.frame_for(at, 900., 540.).unwrap();
    assert!(stage.restrict_motion(Motion::Calm));
    assert!(stage.restrict_motion(Motion::Static));
    assert!(Arc::ptr_eq(
        &visible,
        &stage.frame_for(Duration::from_secs(3), 900., 540.).unwrap()
    ));
    let expected = Playback::new(Expression::Happy, Skin::Fox, Motion::Full, false)
        .frame_for(at, 320., 240.)
        .unwrap();
    assert_eq!(
        stage
            .frame_for(Duration::from_secs(4), 320., 240.)
            .unwrap()
            .art,
        expected.art
    );
}

#[test]
fn resident_hints_hold_one_body_with_stable_labels_in_all_motion_modes() {
    use companion_host::{
        expressions::{sample_resident, work_label, LiveBody},
        TaskStatus::*,
    };
    for skin in Skin::ALL {
        for motion in [Motion::Full, Motion::Calm, Motion::Static] {
            for reduced in [true, false] {
                let mut body = LiveBody::default();
                for (status, pose, marker) in [
                    (Running, Pose::LookAt, "[RUN "),
                    (NeedsReview, Pose::LookAt, "[REVIEW?]"),
                    (Failed, Pose::GuardFailure, "[FAIL !]"),
                    (Succeeded, Pose::CelebrateBriefly, "[OK +]"),
                ] {
                    let mut r = Request::new(skin, pose);
                    r.motion = motion;
                    r.reduced_motion = reduced;
                    assert!(body.update_resident(r, Some(status)));
                    let initial = body.frame().unwrap().clone();
                    assert!(initial.lines()[1].contains(marker));
                    assert!(initial.accessible_label.contains(work_label(status)));
                    assert_eq!(
                        (initial.width, initial.height),
                        (atlas::WIDTH, atlas::HEIGHT)
                    );
                    if motion == Motion::Static || reduced || status == NeedsReview {
                        assert!(initial.next_frame_in_ms.is_none());
                    }
                    for elapsed in [1, 1199, 1200, 2400, 3600, u64::MAX] {
                        r.elapsed_ms = elapsed;
                        body.update_resident(r, Some(status));
                        let frame = body.frame().unwrap();
                        assert_eq!(Some(frame), sample_resident(r, Some(status)).as_ref());
                        assert_eq!(frame.accessible_label, initial.accessible_label);
                        assert!(frame.lines()[1].contains(marker));
                        assert!(frame.cells.iter().all(|c| (' '..='~').contains(&c.glyph)));
                        if status == Running && (reduced || motion != Motion::Full) {
                            assert_eq!(frame.cells, initial.cells);
                            assert_eq!(frame.next_frame_in_ms, None);
                        }
                    }
                    r.visible = false;
                    assert!(sample_resident(r, Some(status)).is_none());
                }
            }
        }
    }
}

#[test]
fn generic_gestures_never_invent_task_receipts() {
    use companion_host::{
        expressions::{sample_resident, work_label},
        TaskStatus::*,
    };
    for pose in Pose::ALL {
        for status in [Running, NeedsReview, Succeeded, Failed, Unknown] {
            if status.matches_pose(pose.key()) {
                continue;
            }
            let request = Request::new(Skin::Fox, pose);
            let plain = sample_resident(request, None).unwrap();
            assert_eq!(sample_resident(request, Some(status)).unwrap(), plain);
            assert_eq!(plain.cells, atlas::sample(request).unwrap().cells);
            assert!(!plain.accessible_label.contains(work_label(status)));
            if matches!(pose, Pose::CelebrateBriefly | Pose::GuardFailure) {
                assert!(!plain.accessible_label.contains("成功"));
                assert!(!plain.accessible_label.contains("失败"));
            }
        }
    }
}

#[test]
fn scheduler_tracks_the_reason_even_when_the_same_pose_can_mean_a_gesture() {
    use companion_core::behavior::{Directed, PlayAction, Pose as Action, Work};
    let mut scheduler = Scheduler::new(7);
    let mut facts = Facts {
        work: Work::Running,
        ..Default::default()
    };
    let motion = SchedulerMotion::Full;
    assert_eq!(
        scheduler.tick_with_work(0, &facts, motion),
        (Some(Action::LookAt), Some(Work::Running))
    );
    scheduler.direct(Directed {
        pose: Action::LookAt,
        until: 2_000,
        end_on_input: false,
        end_on_work_change: true,
    });
    assert_eq!(
        scheduler.tick_with_work(120, &facts, motion),
        (Some(Action::LookAt), None)
    );
    facts.work = Work::NeedsReview;
    assert_eq!(
        scheduler.tick_with_work(240, &facts, motion),
        (Some(Action::LookAt), Some(Work::NeedsReview))
    );
    facts.work = Work::Succeeded;
    scheduler.play_action(PlayAction::Cheer, 300);
    assert_eq!(
        scheduler.tick_with_work(500, &facts, motion),
        (Some(Action::CelebrateBriefly), None)
    );
    facts.input = true;
    assert_eq!(
        scheduler.tick_with_work(600, &facts, motion),
        (Some(Action::Retreat), None)
    );
    facts.hidden = true;
    assert_eq!(scheduler.tick_with_work(700, &facts, motion), (None, None));
}

#[test]
fn compact_grid_preserves_one_face_the_work_binding_and_all_accessibility_modes() {
    use companion_host::{
        expressions::{sample_compact, sample_resident, COMPACT_COLS, COMPACT_ROWS},
        TaskStatus::*,
    };
    let mut resting = std::collections::HashSet::new();
    for skin in Skin::ALL {
        resting.insert(
            sample_compact(Request::new(skin, Pose::Idle), None)
                .unwrap()
                .lines(),
        );
        for pose in Pose::ALL {
            for motion in [Motion::Full, Motion::Calm, Motion::Static] {
                for work in [
                    None,
                    Some(Running),
                    Some(NeedsReview),
                    Some(Failed),
                    Some(Succeeded),
                    Some(Unknown),
                ] {
                    let mut request = Request::new(skin, pose);
                    request.motion = motion;
                    request.visible = false;
                    assert!(sample_compact(request, work).is_none());
                    request.visible = true;
                    let first = sample_compact(request, work).unwrap();
                    assert_eq!(
                        first.accessible_label,
                        sample_resident(request, work).unwrap().accessible_label
                    );
                    for _ in 0..16 {
                        let frame = sample_compact(request, work).unwrap();
                        assert_eq!((frame.width, frame.height), (COMPACT_COLS, COMPACT_ROWS));
                        assert_eq!(frame.cells.len(), 16 * 6);
                        assert!(frame.cells.iter().all(|c| (' '..='~').contains(&c.glyph)));
                        assert_eq!(
                            frame
                                .cells
                                .iter()
                                .filter(|c| c.layer == Layer::Face)
                                .count(),
                            5,
                            "{skin:?}/{pose:?}"
                        );
                        assert_eq!(frame.accessible_label, first.accessible_label);
                        let marker = frame.lines()[0].contains('[');
                        assert_eq!(marker, work.is_some_and(|s| s.matches_pose(pose.key())));
                        if motion == Motion::Static {
                            assert!(frame.next_frame_in_ms.is_none());
                        }
                        let Some(ms) = frame.next_frame_in_ms else {
                            break;
                        };
                        assert!(ms > 0);
                        request.elapsed_ms += ms - 1;
                        let held = sample_compact(request, work).unwrap();
                        assert_eq!(held.cells, frame.cells);
                        assert_eq!(held.next_frame_in_ms, Some(1));
                        request.elapsed_ms += 1;
                    }
                    request.elapsed_ms = u64::MAX;
                    request.reduced_motion = true;
                    let still = sample_compact(request, work).unwrap();
                    assert!(still.next_frame_in_ms.is_none());
                    request.elapsed_ms = 0;
                    assert_eq!(still, sample_compact(request, work).unwrap());
                }
            }
        }
    }
    assert_eq!(resting.len(), Skin::ALL.len());
}

#[test]
fn resizing_the_live_body_changes_only_the_grid_without_replaying_a_pose() {
    use companion_host::expressions::{sample_compact, sample_resident, LiveBody};
    let mut body = LiveBody::default();
    for skin in Skin::ALL {
        let mut r = Request::new(skin, Pose::Idle);
        r.motion = Motion::Full;
        let scale = if skin == Skin::Night { 2 } else { 1 };
        for t in [1800, 4400, 8230, 9200, 13400, 13640, 14000] {
            r.elapsed_ms = t * scale;
            body.update_resident(r, None);
            let original = body.frame().unwrap().clone();
            assert!(body.update_compact(r, None));
            assert_eq!(body.frame(), sample_compact(r, None).as_ref());
            assert_eq!(
                body.frame().unwrap().next_frame_in_ms,
                original.next_frame_in_ms
            );
            assert!(!body.update_compact(r, None));
            assert!(body.update_resident(r, None));
            assert_eq!(body.frame(), sample_resident(r, None).as_ref());
            assert_eq!(body.frame(), Some(&original));
        }
    }
}

#[test]
fn compact_animation_only_schedules_visible_changes() {
    use companion_host::expressions::sample_compact;
    for skin in Skin::ALL {
        for pose in Pose::ALL {
            for motion in [Motion::Full, Motion::Calm] {
                let mut request = Request::new(skin, pose);
                request.motion = motion;
                let mut frame = sample_compact(request, None).unwrap();
                for _ in 0..15 {
                    let Some(delay) = frame.next_frame_in_ms else {
                        request.elapsed_ms = u64::MAX;
                        assert_eq!(frame.cells, sample_compact(request, None).unwrap().cells);
                        break;
                    };
                    request.elapsed_ms += delay;
                    let next = sample_compact(request, None).unwrap();
                    assert!(
                        next.cells != frame.cells,
                        "unchanged {skin:?}/{pose:?}/{motion:?} at {}",
                        request.elapsed_ms
                    );
                    frame = next;
                }
            }
        }
    }
}

#[test]
fn calm_label_change_preserves_shaping_and_only_the_eye_changes_wake() {
    use companion_host::expressions::LiveBody;
    for compact in [false, true] {
        let mut body = LiveBody::default();
        let update = if compact {
            LiveBody::update_compact
        } else {
            LiveBody::update_resident
        };
        let mut r = Request::new(Skin::Cat, Pose::Idle);
        r.motion = Motion::Calm;
        assert!(update(&mut body, r, None));
        let start = body.glyph_revision();
        let label = body.frame().unwrap().accessible_label.clone();
        r.pose = Pose::Blink;
        assert!(update(&mut body, r, None));
        assert_ne!(body.frame().unwrap().accessible_label, label);
        assert_eq!(body.glyph_revision(), start);
        assert_eq!(body.frame().unwrap().next_frame_in_ms, Some(300));
        r.elapsed_ms = 300;
        assert!(update(&mut body, r, None));
        assert_eq!(body.glyph_revision(), start + 1);
        assert_eq!(body.frame().unwrap().next_frame_in_ms, Some(240));
        r.elapsed_ms = 540;
        assert!(update(&mut body, r, None));
        assert_eq!(body.glyph_revision(), start + 2);
        assert_eq!(body.frame().unwrap().next_frame_in_ms, None);
        r.elapsed_ms = 800;
        assert!(!update(&mut body, r, None));
        r.pose = Pose::Idle;
        r.elapsed_ms = 0;
        assert!(update(&mut body, r, None));
        assert_eq!(body.frame().unwrap().accessible_label, label);
        assert_eq!(body.glyph_revision(), start + 2);
        body.clear();
        assert_eq!(body.glyph_revision(), start + 3);
        body.clear();
        assert_eq!(body.glyph_revision(), start + 3);
    }
}

#[test]
fn merged_deadlines_match_the_original_atlas_for_all_one_shots() {
    use companion_host::expressions::sample_resident;
    for skin in Skin::ALL {
        for pose in Pose::ALL.into_iter().filter(|pose| !pose.is_looping()) {
            for motion in [Motion::Calm, Motion::Full] {
                let mut r = Request::new(skin, pose);
                r.motion = motion;
                loop {
                    let original = atlas::sample(r).unwrap();
                    let live = sample_resident(r, None).unwrap();
                    assert_eq!(original.cells, live.cells);
                    let mut probe = r;
                    let mut sampled = original;
                    let expected = loop {
                        let Some(ms) = sampled.next_frame_in_ms else {
                            break None;
                        };
                        probe.elapsed_ms += ms;
                        sampled = atlas::sample(probe).unwrap();
                        if sampled.cells != live.cells {
                            break Some(probe.elapsed_ms - r.elapsed_ms);
                        }
                    };
                    assert_eq!(
                        live.next_frame_in_ms, expected,
                        "{skin:?} {pose:?} {motion:?} {}",
                        r.elapsed_ms
                    );
                    let Some(ms) = atlas::sample(r).unwrap().next_frame_in_ms else {
                        break;
                    };
                    r.elapsed_ms += ms;
                }
            }
        }
    }
}

#[test]
fn local_calm_idle_has_two_visual_changes_per_period_and_no_label_churn() {
    use companion_host::expressions::{sample_body, LiveBody};
    for skin in Skin::ALL {
        let scale = if skin == Skin::Night { 2 } else { 1 };
        let cycle = 8_000 * scale;
        for compact in [false, true] {
            let mut r = Request::new(skin, Pose::Idle);
            r.motion = Motion::Calm;
            let mut body = LiveBody::default();
            assert!(body.update_body(r, None, compact, true));
            let first = body.frame().unwrap().clone();
            let revision = body.glyph_revision();
            let mut changes = 0;
            for now in (0..cycle * 2).step_by(10) {
                r.elapsed_ms = now;
                let changed = body.update_body(r, None, compact, true);
                let frame = body.frame().unwrap();
                let t = now % cycle;
                let closed = (5200 * scale..5440 * scale).contains(&t);
                assert_eq!(frame.accessible_label, first.accessible_label);
                assert_eq!(frame.cells != first.cells, closed, "{skin:?} {now}");
                assert_eq!(changed, t == 5200 * scale || t == 5440 * scale);
                changes += u64::from(changed);
                if changed {
                    assert!(frame.cells.iter().zip(&first.cells).all(|(a, b)| {
                        a == b || (a.layer == Layer::Face && b.layer == Layer::Face)
                    }));
                }
                assert!(frame.next_frame_in_ms.is_some_and(|d| d > 0));
            }
            assert_eq!(changes, 4);
            assert_eq!(body.glyph_revision(), revision + changes);
            for now in [
                5200 * scale - 1,
                5200 * scale,
                5440 * scale - 1,
                5440 * scale,
                u64::MAX,
            ] {
                r.elapsed_ms = now;
                body.update_body(r, None, compact, true);
                assert_eq!(body.frame(), sample_body(r, None, compact, true).as_ref());
                if now == 5200 * scale - 1 || now == 5440 * scale - 1 {
                    assert_eq!(body.frame().unwrap().next_frame_in_ms, Some(1));
                }
            }
        }
    }
}

#[test]
fn changing_local_policy_invalidates_holds_and_leaves_every_explicit_pose_alone() {
    use companion_host::expressions::{sample_body, LiveBody};
    for compact in [true, false] {
        let mut body = LiveBody::default();
        let mut request = Request::new(Skin::Cat, Pose::Idle);
        request.motion = Motion::Calm;
        request.elapsed_ms = 5220;
        assert!(body.update_body(request, None, compact, false));
        let legacy = body.frame().unwrap().clone();
        assert_eq!(legacy.next_frame_in_ms, None);
        assert!(body.update_body(request, None, compact, true));
        assert_eq!(body.frame().unwrap().next_frame_in_ms, Some(220));
        assert!(body.update_body(request, None, compact, false));
        assert_eq!(body.frame(), Some(&legacy));
        request.reduced_motion = true;
        assert!(!body.update_body(request, None, compact, true));
        assert_eq!(body.frame(), Some(&legacy));
        request.visible = false;
        request.reduced_motion = false;
        assert!(body.update_body(request, None, compact, true));
        assert!(body.frame().is_none());

        for pose in Pose::ALL {
            let mut request = Request::new(Skin::Fox, pose);
            for motion in [Motion::Full, Motion::Calm, Motion::Static] {
                if pose == Pose::Idle && motion == Motion::Calm {
                    continue;
                }
                request.motion = motion;
                for time in [0, 300, 5200, u64::MAX] {
                    request.elapsed_ms = time;
                    assert_eq!(
                        sample_body(request, None, compact, true),
                        sample_body(request, None, compact, false)
                    );
                }
            }
        }
    }
}
