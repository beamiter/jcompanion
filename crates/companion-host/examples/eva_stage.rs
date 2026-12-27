//! Write a self-contained, offline preview of the native grids to stdout.
//! Colors, text runs, rows and whole grids are shared across skins and modes.
use companion_core::behavior::{Facts, Motion as SchedulerMotion, Scheduler, Work};
use companion_host::{
    atlas::{self, Motion, Pose, Skin},
    expressions::{sample_grid, work_label, BodyGrid, Expression, Playback, StageFrame},
    TaskStatus,
};
use serde_json::json;
use std::{collections::HashMap, time::Duration};

/// IDs are assigned in render order, independent of hash iteration order.
/// The browser can address any frame directly, including on a backwards seek.
#[derive(Default)]
struct Table<T> {
    values: Vec<T>,
    indices: HashMap<T, usize>,
}

impl<T: Clone + Eq + std::hash::Hash> Table<T> {
    fn intern(&mut self, value: T) -> usize {
        if let Some(&id) = self.indices.get(&value) {
            return id;
        }
        let id = self.values.len();
        self.values.push(value.clone());
        self.indices.insert(value, id);
        id
    }
}

#[derive(Default)]
struct Atlas {
    runs: Table<(String, usize)>,
    rows: Table<Vec<usize>>,
    grids: Table<Vec<usize>>,
    colors: Vec<([u8; 3], [u8; 3])>,
}

impl Atlas {
    fn line<'a>(&mut self, runs: impl Iterator<Item = (&'a str, [u8; 3], [u8; 3])>) -> usize {
        let runs = runs
            .map(|(text, color, contrast)| {
                let color = (color, contrast);
                let id = self
                    .colors
                    .iter()
                    .position(|c| *c == color)
                    .unwrap_or_else(|| {
                        self.colors.push(color);
                        self.colors.len() - 1
                    });
                self.runs.intern((text.to_owned(), id))
            })
            .collect();
        self.rows.intern(runs)
    }

    fn lines(&mut self, frame: &StageFrame) -> usize {
        let rows = frame
            .rows()
            .map(|row| self.line(row.map(|(text, color)| (text, color, [255; 3]))))
            .collect();
        self.grids.intern(rows)
    }

    fn resident_lines(&mut self, frame: &atlas::Frame, skin: Skin) -> usize {
        let palette = skin.palette(false);
        let contrast = skin.palette(true);
        let rows = frame
            .cells
            .chunks_exact(frame.width)
            .map(|row| {
                let text: String = row.iter().map(|cell| cell.glyph).collect();
                let mut col = 0;
                self.line(row.chunk_by(|a, b| a.ink == b.ink).map(|run| {
                    let start = col;
                    col += run.len();
                    (
                        &text[start..col],
                        palette.color(run[0].ink),
                        contrast.color(run[0].ink),
                    )
                }))
            })
            .collect();
        self.grids.intern(rows)
    }
}

type Frames = Vec<(u64, usize, usize, usize)>;

fn add_clip(
    atlas: &mut Atlas,
    frames: &mut Frames,
    skin: Skin,
    motion: Motion,
    pose: Pose,
    status: Option<TaskStatus>,
    duration: u64,
) {
    let start = frames.last().map_or(0, |frame| frame.0);
    let mut request = atlas::Request::new(skin, pose);
    request.motion = motion;
    while request.elapsed_ms < duration {
        let frame = sample_grid(request, status, BodyGrid::Full, true).unwrap();
        let compact = sample_grid(request, status, BodyGrid::Compact, true).unwrap();
        let mini = sample_grid(request, status, BodyGrid::Mini, true).unwrap();
        let delay = frame
            .next_frame_in_ms
            .into_iter()
            .chain(compact.next_frame_in_ms)
            .chain(mini.next_frame_in_ms)
            .min()
            .unwrap_or(duration);
        request.elapsed_ms = (request.elapsed_ms + delay).min(duration);
        let wide = atlas.resident_lines(&frame, skin);
        let narrow = atlas.resident_lines(&compact, skin);
        let tiny = atlas.resident_lines(&mini, skin);
        if let Some((end, _, _, _)) = frames
            .last_mut()
            .filter(|(_, w, n, m)| *w == wide && *n == narrow && *m == tiny)
        {
            *end = start + request.elapsed_ms;
        } else {
            frames.push((start + request.elapsed_ms, wide, narrow, tiny));
        }
    }
}

