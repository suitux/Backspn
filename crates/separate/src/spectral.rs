//! The spectrum the separation model reads, and the way back from the
//! spectra it returns. The model file holds only the network, so these run
//! here, on the processor, around it (on any device).
//!
//! Spectrum of one channel of a window: the window is extended by mirroring
//! (1536 samples before it, to 336 hops + 1536 after it), then again by half
//! a frame on each side; frames of 4096 samples every 1024, under a periodic
//! Hann window, scaled by 1/64; the top bin is dropped and frames 2 to 337
//! kept. The way back puts the top bin and two silent frames on each side
//! back, overlap-adds the windowed frames, divides by the summed squared
//! window and trims the extensions.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::SEGMENT;

/// Frame length.
const N: usize = 4096;
const HOP: usize = N / 4;
/// Bins the model sees (the top one is dropped).
pub const BINS: usize = N / 2;
/// Frames the model sees: one per hop of the window.
pub const FRAMES: usize = SEGMENT.div_ceil(HOP);
/// Mirrored samples before the window.
const PAD: usize = HOP / 2 * 3;
/// Frames dropped before the ones the model sees (and put back silent).
const SKIP: usize = 2;
/// Length after both extensions: `FRAMES + 2 * SKIP` frames.
const EXTENDED: usize = FRAMES * HOP + 2 * PAD + N;
/// Values in the spectrum of a window: (left re, left im, right re,
/// right im) × bins × frames.
pub const SPEC: usize = 4 * BINS * FRAMES;

/// FFT plans and the window, made once per separator.
pub struct Spectral {
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    window: Vec<f32>,
    /// The summed squared window at each sample of a hop: every sample kept
    /// is covered by four frames.
    envelope: Vec<f32>,
    threads: usize,
}

impl std::fmt::Debug for Spectral {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spectral")
            .field("threads", &self.threads)
            .finish_non_exhaustive()
    }
}

/// Periodic Hann window.
fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos()) as f32)
        .collect()
}

/// Mirrors `x` by `before` and `after` samples, the edge sample not repeated.
fn mirror(x: &[f32], before: usize, after: usize) -> Vec<f32> {
    let last = x.len() - 1;
    (0..before + x.len() + after)
        .map(|i| {
            let i = i as isize - before as isize;
            let j = if i < 0 {
                i.unsigned_abs()
            } else if i as usize > last {
                2 * last - i as usize
            } else {
                i as usize
            };
            x[j]
        })
        .collect()
}

