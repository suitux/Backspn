//! Renders the channels' sources side by side on worker threads.
//!
//! Each callback, every channel that plays a deck or a sample deck renders
//! it (reading, stems, keylock) and puts it through its stem controls on a
//! core of its own: a queue that the workers and the audio thread empty
//! together. The audio thread waits until every channel is back, then runs
//! what needs them all (the effect units, the mixer, the master). A channel
//! runs exactly the same code whichever thread takes it, so the output is
//! the same, bit for bit, as rendering the channels one after the other.
//!
//! No locks and no allocations on the audio thread or the workers: a
//! channel's deck, sample deck and stem controls are moved into a box made
//! at start (their places in the renderer hold the box's spares meanwhile),
//! the box travels through fixed-size lock-free queues, and everything is
//! moved back once rendered. Idle workers sleep and are woken when there is
//! work; the audio thread waits by spinning, and renders whatever channel
//! no worker has taken yet itself.

use std::any::Any;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::Thread;

use backspn_deck::{Deck, STEMS};
use backspn_mixer::FilterModel;
use backspn_mixer::stem_strip::StemStrip;
use backspn_sampler::SampleDeck;
use crossbeam_queue::ArrayQueue;

use crate::{DECKS, MAX_BLOCK_FRAMES};

/// Spins of the waiting audio thread before it starts yielding its core.
const SPINS_BEFORE_YIELD: u32 = 1 << 14;

/// What a channel plays this callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// Nothing to render here (a live input).
    None,
    Deck,
    Sample,
}

/// The parts of the renderer a channel's rendering works on.
pub(crate) struct Channels<'a> {
    pub decks: &'a mut [Deck; DECKS],
    pub samples: &'a mut [Option<Box<SampleDeck>>; DECKS],
    pub strips: &'a mut [StemStrip; DECKS],
}

/// One channel's rendering: its parts while they are out, and its output.
struct ChannelWork {
    index: usize,
    source: Source,
    deck: Deck,
    sample: Option<Box<SampleDeck>>,
    strip: StemStrip,
    stems: [Box<[f32]>; STEMS],
    /// The channel's sound, and its stems' share that skips the effects.
    out: Box<[f32]>,
    bypass: Box<[f32]>,
    len: usize,
    filter: (FilterModel, f32),
    /// Why the rendering failed on a worker, to fail on the audio thread.
    panic: Option<Box<dyn Any + Send>>,
}

impl ChannelWork {
    fn new(index: usize, sample_rate: u32) -> Self {
        let buffer = || vec![0.0f32; 2 * MAX_BLOCK_FRAMES].into_boxed_slice();
        Self {
            index,
            source: Source::None,
            deck: Deck::new(sample_rate),
            sample: None,
            strip: StemStrip::new(f64::from(sample_rate)),
            stems: std::array::from_fn(|_| buffer()),
            out: buffer(),
            bypass: buffer(),
            len: 0,
            filter: (FilterModel::default(), 0.0),
            panic: None,
        }
    }

    /// Swaps the channel's parts with the box's.
    fn swap(&mut self, channels: &mut Channels<'_>) {
        let i = self.index;
        match self.source {
            Source::None => {}
            Source::Deck => std::mem::swap(&mut channels.decks[i], &mut self.deck),
            Source::Sample => std::mem::swap(&mut channels.samples[i], &mut self.sample),
        }
        std::mem::swap(&mut channels.strips[i], &mut self.strip);
    }

    fn run(&mut self) {
        #[cfg(test)]
        assert!(
            tests::FAIL.load(Ordering::Relaxed) != self.len,
            "a channel's render fails"
        );
        render(
            self.source,
            &mut self.deck,
            self.sample.as_deref_mut(),
            &mut self.strip,
            &mut Buffers {
                stems: &mut self.stems,
                out: &mut self.out,
                bypass: &mut self.bypass,
            },
            self.len,
            self.filter,
        );
    }

    /// `run`, keeping a panic in `panic` (raised again on the audio thread
    /// once every box is back), whichever thread renders it.
    fn run_caught(&mut self) {
        self.panic = std::panic::catch_unwind(AssertUnwindSafe(|| self.run())).err();
    }
}

struct Buffers<'a> {
    stems: &'a mut [Box<[f32]>; STEMS],
    out: &'a mut [f32],
    bypass: &'a mut [f32],
}

