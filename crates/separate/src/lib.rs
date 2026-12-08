mod chunks;
pub mod device;
mod model;
mod runtime;
mod spectral;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use backspn_analysis::signal::resample_stereo;
use backspn_decode::Track;
use ort::environment::Environment;
use ort::ep::{self, ExecutionProviderDispatch};
use ort::session::Session;
use ort::session::builder::AutoDevicePolicy;
use ort::value::Tensor;

pub use chunks::{OVERLAP, OverlapAdd, SEGMENT, segments, weight};
pub use device::{Device, Gpu};
pub use model::{MODEL_FILE, MODEL_SHA256, MODEL_SIZE, MODEL_URL, download, verify};
pub use runtime::{MIN_MACOS, supported};
use spectral::{BINS, FRAMES, Spectral};

pub const STEMS: usize = 4;
pub const MODEL_RATE: u32 = 44_100;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("separation model: {0}")]
    Model(#[from] ort::Error),
    #[error("model download failed: {0}")]
    Download(String),
    #[error("the downloaded model does not match its checksum")]
    Checksum,
    #[error("cancelled")]
    Cancelled,
    #[error("generating stems needs macOS {}.{} or later", MIN_MACOS.0, MIN_MACOS.1)]
    Unsupported,
    #[error("separation runtime: {0}")]
    Runtime(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

fn environment() -> Result<Environment, Error> {
    static ENV: Mutex<Option<Environment>> = Mutex::new(None);
    let mut env = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if env.is_none() {
        *env = Some(runtime::builder()?.with_name("backspn").build()?);
    }
    Ok(env.clone().expect("set above"))
}

#[derive(Debug)]
pub struct Separator {
    session: Session,
    path: PathBuf,
    gpu: Gpu,
    /// The provider name of the graphics processor this system would use.
    gpu_name: &'static str,
    spectral: Spectral,
}

/// Threads for the spectra around the model: half the cores, at least one.
fn spectral_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1))
}

/// The model's output for one planar window (`[stem][channel][SEGMENT]`):
/// its time branch plus the sound of the spectra it returns.
fn run_model(
    session: &mut Session,
    spectral: &Spectral,
    planar: Vec<f32>,
) -> Result<Vec<f32>, Error> {
    let spec = spectral.spectrum(&planar);
    let mix = Tensor::from_array(([1usize, 2, SEGMENT], planar))?;
    let spec = Tensor::from_array(([1usize, 4, BINS, FRAMES], spec))?;
    let outputs = session.run(ort::inputs!["mix" => mix, "spec" => spec])?;
    let (_, spectra) = outputs["spec_stems"].try_extract_tensor::<f32>()?;
    let (_, wave) = outputs["wave_stems"].try_extract_tensor::<f32>()?;
    let mut stems = wave.to_vec();
    spectral.add_inverse(spectra, &mut stems);
    Ok(stems)
}

/// The model on the processor, set up as before graphics processors were
/// tried.
fn cpu_session(path: &Path) -> Result<Session, Error> {
    let env = environment()?;
    Ok(Session::builder(&env)?
        .with_auto_device(AutoDevicePolicy::PreferCPU)
        .map_err(ort::Error::from)?
        .commit_from_file(path)?)
}

/// The model on a graphics processor, through `provider`.
fn gpu_session(path: &Path, provider: ExecutionProviderDispatch) -> Result<Session, Error> {
    let env = environment()?;
    Ok(Session::builder(&env)?
        .with_execution_providers([provider])
        .map_err(ort::Error::from)?
        .commit_from_file(path)?)
}

/// Core ML on the graphics processor, as an ML program; it compiles the
/// model once (about 25 s) and keeps the result next to the model file.
#[cfg(target_os = "macos")]
fn gpu_provider(model: &Path) -> Option<(&'static str, ExecutionProviderDispatch)> {
    use ort::ep::ExecutionProvider;
    use ort::ep::coreml::{ComputeUnits, ModelFormat};
    if !ep::CoreML::is_available().unwrap_or(false) {
        return None;
    }
    let mut coreml = ep::CoreML::default()
        .with_model_format(ModelFormat::MLProgram)
        .with_compute_units(ComputeUnits::CPUAndGPU)
        .with_static_input_shapes(true);
    let cache = model.with_file_name("coreml-cache");
    if std::fs::create_dir_all(&cache).is_ok() {
        coreml = coreml.with_model_cache_dir(cache.display());
    }
    Some(("CoreML", coreml.build().error_on_failure()))
}

/// `DirectML`, when the runtime library shipped has it.
#[cfg(windows)]
fn gpu_provider(_model: &Path) -> Option<(&'static str, ExecutionProviderDispatch)> {
    use ort::ep::ExecutionProvider;
    ep::DirectML::is_available().unwrap_or(false).then(|| {
        (
            "DirectML",
            ep::DirectML::default().build().error_on_failure(),
        )
    })
}

