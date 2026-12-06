//! Leaving the keylock while it sounds (a scratch, reverse) switches from
//! the stretched sound to the track read straight, two different waveforms:
//! the stretched sound plays on for one declick time, fading out under what
//! the deck plays next.

use crate::{Deck, SUB_BLOCK, Track};

impl Deck {
    /// The keylock is about to be left: the next block starts with the
    /// stretched sound fading out, if it sounds.
    pub(crate) fn leave_keylock(&mut self) {
        self.exit_due = self.stretching && self.gain > 0.0;
    }

    /// Plays ahead what the keylock would play next into the exit fade
    /// (the playhead does not move: it plays on straight from where it is).
    pub(crate) fn render_exit_fade(&mut self, layers: &[Track]) {
        if !std::mem::take(&mut self.exit_due) {
            return;
        }
        let (position, nudge, seam, bridge) = (self.position, self.nudge, self.seam, self.bridge);
        let mut fade = std::mem::take(&mut self.exit_fade);
        let frames = fade.first().map_or(0, |f| f.len());
        let mut done = 0;
        while done < frames {
            let len = SUB_BLOCK.min(frames - done);
            self.render_keylock(layers, &mut fade, done..done + len);
            done += len;
        }
        for frame in fade.iter_mut().flat_map(|f| f.iter_mut()) {
            *frame = [frame[0] * self.gain, frame[1] * self.gain];
        }
        self.exit_fade = fade;
        (self.position, self.nudge, self.seam, self.bridge) = (position, nudge, seam, bridge);
        // The keylock starts afresh when it comes back.
        self.stretching = false;
        self.exit_left = frames;
    }

    /// Mixes the exit fade into `segment` of `out`, what the deck plays now
    /// rising as the stretched sound falls.
    pub(crate) fn mix_exit_fade(
        &mut self,
        out: &mut [Box<[[f32; 2]]>],
        segment: std::ops::Range<usize>,
    ) {
        let frames = self.exit_fade.first().map_or(0, |f| f.len());
        for i in segment {
            if self.exit_left == 0 {
                return;
            }
            let k = frames - self.exit_left;
            let share = exit_share(k, self.gain_step);
            for (o, fade) in out.iter_mut().zip(&self.exit_fade) {
                o[i] = crate::seam::blend(o[i], fade[k], share);
            }
            self.exit_left -= 1;
        }
    }
}

/// The new sound's share `k` frames into the exit fade: rising by
/// `gain_step` a frame, whole at the end.
fn exit_share(k: usize, gain_step: f32) -> f32 {
    ((k + 1) as f32 * gain_step).min(1.0)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use backspn_dsp::click::max_step;

    use super::*;
    use crate::Command;

    #[test]
    fn the_new_sound_rises_to_whole() {
        let shares: Vec<f32> = (0..5).map(|k| exit_share(k, 0.25)).collect();
        assert_eq!(shares, [0.25, 0.5, 0.75, 1.0, 1.0]);
    }

    const RATE: u32 = 48_000;
    const BLOCK: usize = 256;

    /// A low and a mid tone, stereo.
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

    /// The left channel around `command` sent to a keylocked deck at +3 %:
    /// 0.5 s played on before, and 20 ms after.
    fn around(command: Command) -> (Vec<f32>, Vec<f32>) {
        let mut deck = Deck::new(RATE);
        deck.handle(Command::Load(tones()));
        deck.handle(Command::SetTempo(1.03));
        deck.handle(Command::SetKeylock(true));
        deck.handle(Command::Seek { seconds: 2.0 });
        deck.handle(Command::Play);
        let mut out = vec![0.0; 2 * BLOCK];
        let mut left = Vec::new();
        let blocks = RATE as usize / BLOCK;
        for _ in 0..blocks {
            deck.process(&mut out);
            left.extend(out.chunks(2).map(|f| f[0]));
        }
        let steady = left[left.len() / 2..].to_vec();
        let before = left.len() - 64;
        deck.handle(command);
        for _ in 0..4 {
            deck.process(&mut out);
            left.extend(out.chunks(2).map(|f| f[0]));
        }
        (steady, left[before..].to_vec())
    }

    /// Reverse and a jog touch on a keylocked deck: the stretched sound
    /// fades out under the straight one, no step stands out.
    #[test]
    fn leaving_the_keylock_does_not_click() {
        for command in [Command::Reverse(true), Command::ScratchStart] {
            let (steady, switched) = around(command.clone());
            let (s, w) = (max_step(&steady), max_step(&switched));
            assert!(w < 1.5 * s, "{command:?}: step {w} against {s}");
        }
    }
}
