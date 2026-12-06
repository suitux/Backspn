//! Every audio switch, played against the same set played on without it:
//! none may click. Each case is played at both output rates, at block
//! sizes from 64 to 1024 frames, landing at random places in the music.
//! `cargo test -p backspn-engine --test switch_clicks -- --nocapture`
//! prints the table.

mod clicks;

use std::sync::Arc;

use backspn_dsp::click::LIMITS;
use backspn_engine::{
    Assign, Band, Command, CueKind, DeckCommand, EqModel, FilterModel, Grid, HOTCUES, HotcuePoint,
    LoopEdge, MixerCommand, StemCommand, StemControls, SyncCommand,
};
use clicks::{Bus, Case, Media, Script, Step, deck, measure_case, mixer, playing, step, takes};

const TAKES: usize = 3;

#[derive(Debug, Clone, Copy)]
enum Sound {
    Tones,
    Kick,
    Stems,
}

impl Sound {
    fn name(self) -> &'static str {
        match self {
            Self::Tones => "tones",
            Self::Kick => "kick",
            Self::Stems => "stems",
        }
    }

    /// Deck 1 playing this sound.
    fn playing(self, m: &Media) -> Vec<Command> {
        playing(
            0,
            match self {
                Self::Tones => DeckCommand::Load(Arc::clone(&m.tones)),
                Self::Kick => DeckCommand::Load(Arc::clone(&m.kick)),
                Self::Stems => DeckCommand::LoadStems(Arc::clone(&m.stems)),
            },
        )
    }
}

const TRACKS: [Sound; 2] = [Sound::Tones, Sound::Kick];

/// A case on the master: `script` gives the commands after the sound's
/// setup, and the steps.
fn case(
    name: &str,
    m: &Arc<Media>,
    sound: Sound,
    script: impl Fn(&Media) -> (Vec<Command>, Vec<Step>) + 'static,
) -> Case {
    let m = Arc::clone(m);
    Case {
        name: format!("{name} ({})", sound.name()),
        bus: Bus::Master,
        sweeps: false,
        script: Box::new(move || {
            let (more, steps) = script(&m);
            let mut setup = sound.playing(&m);
            setup.extend(more);
            Script { setup, steps }
        }),
    }
}

fn d0(c: DeckCommand) -> Command {
    deck(0, c)
}

fn jump(beats: f64) -> Command {
    d0(DeckCommand::BeatJump {
        beats,
        stay_in_loop: false,
    })
}

/// Plays every case; prints the table; fails on the ones that click.
fn check(cases: &[Case]) {
    let mut failed = Vec::new();
    for (i, c) in cases.iter().enumerate() {
        let click = measure_case(c, &takes(i, TAKES));
        let verdict = if click.clicks(LIMITS) { "CLICK" } else { "ok" };
        println!(
            "{:<48} step x{:<6.2} burst {:>+6.1} dB  {verdict}",
            c.name, click.step_ratio, click.burst_db
        );
        if click.clicks(LIMITS) {
            failed.push(format!("{} ({click:?})", c.name));
        }
    }
    assert!(failed.is_empty(), "clicks: {failed:#?}");
}

fn hotcues() -> [Option<HotcuePoint>; HOTCUES] {
    let mut h = [None; HOTCUES];
    h[0] = Some(HotcuePoint {
        start_s: 2.371,
        kind: CueKind::Cue,
        loop_s: None,
    });
    h
}

#[test]
fn transport_switches_do_not_click_on_tones() {
    transport_switches_do_not_click(Sound::Tones);
}

#[test]
fn transport_switches_do_not_click_on_a_kick() {
    transport_switches_do_not_click(Sound::Kick);
}

