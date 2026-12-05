//! Band-limited reading of a track at a fractional position.
//!
//! A Kaiser-windowed sinc, tabulated once. When the deck reads faster than the
//! output rate (pitch up, scratching, a file at a higher rate than the device),
//! the kernel is widened so content above the output's Nyquist frequency is
//! filtered out instead of folding back as aliases. Read at the source's
//! own rate on one of its frames, the frame comes out as it is.

/// Zero crossings on each side of the kernel at full bandwidth.
const HALF: usize = 16;
/// Table points per zero crossing.
const OVERSAMPLE: usize = 256;
/// Kaiser window shape: about 90 dB of stopband.
const BETA: f64 = 9.0;
/// Passband edge as a fraction of the slower side's Nyquist frequency.
const PASSBAND: f64 = 0.97;
/// Fastest read speed filtered properly; faster reads reuse this kernel width.
const MAX_SPEED: f64 = 8.0;

#[derive(Debug)]
pub struct Kernel {
    table: Box<[f32]>,
}

impl Kernel {
    /// Builds the table. Allocates: call it outside the audio callback.
    pub fn new() -> Self {
        let len = HALF * OVERSAMPLE + 2;
        let norm = bessel_i0(BETA);
        let table = (0..len)
            .map(|i| {
                let t = i as f64 / OVERSAMPLE as f64;
                if t >= HALF as f64 {
                    return 0.0;
                }
                let x = t / HALF as f64;
                let window = bessel_i0(BETA * (1.0 - x * x).sqrt()) / norm;
                (sinc(t) * window) as f32
            })
            .collect();
        Self { table }
    }

    /// The stereo frame at `pos` (in source frames) of the material read by
    /// `frame`, filtered for reading at `speed` source frames per output
    /// frame.
    #[inline]
    pub fn sample(&self, frame: impl Fn(isize) -> [f32; 2], pos: f64, speed: f64) -> [f32; 2] {
        if (speed.abs() - 1.0).abs() < f64::EPSILON && pos.fract() == 0.0 {
            return frame(pos as isize);
        }
        let cutoff = PASSBAND / speed.abs().clamp(1.0, MAX_SPEED);
        let reach = HALF as f64 / cutoff;
        let first = (pos - reach).floor() as isize + 1;
        let last = (pos + reach).floor() as isize;
        let scale = cutoff * OVERSAMPLE as f64;
        let mut acc = [0.0f32; 2];
        let mut total = 0.0f32;
        for k in first..=last {
            let t = ((k as f64 - pos).abs() * scale) as f32;
            let index = t as usize;
            if index + 1 >= self.table.len() {
                continue;
            }
            let frac = t - index as f32;
            let weight = self.table[index] + (self.table[index + 1] - self.table[index]) * frac;
            let [l, r] = frame(k);
            acc[0] += l * weight;
            acc[1] += r * weight;
            total += weight;
        }
        // Normalised per sample: a constant signal comes out exactly constant.
        if total == 0.0 {
            return [0.0; 2];
        }
        [acc[0] / total, acc[1] / total]
    }
}

impl Default for Kernel {
    fn default() -> Self {
        Self::new()
    }
}

fn sinc(t: f64) -> f64 {
    if t == 0.0 {
        1.0
    } else {
        let x = std::f64::consts::PI * t;
        x.sin() / x
    }
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..50u32 {
        term *= half / f64::from(k);
        sum += term * term;
        if term * term < sum * 1e-17 {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;

    /// A tone of `cycles` per source frame, both channels.
    fn tone(cycles: f64) -> impl Fn(isize) -> [f32; 2] {
        move |k| {
            let v = (TAU * cycles * k as f64).sin() as f32;
            [v, v]
        }
    }

    /// The RMS of `n` frames read from `frame` at `speed`, starting at a
    /// fractional place.
    fn rms(kernel: &Kernel, frame: impl Fn(isize) -> [f32; 2], speed: f64, n: usize) -> f64 {
        let sum: f64 = (0..n)
            .map(|i| {
                let pos = 1_000.37 + i as f64 * speed;
                f64::from(kernel.sample(&frame, pos, speed)[0]).powi(2)
            })
            .sum();
        (sum / n as f64).sqrt()
    }

    fn db(ratio: f64) -> f64 {
        20.0 * ratio.log10()
    }

    #[test]
    fn a_constant_comes_out_exactly() {
        let kernel = Kernel::new();
        for speed in [0.3, 1.0, 1.06, -1.5, 2.5, 8.0, 20.0] {
            for pos in [10.0, 100.25, 1_000.7] {
                assert_eq!(kernel.sample(|_| [0.5, -0.25], pos, speed), [0.5, -0.25]);
            }
        }
    }

    #[test]
    fn at_the_source_rate_a_frame_comes_out_as_it_is() {
        let kernel = Kernel::new();
        let frame = |k: isize| {
            let v = (k as f32 * 0.7).sin();
            [v, -v]
        };
        for pos in [0.0, 17.0, 12_345.0] {
            for speed in [1.0, -1.0] {
                assert_eq!(kernel.sample(frame, pos, speed), frame(pos as isize));
            }
        }
    }

    #[test]
    fn a_line_stays_on_the_line() {
        let kernel = Kernel::new();
        let [l, r] = kernel.sample(|k| [k as f32 / 1_000.0, 1.0], 100.25, 1.0);
        assert!((l - 0.100_25).abs() < 1e-5, "{l}");
        assert!((r - 1.0).abs() < 1e-6, "{r}");
    }

    #[test]
    fn tones_in_the_passband_keep_their_level() {
        let kernel = Kernel::new();
        for (cycles, speed) in [(0.05, 1.06), (0.3, 1.06), (0.2, 0.92), (0.1, 2.0)] {
            let level = db(rms(&kernel, tone(cycles), speed, 4_096) * 2f64.sqrt());
            assert!(level.abs() < 0.01, "{cycles} at {speed}: {level:+.3} dB");
        }
    }

    /// Read faster than the source, a tone above the output's Nyquist
    /// frequency would fold back: from 1.2 times it, it is filtered out
    /// instead (closer to it, the filter is still on its way down).
    #[test]
    fn tones_above_the_output_nyquist_do_not_fold_back() {
        let kernel = Kernel::new();
        for speed in [1.5, 2.0, 4.0, 8.0] {
            let cycles = 1.2 * 0.5 / speed;
            let level = db(rms(&kernel, tone(cycles), speed, 4_096) * 2f64.sqrt());
            assert!(level < -90.0, "{cycles} at {speed}: {level:+.1} dB");
        }
    }
}
