//! A loop going round cross-fades: the sound past the loop's end keeps
//! playing for a declick time, fading out, while the loop's start fades in.
//! The loop's start plays exactly when it would without the fade, so the
//! loop keeps its timing.

use crate::Loop;

/// The fade at a loop's seam for one reader: the playhead, or a layer's
/// keylock input.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Seam {
    /// The loop start's share, rising to 1 over the fade.
    share: f32,
    /// How far the place past the loop's end is ahead of the reader.
    ahead: f64,
    gain_step: f32,
}

impl Seam {
    pub(crate) fn new(gain_step: f32) -> Self {
        Self {
            share: 1.0,
            ahead: 0.0,
            gain_step,
        }
    }

    /// Ends the fade: the reader jumped, or starts afresh.
    pub(crate) fn stop(&mut self) {
        self.share = 1.0;
    }

    /// Moves `pos` on by `step` round `looping`. Going round starts a fade.
    #[inline]
    pub(crate) fn advance(&mut self, looping: Loop, pos: f64, step: f64) -> f64 {
        let moved = pos + step;
        let wrapped = looping.wrap(pos, moved);
        let ahead = moved - wrapped;
        if ahead != 0.0 {
            self.share = 0.0;
            self.ahead = ahead;
        }
        wrapped
    }

    /// Brings a reader ahead of the playhead (`read`) into `looping` when the
    /// playhead is in it: a read past the loop's end goes round, faded.
    #[inline]
    pub(crate) fn enter(&mut self, looping: Loop, playhead: f64, read: f64) -> f64 {
        let wrapped = looping.wrap(playhead, read);
        let ahead = read - wrapped;
        if ahead != 0.0 {
            self.share = 0.0;
            self.ahead = ahead;
        }
        wrapped
    }

    /// The next frame's share of the loop's start, and how far ahead the
    /// place past the loop's end is; `None` outside a fade.
    #[inline]
    pub(crate) fn next(&mut self) -> Option<(f32, f64)> {
        if self.share >= 1.0 {
            return None;
        }
        self.share = (self.share + self.gain_step).min(1.0);
        Some((self.share, self.ahead))
    }

    /// Reads `input` with `sample` from `read`, `step` apart, round
    /// `looping`, its seams faded. Returns where the next read is.
    #[inline]
    pub(crate) fn read(
        &mut self,
        sample: impl Fn(f64) -> [f32; 2],
        looping: Loop,
        mut read: f64,
        step: f64,
        input: &mut [[f32; 2]],
    ) -> f64 {
        for frame in input {
            let new = sample(read);
            *frame = match self.next() {
                Some((share, ahead)) => blend(new, sample(read + ahead), share),
                None => new,
            };
            read = self.advance(looping, read, step);
        }
        read
    }
}