fn transport_switches_do_not_click(sound: Sound) {
    let m = Arc::new(Media::new());
    let mut cases = Vec::new();
    {
        let c = |name: &str, script: fn(&Media) -> (Vec<Command>, Vec<Step>)| {
            case(name, &m, sound, script)
        };
        cases.push(c("pause, play", |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::Pause)], 60.0),
                    step([d0(DeckCommand::Play)], 80.0),
                ],
            )
        }));
        cases.push(c("cue while playing, play", |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::CueDown), d0(DeckCommand::CueUp)], 60.0),
                    step([d0(DeckCommand::Play)], 80.0),
                ],
            )
        }));
        cases.push(c("cue preview held, released", |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::Pause)], 40.0),
                    step([d0(DeckCommand::CueDown)], 120.0),
                    step([d0(DeckCommand::CueUp)], 40.0),
                    step([d0(DeckCommand::Play)], 60.0),
                ],
            )
        }));
        cases.push(c("hot cue", |_| {
            (
                vec![d0(DeckCommand::SetHotcues(hotcues()))],
                vec![step([d0(DeckCommand::Hotcue(0))], 120.0)],
            )
        }));
        cases.push(c("hot cue quantised", |_| {
            (
                vec![
                    d0(DeckCommand::SetHotcues(hotcues())),
                    d0(DeckCommand::SetQuantize(true)),
                ],
                vec![step([d0(DeckCommand::Hotcue(0))], 700.0)],
            )
        }));
        cases.push(c("beat jump +4", |_| {
            (vec![], vec![step([jump(4.0)], 120.0)])
        }));
        cases.push(c("beat jump -1", |_| {
            (vec![], vec![step([jump(-1.0)], 120.0)])
        }));
        cases.push(c("beat jump 1/32", |_| {
            (vec![], vec![step([jump(1.0 / 32.0)], 120.0)])
        }));
        cases.push(c("seek", |_| {
            (
                vec![],
                vec![step([d0(DeckCommand::Seek { seconds: 9.13 })], 120.0)],
            )
        }));
        cases.push(c("tempo step +4 %", |_| {
            (vec![], vec![step([d0(DeckCommand::SetTempo(1.04))], 120.0)])
        }));
        cases.push(c("nudge", |_| {
            (vec![], vec![step([d0(DeckCommand::Nudge(0.02))], 200.0)])
        }));
        cases.push(c("reverse on, off", |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::Reverse(true))], 120.0),
                    step([d0(DeckCommand::Reverse(false))], 120.0),
                ],
            )
        }));
        cases.push(c("scratch touch, release", |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::ScratchStart)], 60.0),
                    step([d0(DeckCommand::ScratchEnd)], 120.0),
                ],
            )
        }));
    }
    check(&cases);
}

/// Loading over, unloading and running off the end of a playing deck.
#[test]
fn loads_do_not_click() {
    let m = Arc::new(Media::new());
    let mut cases = Vec::new();
    for sound in TRACKS {
        cases.push(case("load over a playing deck", &m, sound, |m| {
            (
                vec![],
                vec![step([d0(DeckCommand::Load(Arc::clone(&m.other)))], 80.0)],
            )
        }));
        cases.push(case("unload a playing deck", &m, sound, |_| {
            (vec![], vec![step([d0(DeckCommand::Unload)], 80.0)])
        }));
        cases.push(case("track end", &m, sound, |_| {
            (
                vec![d0(DeckCommand::Seek { seconds: 23.5 })],
                vec![step([], 200.0)],
            )
        }));
    }
    check(&cases);
}

/// Loops going round, set by hand, rolled, resized and moved.
#[test]
fn loops_do_not_click() {
    let m = Arc::new(Media::new());
    let mut cases = Vec::new();
    for sound in TRACKS {
        cases.push(case("loop 1 beat going round", &m, sound, |_| {
            (
                vec![],
                vec![step([d0(DeckCommand::AutoLoop { beats: 1.0 })], 1_100.0)],
            )
        }));
        cases.push(case("loop 1/4 beat going round", &m, sound, |_| {
            (
                vec![],
                vec![step([d0(DeckCommand::AutoLoop { beats: 0.25 })], 800.0)],
            )
        }));
        cases.push(case("loop 1/16 beat going round", &m, sound, |_| {
            (
                vec![],
                vec![step(
                    [d0(DeckCommand::AutoLoop { beats: 1.0 / 16.0 })],
                    400.0,
                )],
            )
        }));
        // By hand, off the beat: the seam is anywhere in the music.
        cases.push(case("loop in, out by hand, exit", &m, sound, |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::LoopIn)], 230.0),
                    step([d0(DeckCommand::LoopOut)], 700.0),
                    step([d0(DeckCommand::LoopToggle)], 120.0),
                ],
            )
        }));
        cases.push(case("loop roll 1/4 and slip back", &m, sound, |_| {
            (
                vec![],
                vec![
                    step(
                        [
                            d0(DeckCommand::SetSlip(true)),
                            d0(DeckCommand::AutoLoop { beats: 0.25 }),
                        ],
                        400.0,
                    ),
                    step(
                        [d0(DeckCommand::LoopToggle), d0(DeckCommand::SetSlip(false))],
                        150.0,
                    ),
                ],
            )
        }));
        cases.push(case("loop halve, double, move", &m, sound, |_| {
            (
                vec![d0(DeckCommand::AutoLoop { beats: 2.0 })],
                vec![
                    step([d0(DeckCommand::LoopScale(0.5))], 600.0),
                    step([d0(DeckCommand::LoopScale(2.0))], 300.0),
                    step(
                        [d0(DeckCommand::MoveLoop {
                            edge: LoopEdge::Both,
                            beats: Some(1.0),
                            steps: 1,
                        })],
                        600.0,
                    ),
                ],
            )
        }));
    }
    check(&cases);
}

