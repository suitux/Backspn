//! The keylock primed afresh (play from a stop, keylock turned on, a jump,
//! a scratch or reverse let go) has nothing to play for its output latency.
//! Until then the playhead plays straight, resampled at the deck's tempo
//! (the same place at the same time), then cross-fades into the stretched
//! sound: no drop-out, and no hard start when the stretched sound comes in.

use crate::seam::blend;
use crate::{Deck, Track};

/// The playing-straight stretch after the keylock is primed.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Bridge {
    /// Output frames since the start.
    done: usize,
    /// Frames before the stretched sound comes (its output latency).
    latency: usize,
    active: bool,
}

impl Bridge {
    pub(crate) fn start(&mut self, latency: usize) {
        *self = Self {
            done: 0,
            latency,
            active: true,
        };
    }

    pub(crate) fn stop(&mut self) {
        self.active = false;
    }

    pub(crate) fn active(&self) -> bool {
        self.active
    }

    /// The stretched sound's share of the next frame; the bridge ends once
    /// it reaches 1.
    fn next(&mut self, gain_step: f32) -> f32 {
        let share = stretched_share(self.done, self.latency, gain_step);
        self.done += 1;
        if share >= 1.0 {
            self.active = false;
        }
        share
    }
}

/// The stretched sound's share `done` frames after the keylock is primed:
/// none for `latency` frames, then rising by `gain_step` a frame.
pub(crate) fn stretched_share(done: usize, latency: usize, gain_step: f32) -> f32 {
    match done.checked_sub(latency) {
        None => 0.0,
        Some(k) => ((k + 1) as f32 * gain_step).min(1.0),
    }
}

