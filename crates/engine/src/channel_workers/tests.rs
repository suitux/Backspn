use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use backspn_sampler::{CellAudio, CellParams, Command as SampleCommand};

use super::{ChannelWorkers, Priority, parse_count, worker_count};
use crate::{
    Command, Controller, DeckCommand, Grid, Renderer, SampleDeckCommand, Stems, SyncCommand, Track,
    channel_with_workers,
};

/// Channels rendering blocks of this many samples fail (`ChannelWork::run`);
/// 0: none. Only the test that sets it renders blocks of that size.
pub(super) static FAIL: AtomicUsize = AtomicUsize::new(0);

const RATE: u32 = 48_000;
const BLOCK: usize = 192;

fn track(freq: f32) -> Track {
    let step = freq * std::f32::consts::TAU / RATE as f32;
    let samples = (0..RATE as usize * 6)
        .flat_map(|i| {
            let x = (i as f32 * step).sin() * 0.3;
            [x, -x]
        })
        .collect();
    Track::from_stereo(RATE, samples)
}

/// Two stem decks, a plain track and a sample deck, keylocked and synced.
fn set_up(controller: &mut Controller) {
    let stems = |base: f32| Arc::new(Stems(std::array::from_fn(|k| track(base * (k + 1) as f32))));
    let mut sample = backspn_sampler::SampleDeck::new(RATE);
    for command in [
        SampleCommand::SetBaseBpm(124.0),
        SampleCommand::LoadCell {
            slot: 0,
            cell: 0,
            audio: CellAudio {
                track: Arc::new(track(330.0)),
                params: CellParams::default(),
            },
        },
        SampleCommand::Play(true),
        SampleCommand::Trigger {
            slot: 0,
            cell: 0,
            pressed: true,
        },
    ] {
        sample.handle(command);
    }
    let commands = [
        Command::Deck(0, DeckCommand::LoadStems(stems(110.0))),
        Command::Deck(1, DeckCommand::LoadStems(stems(150.0))),
        Command::Deck(2, DeckCommand::Load(Arc::new(track(440.0)))),
        Command::SampleDeck(3, SampleDeckCommand::Install(Box::new(sample))),
    ];
    for command in commands {
        controller.send(command).unwrap();
    }
    for deck in 0..3 {
        for command in [
            DeckCommand::SetGrid(Some(Grid::new(120.0 + 4.0 * deck as f64, 0.0))),
            DeckCommand::SetKeylock(true),
            DeckCommand::Play,
        ] {
            controller.send(Command::Deck(deck, command)).unwrap();
        }
        controller
            .send(Command::Sync(SyncCommand::SetSync(deck, deck > 0)))
            .unwrap();
    }
}

/// What happens at block `b`: jumps, tempo, a loop, a scratch.
fn events(b: usize) -> Vec<Command> {
    let deck = |d, c| vec![Command::Deck(d, c)];
    match b {
        40 => deck(0, DeckCommand::Seek { seconds: 2.5 }),
        70 => deck(0, DeckCommand::SetTempo(1.04)),
        90 => deck(1, DeckCommand::Seek { seconds: 1.0 }),
        110 => deck(0, DeckCommand::AutoLoop { beats: 1.0 }),
        150 => deck(2, DeckCommand::ScratchStart),
        155 => deck(2, DeckCommand::ScratchMove(0.05)),
        165 => deck(2, DeckCommand::ScratchEnd),
        180 => deck(0, DeckCommand::LoopToggle),
        200 => deck(1, DeckCommand::Pause),
        _ => Vec::new(),
    }
}

fn engine(workers: usize) -> (Renderer, Controller) {
    let (renderer, mut controller) = channel_with_workers(RATE, workers);
    set_up(&mut controller);
    (renderer, controller)
}

