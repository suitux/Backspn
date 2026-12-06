//! Section cues: hotcues set where a track's drops and breaks start.
//!
//! The rules ([`plan`]) are pure: the user's hotcues stay as they are,
//! section cues set earlier are replaced, new ones go into the free slots
//! in time order, and one within a beat of a cue that stays is left out.
//! The detection itself runs on a worker thread ([`SectionJob`]).

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use backspn_analysis::sections::{self, Section, SectionKind};
use backspn_decode::Track;
use backspn_engine::{Grid, HOTCUES};
use backspn_library::CuePoint;

/// Every section cue's name starts with this, so a later run can tell them
/// from the user's own.
pub const PREFIX: &str = "auto: ";

/// The stored name of a section cue.
pub fn name(kind: SectionKind) -> String {
    let word = match kind {
        SectionKind::Drop => "Drop",
        SectionKind::Break => "Break",
    };
    format!("{PREFIX}{word}")
}

/// Whether `cue` is a section cue: on a pad, with the name the detection
/// gave it. Renamed by the user it is theirs, as is a cue taken off its pad.
pub fn is_auto(cue: &CuePoint) -> bool {
    cue.hotcue.is_some() && cue.name.starts_with(PREFIX)
}

/// Where the bars of `grid` start, from the first bar line at or after the
/// track's start to the first at or after its end (`duration_s`).
pub fn bar_lines(grid: &Grid, duration_s: f64) -> Vec<f64> {
    let first = (grid.beat_at(0.0) / 4.0).ceil() * 4.0;
    let mut bars = Vec::new();
    for k in 0..u32::MAX {
        let t = grid.time_of(first + 4.0 * f64::from(k));
        bars.push(t);
        if t >= duration_s || !t.is_finite() {
            break;
        }
    }
    bars
}

/// The section cues to set among `existing` for `found`, a beat being
/// `beat_s` long: every earlier section cue goes, these come in. `None`
/// when that would change nothing.
pub fn plan(existing: &[CuePoint], found: &[Section], beat_s: f64) -> Option<Vec<CuePoint>> {
    let kept: Vec<&CuePoint> = existing.iter().filter(|c| !is_auto(c)).collect();
    let taken: Vec<u8> = kept.iter().filter_map(|c| c.hotcue).collect();
    let free = (0..HOTCUES as u8).filter(|s| !taken.contains(s));
    let clear = |s: &&Section| {
        kept.iter()
            .filter(|c| c.kind != CuePoint::GRID)
            .all(|c| (c.start_s - s.time_s).abs() > beat_s)
    };
    let added: Vec<CuePoint> = free
        .zip(found.iter().filter(clear))
        .map(|(slot, s)| CuePoint {
            kind: CuePoint::CUE,
            name: name(s.kind),
            start_s: s.time_s,
            len_s: 0.0,
            hotcue: Some(slot),
            display_order: i32::from(slot),
            repeats: -1,
            color: None,
        })
        .collect();
    let mut before: Vec<&CuePoint> = existing.iter().filter(|c| is_auto(c)).collect();
    before.sort_by_key(|c| c.hotcue);
    let same = before.len() == added.len() && before.iter().zip(&added).all(|(a, b)| *a == b);
    (!same).then_some(added)
}

/// The detection for one deck's track, on a thread of its own.
#[derive(Debug)]
pub struct SectionJob {
    /// The track looked at: a result for another one is dropped.
    pub track: Arc<Track>,
    /// The length of a beat where the sections were looked for.
    pub beat_s: f64,
    found: Receiver<Vec<Section>>,
}