/// CUDA, when the runtime library shipped has it.
#[cfg(all(unix, not(target_os = "macos")))]
fn gpu_provider(_model: &Path) -> Option<(&'static str, ExecutionProviderDispatch)> {
    use ort::ep::ExecutionProvider;
    ep::CUDA::is_available()
        .unwrap_or(false)
        .then(|| ("CUDA", ep::CUDA::default().build().error_on_failure()))
}

/// What the check of the graphics processor left.
enum Checked {
    Gpu(Session),
    /// The processor's session, and why the graphics processor is not used.
    Cpu(Session, String),
}

/// Loads the model on the graphics processor and checks it against the
/// processor on the check window.
fn checked_gpu(
    path: &Path,
    provider: ExecutionProviderDispatch,
    spectral: &Spectral,
) -> Result<Checked, Error> {
    let mut gpu = match gpu_session(path, provider) {
        Ok(s) => s,
        Err(e) => return Ok(Checked::Cpu(cpu_session(path)?, e.to_string())),
    };
    let mut cpu = cpu_session(path)?;
    let window = device::check_window();
    let on_cpu = run_model(&mut cpu, spectral, window.clone())?;
    let on_gpu = match run_model(&mut gpu, spectral, window) {
        Ok(out) => out,
        Err(e) => return Ok(Checked::Cpu(cpu, e.to_string())),
    };
    let db = device::match_db(&on_cpu, &on_gpu);
    Ok(match device::verdict(&on_cpu, &on_gpu) {
        Gpu::Verified => {
            log::info!("stems: the graphics processor matches the processor ({db:.0} dB)");
            Checked::Gpu(gpu)
        }
        Gpu::Missing | Gpu::Failed => Checked::Cpu(
            cpu,
            format!("its result differs from the processor's ({db:.1} dB)"),
        ),
    })
}

impl Separator {
    /// The graphics processor when the runtime has one for this system and
    /// it gives the processor's result on a check window, else the
    /// processor.
    pub fn load(path: &Path) -> Result<Self, Error> {
        Self::load_with(path, true)
    }

    /// `load`, trying the graphics processor only when `gpu` is set.
    pub fn load_with(path: &Path, gpu: bool) -> Result<Self, Error> {
        // The runtime must be told where its library is before anything asks
        // it a question (such as which graphics processor it has): asked
        // first, it looks for the library by name only and fails in an
        // installed app.
        environment()?;
        let spectral = Spectral::new(spectral_threads());
        let provider = if gpu { gpu_provider(path) } else { None };
        let Some((name, provider)) = provider else {
            return Ok(Self {
                session: cpu_session(path)?,
                path: path.to_path_buf(),
                gpu: Gpu::Missing,
                gpu_name: "",
                spectral,
            });
        };
        let (session, gpu) = match checked_gpu(path, provider, &spectral)? {
            Checked::Gpu(session) => (session, Gpu::Verified),
            Checked::Cpu(session, why) => {
                log::warn!("stems: not using the graphics processor ({name}): {why}");
                (session, Gpu::Failed)
            }
        };
        Ok(Self {
            session,
            path: path.to_path_buf(),
            gpu,
            gpu_name: name,
            spectral,
        })
    }

    /// Where the next window runs.
    pub fn device(&self) -> Device {
        device::choose(self.gpu, self.gpu_name)
    }

    /// The stems of one planar window; a failed or unusable run on the
    /// graphics processor is run again on the processor, which then does
    /// the rest.
    fn model(&mut self, planar: Vec<f32>) -> Result<Vec<f32>, Error> {
        if !matches!(self.device(), Device::Gpu(_)) {
            return run_model(&mut self.session, &self.spectral, planar);
        }
        let why = match run_model(&mut self.session, &self.spectral, planar.clone()) {
            Ok(stems) if device::is_finite(&stems) => return Ok(stems),
            Ok(_) => "it returned values that are not numbers".to_string(),
            Err(e) => e.to_string(),
        };
        log::warn!(
            "stems: the graphics processor ({}) failed, using the processor from now on: {why}",
            self.gpu_name
        );
        self.session = cpu_session(&self.path)?;
        self.gpu = Gpu::Failed;
        run_model(&mut self.session, &self.spectral, planar)
    }