/// Deck 2 leads at 124 BPM out of phase, its fader down: the master, so
/// deck 1 is the one that moves when it syncs.
fn lead(m: &Media) -> Vec<Command> {
    vec![
        deck(1, DeckCommand::Load(Arc::clone(&m.other))),
        deck(1, DeckCommand::SetGrid(Some(Grid::new(124.0, 0.13)))),
        deck(1, DeckCommand::Play),
        mixer(MixerCommand::Fader(1, 0.0)),
        Command::Sync(SyncCommand::SetSync(1, true)),
        Command::Sync(SyncCommand::SetMaster(Some(1))),
    ]
}

fn synced(m: &Media, keylock: bool) -> Vec<Command> {
    let mut c = lead(m);
    c.push(d0(DeckCommand::SetKeylock(keylock)));
    c.push(Command::Sync(SyncCommand::SetSync(0, true)));
    c
}

#[test]
fn sync_does_not_click() {
    let m = Arc::new(Media::new());
    let mut cases = Vec::new();
    for sound in TRACKS {
        for keylock in [false, true] {
            let k = if keylock { " keylock" } else { "" };
            cases.push(case(&format!("sync on{k}"), &m, sound, move |m| {
                let mut c = lead(m);
                c.push(d0(DeckCommand::SetKeylock(keylock)));
                (
                    c,
                    vec![step([Command::Sync(SyncCommand::SetSync(0, true))], 500.0)],
                )
            }));
            cases.push(case(
                &format!("synced: lead jumps 1/2 beat{k}"),
                &m,
                sound,
                move |m| {
                    let lead_jump = deck(
                        1,
                        DeckCommand::BeatJump {
                            beats: 0.5,
                            stay_in_loop: false,
                        },
                    );
                    (synced(m, keylock), vec![step([lead_jump], 500.0)])
                },
            ));
            cases.push(case(
                &format!("synced: nudged, pulled back{k}"),
                &m,
                sound,
                move |m| {
                    (
                        synced(m, keylock),
                        vec![step([d0(DeckCommand::Nudge(0.004))], 600.0)],
                    )
                },
            ));
        }
    }
    check(&cases);
}

/// `c` on a deck playing at +3 % with keylock on.
fn locked(c: Case) -> Case {
    let script = c.script;
    Case {
        script: Box::new(move || {
            let mut s = script();
            s.setup.extend([
                d0(DeckCommand::SetTempo(1.03)),
                d0(DeckCommand::SetKeylock(true)),
            ]);
            s
        }),
        ..c
    }
}

#[test]
fn keylock_on_off_does_not_click() {
    let m = Arc::new(Media::new());
    let mut cases = Vec::new();
    for sound in TRACKS {
        cases.push(case("keylock on, off", &m, sound, |_| {
            (
                vec![d0(DeckCommand::SetTempo(1.03))],
                vec![
                    step([d0(DeckCommand::SetKeylock(true))], 150.0),
                    step([d0(DeckCommand::SetKeylock(false))], 150.0),
                ],
            )
        }));
    }
    check(&cases);
}

