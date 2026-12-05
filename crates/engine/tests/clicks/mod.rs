//! The rig for the switch click battery: test sounds, a renderer, and a
//! switch played against the same set played on without it.

use std::sync::Arc;

use backspn_dsp::click::{Click, measure_stereo};
use backspn_engine::{
    Command, Controller, DeckCommand, Grid, MixerCommand, Renderer, Stems, Track, channel,
};

/// The tracks' rate; the output runs at it or at 48 kHz (resampled).
pub const SOURCE_RATE: u32 = 44_100;
pub const BPM: f64 = 120.0;
const TRACK_S: usize = 24;
/// Played before anything is measured: smoothers and stretchers settle.
const WARM_UP_S: f64 = 0.25;
/// Output channels: the master on 0 and 1, the headphones on 2 and 3.
const OUT_CHANNELS: usize = 4;

pub const RATES: [u32; 2] = [44_100, 48_000];
pub const BLOCKS: [usize; 4] = [64, 256, 512, 1024];

/// The sounds the switches play.
#[derive(Debug)]
pub struct Media {
    /// A low tone, a mid tone and a little hiss.
    pub tones: Arc<Track>,
    /// A kick on every beat over a quiet mid tone.
    pub kick: Arc<Track>,
    /// Kick, bass, mid tone and hiss as four stems.
    pub stems: Arc<Stems>,
    /// Another track, to load over a playing one.
    pub other: Arc<Track>,
}

struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 9) as f32 / (1 << 23) as f32 - 0.5
    }
}

fn sine(hz: f64, t: f64) -> f32 {
    (std::f64::consts::TAU * hz * t).sin() as f32
}

/// A kick: a 2 ms rise, a fall in pitch from 150 to 50 Hz, a 120 ms decay.
fn kick(t: f64) -> f32 {
    let beat = 60.0 / BPM;
    let t = t.rem_euclid(beat);
    let rise = (t / 0.002).min(1.0);
    let phase = 50.0 * t + 100.0 * 0.03 * (1.0 - (-t / 0.03).exp());
    let rise = (rise * std::f64::consts::FRAC_PI_2).sin().powi(2);
    (rise * (-t / 0.12).exp() * (std::f64::consts::TAU * phase).sin()) as f32
}

fn track(f: impl Fn(f64, usize, &mut Noise) -> f32) -> Track {
    let mut noise = Noise(0x2545_f491);
    let frames = SOURCE_RATE as usize * TRACK_S;
    let samples = (0..frames)
        .flat_map(|i| {
            let t = i as f64 / f64::from(SOURCE_RATE);
            [f(t, 0, &mut noise), f(t, 1, &mut noise)]
        })
        .collect();
    Track::from_stereo(SOURCE_RATE, samples)
}

impl Media {
    pub fn new() -> Self {
        // 61.7 Hz and 997 Hz: no whole number of periods in a beat, so
        // jumps land out of phase.
        let bass = |t: f64, _: usize, _: &mut Noise| 0.3 * sine(61.7, t);
        let mid = |t: f64, ch: usize, _: &mut Noise| 0.15 * sine(997.0, t + ch as f64 * 1e-4);
        let hiss = |_: f64, _: usize, n: &mut Noise| 0.008 * n.next();
        let kick_stem = |t: f64, _: usize, _: &mut Noise| 0.45 * kick(t);
        Self {
            tones: Arc::new(track(|t, ch, n| {
                bass(t, ch, n) + mid(t, ch, n) + hiss(t, ch, n)
            })),
            kick: Arc::new(track(|t, ch, n| {
                kick_stem(t, ch, n) + 0.3 * mid(t, ch, n) + hiss(t, ch, n)
            })),
            stems: Arc::new(Stems([
                track(kick_stem),
                track(bass),
                track(mid),
                track(hiss),
            ])),
            other: Arc::new(track(|t, _, _| {
                0.3 * sine(83.0, t) + 0.1 * sine(1_510.0, t)
            })),
        }
    }
}

/// Commands, then `ms` of sound.
#[derive(Debug)]
pub struct Step {
    pub commands: Vec<Command>,
    pub ms: f64,
}

pub fn step(commands: impl IntoIterator<Item = Command>, ms: f64) -> Step {
    Step {
        commands: commands.into_iter().collect(),
        ms,
    }
}

pub fn deck(d: usize, c: DeckCommand) -> Command {
    Command::Deck(d, c)
}

pub fn mixer(c: MixerCommand) -> Command {
    Command::Mixer(c)
}

/// Where the switch is heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bus {
    Master,
    Headphones,
}