/// Renders `len` samples of a channel's source into `buffers.out` (and the
/// stems' bypass share into `buffers.bypass`).
fn render(
    source: Source,
    deck: &mut Deck,
    sample: Option<&mut SampleDeck>,
    strip: &mut StemStrip,
    buffers: &mut Buffers<'_>,
    len: usize,
    filter: (FilterModel, f32),
) {
    let [a, b, c, d] = &mut *buffers.stems;
    let mut stems = [&mut a[..len], &mut b[..len], &mut c[..len], &mut d[..len]];
    let (out, bypass) = (&mut buffers.out[..len], &mut buffers.bypass[..len]);
    match source {
        Source::None => {}
        Source::Sample => {
            if let Some(sample) = sample {
                sample.process(&mut stems);
            }
            strip.process(&mut stems, out, bypass, filter);
        }
        Source::Deck if deck.has_stems() => {
            deck.process_layers(&mut stems);
            strip.process(&mut stems, out, bypass, filter);
        }
        Source::Deck => deck.process(out),
    }
}

struct Shared {
    todo: ArrayQueue<Box<ChannelWork>>,
    done: ArrayQueue<Box<ChannelWork>>,
    stop: AtomicBool,
    /// Workers that take channels.
    ready: AtomicUsize,
}

/// What a worker needs to take channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Real-time priority, like the audio thread's: a worker that does not
    /// get it takes nothing, since any other program could hold it, and
    /// the block with it, back. With none left the audio thread renders
    /// every channel.
    RealTime,
    /// Whatever it gets. For tests and measures.
    Any,
}

/// The worker threads and every channel's rendering box.
pub(crate) struct ChannelWorkers {
    shared: Arc<Shared>,
    threads: Box<[Thread]>,
    work: [Option<Box<ChannelWork>>; DECKS],
    /// Off: the audio thread renders every channel.
    side_by_side: bool,
}

impl std::fmt::Debug for ChannelWorkers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelWorkers")
            .field("threads", &self.threads.len())
            .finish_non_exhaustive()
    }
}

impl ChannelWorkers {
    /// Starts `threads` workers (none: the audio thread renders every
    /// channel), at real-time priority for a device calling back every
    /// `period_frames` frames. Allocates and spawns: never on the audio
    /// thread.
    pub(crate) fn new(
        sample_rate: u32,
        threads: usize,
        period_frames: u32,
        priority: Priority,
    ) -> Self {
        let shared = Arc::new(Shared {
            todo: ArrayQueue::new(DECKS),
            done: ArrayQueue::new(DECKS),
            stop: AtomicBool::new(false),
            ready: AtomicUsize::new(0),
        });
        let threads: Box<[Thread]> = (0..threads)
            .filter_map(|i| {
                let shared = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name(format!("backspn-channel-{i}"))
                    .spawn(move || work(&shared, sample_rate, period_frames, priority))
                    .inspect_err(|e| log::error!("could not start channel worker {i}: {e}"))
                    .ok()
                    .map(|handle| handle.thread().clone())
            })
            .collect();
        if priority == Priority::Any {
            // Counted here, not as each one starts: the same from the first block.
            shared.ready.store(threads.len(), Ordering::Release);
        }
        Self {
            shared,
            threads,
            work: std::array::from_fn(|i| Some(Box::new(ChannelWork::new(i, sample_rate)))),
            side_by_side: true,
        }
    }

    /// Whether the workers take channels (they do at start); off, the audio
    /// thread renders every channel and the workers sleep.
    pub(crate) fn set_side_by_side(&mut self, on: bool) {
        self.side_by_side = on;
    }

    /// The workers to start by default (`worker_count`) on this machine.
    pub(crate) fn default_threads() -> usize {
        static PERFORMANCE: OnceLock<Option<usize>> = OnceLock::new();
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        worker_count(cores, *PERFORMANCE.get_or_init(performance_cores))
    }