/// The transport, jumps and loops on a keylocked deck.
#[test]
fn keylocked_switches_do_not_click() {
    let m = Arc::new(Media::new());
    let mut cases = Vec::new();
    for sound in TRACKS {
        let mut add = |name: &str, script: fn(&Media) -> (Vec<Command>, Vec<Step>)| {
            cases.push(locked(case(name, &m, sound, script)));
        };
        add("keylock pause, play", |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::Pause)], 60.0),
                    step([d0(DeckCommand::Play)], 150.0),
                ],
            )
        });
        add("keylock cue preview held, released", |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::Pause)], 40.0),
                    step([d0(DeckCommand::CueDown)], 150.0),
                    step([d0(DeckCommand::CueUp)], 40.0),
                    step([d0(DeckCommand::Play)], 150.0),
                ],
            )
        });
        add("keylock beat jump", |_| {
            (vec![], vec![step([jump(4.0)], 150.0)])
        });
        add("keylock hot cue", |_| {
            (
                vec![d0(DeckCommand::SetHotcues(hotcues()))],
                vec![step([d0(DeckCommand::Hotcue(0))], 150.0)],
            )
        });
        add("keylock key adjust", |_| {
            (
                vec![],
                vec![step([d0(DeckCommand::SetKeyAdjust(1.0))], 150.0)],
            )
        });
        add("keylock loop 1 beat", |_| {
            (
                vec![],
                vec![step([d0(DeckCommand::AutoLoop { beats: 1.0 })], 700.0)],
            )
        });
        add("keylock loop roll 1/4, slip back", |_| {
            (
                vec![],
                vec![
                    step(
                        [
                            d0(DeckCommand::SetSlip(true)),
                            d0(DeckCommand::AutoLoop { beats: 0.25 }),
                        ],
                        300.0,
                    ),
                    step(
                        [d0(DeckCommand::LoopToggle), d0(DeckCommand::SetSlip(false))],
                        150.0,
                    ),
                ],
            )
        });
        add("keylock scratch touch, release", |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::ScratchStart)], 60.0),
                    step([d0(DeckCommand::ScratchEnd)], 150.0),
                ],
            )
        });
        add("keylock reverse on, off", |_| {
            (
                vec![],
                vec![
                    step([d0(DeckCommand::Reverse(true))], 120.0),
                    step([d0(DeckCommand::Reverse(false))], 150.0),
                ],
            )
        });
    }
    check(&cases);
}

fn stem(s: usize, c: StemControls) -> Command {
    Command::Stem(0, StemCommand::Controls(s, c))
}

fn stem_toggle(s: usize, changed: StemControls, ms: f64) -> Vec<Step> {
    vec![
        step([stem(s, changed)], ms),
        step([stem(s, StemControls::default())], ms),
    ]
}

#[test]
fn stem_switches_do_not_click() {
    let m = Arc::new(Media::new());
    let stems = Sound::Stems;
    let mut cases = Vec::new();
    for s in 0..2 {
        cases.push(case(
            &format!("stem {s} mute, unmute"),
            &m,
            stems,
            move |_| {
                let muted = StemControls {
                    mute: true,
                    ..StemControls::default()
                };
                (vec![], stem_toggle(s, muted, 80.0))
            },
        ));
        cases.push(case(
            &format!("stem {s} volume to 0, back"),
            &m,
            stems,
            move |_| {
                let silent = StemControls {
                    volume: 0.0,
                    ..StemControls::default()
                };
                (vec![], stem_toggle(s, silent, 80.0))
            },
        ));
        cases.push(case(
            &format!("stem {s} filter on, off"),
            &m,
            stems,
            move |_| {
                let filtered = StemControls {
                    filter_on: true,
                    filter: 0.15,
                    ..StemControls::default()
                };
                (vec![], stem_toggle(s, filtered, 120.0))
            },
        ));
        cases.push(case(
            &format!("stem {s} fx send off, on"),
            &m,
            stems,
            move |_| {
                let dry = StemControls {
                    fx_on: false,
                    ..StemControls::default()
                };
                (vec![], stem_toggle(s, dry, 80.0))
            },
        ));
    }
    cases.push(case("all stems mute, unmute", &m, stems, |_| {
        let muted = StemControls {
            mute: true,
            ..StemControls::default()
        };
        (
            vec![],
            vec![
                step((0..4).map(|s| stem(s, muted)), 80.0),
                step((0..4).map(|s| stem(s, StemControls::default())), 80.0),
            ],
        )
    }));
    cases.push(case("stems beat jump", &m, stems, |_| {
        (vec![], vec![step([jump(4.0)], 120.0)])
    }));
    cases.push(case("stems loop 1/4 going round", &m, stems, |_| {
        (
            vec![],
            vec![step([d0(DeckCommand::AutoLoop { beats: 0.25 })], 800.0)],
        )
    }));
    cases.push(case("stems pause, play", &m, stems, |_| {
        (
            vec![],
            vec![
                step([d0(DeckCommand::Pause)], 60.0),
                step([d0(DeckCommand::Play)], 80.0),
            ],
        )
    }));
    cases.push(case("stems: load a track over them", &m, stems, |m| {
        (
            vec![],
            vec![step([d0(DeckCommand::Load(Arc::clone(&m.other)))], 80.0)],
        )
    }));
    check(&cases);
}

const EQ_MODELS: [EqModel; 7] = [
    EqModel::Isolator,
    EqModel::FourBand,
    EqModel::WideIsolator,
    EqModel::Classic,
    EqModel::ThreeCentre,
    EqModel::SweepingShelves,
    EqModel::WideBands,
];