#[test]
fn workers_fit_the_fast_cores_and_leave_two_of_them() {
    // A large Apple chip (12 fast cores), a small one (4 fast, 6 slow).
    assert_eq!(worker_count(16, Some(12)), 3);
    assert_eq!(worker_count(10, Some(4)), 2);
    assert_eq!(worker_count(8, Some(2)), 1);
    assert_eq!(worker_count(8, Some(3)), 1);
    // One kind of core: every core but the audio thread's.
    assert_eq!(worker_count(16, None), 3);
    assert_eq!(worker_count(2, None), 1);
    assert_eq!(worker_count(1, None), 0);
    assert_eq!(parse_count("4\n"), Some(4));
    assert_eq!(parse_count(""), None);
    assert_eq!(parse_count("0"), None);
}

#[test]
fn a_channel_that_fails_on_any_thread_comes_back_and_plays_on() {
    // Blocks of a size no other test renders: only these fail.
    const ODD: usize = 77;
    let (mut renderer, mut controller) = engine(1);
    let mut out = [0.0f32; 4 * ODD];
    renderer.render(&mut out, 4, Some((2, 3)));
    FAIL.store(2 * ODD, Ordering::Relaxed);
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        renderer.render(&mut out, 4, Some((2, 3)));
    }));
    FAIL.store(0, Ordering::Relaxed);
    assert!(failed.is_err(), "the failure reaches the audio callback");
    let boxes = &renderer.channel_workers.work;
    assert!(
        boxes.iter().all(Option::is_some),
        "every channel's box is back"
    );
    let mut heard = 0.0f32;
    for _ in 0..100 {
        renderer.render(&mut out, 4, Some((2, 3)));
        heard = out.iter().fold(heard, |m, x| m.max(x.abs()));
    }
    assert!(heard > 0.1, "the decks play on: {heard}");
    assert!(controller.state().decks[0].playing);
}

#[test]
fn turning_side_by_side_off_and_on_while_playing_changes_no_sample() {
    let (mut serial, mut serial_control) = engine(0);
    let (mut switched, mut switched_control) = engine(3);
    let mut expected = [0.0f32; 4 * BLOCK];
    let mut got = [0.0f32; 4 * BLOCK];
    for b in 0..240 {
        for command in events(b) {
            serial_control.send(command).unwrap();
        }
        for command in events(b) {
            switched_control.send(command).unwrap();
        }
        match b {
            60 => switched_control.send(Command::SideBySide(false)).unwrap(),
            150 => switched_control.send(Command::SideBySide(true)).unwrap(),
            _ => {}
        }
        serial.render(&mut expected, 4, Some((2, 3)));
        switched.render(&mut got, 4, Some((2, 3)));
        let same = expected
            .iter()
            .zip(&got)
            .all(|(a, b)| a.to_bits() == b.to_bits());
        assert!(same, "block {b} differs");
    }
}

#[test]
fn workers_at_any_priority_take_channels_from_the_first_block() {
    let workers = ChannelWorkers::new(RATE, 2, BLOCK as u32, Priority::Any);
    assert_eq!(workers.shared.ready.load(Ordering::Acquire), 2);
}

#[test]
fn channels_rendered_side_by_side_sound_the_same_as_one_by_one() {
    let (mut serial, mut serial_control) = engine(0);
    let mut parallel: Vec<_> = [1, 3].into_iter().map(engine).collect();
    let mut expected = [0.0f32; 4 * BLOCK];
    let mut got = [0.0f32; 4 * BLOCK];
    let mut heard = 0.0f32;
    for b in 0..240 {
        for control in
            std::iter::once(&mut serial_control).chain(parallel.iter_mut().map(|(_, c)| c))
        {
            for command in events(b) {
                control.send(command).unwrap();
            }
        }
        serial.render(&mut expected, 4, Some((2, 3)));
        heard = expected.iter().fold(heard, |m, x| m.max(x.abs()));
        for (renderer, _) in &mut parallel {
            renderer.render(&mut got, 4, Some((2, 3)));
            let same = expected
                .iter()
                .zip(&got)
                .all(|(a, b)| a.to_bits() == b.to_bits());
            assert!(same, "block {b} differs");
        }
    }
    assert!(heard > 0.1, "the decks are heard: {heard}");
    assert!(serial_control.state().sample_deck[3].is_some());
}
