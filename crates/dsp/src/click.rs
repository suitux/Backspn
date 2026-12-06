//! How much a switch clicks (a jump, a mute, a loop going round, an effect
//! turned on): the sharpest step from one sample to the next, and the
//! loudest short burst of high frequencies, each measured with the switch
//! and against the same sound played on without it.

/// Samples a high-frequency burst is summed over: about 1 ms.
pub const BURST_WINDOW: usize = 48;

/// What a switch may add before it counts as a click: a 5 ms fade of a
/// full-scale cut stays well under both.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// The sharpest step with the switch over the sharpest without.
    pub step_ratio: f32,
    /// The loudest burst with the switch over the loudest without, in dB.
    pub burst_db: f32,
}

pub const LIMITS: Limits = Limits {
    step_ratio: 1.5,
    burst_db: 6.0,
};

/// A switch measured against the sound without it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Click {
    pub step_ratio: f32,
    pub burst_db: f32,
}

impl Click {
    pub fn clicks(self, limits: Limits) -> bool {
        self.step_ratio > limits.step_ratio || self.burst_db > limits.burst_db
    }

    /// The worse of two measures (two channels, two takes).
    #[must_use]
    pub fn worst(self, other: Self) -> Self {
        Self {
            step_ratio: self.step_ratio.max(other.step_ratio),
            burst_db: self.burst_db.max(other.burst_db),
        }
    }
}

/// The largest step between neighbouring samples.
pub fn max_step(x: &[f32]) -> f32 {
    x.windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f32::max)
}

/// The loudest `window` samples of the second difference (a steep
/// high-pass: 4 sin²(ω/2), so lows hardly count and a step counts fully).
pub fn loudest_burst(x: &[f32], window: usize) -> f32 {
    let d: Vec<f32> = x
        .windows(3)
        .map(|w| {
            let d = w[2] - 2.0 * w[1] + w[0];
            d * d
        })
        .collect();
    if d.is_empty() {
        return 0.0;
    }
    let window = window.clamp(1, d.len());
    let mut sum: f32 = d[..window].iter().sum();
    let mut loudest = sum;
    for i in window..d.len() {
        sum += d[i] - d[i - window];
        loudest = loudest.max(sum);
    }
    loudest
}

/// `switched` (the sound with the switch) against `steady` (the same sound
/// played on without it), one channel each.
pub fn measure(switched: &[f32], steady: &[f32]) -> Click {
    // A floor keeps silence against silence a ratio of 1.
    const STEP_FLOOR: f32 = 1e-6;
    const BURST_FLOOR: f32 = 1e-12;
    let step_ratio = max_step(switched).max(STEP_FLOOR) / max_step(steady).max(STEP_FLOOR);
    let burst = loudest_burst(switched, BURST_WINDOW).max(BURST_FLOOR)
        / loudest_burst(steady, BURST_WINDOW).max(BURST_FLOOR);
    Click {
        step_ratio,
        burst_db: 10.0 * burst.log10(),
    }
}

/// [`measure`] over interleaved stereo: the worse channel.
pub fn measure_stereo(switched: &[f32], steady: &[f32]) -> Click {
    let channel = |x: &[f32], ch: usize| x.iter().skip(ch).step_by(2).copied().collect::<Vec<_>>();
    let left = measure(&channel(switched, 0), &channel(steady, 0));
    let right = measure(&channel(switched, 1), &channel(steady, 1));
    left.worst(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    /// A low and a mid tone with a little hiss: what the switches play.
    fn tone(n: usize, offset: usize) -> Vec<f32> {
        let mut seed = 0x1234_5678u32 ^ offset as u32;
        (offset..offset + n)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 9) as f32 / (1 << 23) as f32 - 0.5;
                let t = i as f32 / RATE;
                0.35 * (std::f32::consts::TAU * 61.7 * t).sin()
                    + 0.18 * (std::f32::consts::TAU * 997.0 * t).sin()
                    + 0.008 * noise
            })
            .collect()
    }

    fn fade(x: &mut [f32], from: usize, len: usize, out: bool) {
        for (k, s) in x[from..].iter_mut().enumerate() {
            let g = (k as f32 / len as f32).min(1.0);
            *s *= if out { 1.0 - g } else { g };
        }
    }

    #[test]
    fn the_same_sound_does_not_click() {
        let x = tone(9_600, 0);
        let c = measure(&x, &x);
        assert!((c.step_ratio - 1.0).abs() < 1e-6 && c.burst_db.abs() < 1e-3);
        assert!(!c.clicks(LIMITS));
        assert!(!measure(&[0.0; 100], &[0.0; 100]).clicks(LIMITS));
    }

    #[test]
    fn a_hard_cut_clicks_and_a_5_ms_fade_does_not() {
        let steady = tone(9_600, 0);
        let mut cut = steady.clone();
        // At the low tone's crest: the hardest cut.
        let at = (RATE / 61.7 / 4.0) as usize;
        cut[at..].fill(0.0);
        assert!(
            measure(&cut, &steady).clicks(LIMITS),
            "{:?}",
            measure(&cut, &steady)
        );
        let mut faded = steady.clone();
        fade(&mut faded, at, (0.005 * RATE) as usize, true);
        let c = measure(&faded, &steady);
        assert!(!c.clicks(LIMITS), "{c:?}");
    }

    #[test]
    fn a_splice_clicks_and_a_5_ms_crossfade_does_not() {
        let steady = tone(9_600, 0);
        // Half a low period later: the far side of the wave.
        let other = tone(9_600, 389);
        let at = 4_000;
        let mut splice = steady.clone();
        splice[at..].copy_from_slice(&other[at..]);
        assert!(measure(&splice, &steady).clicks(LIMITS));
        let len = (0.005 * RATE) as usize;
        let mut crossfaded = steady.clone();
        for i in at..crossfaded.len() {
            let g = ((i - at) as f32 / len as f32).min(1.0);
            crossfaded[i] = steady[i] * (1.0 - g) + other[i] * g;
        }
        let c = measure(&crossfaded, &steady);
        assert!(!c.clicks(LIMITS), "{c:?}");
    }

    #[test]
    fn a_small_step_in_quiet_music_still_clicks() {
        let steady: Vec<f32> = tone(9_600, 0).iter().map(|x| x * 0.1).collect();
        let mut stepped = steady.clone();
        for s in &mut stepped[5_000..] {
            *s += 0.02;
        }
        assert!(measure(&stepped, &steady).clicks(LIMITS));
    }

    #[test]
    fn stereo_takes_the_worse_channel() {
        let steady: Vec<f32> = tone(4_800, 0).iter().flat_map(|&x| [x, x]).collect();
        let mut switched = steady.clone();
        for frame in switched.chunks_mut(2).skip(2_000) {
            frame[1] = 0.0;
        }
        let c = measure_stereo(&switched, &steady);
        assert!(c.clicks(LIMITS), "{c:?}");
        assert_eq!(c, c.worst(measure_stereo(&steady, &steady)));
    }

    #[test]
    fn bursts_sum_over_the_window() {
        let mut x = vec![0.0; 200];
        x[100] = 1.0;
        // Second differences 1, -2, 1 around the impulse.
        assert!((loudest_burst(&x, BURST_WINDOW) - 6.0).abs() < 1e-6);
        assert!((loudest_burst(&x, 1) - 4.0).abs() < 1e-6);
        assert!((max_step(&x) - 1.0).abs() < 1e-6);
        assert!(loudest_burst(&[1.0, 2.0], 4).abs() < 1e-9);
    }
}