/// A switch: the set before it (both takes), and the steps measured (only
/// the switched take acts on them).
#[derive(Debug)]
pub struct Script {
    pub setup: Vec<Command>,
    pub steps: Vec<Step>,
}

/// A switch, its script written anew for each take.
pub struct Case {
    pub name: String,
    pub bus: Bus,
    /// The switch sweeps a resonant filter: the level rises on the way
    /// (bigger steps, smoothly), so only a burst of highs is a click.
    pub sweeps: bool,
    pub script: Box<dyn Fn() -> Script>,
}

/// How a case is played: the output rate, the block, and blocks played
/// before the switch (where in the music it lands).
#[derive(Debug, Clone, Copy)]
pub struct Take {
    pub rate: u32,
    pub block: usize,
    pub lead_blocks: usize,
}

/// `n` takes for case number `index`: the rates and blocks taken in turn,
/// the lead picked at random (the same each run).
pub fn takes(index: usize, n: usize) -> Vec<Take> {
    let mut noise = Noise(0x9e37_79b9 ^ index as u32);
    (0..n)
        .map(|k| {
            let combo = index * n + k;
            let block = BLOCKS[combo % BLOCKS.len()];
            let rate = RATES[(combo / BLOCKS.len() + index) % RATES.len()];
            // Up to about 60 ms more lead, in whole blocks.
            let max_lead = (rate as usize * 6 / 100 / block).max(1);
            let lead_blocks = ((noise.next() + 0.5) * max_lead as f32) as usize;
            Take {
                rate,
                block,
                lead_blocks,
            }
        })
        .collect()
}

struct Rig {
    renderer: Renderer,
    controller: Controller,
    take: Take,
    out: Vec<f32>,
}

impl Rig {
    fn new(take: Take) -> Self {
        let (renderer, controller) = channel(take.rate);
        Self {
            renderer,
            controller,
            take,
            out: vec![0.0; take.block * OUT_CHANNELS],
        }
    }

    fn send(&mut self, command: Command) {
        self.controller.send(command).expect("command queue full");
        // Takes the state the renderer published, as the app would.
        let _ = self.controller.state();
    }

    /// Plays about `ms` (whole blocks); the bus's samples, interleaved.
    fn play(&mut self, ms: f64, bus: Bus, into: &mut Vec<f32>) {
        let frames = (ms / 1000.0 * f64::from(self.take.rate)).ceil() as usize;
        let blocks = frames.div_ceil(self.take.block).max(1);
        let pick = match bus {
            Bus::Master => 0,
            Bus::Headphones => 2,
        };
        for _ in 0..blocks {
            self.renderer
                .render(&mut self.out, OUT_CHANNELS, Some((2, 3)));
            for frame in self.out.as_chunks::<OUT_CHANNELS>().0 {
                into.extend_from_slice(&frame[pick..pick + 2]);
            }
            self.controller.collect_garbage();
        }
    }
}

/// Plays `case` in `take`, with the switch or without; the measured part.
pub fn play(case: &Case, take: Take, switched: bool) -> Vec<f32> {
    let mut rig = Rig::new(take);
    let script = (case.script)();
    for c in script.setup {
        rig.send(c);
    }
    let lead_ms =
        WARM_UP_S * 1000.0 + (take.lead_blocks * take.block) as f64 * 1000.0 / f64::from(take.rate);
    let mut unused = Vec::new();
    rig.play(lead_ms, case.bus, &mut unused);
    let mut measured = Vec::new();
    for s in script.steps {
        if switched {
            for c in s.commands {
                rig.send(c);
            }
        }
        rig.play(s.ms, case.bus, &mut measured);
    }
    measured
}

/// The worst click of `case` over `takes`.
pub fn measure_case(case: &Case, takes: &[Take]) -> Click {
    let click = takes
        .iter()
        .map(|&take| {
            let switched = play(case, take, true);
            let steady = play(case, take, false);
            measure_stereo(&switched, &steady)
        })
        .reduce(Click::worst)
        .expect("at least one take");
    if case.sweeps {
        Click {
            step_ratio: 1.0,
            ..click
        }
    } else {
        click
    }
}

/// A deck playing `material` (a track or stems) at 120 BPM from 4 s.
pub fn playing(d: usize, load: DeckCommand) -> Vec<Command> {
    [
        load,
        DeckCommand::SetGrid(Some(Grid::new(BPM, 0.0))),
        DeckCommand::Seek { seconds: 4.0 },
        DeckCommand::Play,
    ]
    .into_iter()
    .map(|c| deck(d, c))
    .collect()
}
