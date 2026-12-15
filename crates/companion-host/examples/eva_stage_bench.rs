//! Compare the cost of a new scene cue with redrawing a held frame.
//! Run with --release on an idle machine. This measures no terminal or GPU.
use companion_host::{
    atlas::{Motion, Skin},
    expressions::{Expression, Playback},
};
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

fn measure(width: f32, height: f32, paints: u32, color: bool) -> (u64, Duration) {
    let mut cues = 0;
    let start = Instant::now();
    for skin in Skin::ALL {
        for expression in Expression::ALL {
            for motion in [Motion::Full, Motion::Calm, Motion::Static] {
                let stage = Playback::new(expression, skin, motion, false);
                let mut elapsed = Duration::ZERO;
                while let Some(delay) = stage.next_wake(elapsed) {
                    for paint in 0..paints {
                        let at = elapsed + delay * paint / paints;
                        let frame = stage.frame_for(at, width, height).unwrap();
                        if color {
                            for run in frame.rows().flatten() {
                                black_box(run);
                            }
                        } else {
                            black_box(&frame.art);
                        }
                    }
                    cues += 1;
                    elapsed += delay;
                }
                assert_eq!(elapsed, stage.duration());
            }
        }
    }
    (cues, start.elapsed())
}

fn main() {
    println!("grid,output,paints_per_cue,cues,median_ns_per_cue");
    for (grid, width, height) in [("wide", 800., 480.), ("compact", 320., 220.)] {
        for (output, color, paints) in [("text", false, 1), ("rgb", true, 1), ("rgb", true, 5)] {
            let (cues, _) = measure(width, height, paints, color);
            let mut samples = [0; 5];
            for sample in &mut samples {
                let (count, elapsed) = measure(width, height, paints, color);
                assert_eq!(count, cues);
                *sample = elapsed.as_nanos() / u128::from(cues);
            }
            samples.sort_unstable();
            println!("{grid},{output},{paints},{cues},{}", samples[2]);
        }
    }
}