    /// Renders `frames` frames of every channel's `sources`, side by side
    /// when more than one has something to play. Afterwards `output` holds
    /// what each rendered.
    pub(crate) fn render(
        &mut self,
        channels: &mut Channels<'_>,
        sources: [Source; DECKS],
        filter: (FilterModel, f32),
        frames: usize,
    ) {
        let len = 2 * frames;
        let busy: [bool; DECKS] = std::array::from_fn(|i| match sources[i] {
            Source::None => false,
            Source::Deck => channels.decks[i].state().loaded,
            Source::Sample => true,
        });
        let side_by_side = self.side_by_side
            && self.shared.ready.load(Ordering::Acquire) > 0
            && busy.iter().filter(|&&b| b).count() > 1;
        let mut sent = 0usize;
        for i in 0..DECKS {
            let Some(work) = &mut self.work[i] else {
                continue;
            };
            (work.source, work.len, work.filter) = (sources[i], len, filter);
            if sources[i] == Source::None {
                continue;
            }
            if !(side_by_side && busy[i]) {
                // In place: silence costs nothing, and one channel alone
                // gains nothing from a worker.
                render(
                    sources[i],
                    &mut channels.decks[i],
                    channels.samples[i].as_deref_mut(),
                    &mut channels.strips[i],
                    &mut Buffers {
                        stems: &mut work.stems,
                        out: &mut work.out,
                        bypass: &mut work.bypass,
                    },
                    len,
                    filter,
                );
                continue;
            }
            let Some(mut work) = self.work[i].take() else {
                continue;
            };
            work.swap(channels);
            match self.shared.todo.push(work) {
                Ok(()) => sent += 1,
                // Cannot happen (the queue holds every channel): render here.
                Err(mut work) => {
                    work.run_caught();
                    self.finish(channels, work);
                }
            }
        }
        // The audio thread renders one channel itself.
        for thread in self.threads.iter().take(sent.saturating_sub(1)) {
            thread.unpark();
        }
        while let Some(mut work) = self.shared.todo.pop() {
            sent -= 1;
            // Caught like on a worker: the box goes back, the panic is raised after.
            work.run_caught();
            self.finish(channels, work);
        }
        self.wait(channels, sent);
        if let Some(panic) = self.work.iter_mut().flatten().find_map(|w| w.panic.take()) {
            // A channel failed on a worker: fail here, as it would have.
            std::panic::resume_unwind(panic);
        }
    }

    /// Waits for the `sent` channels the workers render.
    fn wait(&mut self, channels: &mut Channels<'_>, mut sent: usize) {
        let mut spins = 0u32;
        while sent > 0 {
            if let Some(work) = self.shared.done.pop() {
                sent -= 1;
                self.finish(channels, work);
            } else if spins < SPINS_BEFORE_YIELD {
                spins += 1;
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
    }

    /// Puts a rendered channel's parts back in their places.
    fn finish(&mut self, channels: &mut Channels<'_>, mut work: Box<ChannelWork>) {
        work.swap(channels);
        let i = work.index;
        self.work[i] = Some(work);
    }

    /// Channel `i`'s sound as last rendered, and its stems' share that skips
    /// the effects.
    pub(crate) fn output(&self, i: usize, len: usize) -> Option<(&[f32], &[f32])> {
        self.work[i]
            .as_ref()
            .map(|w| (&w.out[..len], &w.bypass[..len]))
    }
}

impl Drop for ChannelWorkers {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        for thread in &self.threads {
            thread.unpark();
        }
    }
}

/// Workers to start: one per channel beyond the audio thread's, but only
/// as many as there are fast cores to spare. With `performance` cores known
/// (Apple silicon has fast and slow ones), the audio thread and the rest of
/// the app keep two of them: a worker that lands on a slow core takes about
/// three times as long and holds the whole block back. Otherwise, every
/// core but the audio thread's.
pub(crate) fn worker_count(cores: usize, performance: Option<usize>) -> usize {
    let spare = match performance {
        Some(fast) => fast.saturating_sub(2).max(1),
        None => cores.saturating_sub(1),
    };
    (DECKS - 1).min(spare)
}

/// The machine's performance cores, where it has two kinds (macOS on Apple
/// silicon: `hw.perflevel0.physicalcpu`); `None` when unknown.
fn performance_cores() -> Option<usize> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "hw.perflevel0.physicalcpu"])
        .output()
        .ok()?;
    let cores = parse_count(&String::from_utf8_lossy(&out.stdout));
    log::info!("performance cores: {cores:?}");
    cores
}

fn parse_count(text: &str) -> Option<usize> {
    text.trim().parse().ok().filter(|&n| n > 0)
}

fn work(shared: &Shared, sample_rate: u32, period_frames: u32, priority: Priority) {
    // Real-time priority like the audio thread's, so that other programs do
    // not hold a channel back.
    let real_time =
        audio_thread_priority::promote_current_thread_to_real_time(period_frames, sample_rate);
    match (&real_time, priority) {
        (Err(e), Priority::RealTime) => {
            log::warn!("channel worker without real-time priority, not used: {e}");
            return;
        }
        (Err(e), Priority::Any) => log::warn!("channel worker without real-time priority: {e}"),
        (Ok(_), Priority::RealTime) => {
            shared.ready.fetch_add(1, Ordering::AcqRel);
        }
        (Ok(_), Priority::Any) => {}
    }
    loop {
        while let Some(mut work) = shared.todo.pop() {
            work.run_caught();
            // Cannot fail: the queue holds every channel.
            let returned = shared.done.push(work);
            debug_assert!(returned.is_ok(), "the done queue holds every channel");
        }
        if shared.stop.load(Ordering::Acquire) {
            return;
        }
        std::thread::park();
    }
}

#[cfg(test)]
mod tests;
