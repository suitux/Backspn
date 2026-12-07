//! The renderer allocates nothing while it plays, on the audio thread or on
//! the workers that render the channels beside it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use backspn_engine::{Command, DeckCommand, Grid, Stems, SyncCommand, Track, channel_with_workers};

/// Counts allocations on every thread: the workers' count too.
struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn channels_rendered_side_by_side_do_not_allocate() {
    let rate = 48_000u32;
    let samples: Vec<f32> = (0..rate * 4)
        .flat_map(|i| [(i as f32 * 0.02).sin() * 0.3, 0.1])
        .collect();
    let track = Track::from_stereo(rate, samples);
    let (mut renderer, mut controller) = channel_with_workers(rate, 3);
    for deck in 0..4 {
        let stems = Arc::new(Stems(std::array::from_fn(|_| track.clone())));
        for command in [
            DeckCommand::LoadStems(stems),
            DeckCommand::SetGrid(Some(Grid::new(120.0 + 3.0 * deck as f64, 0.0))),
            DeckCommand::SetKeylock(true),
            DeckCommand::Play,
        ] {
            controller.send(Command::Deck(deck, command)).unwrap();
        }
        controller
            .send(Command::Sync(SyncCommand::SetSync(deck, deck > 0)))
            .unwrap();
    }
    let mut out = vec![0.0f32; 2 * 256];
    // Takes the commands in and starts every layer.
    for _ in 0..40 {
        renderer.render(&mut out, 2, None);
    }
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for _ in 0..200 {
        renderer.render(&mut out, 2, None);
    }
    let allocated = ALLOCATIONS.load(Ordering::Relaxed) - before;
    assert_eq!(allocated, 0, "allocations while playing");
    assert!(out.iter().any(|x| x.abs() > 0.01), "the decks are heard");
}