// Only scripted facts are synthetic. The real scheduler chooses every
// pose and attribution on the coordinator's regular 100 ms cadence.
fn stories(atlas: &mut Atlas, skin: Skin, motion: Motion) -> Vec<serde_json::Value> {
    use Work::{Failed, NeedsReview, Running, Succeeded, Unknown};
    let policy = match motion {
        Motion::Static => SchedulerMotion::Static,
        Motion::Calm => SchedulerMotion::Calm,
        Motion::Full => SchedulerMotion::Full,
    };
    let mut shows = Vec::new();
    for (key, title) in [
        ("approval", "等待审阅"),
        ("retry", "失败重试"),
        ("missing", "结果未知"),
        ("voice", "语音插话"),
    ] {
        let mut scheduler = Scheduler::new(7);
        let mut clips = Vec::new();
        let mut previous = None;
        let duration = if key == "missing" { 5_200 } else { 9_000 };
        for now in (0..duration).step_by(100) {
            let work = match (key, now) {
                ("approval", 2400..4400) => NeedsReview,
                ("retry", 1900..4000) => Failed,
                ("missing", 2600..) => Unknown,
                (_, 6000..) => Succeeded,
                _ => Running,
            };
            let facts = Facts {
                local_calm_idle: true,
                work,
                work_event: (work != Unknown).then(|| {
                    if key == "retry" && now >= 4000 {
                        "second"
                    } else {
                        "first"
                    }
                    .to_owned()
                }),
                listening: key == "voice" && (1400..3000).contains(&now),
                playing: key == "voice" && (3000..4600).contains(&now),
                ..Facts::default()
            };
            let (pose, source) = scheduler.tick_with_work(now, &facts, policy);
            let pose = Pose::from_key(pose.unwrap().as_str()).unwrap();
            let status = source.and_then(|s| match s {
                Running => Some(TaskStatus::Running),
                Failed => Some(TaskStatus::Failed),
                Succeeded => Some(TaskStatus::Succeeded),
                NeedsReview => Some(TaskStatus::NeedsReview),
                Unknown => None,
            });
            if previous != Some((pose, status)) {
                clips.push((now, pose, status));
                previous = Some((pose, status));
            }
        }
        let mut steps = Vec::new();
        let mut frames = Vec::new();
        for (i, &(start, pose, status)) in clips.iter().enumerate() {
            let end = clips.get(i + 1).map_or(duration, |c| c.0);
            let caption = match (key, start, status) {
                ("retry", 4000, _) => "重新运行",
                ("missing", 2600, _) => "未收到结果",
                _ => status.map(work_label).unwrap_or(pose.label()),
            };
            steps.push((start, caption));
            add_clip(atlas, &mut frames, skin, motion, pose, status, end - start);
        }
        shows.push(json!({
            "skin":skin.name(), "key":key, "label":title, "mode":format!("{motion:?}"),
            "bg":[13,20,31], "fg":skin.palette(false).color(atlas::Ink::Face),
            "frames":frames,"steps":steps,
        }));
    }
    shows
}

// Local examples of accepted scheduler outputs. These never connect to a host.
fn resident_examples(atlas: &mut Atlas, skin: Skin, motion: Motion) -> Vec<serde_json::Value> {
    use TaskStatus::*;
    let slow = if skin == Skin::Night { 2 } else { 1 };
    let calm = if motion == Motion::Calm { 2 } else { 1 };
    // add_clip samples a half-open interval. Include a quiet hold after
    // the last shower so the preview ends on the live resident's cells.
    let guard = Pose::GuardFailure.durations().iter().sum::<u64>() * slow + 2_000;
    let mut examples = Vec::new();
    for (key, pose, status, duration) in [
        ("idle", Pose::Idle, None, 16_000 * slow),
        ("running", Pose::LookAt, Some(Running), 3_600 * slow),
        ("review", Pose::LookAt, Some(NeedsReview), 3_600),
        ("failed", Pose::GuardFailure, Some(Failed), guard),
        ("success", Pose::CelebrateBriefly, Some(Succeeded), 1_200),
        ("rest", Pose::CurlUp, None, 3_600 * slow),
        ("blink", Pose::Blink, None, 800 * slow * calm),
        ("peek", Pose::Peek, None, 1_250 * slow * calm),
        ("sit", Pose::Sit, None, 1_420 * slow * calm),
        ("stretch", Pose::Stretch, None, 1_200 * slow * calm),
        ("retreat", Pose::Retreat, None, 420 * slow * calm),
        ("walk", Pose::Walk, None, 1_020 * slow * calm),
        ("listen", Pose::Listen, None, 1_800 * slow * calm),
        ("speak", Pose::Speak, None, 1_120 * slow * calm),
    ] {
        let mut frames = Vec::new();
        add_clip(atlas, &mut frames, skin, motion, pose, status, duration);
        examples.push(json!({
            "skin": skin.name(), "key": key, "label": status.map(work_label).unwrap_or(pose.label()),
            "mode": format!("{motion:?}"), "bg": [13,20,31], "fg": skin.palette(false).color(atlas::Ink::Face),
            "frames": frames,
        }));
    }
    examples
}

