//! Where a track's sections change: a drop (the bass comes in) or a break
//! (the bass goes out), placed on the bar where the change starts.
//!
//! The low end (30-150 Hz) is averaged into one value per bar of the beat
//! grid. A smoothed derivative finds the regions where that level moves;
//! each is then walked back to the first bar already on the new level.

use backspn_decode::Track;

use crate::peaks;
use crate::signal::{ANALYSIS_RATE, mono_at_analysis_rate};
use crate::stft::Stft;

const FFT: usize = 2048;
const HOP: usize = 1024;
const LOW_HZ: f32 = 30.0;
const HIGH_HZ: f32 = 150.0;
/// Shortest track worth looking at.
const MIN_TRACK_S: f64 = 20.0;
/// Bars between two changes of the same kind.
const MIN_GAP_BARS: usize = 16;
/// Smoothing window: no longer than the shortest section looked for.
const SMOOTH_BARS: usize = 4;
const MIN_PROMINENCE: f32 = 0.15;
/// A break counts a little less than a drop when slots are short.
const BREAK_WEIGHT: f32 = 0.8;
/// No change in the first two bars or the last seconds.
const LEAD_BARS: f64 = 2.0;
const TAIL_S: f64 = 10.0;
/// Two changes closer than this are one.
const SAME_BARS: f64 = 4.0;
/// A break and the drop after it make a pair within this many bars.
const PAIR_BARS: (f64, f64) = (4.0, 64.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    Drop,
    Break,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Section {
    pub time_s: f64,
    pub kind: SectionKind,
}

/// A section change with how clear it is: the larger `score`, the clearer.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Candidate {
    time_s: f64,
    kind: SectionKind,
    score: f32,
}

impl From<Candidate> for Section {
    fn from(c: Candidate) -> Self {
        Self {
            time_s: c.time_s,
            kind: c.kind,
        }
    }
}

/// Up to `max` section changes of `track`, in time order. `bars` are the
/// times where the beat grid's bars start, in order, the last one at or
/// after the track's end.
pub fn find(track: &Track, bars: &[f64], max: usize) -> Vec<Section> {
    let mono = mono_at_analysis_rate(track);
    let duration = mono.len() as f64 / f64::from(ANALYSIS_RATE);
    if duration < MIN_TRACK_S {
        return Vec::new();
    }
    let energy = bar_energy(&low_end(&mono), bars);
    sections(&energy, bars, duration, max)
}

/// The mean low-end magnitude of each analysis frame, frame `i` centred on
/// sample `i * HOP`.
fn low_end(mono: &[f32]) -> Vec<f32> {
    let bin_hz = ANALYSIS_RATE as f32 / FFT as f32;
    let bins = (LOW_HZ / bin_hz).ceil() as usize..=(HIGH_HZ / bin_hz).floor() as usize;
    let count = bins.clone().count() as f32;
    let mut stft = Stft::hann(FFT);
    let mut frame = vec![0.0f32; FFT];
    (0..mono.len().div_ceil(HOP))
        .map(|i| {
            frame.fill(0.0);
            let centre = i * HOP;
            for (k, x) in frame.iter_mut().enumerate() {
                if let Some(&s) = (centre + k)
                    .checked_sub(FFT / 2)
                    .and_then(|at| mono.get(at))
                {
                    *x = s;
                }
            }
            let spectrum = stft.spectrum(&frame);
            bins.clone().map(|b| spectrum[b].norm()).sum::<f32>() / count
        })
        .collect()
}

/// The mean frame level of each bar, scaled so the loudest bar is 1.
fn bar_energy(frames: &[f32], bars: &[f64]) -> Vec<f32> {
    if frames.is_empty() {
        return Vec::new();
    }
    let frame_of = |t: f64| {
        ((t.max(0.0) * f64::from(ANALYSIS_RATE) / HOP as f64) as usize).min(frames.len() - 1)
    };
    let energy: Vec<f32> = bars
        .windows(2)
        .map(|w| {
            let from = frame_of(w[0]);
            let to = frame_of(w[1]).max(from + 1).min(frames.len());
            frames[from..to].iter().sum::<f32>() / (to - from) as f32
        })
        .collect();
    let top = energy.iter().copied().fold(0.0f32, f32::max) + 1e-8;
    energy.iter().map(|e| e / top).collect()
}