impl Spectral {
    /// `threads`: how many channels are transformed at once.
    pub fn new(threads: usize) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let window = hann(N);
        let envelope = (0..HOP)
            .map(|i| (0..N / HOP).map(|k| window[i + k * HOP].powi(2)).sum())
            .collect();
        Self {
            forward: planner.plan_fft_forward(N),
            inverse: planner.plan_fft_inverse(N),
            window,
            envelope,
            threads: threads.max(1),
        }
    }

    /// The spectrum of a planar stereo window (`2 * SEGMENT` samples):
    /// `[channel re/im][bin][frame]`, `SPEC` values.
    pub fn spectrum(&self, planar: &[f32]) -> Vec<f32> {
        assert_eq!(planar.len(), 2 * SEGMENT, "one planar stereo window");
        let mut spec = vec![0.0f32; SPEC];
        let (left, right) = spec.split_at_mut(SPEC / 2);
        std::thread::scope(|s| {
            let run = |c: usize, out: &mut [f32]| {
                self.channel_spectrum(&planar[c * SEGMENT..(c + 1) * SEGMENT], out);
            };
            if self.threads > 1 {
                s.spawn(move || run(1, right));
                run(0, left);
            } else {
                run(0, left);
                run(1, right);
            }
        });
        spec
    }

    /// One channel: `out` is `[re/im][bin][frame]`.
    fn channel_spectrum(&self, x: &[f32], out: &mut [f32]) {
        let once = mirror(x, PAD, PAD + FRAMES * HOP - SEGMENT);
        let ext = mirror(&once, N / 2, N / 2);
        debug_assert_eq!(ext.len(), EXTENDED);
        let scale = 1.0 / (N as f32).sqrt();
        let mut input = self.forward.make_input_vec();
        let mut output = self.forward.make_output_vec();
        let mut scratch = self.forward.make_scratch_vec();
        let (re, im) = out.split_at_mut(BINS * FRAMES);
        for t in 0..FRAMES {
            let start = (t + SKIP) * HOP;
            for ((v, s), w) in input
                .iter_mut()
                .zip(&ext[start..start + N])
                .zip(&self.window)
            {
                *v = s * w;
            }
            self.forward
                .process_with_scratch(&mut input, &mut output, &mut scratch)
                .expect("buffer sizes come from the plan");
            for (f, z) in output[..BINS].iter().enumerate() {
                re[f * FRAMES + t] = z.re * scale;
                im[f * FRAMES + t] = z.im * scale;
            }
        }
    }

    /// Adds the sound of the stems' spectra (`[stem][channel re/im][bin][frame]`)
    /// to `stems` (`[stem][channel][SEGMENT]`).
    pub fn add_inverse(&self, spectra: &[f32], stems: &mut [f32]) {
        let parts = stems.len() / SEGMENT;
        assert_eq!(
            spectra.len(),
            parts * 2 * BINS * FRAMES,
            "spectra for every stem channel"
        );
        let per = parts.div_ceil(self.threads);
        std::thread::scope(|s| {
            for (outs, ins) in stems
                .chunks_mut(per * SEGMENT)
                .zip(spectra.chunks(per * 2 * BINS * FRAMES))
            {
                s.spawn(move || {
                    for (out, spec) in outs.chunks_mut(SEGMENT).zip(ins.chunks(2 * BINS * FRAMES)) {
                        self.add_channel_inverse(spec, out);
                    }
                });
            }
        });
    }

    /// One channel: `spec` is `[re/im][bin][frame]`.
    fn add_channel_inverse(&self, spec: &[f32], out: &mut [f32]) {
        let (re, im) = spec.split_at(BINS * FRAMES);
        let mut input = self.inverse.make_input_vec();
        let mut frame = self.inverse.make_output_vec();
        let mut scratch = self.inverse.make_scratch_vec();
        let mut sum = vec![0.0f32; EXTENDED];
        // realfft leaves the 1/N of the inverse out; the model's frames
        // carry 1/sqrt(N) from the forward side.
        let scale = 1.0 / (N as f32).sqrt();
        for t in 0..FRAMES {
            for (f, z) in input[..BINS].iter_mut().enumerate() {
                *z = Complex::new(re[f * FRAMES + t], im[f * FRAMES + t]);
            }
            input[0].im = 0.0;
            input[BINS] = Complex::new(0.0, 0.0);
            self.inverse
                .process_with_scratch(&mut input, &mut frame, &mut scratch)
                .expect("buffer sizes come from the plan");
            let start = (t + SKIP) * HOP;
            for ((acc, v), w) in sum[start..start + N]
                .iter_mut()
                .zip(&frame)
                .zip(&self.window)
            {
                *acc += v * w * scale;
            }
        }
        let first = N / 2 + PAD;
        for (i, o) in out.iter_mut().enumerate() {
            let n = first + i;
            *o += sum[n] / self.envelope[n % HOP];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A few tones, well below the top bin (which the model drops).
    fn tones() -> Vec<f32> {
        (0..2 * SEGMENT)
            .map(|i| {
                let t = (i % SEGMENT) as f32 / 44_100.0;
                let c = (i / SEGMENT) as f32;
                [55.0, 220.0 + 3.0 * c, 1234.5, 7000.0]
                    .iter()
                    .map(|f| 0.2 * (std::f32::consts::TAU * f * t + c).sin())
                    .sum()
            })
            .collect()
    }

    #[test]
    fn mirrors_without_repeating_the_edge() {
        assert_eq!(
            mirror(&[1.0, 2.0, 3.0], 2, 2),
            [3.0, 2.0, 1.0, 2.0, 3.0, 2.0, 1.0]
        );
    }

    #[test]
    fn the_overlapping_windows_sum_to_a_constant() {
        let sp = Spectral::new(1);
        assert!(sp.envelope.iter().all(|e| (e - 1.5).abs() < 1e-5));
    }

    #[test]
    fn a_tone_lands_in_its_bin_with_the_model_scale() {
        let sp = Spectral::new(2);
        let bin = 100;
        let planar: Vec<f32> = (0..2 * SEGMENT)
            .map(|i| (std::f32::consts::TAU * bin as f32 * (i % SEGMENT) as f32 / N as f32).cos())
            .collect();
        let spec = sp.spectrum(&planar);
        let t = FRAMES / 2;
        let mag = |c: usize, f: usize| {
            let re = spec[(2 * c) * BINS * FRAMES + f * FRAMES + t];
            let im = spec[(2 * c + 1) * BINS * FRAMES + f * FRAMES + t];
            re.hypot(im)
        };
        // sum of the window / 2, scaled by 1/sqrt(N): sqrt(N) / 4
        let want = (N as f32).sqrt() / 4.0;
        for c in 0..2 {
            assert!((mag(c, bin) - want).abs() < 1e-2 * want, "{}", mag(c, bin));
            assert!(mag(c, bin + 5) < 1e-3 * want);
        }
    }

    #[test]
    fn the_way_back_restores_the_window_away_from_its_ends() {
        let sp = Spectral::new(3);
        let planar = tones();
        let spec = sp.spectrum(&planar);
        let mut back = vec![0.0f32; 2 * SEGMENT];
        sp.add_inverse(&spec, &mut back);
        // The two frames dropped at each end leave the first and last few
        // thousand samples short; the cross-fade with the neighbouring
        // windows covers those.
        let inner = 3 * N..SEGMENT - 3 * N;
        for c in 0..2 {
            let x = &planar[c * SEGMENT..(c + 1) * SEGMENT];
            let y = &back[c * SEGMENT..(c + 1) * SEGMENT];
            let err = inner
                .clone()
                .map(|i| (x[i] - y[i]).abs())
                .fold(0.0, f32::max);
            assert!(err < 1e-4, "channel {c}: {err}");
        }
    }

    #[test]
    fn the_way_back_adds_to_what_is_there() {
        let sp = Spectral::new(2);
        let spec = vec![0.0f32; 2 * 2 * BINS * FRAMES];
        let mut stems = vec![0.25f32; 2 * SEGMENT];
        sp.add_inverse(&spec, &mut stems);
        assert!(stems.iter().all(|&v| (v - 0.25).abs() < 1e-7));
    }
}
