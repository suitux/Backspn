//! The channel filter's switches, against the same sound played on without
//! them: none may click.

use backspn_dsp::click::{Click, LIMITS, measure_stereo};

use crate::{ChannelFilter, FilterModel};

const RATE: f64 = 48_000.0;
const BLOCK: usize = 256;

/// A low and a mid tone, stereo.
fn tones(frames: usize) -> Vec<f32> {
    (0..frames)
        .flat_map(|i| {
            let t = i as f64 / RATE;
            let x = 0.3 * (std::f64::consts::TAU * 61.7 * t).sin()
                + 0.15 * (std::f64::consts::TAU * 997.0 * t).sin();
            [x as f32, x as f32]
        })
        .collect()
}

/// The filter's output when the knob goes through `moves` (block, knob).
fn play(model: FilterModel, moves: &[(usize, f32)], blocks: usize) -> Vec<f32> {
    let mut filter = ChannelFilter::new(RATE);
    let mut audio = tones(blocks * BLOCK);
    for (b, block) in audio.chunks_mut(2 * BLOCK).enumerate() {
        for &(_, knob) in moves.iter().filter(|(at, _)| *at == b) {
            filter.set(knob);
        }
        filter.process(block, model, 0.5, RATE);
    }
    audio
}

const MODELS: [FilterModel; 3] = [
    FilterModel::Standard,
    FilterModel::Club,
    FilterModel::Ladder,
];

/// Where block `b` starts in the interleaved samples.
fn at(b: usize) -> usize {
    2 * BLOCK * b
}

/// The better of two measures: a switch between two sounds is measured
/// against each, and only clicks if it stands out from both.
fn best(a: Click, b: Click) -> Click {
    Click {
        step_ratio: a.step_ratio.min(b.step_ratio),
        burst_db: a.burst_db.min(b.burst_db),
    }
}

#[test]
fn the_filter_leaves_the_middle_without_a_click() {
    for model in MODELS {
        let steady = play(model, &[], 40);
        for knob in [0.05, -0.05, 0.3, -0.3] {
            let moved = play(model, &[(10, knob), (25, 0.0)], 40);
            let off = measure_stereo(&moved[at(5)..], &steady[at(5)..]);
            let on = play(model, &[(0, knob)], 40);
            let c = best(off, measure_stereo(&moved[at(5)..], &on[at(5)..]));
            assert!(!c.clicks(LIMITS), "{model:?} to {knob}: {c:?}");
        }
    }
}

#[test]
fn the_filter_crosses_from_low_to_high_without_a_click() {
    for model in MODELS {
        let low = play(model, &[(0, -0.6)], 60);
        let high = play(model, &[(0, 0.6)], 60);
        let moved = play(model, &[(0, -0.6), (30, 0.6)], 60);
        let range = at(25)..;
        let c = best(
            measure_stereo(&moved[range.clone()], &low[range.clone()]),
            measure_stereo(&moved[range.clone()], &high[range]),
        );
        // A resonant sweep through the middle lifts the tones on its way
        // (bigger steps, smoothly): only a burst of highs is a click here.
        assert!(c.burst_db < LIMITS.burst_db, "{model:?}: {c:?}");
    }
}

#[test]
fn the_filter_mode_blend_settles_on_exact_outputs() {
    assert_eq!(
        crate::filter_mode_mix(0.3, -0.7, 0.0).to_bits(),
        0.3f32.to_bits()
    );
    assert_eq!(
        crate::filter_mode_mix(0.3, -0.7, 1.0).to_bits(),
        (-0.7f32).to_bits()
    );
    assert!((crate::filter_mode_mix(0.3, -0.7, 0.5) + 0.2).abs() < 1e-6);
}