/// The section changes in a series of bar levels, bar `i` starting at
/// `bars[i]`, in a track of `duration` seconds: at most `max`.
pub fn sections(energy: &[f32], bars: &[f64], duration: f64, max: usize) -> Vec<Section> {
    let (all, bar) = candidates(energy, bars, duration);
    pick(all, max, bar).into_iter().map(Section::from).collect()
}

/// Every change in a series of bar levels, merged and in time order, and
/// the bar length.
fn candidates(energy: &[f32], bars: &[f64], duration: f64) -> (Vec<Candidate>, f64) {
    if energy.len() < MIN_GAP_BARS * 2 || bars.len() < 2 {
        return (Vec::new(), 0.0);
    }
    let bar = bars[1] - bars[0];
    let smooth = peaks::smooth(energy, SMOOTH_BARS);
    let slope: Vec<f32> = smooth.windows(2).map(|w| w[1] - w[0]).collect();
    let steepest = slope.iter().fold(0.0f32, |m, s| m.max(s.abs())) + 1e-8;
    let rising: Vec<f32> = slope.iter().map(|s| s / steepest).collect();
    let falling: Vec<f32> = rising.iter().map(|s| -s).collect();
    let mut candidates = Vec::new();
    for (series, kind, weight) in [
        (&rising, SectionKind::Drop, 1.0),
        (&falling, SectionKind::Break, BREAK_WEIGHT),
    ] {
        for p in peaks::find(series, MIN_GAP_BARS, MIN_PROMINENCE) {
            let start = refine(p.index + 1, energy, kind);
            let time_s = bars[start.min(bars.len() - 1)];
            if LEAD_BARS * bar < time_s && time_s < duration - TAIL_S {
                candidates.push(Candidate {
                    time_s,
                    kind,
                    score: p.prominence * weight,
                });
            }
        }
    }
    (merge(candidates, SAME_BARS * bar), bar)
}

/// Walks back from the middle of a slope to the first bar already past
/// halfway between the levels before and after it.
fn refine(coarse: usize, energy: &[f32], kind: SectionKind) -> usize {
    let after = coarse..(coarse + SMOOTH_BARS / 2).min(energy.len());
    let before = coarse.saturating_sub(SMOOTH_BARS)..coarse;
    if after.is_empty() || before.is_empty() {
        return coarse;
    }
    let mean = |r: std::ops::Range<usize>| energy[r.clone()].iter().sum::<f32>() / r.len() as f32;
    let threshold = f32::midpoint(mean(before.clone()), mean(after));
    for bar in (before.start..=coarse).rev() {
        let crossed = match kind {
            SectionKind::Drop => energy[bar] < threshold,
            SectionKind::Break => energy[bar] > threshold,
        };
        if crossed {
            return bar + 1;
        }
    }
    coarse
}

