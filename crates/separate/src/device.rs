//! Where separation runs: the graphics processor when the runtime has one
//! for this system and it gives the processor's result, else the processor.

/// Where the model runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    /// A graphics processor, through the runtime's provider of that name.
    Gpu(&'static str),
    /// The processor.
    Cpu,
}

impl std::fmt::Display for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Gpu(name) => write!(f, "graphics processor ({name})"),
            Self::Cpu => write!(f, "processor"),
        }
    }
}

/// What is known of the graphics processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gpu {
    /// The runtime has no provider for one on this system.
    Missing,
    /// It loaded the model and matched the processor on the check window.
    Verified,
    /// It did not load the model, did not match, or failed a run: the
    /// processor does the rest of this session's work.
    Failed,
}

/// Lowest agreement with the processor, over all stems, for the graphics
/// processor to be used. Measured on Core ML: 72-86 dB (float differences);
/// a broken provider gives noise or silence (below 10 dB).
pub const MIN_MATCH_DB: f64 = 40.0;

/// The device for the next run.
pub fn choose(gpu: Gpu, name: &'static str) -> Device {
    match gpu {
        Gpu::Verified => Device::Gpu(name),
        Gpu::Missing | Gpu::Failed => Device::Cpu,
    }
}

/// How closely `other` matches `reference`, in dB (signal to difference);
/// infinite when equal, NaN when either holds a non-finite value.
pub fn match_db(reference: &[f32], other: &[f32]) -> f64 {
    assert_eq!(reference.len(), other.len(), "same shape");
    let (mut signal, mut diff) = (0.0f64, 0.0f64);
    for (&r, &o) in reference.iter().zip(other) {
        signal += f64::from(r).powi(2);
        diff += (f64::from(r) - f64::from(o)).powi(2);
    }
    if !(signal.is_finite() && diff.is_finite()) {
        return f64::NAN;
    }
    10.0 * (signal / diff).log10()
}

/// The graphics processor's verdict from its output and the processor's on
/// the same window.
pub fn verdict(cpu: &[f32], gpu: &[f32]) -> Gpu {
    let db = match_db(cpu, gpu);
    if db >= MIN_MATCH_DB {
        Gpu::Verified
    } else {
        Gpu::Failed
    }
}

/// The window both devices separate before the graphics processor is used:
/// planar stereo, a bass line, a chord, a beat-like burst and some noise,
/// so every stem gets something.
pub fn check_window() -> Vec<f32> {
    let mut state = 0x2545_f491_u32;
    (0..2 * crate::SEGMENT)
        .map(|i| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (state >> 8) as f32 / (1u32 << 24) as f32 - 0.5;
            let t = (i % crate::SEGMENT) as f32 / crate::MODEL_RATE as f32;
            let tone = |f: f32| (std::f32::consts::TAU * f * t).sin();
            let beat = (-(t * 2.0).fract() * 30.0).exp();
            0.25 * tone(55.0) + 0.1 * (tone(440.0) + tone(554.4) + tone(659.3)) + 0.3 * beat * noise
        })
        .collect()
}

/// Whether a run's output can be used (no NaN or infinity).
pub fn is_finite(output: &[f32]) -> bool {
    output.iter().all(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gpu_only_when_verified() {
        assert_eq!(choose(Gpu::Verified, "CoreML"), Device::Gpu("CoreML"));
        assert_eq!(choose(Gpu::Missing, "CoreML"), Device::Cpu);
        assert_eq!(choose(Gpu::Failed, "CoreML"), Device::Cpu);
    }

    #[test]
    fn matches_within_float_differences() {
        let cpu: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.01).sin()).collect();
        let close: Vec<f32> = cpu.iter().map(|v| v * (1.0 + 1e-5)).collect();
        assert!(match_db(&cpu, &close) > 90.0);
        assert_eq!(verdict(&cpu, &close), Gpu::Verified);
        assert!(match_db(&cpu, &cpu).is_infinite());
        assert_eq!(verdict(&cpu, &cpu), Gpu::Verified);
    }

    #[test]
    fn refuses_silence_noise_and_nan() {
        let cpu: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.01).sin()).collect();
        assert_eq!(verdict(&cpu, &vec![0.0; 1000]), Gpu::Failed);
        let off: Vec<f32> = cpu.iter().map(|v| v * 0.9).collect();
        assert_eq!(verdict(&cpu, &off), Gpu::Failed, "20 dB");
        let mut nan = cpu.clone();
        nan[3] = f32::NAN;
        assert!(match_db(&cpu, &nan).is_nan());
        assert_eq!(verdict(&cpu, &nan), Gpu::Failed);
        assert!(!is_finite(&nan) && is_finite(&cpu));
    }

    #[test]
    fn the_check_window_is_one_loud_planar_window() {
        let w = check_window();
        assert_eq!(w.len(), 2 * crate::SEGMENT);
        assert_eq!(w, check_window(), "the same every time");
        let peak = w.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak > 0.3 && peak < 1.0, "{peak}");
    }

    #[test]
    fn names_the_device_for_the_log() {
        assert_eq!(
            Device::Gpu("CoreML").to_string(),
            "graphics processor (CoreML)"
        );
        assert_eq!(Device::Cpu.to_string(), "processor");
    }
}