/// `new` faded in to `share`, `old` faded out as much.
#[inline]
pub(crate) fn blend(new: [f32; 2], old: [f32; 2], share: f32) -> [f32; 2] {
    let keep = 1.0 - share;
    [
        new[0] * share + old[0] * keep,
        new[1] * share + old[1] * keep,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: f32 = 0.25;

    fn looping(start: f64, end: f64) -> Loop {
        Loop {
            start,
            end: Some(end),
            active: true,
        }
    }

    /// A ramp: the sample is the place read.
    fn ramp(at: f64) -> [f32; 2] {
        [at as f32, -(at as f32)]
    }

    #[test]
    fn without_a_loop_it_reads_straight_through() {
        let mut seam = Seam::new(STEP);
        let mut input = [[0.0; 2]; 6];
        let next = seam.read(ramp, Loop::default(), 10.0, 1.0, &mut input);
        assert_eq!(next, 16.0);
        assert_eq!(input.map(|f| f[0]), [10.0, 11.0, 12.0, 13.0, 14.0, 15.0]);
    }

    #[test]
    fn going_round_fades_from_past_the_end_to_the_start() {
        let mut seam = Seam::new(STEP);
        let mut input = [[0.0; 2]; 8];
        let next = seam.read(ramp, looping(96.0, 104.0), 102.0, 1.0, &mut input);
        // Unfaded: 102, 103, then the start (96…) while past the end
        // (104…) fades out over four frames.
        let past = [104.0, 105.0, 106.0, 107.0];
        let start = [96.0, 97.0, 98.0, 99.0];
        let mut expected = vec![102.0, 103.0];
        for k in 0..4 {
            let share = (k + 1) as f32 * STEP;
            expected.push(start[k] * share + past[k] * (1.0 - share));
        }
        expected.extend([100.0, 101.0]);
        let got: Vec<f32> = input.iter().map(|f| f[0]).collect();
        for (g, e) in got.iter().zip(&expected) {
            assert!((g - e).abs() < 1e-4, "{got:?} against {expected:?}");
        }
        // The loop keeps its timing: the reader is where it would be.
        assert_eq!(next, 102.0);
    }

    #[test]
    fn a_read_ahead_entering_a_loop_goes_round_faded() {
        let mut seam = Seam::new(STEP);
        let l = looping(96.0, 104.0);
        // The playhead in the loop, the read past its end.
        assert_eq!(seam.enter(l, 100.0, 106.0), 98.0);
        assert_eq!(seam.next(), Some((STEP, 8.0)));
        // Inside already: nothing moves, nothing fades.
        let mut calm = Seam::new(STEP);
        assert_eq!(calm.enter(l, 100.0, 103.0), 103.0);
        assert!(calm.next().is_none());
    }

    #[test]
    fn stop_ends_a_fade() {
        let mut seam = Seam::new(STEP);
        seam.advance(looping(0.0, 4.0), 3.5, 1.0);
        assert!(seam.next().is_some());
        seam.stop();
        assert!(seam.next().is_none());
    }

    #[test]
    fn the_blend_is_exact_at_its_ends() {
        let (a, b) = ([0.3, -0.7], [0.11, 0.9]);
        assert_eq!(blend(a, b, 1.0), a);
        assert_eq!(blend(a, b, 0.0), b);
    }

    /// Outside its seams a loop plays the very bits the track plays
    /// straight through: the fade touches the seam and nothing else.
    #[test]
    fn a_loop_plays_the_same_bits_as_the_track_outside_its_seams() {
        use std::sync::Arc;

        use crate::{Command, DECLICK_S, Deck, LoopRange, Track};

        const RATE: u32 = 44_100;
        let samples = (0..RATE as usize * 6)
            .flat_map(|i| {
                let t = i as f32 / RATE as f32;
                let v = 0.3 * (std::f32::consts::TAU * 61.7 * t).sin()
                    + 0.15 * (std::f32::consts::TAU * 997.0 * t).sin();
                [v, -v]
            })
            .collect();
        let track = Arc::new(Track::from_stereo(RATE, samples));
        let render = |looped: bool, frames: usize| {
            let mut deck = Deck::new(RATE);
            deck.handle(Command::Load(Arc::clone(&track)));
            deck.handle(Command::Seek { seconds: 2.0 });
            if looped {
                deck.handle(Command::SetLoop(Some(LoopRange {
                    start_s: 2.0,
                    end_s: 2.5,
                    active: true,
                })));
            }
            deck.handle(Command::Play);
            let mut out = vec![0.0; 2 * 256];
            let mut all = Vec::new();
            while all.len() < 2 * frames {
                deck.process(&mut out);
                all.extend_from_slice(&out);
            }
            all
        };
        let length = RATE as usize / 2;
        let straight = render(false, length);
        let looped = render(true, 3 * length);
        let seam = (DECLICK_S * f64::from(RATE)).ceil() as usize + 1;
        let mut compared = 0;
        for k in length..3 * length {
            if k % length < seam {
                continue;
            }
            let (a, b) = (
                &looped[2 * k..2 * k + 2],
                &straight[2 * (k % length)..][..2],
            );
            assert_eq!(
                [a[0].to_bits(), a[1].to_bits()],
                [b[0].to_bits(), b[1].to_bits()],
                "frame {k}"
            );
            compared += 1;
        }
        assert!(compared > length);
    }
}