impl SectionJob {
    /// Looks for up to [`HOTCUES`] drops and breaks of `track` on `grid`;
    /// `wake` is called when they are found.
    pub fn start(
        track: Arc<Track>,
        grid: Grid,
        wake: impl FnOnce() + Send + 'static,
    ) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let audio = Arc::clone(&track);
        let spawned = std::thread::Builder::new()
            .name("section cues".into())
            .spawn(move || {
                let bars = bar_lines(&grid, audio.duration_s());
                let found = sections::find(&audio, &bars, HOTCUES);
                if tx.send(found).is_ok() {
                    wake();
                }
            });
        match spawned {
            Ok(_) => Some(Self {
                track,
                beat_s: grid.period_s(),
                found: rx,
            }),
            Err(e) => {
                log::warn!("section cues: cannot start a worker: {e}");
                None
            }
        }
    }

    /// The sections once found; `Err` when the worker is gone without them.
    pub fn poll(&self) -> Result<Option<Vec<Section>>, ()> {
        match self.found.try_recv() {
            Ok(found) => Ok(Some(found)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(name: &str, start_s: f64, hotcue: Option<u8>) -> CuePoint {
        CuePoint {
            kind: CuePoint::CUE,
            name: name.into(),
            start_s,
            len_s: 0.0,
            hotcue,
            display_order: 0,
            repeats: -1,
            color: None,
        }
    }

    fn drop_at(time_s: f64) -> Section {
        Section {
            time_s,
            kind: SectionKind::Drop,
        }
    }

    fn break_at(time_s: f64) -> Section {
        Section {
            time_s,
            kind: SectionKind::Break,
        }
    }

    /// At 120 BPM.
    const BEAT_S: f64 = 0.5;

    fn slots(cues: &[CuePoint]) -> Vec<(Option<u8>, &str, f64)> {
        cues.iter()
            .map(|c| (c.hotcue, c.name.as_str(), c.start_s))
            .collect()
    }

    #[test]
    fn a_hotcue_is_a_section_cue_while_it_keeps_the_detection_s_name() {
        let drop = name(SectionKind::Drop);
        assert!(is_auto(&cue(&drop, 1.0, Some(0))));
        assert!(is_auto(&cue(&name(SectionKind::Break), 1.0, Some(7))));
        assert!(!is_auto(&cue("Drop", 1.0, Some(0))), "renamed by the user");
        assert!(!is_auto(&cue("", 1.0, Some(0))), "set by hand");
        assert!(!is_auto(&cue("Auto: Drop", 1.0, Some(0))));
        assert!(!is_auto(&cue(&drop, 1.0, None)), "taken off its pad");
    }

    #[test]
    fn sections_fill_the_free_slots_in_time_order() {
        let found = [break_at(32.0), drop_at(64.0)];
        let added = plan(&[], &found, BEAT_S).unwrap();
        assert_eq!(
            slots(&added),
            [
                (Some(0), "auto: Break", 32.0),
                (Some(1), "auto: Drop", 64.0)
            ]
        );
    }

    #[test]
    fn the_users_hotcues_keep_their_slots() {
        let existing = [cue("Intro", 1.0, Some(0)), cue("Mine", 10.0, Some(2))];
        let found = [break_at(32.0), drop_at(64.0), break_at(96.0)];
        let added = plan(&existing, &found, BEAT_S).unwrap();
        assert_eq!(
            slots(&added),
            [
                (Some(1), "auto: Break", 32.0),
                (Some(3), "auto: Drop", 64.0),
                (Some(4), "auto: Break", 96.0),
            ]
        );
    }

    #[test]
    fn earlier_section_cues_are_replaced() {
        let existing = [cue("auto: Drop", 10.0, Some(0)), cue("memory", 50.0, None)];
        let added = plan(&existing, &[drop_at(20.0)], BEAT_S).unwrap();
        assert_eq!(slots(&added), [(Some(0), "auto: Drop", 20.0)]);
    }

    #[test]
    fn a_section_within_a_beat_of_a_kept_cue_is_left_out() {
        let existing = [cue("memory", 64.2, None)];
        let added = plan(&existing, &[drop_at(64.0), break_at(96.0)], BEAT_S).unwrap();
        assert_eq!(slots(&added), [(Some(0), "auto: Break", 96.0)]);
    }

    #[test]
    fn the_same_sections_again_change_nothing() {
        let added = plan(&[], &[drop_at(64.0)], BEAT_S).unwrap();
        assert_eq!(plan(&added, &[drop_at(64.0)], BEAT_S), None);
        assert_eq!(plan(&[], &[], BEAT_S), None);
    }

    #[test]
    fn no_more_cues_than_free_slots() {
        let found: Vec<Section> = (0..12).map(|i| drop_at(f64::from(i) * 30.0)).collect();
        assert_eq!(plan(&[], &found, BEAT_S).unwrap().len(), HOTCUES);
        let full: Vec<CuePoint> = (0..HOTCUES as u8)
            .map(|s| cue("Mine", 400.0 + f64::from(s), Some(s)))
            .collect();
        assert_eq!(plan(&full, &found, BEAT_S), None);
    }

    #[test]
    fn bar_lines_start_from_the_grid_anchor() {
        let grid = Grid::new(120.0, 5.0);
        assert_eq!(bar_lines(&grid, 9.0), vec![1.0, 3.0, 5.0, 7.0, 9.0]);
        // A grid whose tempo changes at 5 s: each bar where the grid puts
        // its downbeat.
        let flex = Grid::new(120.0, 1.0).with_markers(&[5.0, 8.2]);
        let bars = bar_lines(&flex, 12.0);
        assert_eq!(&bars[..3], [1.0, 3.0, 5.0]);
        for (k, t) in bars.iter().enumerate() {
            assert!((t - flex.time_of(4.0 * k as f64)).abs() < 1e-9, "{bars:?}");
        }
        assert!(bars[bars.len() - 2] < 12.0 && bars[bars.len() - 1] >= 12.0);
    }
}