fn toggle(away: MixerCommand, back: MixerCommand, ms: f64) -> Vec<Step> {
    vec![step([mixer(away)], ms), step([mixer(back)], ms)]
}

#[test]
fn eq_kills_do_not_click() {
    let m = Arc::new(Media::new());
    let mut cases = Vec::new();
    for model in EQ_MODELS {
        for band in [Band::Low, Band::Mid, Band::High] {
            let name = format!("EQ kill {band:?} {model:?}");
            cases.push(case(&name, &m, Sound::Tones, move |_| {
                (
                    vec![mixer(MixerCommand::EqModel(model))],
                    toggle(
                        MixerCommand::Eq(0, band, 0.0),
                        MixerCommand::Eq(0, band, 0.5),
                        80.0,
                    ),
                )
            }));
        }
    }
    check(&cases);
}

#[test]
fn mixer_switches_do_not_click() {
    let m = Arc::new(Media::new());
    let tones = Sound::Tones;
    let mut cases = filter_cases(&m);
    cases.push(case("channel mute", &m, tones, |_| {
        (
            vec![],
            toggle(
                MixerCommand::Mute(0, true),
                MixerCommand::Mute(0, false),
                60.0,
            ),
        )
    }));
    cases.push(case("fader cut", &m, tones, |_| {
        (
            vec![],
            toggle(
                MixerCommand::Fader(0, 0.0),
                MixerCommand::Fader(0, 1.0),
                60.0,
            ),
        )
    }));
    cases.push(case("crossfader cut, sharp curve", &m, tones, |_| {
        (
            vec![
                mixer(MixerCommand::Assign(0, Assign::A)),
                mixer(MixerCommand::CrossfaderCurve(1.0)),
                mixer(MixerCommand::Crossfader(0.0)),
            ],
            toggle(
                MixerCommand::Crossfader(1.0),
                MixerCommand::Crossfader(0.0),
                60.0,
            ),
        )
    }));
    let mut cue = case("headphone CUE off, on", &m, tones, |_| {
        (
            vec![mixer(MixerCommand::Cue(0, true))],
            toggle(
                MixerCommand::Cue(0, false),
                MixerCommand::Cue(0, true),
                60.0,
            ),
        )
    });
    cue.bus = Bus::Headphones;
    cases.push(cue);
    cases.push(case(
        "headphone CUE on: the master stays",
        &m,
        tones,
        |_| {
            (
                vec![],
                toggle(
                    MixerCommand::Cue(0, true),
                    MixerCommand::Cue(0, false),
                    60.0,
                ),
            )
        },
    ));
    check(&cases);
}

/// The channel filter of each model: sweeps, leaving the middle, a model
/// change at rest.
fn filter_cases(m: &Arc<Media>) -> Vec<Case> {
    let tones = Sound::Tones;
    let mut cases = Vec::new();
    for model in [
        FilterModel::Standard,
        FilterModel::Club,
        FilterModel::Ladder,
    ] {
        let mut sweep = case(
            &format!("filter low, high, off {model:?}"),
            m,
            tones,
            move |_| {
                (
                    vec![mixer(MixerCommand::FilterModel(model))],
                    vec![
                        step([mixer(MixerCommand::Filter(0, -0.6))], 100.0),
                        step([mixer(MixerCommand::Filter(0, 0.6))], 100.0),
                        step([mixer(MixerCommand::Filter(0, 0.0))], 100.0),
                    ],
                )
            },
        );
        sweep.sweeps = true;
        cases.push(sweep);
        cases.push(case(
            &format!("filter just off the middle {model:?}"),
            m,
            tones,
            move |_| {
                (
                    vec![mixer(MixerCommand::FilterModel(model))],
                    toggle(
                        MixerCommand::Filter(0, 0.05),
                        MixerCommand::Filter(0, 0.0),
                        100.0,
                    ),
                )
            },
        ));
    }
    cases.push(case(
        "filter model change, filter at rest",
        m,
        tones,
        |_| {
            (
                vec![],
                vec![
                    step([mixer(MixerCommand::FilterModel(FilterModel::Club))], 80.0),
                    step(
                        [mixer(MixerCommand::FilterModel(FilterModel::Ladder))],
                        80.0,
                    ),
                    step(
                        [mixer(MixerCommand::FilterModel(FilterModel::Standard))],
                        80.0,
                    ),
                ],
            )
        },
    ));
    cases
}