impl Deck {
    /// Blends the straight playhead into `segment` of `out` (the stretched
    /// sound) while the bridge lasts. `advance` is how far the playhead
    /// moves over the segment, from `self.position`. Going round a loop
    /// fades as playing without keylock does.
    pub(crate) fn bridge_keylock(
        &mut self,
        layers: &[Track],
        out: &mut [Box<[[f32; 2]]>],
        segment: std::ops::Range<usize>,
        advance: f64,
    ) {
        let step = advance / segment.len().max(1) as f64;
        let looping = self.looping.unwrap_or_default();
        let mut pos = self.position;
        for i in segment {
            if !self.bridge.active() {
                break;
            }
            let share = self.bridge.next(self.gain_step);
            let seam = self.seam.next();
            for (o, track) in out.iter_mut().zip(layers) {
                let new = self.kernel.sample(|k| track.frame(k), pos, step);
                let straight = match seam {
                    Some((seam_share, ahead)) => {
                        // The place past the loop's end is read at the same
                        // speed: the kernel's width follows it.
                        let old = self.kernel.sample(|k| track.frame(k), pos + ahead, step);
                        blend(new, old, seam_share)
                    }
                    None => new,
                };
                o[i] = blend(o[i], straight, share);
            }
            pos = self.seam.advance(looping, pos, step);
        }
        if !self.bridge.active() {
            // The straight sound is gone: a fade still running goes with it.
            self.seam.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use backspn_dsp::click::{loudest_burst, max_step};

    use super::*;
    use crate::Command;

    #[test]
    fn the_stretched_sound_comes_in_after_its_latency() {
        let step = 0.25;
        let shares: Vec<f32> = (0..8).map(|k| stretched_share(k, 3, step)).collect();
        assert_eq!(shares, [0.0, 0.0, 0.0, 0.25, 0.5, 0.75, 1.0, 1.0]);
        let mut bridge = Bridge::default();
        bridge.start(3);
        let taken: Vec<f32> = (0..7).map(|_| bridge.next(step)).collect();
        assert_eq!(taken, shares[..7]);
        assert!(!bridge.active());
    }

    const RATE: u32 = 44_100;

    /// A low and a mid tone, never in phase with themselves.
    fn tones() -> Arc<Track> {
        let samples = (0..RATE as usize * 8)
            .flat_map(|i| {
                let t = i as f32 / RATE as f32;
                let v = 0.3 * (std::f32::consts::TAU * 61.7 * t).sin()
                    + 0.15 * (std::f32::consts::TAU * 997.0 * t).sin();
                [v, v]
            })
            .collect();
        Arc::new(Track::from_stereo(RATE, samples))
    }

    /// The left channel of `blocks` blocks of 256 frames, `at` called
    /// before block `b`.
    fn play(deck: &mut Deck, blocks: usize, mut at: impl FnMut(&mut Deck, usize)) -> Vec<f32> {
        let mut out = vec![0.0; 512];
        let mut left = Vec::new();
        for b in 0..blocks {
            at(deck, b);
            deck.process(&mut out);
            left.extend(out.chunks(2).map(|f| f[0]));
        }
        left
    }

    /// Keylock started from a stop, and turned on while playing: the
    /// sound neither drops out nor clicks.
    #[test]
    fn the_keylock_starts_at_once_without_a_click() {
        for toggle in [false, true] {
            let mut deck = Deck::new(RATE);
            deck.handle(Command::Load(tones()));
            deck.handle(Command::SetTempo(1.03));
            deck.handle(Command::SetKeylock(!toggle));
            deck.handle(Command::Seek { seconds: 2.0 });
            deck.handle(Command::Play);
            let left = play(&mut deck, 60, |deck, b| match (b, toggle) {
                (30, false) => drop(deck.handle(Command::Pause)),
                (34, false) => drop(deck.handle(Command::Play)),
                (30, true) => drop(deck.handle(Command::SetKeylock(true))),
                _ => {}
            });
            let steady = &left[20 * 256..30 * 256];
            let after = &left[36 * 256..];
            let worst = max_step(after);
            let case = if toggle { "keylock on" } else { "play" };
            assert!(worst < 1.5 * max_step(steady), "{case}: step {worst}");
            // No window of 10 ms after the start falls silent.
            let quiet = after
                .chunks(441)
                .map(|c| c.iter().fold(0.0f32, |a, b| a.max(b.abs())))
                .fold(f32::MAX, f32::min);
            assert!(quiet > 0.2, "{case}: drops to {quiet}");
        }
    }

    /// The loudest burst of highs while playing on, and from just before a
    /// jump to 300 ms after it (the keylock's latency included).
    fn jump_bursts(rate: u32, block: usize, keylock: bool) -> (f32, f32) {
        let mut deck = Deck::new(rate);
        deck.handle(Command::Load(tones()));
        deck.handle(Command::SetTempo(1.03));
        deck.handle(Command::SetKeylock(keylock));
        deck.handle(Command::Seek { seconds: 2.0 });
        deck.handle(Command::Play);
        let mut out = vec![0.0; 2 * block];
        let mut left = Vec::new();
        let blocks = |ms: usize| ms * rate as usize / 1000 / block;
        for b in 0..blocks(1_200) {
            if b == blocks(900) {
                deck.handle(Command::BeatJump {
                    beats: 1.37,
                    stay_in_loop: false,
                });
            }
            deck.process(&mut out);
            left.extend(out.chunks(2).map(|f| f[0]));
        }
        let ms = |ms: usize| ms * rate as usize / 1000;
        let burst = |x: &[f32]| loudest_burst(x, 1);
        (burst(&left[ms(300)..ms(850)]), burst(&left[ms(850)..]))
    }

    /// A keylocked jump is heard at once, and the stretched sound comes in
    /// after its latency without a click: no louder than the same jump
    /// without keylock, at any rate and block.
    #[test]
    fn a_keylocked_jump_brings_the_stretched_sound_in_smoothly() {
        for (rate, block) in [(44_100u32, 64usize), (48_000, 256), (44_100, 512)] {
            let (steady, jumped) = jump_bursts(rate, block, true);
            let (_, straight) = jump_bursts(rate, block, false);
            assert!(
                jumped < 1.5 * steady.max(straight),
                "{rate} Hz, {block}: {jumped} against {steady}, {straight} without keylock"
            );
        }
    }
}