// Neighboring grids often share the actor or a strip of scenery even when
// the first and last rows both change. Five-row blocks keep those strips
// addressable independently, including the short tail of a 27-row stage.
fn pack_grids(grids: &[Vec<usize>]) -> (Vec<Vec<usize>>, Vec<Vec<usize>>) {
    let mut blocks = Table::default();
    let packed = grids
        .iter()
        .map(|grid| {
            grid.chunks(5)
                .map(|strip| blocks.intern(strip.to_vec()))
                .collect()
        })
        .collect();
    (packed, blocks.values)
}

// The renderer emits printable ASCII. Keep internal spaces and store only
// the offsets of the padding, even for a completely blank colored run.
fn pack_run(text: &str, color: usize) -> (&str, usize, usize, usize) {
    let content = text.trim_start_matches(' ');
    (
        content.trim_end_matches(' '),
        color,
        text.len() - content.len(),
        text.len(),
    )
}

fn main() {
    let mut atlas = Atlas::default();
    let mut tracks = Vec::new();
    let mut residents = Vec::new();
    let mut sequences = Vec::new();
    for skin in Skin::ALL {
        for motion in [Motion::Full, Motion::Calm, Motion::Static] {
            residents.extend(resident_examples(&mut atlas, skin, motion));
            sequences.extend(stories(&mut atlas, skin, motion));
        }
        for expression in Expression::ALL {
            for motion in [Motion::Full, Motion::Calm, Motion::Static] {
                let show = Playback::new(expression, skin, motion, false);
                let first = show.frame_for(Duration::ZERO, 800., 500.).unwrap();
                let mut elapsed = Duration::ZERO;
                let mut frames = Vec::new();
                while let Some(delay) = show.next_wake(elapsed) {
                    let wide = atlas.lines(&show.frame_for(elapsed, 800., 500.).unwrap());
                    let compact = atlas.lines(&show.frame_for(elapsed, 320., 240.).unwrap());
                    elapsed += delay;
                    frames.push((elapsed.as_millis(), wide, compact));
                }
                tracks.push(json!({
                    "skin": skin.name(), "key": expression.key(), "label": expression.label(),
                    "mode": format!("{motion:?}"), "bg": first.background, "fg": first.foreground,
                    "frames": frames,
                }));
            }
        }
    }
    let (packed_grids, blocks) = pack_grids(&atlas.grids.values);
    let packed_runs: Vec<_> = atlas
        .runs
        .values
        .iter()
        .map(|(text, color)| pack_run(text, *color))
        .collect();
    let data = json!({
        "tracks": tracks,
        "residents": residents,
        "sequences": sequences,
        "packedRuns": packed_runs,
        "rows": atlas.rows.values,
        "packedGrids": packed_grids,
        "blocks": blocks,
        "colors": atlas.colors,
    })
    .to_string()
    .replace('<', "\\u003c");
    print!(
        "{}",
        include_str!("eva_stage.html")
            .replace("/*ANIMATED_PNG*/", include_str!("eva_apng.js"))
            .replace("/*STORYBOARD*/", include_str!("eva_storyboard.js"))
            .replace("/*FAVORITES*/", include_str!("eva_favorites.js"))
            .replace("/*PROJECTS*/", include_str!("eva_project.js"))
            .replace("/*FRAMES*/", &data)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_preview_recovers_padding_and_shared_partial_blocks() {
        for text in ["", " ", "  <  > ", "   o", "O    ", " # # ", "X"] {
            let (inner, color, left, width) = pack_run(text, 7);
            let mut restored = " ".repeat(left) + inner;
            restored.push_str(&" ".repeat(width - restored.len()));
            assert_eq!(restored, text);
            assert_eq!(color, 7);
        }
        let mut grids: Vec<Vec<usize>> = [4, 6, 20, 22, 27].map(|n| (0..n).collect()).into();
        grids.push(vec![0, 1, 2, 3, 4, 5, 6]);
        let (packed, blocks) = pack_grids(&grids);
        assert_eq!(packed[1][0], packed[5][0]);
        for (grid, ids) in grids.iter().zip(packed) {
            let restored: Vec<_> = ids
                .iter()
                .flat_map(|&id| blocks[id].iter().copied())
                .collect();
            assert_eq!(*grid, restored);
        }
    }

    #[test]
    fn sharing_preserves_spacing_color_and_row_order() {
        let mut atlas = Atlas::default();
        let dark = [0; 3];
        let white = [255; 3];
        let a = atlas.line([(" a ", dark, white), ("b", dark, white)].into_iter());
        let b = atlas.line([(" a ", dark, white), ("b", white, white)].into_iter());
        assert_ne!(a, b);
        assert_eq!(atlas.runs.values.len(), 3);
        assert_eq!(atlas.runs.values[0].0, " a ");
        assert_eq!(atlas.rows.values[a], [0, 1]);
        assert_eq!(atlas.rows.values[b], [0, 2]);
        let id = atlas.grids.intern(vec![a, b, a]);
        assert_eq!(atlas.grids.intern(vec![a, b, a]), id);
        assert_ne!(atlas.grids.intern(vec![a, a, b]), id);
    }

    #[test]
    fn failed_preview_ends_with_the_actual_settled_body_in_every_size() {
        for skin in Skin::ALL {
            for motion in [Motion::Full, Motion::Calm, Motion::Static] {
                let mut atlas = Atlas::default();
                let clips = resident_examples(&mut atlas, skin, motion);
                let failed = clips.iter().find(|clip| clip["key"] == "failed").unwrap();
                let end = failed["frames"].as_array().unwrap().last().unwrap();
                let mut request = atlas::Request::new(skin, Pose::GuardFailure);
                request.motion = motion;
                request.elapsed_ms = end[0].as_u64().unwrap() - 2_000;
                for (column, grid) in BodyGrid::ALL.into_iter().enumerate() {
                    let frame = sample_grid(request, Some(TaskStatus::Failed), grid, true).unwrap();
                    assert_eq!(frame.next_frame_in_ms, None);
                    assert_eq!(end[column + 1], json!(atlas.resident_lines(&frame, skin)));
                }
            }
        }
    }

    #[test]
    fn scheduled_clips_show_only_the_current_fact_on_all_three_grids() {
        for skin in Skin::ALL {
            for motion in [Motion::Full, Motion::Calm, Motion::Static] {
                let mut atlas = Atlas::default();
                let scripts = stories(&mut atlas, skin, motion);
                assert_eq!(scripts.len(), 4);
                for script in scripts {
                    let story = script["key"].as_str().unwrap();
                    let mut start = 0;
                    for frame in script["frames"].as_array().unwrap() {
                        let end = frame[0].as_u64().unwrap();
                        assert!(end > start);
                        for at in [start, end - 1] {
                            let marker = match (story, at) {
                                ("approval", 2400..4400) => Some("[REVIEW?]"),
                                ("retry", 1900..4000) => Some("[FAIL !]"),
                                ("missing", 2600..) | ("voice", 1400..4600) => None,
                                (_, 6000..7200) => Some("[OK +]"),
                                (_, 7200..) => None,
                                _ => Some("[RUN "),
                            };
                            for (grid, line) in [(1, 1), (2, 0), (3, 0)] {
                                let id = frame[grid].as_u64().unwrap() as usize;
                                let row = atlas.grids.values[id][line];
                                let text: String = atlas.rows.values[row]
                                    .iter()
                                    .map(|&run| atlas.runs.values[run].0.as_str())
                                    .collect();
                                if let Some(tag) = marker {
                                    assert!(text.contains(tag), "{story} {at} {text}");
                                } else {
                                    assert!(!text.contains('['), "{story} {at} {text}");
                                }
                            }
                        }
                        start = end;
                    }
                    assert_eq!(start, if story == "missing" { 5200 } else { 9000 });
                }
            }
        }
    }
}