/// Sorts by time and keeps the stronger of two candidates closer than `gap`.
fn merge(mut candidates: Vec<Candidate>, gap: f64) -> Vec<Candidate> {
    candidates.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
    let mut out: Vec<Candidate> = Vec::new();
    for c in candidates {
        match out.last_mut() {
            Some(last) if c.time_s - last.time_s < gap => {
                if c.score > last.score {
                    *last = c;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// At most `max` candidates, `bar` seconds to a bar. When there are more, a
/// break and the drop that follows it go in together, strongest pair first;
/// the rest of the room goes to the strongest single ones. In time order.
fn pick(candidates: Vec<Candidate>, max: usize, bar: f64) -> Vec<Candidate> {
    if candidates.len() <= max {
        return candidates;
    }
    let (near, far) = (PAIR_BARS.0 * bar, PAIR_BARS.1 * bar);
    let of = |kind| candidates.iter().filter(move |c| c.kind == kind);
    let mut pairs: Vec<(Candidate, Candidate)> = of(SectionKind::Break)
        .filter_map(|b| {
            of(SectionKind::Drop)
                .find(|d| (near..=far).contains(&(d.time_s - b.time_s)))
                .map(|d| (*b, *d))
        })
        .collect();
    pairs.sort_by(|a, b| (b.0.score + b.1.score).total_cmp(&(a.0.score + a.1.score)));
    let mut chosen: Vec<Candidate> = Vec::new();
    for (b, d) in pairs {
        if chosen.len() + 2 > max {
            break;
        }
        if !chosen.contains(&b) && !chosen.contains(&d) {
            chosen.extend([b, d]);
        }
    }
    let mut rest: Vec<Candidate> = candidates
        .iter()
        .filter(|c| !chosen.contains(c))
        .copied()
        .collect();
    rest.sort_by(|a, b| b.score.total_cmp(&a.score));
    chosen.extend(rest.into_iter().take(max - chosen.len()));
    chosen.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bar levels: bass for 16 bars, a 16-bar break, 32 bars of bass, a
    /// 16-bar break, 16 bars of bass.
    fn arrangement() -> Vec<f32> {
        [(16, 1.0), (16, 0.1), (32, 1.0), (16, 0.1), (16, 1.0)]
            .iter()
            .flat_map(|&(bars, level)| std::iter::repeat_n(level, bars))
            .collect()
    }

    const NONE: [Section; 0] = [];

    fn bars(count: usize, bar_s: f64) -> Vec<f64> {
        (0..=count).map(|b| b as f64 * bar_s).collect()
    }

    #[test]
    fn breaks_and_drops_land_on_the_bar_where_they_start() {
        let found = sections(&arrangement(), &bars(96, 2.0), 192.0, 8);
        let expected = [
            (32.0, SectionKind::Break),
            (64.0, SectionKind::Drop),
            (128.0, SectionKind::Break),
            (160.0, SectionKind::Drop),
        ];
        let got: Vec<(f64, SectionKind)> = found.iter().map(|s| (s.time_s, s.kind)).collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn short_of_room_a_break_keeps_its_drop() {
        let found = sections(&arrangement(), &bars(96, 2.0), 192.0, 2);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].kind, SectionKind::Break);
        assert_eq!(found[1].kind, SectionKind::Drop);
        assert!((found[1].time_s - found[0].time_s - 32.0).abs() < 1e-9);
    }

    #[test]
    fn a_short_or_flat_series_has_no_sections() {
        assert_eq!(sections(&[1.0; 20], &bars(20, 2.0), 40.0, 8), NONE);
        assert_eq!(sections(&[1.0; 96], &bars(96, 2.0), 192.0, 8), NONE);
    }

    #[test]
    fn changes_in_the_last_seconds_are_left_out() {
        let mut energy = vec![1.0; 48];
        energy.extend([0.1; 16]);
        // The break at bar 48 (96 s) is inside the last ten seconds of 100 s.
        assert_eq!(sections(&energy, &bars(64, 2.0), 100.0, 8), NONE);
    }

    #[test]
    fn close_candidates_merge_into_the_stronger() {
        let c = |time_s, score| Candidate {
            time_s,
            kind: SectionKind::Drop,
            score,
        };
        let merged = merge(vec![c(10.0, 0.2), c(0.0, 0.5), c(4.0, 0.9)], 8.0);
        assert_eq!(merged, vec![c(4.0, 0.9)]);
    }

    #[test]
    fn a_bass_line_that_stops_and_returns_is_found_in_audio() {
        let rate = ANALYSIS_RATE;
        let bar_s = 2.0;
        let levels = arrangement();
        let samples: Vec<f32> = (0..(levels.len() as f64 * bar_s * f64::from(rate)) as usize)
            .flat_map(|i| {
                let t = i as f64 / f64::from(rate);
                let level = levels[(t / bar_s) as usize];
                let s = level * (2.0 * std::f64::consts::PI * 55.0 * t).sin() as f32 * 0.5;
                [s, s]
            })
            .collect();
        let track = Track::from_stereo(rate, samples);
        let got: Vec<(f64, SectionKind)> = find(&track, &bars(levels.len(), bar_s), 8)
            .iter()
            .map(|s| (s.time_s, s.kind))
            .collect();
        assert_eq!(
            got,
            [
                (32.0, SectionKind::Break),
                (64.0, SectionKind::Drop),
                (128.0, SectionKind::Break),
                (160.0, SectionKind::Drop),
            ]
        );
    }

    #[test]
    fn a_short_track_has_no_sections() {
        let track = Track::from_stereo(ANALYSIS_RATE, vec![0.1; 2 * 10 * ANALYSIS_RATE as usize]);
        assert_eq!(find(&track, &bars(5, 2.0), 8), NONE);
    }
}