    pub fn separate(
        &mut self,
        mix: &[f32],
        progress: &mut dyn FnMut(f32),
        cancel: &AtomicBool,
    ) -> Result<[Vec<f32>; STEMS], Error> {
        let frames = mix.len() / 2;
        let parts = segments(frames);
        let mut sum = OverlapAdd::new(STEMS, 2, frames);
        let mut planar = vec![0.0f32; 2 * SEGMENT];
        for (n, seg) in parts.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            planar.fill(0.0);
            for i in 0..seg.len() {
                planar[i] = mix[(seg.start + i) * 2];
                planar[SEGMENT + i] = mix[(seg.start + i) * 2 + 1];
            }
            let stems = self.model(planar.clone())?;
            sum.add(seg, |t, c, i| stems[(t * 2 + c) * SEGMENT + i]);
            progress((n + 1) as f32 / parts.len() as f32);
        }
        let tracks = sum.finish();
        Ok(tracks.try_into().expect("STEMS tracks"))
    }

    pub fn separate_track(
        &mut self,
        track: &Track,
        progress: &mut dyn FnMut(f32),
        cancel: &AtomicBool,
    ) -> Result<[Vec<f32>; STEMS], Error> {
        let rate = track.sample_rate();
        let mix = resample_stereo(track.samples(), rate, MODEL_RATE);
        let stems = self.separate(&mix, progress, cancel)?;
        Ok(stems.map(|s| {
            let mut back = resample_stereo(&s, MODEL_RATE, rate);
            back.resize(track.samples().len(), 0.0);
            back
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_with_the_real_model() {
        let Some(path) = std::env::var_os("BACKSPN_STEM_MODEL") else {
            return;
        };
        let mut sep = Separator::load(Path::new(&path)).unwrap();
        let frames = 3 * MODEL_RATE as usize;
        let mix: Vec<f32> = (0..frames)
            .flat_map(|i| {
                let x = 0.4 * (std::f32::consts::TAU * 55.0 * i as f32 / 44_100.0).sin();
                [x, x]
            })
            .collect();
        let stems = sep
            .separate(&mix, &mut |_| {}, &AtomicBool::new(false))
            .unwrap();
        let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        assert!(stems.iter().all(|s| s.len() == mix.len()));
        assert!(
            rms(&stems[1]) > rms(&stems[3]),
            "bass {} vocals {}",
            rms(&stems[1]),
            rms(&stems[3])
        );
    }

    /// Opt-in, on a system with a graphics processor:
    /// `BACKSPN_STEM_MODEL=…/htdemucs_core.onnx [BACKSPN_STEM_AUDIO=<a copy
    /// of a track>] cargo test -p backspn-separate --lib -- --ignored graphics`
    #[test]
    #[ignore = "needs the model (BACKSPN_STEM_MODEL) and a graphics processor"]
    fn the_graphics_processor_gives_the_processors_stems() {
        let model = std::env::var_os("BACKSPN_STEM_MODEL").expect("BACKSPN_STEM_MODEL");
        let model = Path::new(&model);
        let track = if let Some(file) = std::env::var_os("BACKSPN_STEM_AUDIO") {
            let t = backspn_decode::decode_file(Path::new(&file)).unwrap();
            let len = (20 * t.sample_rate() as usize * 2).min(t.samples().len());
            Track::from_stereo(t.sample_rate(), t.samples()[..len].to_vec())
        } else {
            let planar = device::check_window();
            let (l, r) = planar.split_at(SEGMENT);
            let mix = l.iter().zip(r).flat_map(|(&a, &b)| [a, b]).collect();
            Track::from_stereo(MODEL_RATE, mix)
        };
        let separate = |gpu: bool| {
            let mut sep = Separator::load_with(model, gpu).unwrap();
            let device = sep.device();
            let stems = sep
                .separate_track(&track, &mut |_| {}, &AtomicBool::new(false))
                .unwrap();
            (device, stems)
        };
        let (device, on_gpu) = separate(true);
        assert!(
            matches!(device, Device::Gpu(_)),
            "separated on the {device}"
        );
        let (_, on_cpu) = separate(false);
        for (t, (c, g)) in on_cpu.iter().zip(&on_gpu).enumerate() {
            eprintln!("stem {t}: {:.1} dB", device::match_db(c, g));
        }
        let all = device::match_db(&on_cpu.concat(), &on_gpu.concat());
        assert!(all > 60.0, "the stems differ: {all:.1} dB");
    }

    #[test]
    fn separated_stems_match_a_factory_stem_file() {
        let Some(model) = std::env::var_os("BACKSPN_STEM_MODEL") else {
            return;
        };
        let Some(dir) = std::env::var_os("BACKSPN_STEM_FILES") else {
            return;
        };
        let dir = std::path::Path::new(&dir);
        let Some(file) = std::fs::read_dir(dir).ok().and_then(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| p.to_string_lossy().ends_with(".stem.mp4"))
        }) else {
            return;
        };
        let mix = backspn_decode::decode_file(&file).unwrap();
        let theirs = backspn_decode::decode_stems(&file).unwrap();
        let len = (20 * mix.sample_rate() as usize * 2).min(mix.samples().len());
        let part = Track::from_stereo(mix.sample_rate(), mix.samples()[..len].to_vec());
        let ours = Separator::load(Path::new(&model))
            .unwrap()
            .separate_track(&part, &mut |_| {}, &AtomicBool::new(false))
            .unwrap();
        let corr = |a: &[f32], b: &[f32]| {
            let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            let n = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>().sqrt();
            dot / (n(a) * n(&b[..a.len()]) + 1e-9)
        };
        let drums = corr(&ours[0], &theirs[0].samples()[..len]);
        assert!(drums > 0.7, "drums {drums}");
        let sum: Vec<f32> = (0..len).map(|i| ours.iter().map(|s| s[i]).sum()).collect();
        let whole = corr(&sum, &mix.samples()[..len]);
        assert!(whole > 0.95, "sum {whole}");
    }
}
