use super::*;
use crate::analysis::{AudioSpec, Basis, Codec, FacetValue, Tempo};
use crate::event::{EventQueue, event_channel};
use crate::input::{Action, Input, Key, KeyPress, Pane};
use crate::shelf::{ShelfItem, ShelfName};
use crate::signals;
use crate::view::{AppHandle, Modal, PickerItem, PlayState};

fn channel() -> (EventSink, EventQueue) {
    let (sink, queue, _wake) = event_channel();
    (sink, queue)
}

#[test]
fn fake_library_lists_dirs_first_and_reports_unknown_dirs() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::with_files(
        sink,
        root,
        &["b.wav", "drums/k.wav", "A.wav", "drums/sub/x.wav"],
    );
    lib.list(root);
    lib.list(Path::new("/lib/drums"));
    lib.list(Path::new("/nope"));
    let events: Vec<_> = queue.drain().collect();
    let names = |i: usize| match &events[i] {
        AdapterEvent::DirListed {
            result: Ok(entries),
            ..
        } => entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(names(0), ["drums", "A.wav", "b.wav"]);
    assert_eq!(names(1), ["sub", "k.wav"]);
    assert!(matches!(
        &events[2],
        AdapterEvent::DirListed { result: Err(_), .. }
    ));
    assert_eq!(lib.requests().len(), 3);
}

#[test]
fn fake_player_records_calls_scripts_replies_and_tracks_position() {
    let (sink, queue) = channel();
    let handle = FakePlayer::new(sink);
    let mut player: Box<dyn Player> = Box::new(handle.clone());
    handle.set_load_reply(LoadReply::Loaded {
        frames: Some(100),
        sample_rate: 8_000,
    });
    handle.set_load_reply_for("/bad.wav", LoadReply::Error("boom".into()));
    assert_eq!(player.position(), None, "nothing loaded");
    player.load(Path::new("/a.wav"), true);
    player.seek(Frame(40));
    assert_eq!(player.position(), Some(Frame(40)));
    let r = Region::whole(100);
    player.set_loop(r);
    player.load(Path::new("/bad.wav"), false);
    assert_eq!(
        handle.take_calls(),
        [
            PlayerCall::Load {
                path: "/a.wav".into(),
                play: true
            },
            PlayerCall::Seek(Frame(40)),
            PlayerCall::SetLoop(r),
            PlayerCall::Load {
                path: "/bad.wav".into(),
                play: false
            },
        ]
    );
    assert!(handle.calls().is_empty(), "take_calls clears");
    let events: Vec<_> = queue.drain().collect();
    assert_eq!(
        events,
        [
            AdapterEvent::Loaded {
                path: "/a.wav".into(),
                frames: Some(100),
                sample_rate: 8_000
            },
            AdapterEvent::PlayerError {
                path: "/bad.wav".into(),
                message: "boom".into()
            },
        ]
    );
}

#[test]
fn fake_analysis_replies_only_for_scripted_kinds() {
    let (sink, queue) = channel();
    let analysis = FakeAnalysis::new(sink);
    analysis.script(FacetKind::Properties, Err("no probe".into()));
    analysis.request(
        Path::new("/a.wav"),
        &[FacetKind::Peaks, FacetKind::Properties],
        Priority::Interactive,
    );
    assert_eq!(
        analysis.requests()[0].kinds,
        [FacetKind::Peaks, FacetKind::Properties]
    );
    let events: Vec<_> = queue.drain().collect();
    assert_eq!(
        events,
        [AdapterEvent::FacetFailed {
            path: "/a.wav".into(),
            kind: FacetKind::Properties,
            message: "no probe".into()
        }]
    );
}

#[test]
fn fake_analysis_reports_the_scripted_confidence() {
    let (sink, queue) = channel();
    let analysis = FakeAnalysis::new(sink);
    let value = FacetValue::Tempo(Tempo {
        bpm: 128.0,
        basis: Basis::Signal,
        map: None,
    });
    analysis.script(
        FacetKind::Tempo,
        Ok(Facet {
            value: value.clone(),
            confidence: Some(0.75),
        }),
    );
    analysis.request(
        Path::new("/a.wav"),
        &[FacetKind::Tempo],
        Priority::Interactive,
    );
    let events: Vec<_> = queue.drain().collect();
    assert_eq!(
        events,
        [AdapterEvent::FacetReady {
            path: "/a.wav".into(),
            value,
            provenance: Provenance {
                provider: "fake".into(),
                version: "1".into(),
                confidence: Some(0.75),
            },
        }]
    );
}

#[test]
fn fake_analysis_reports_each_scripted_provider() {
    let (sink, queue) = channel();
    let analysis = FakeAnalysis::new(sink);
    let tempo = |bpm, basis| {
        FacetValue::Tempo(Tempo {
            bpm,
            basis,
            map: None,
        })
    };
    analysis.script_providers(
        FacetKind::Tempo,
        [
            (
                "detector",
                Facet {
                    value: tempo(127.9, Basis::Signal),
                    confidence: Some(0.8),
                },
            ),
            ("name", tempo(128.0, Basis::Name).into()),
        ],
    );
    analysis.request(
        Path::new("/a.wav"),
        &[FacetKind::Tempo],
        Priority::Interactive,
    );
    let readings: Vec<_> = queue
        .drain()
        .map(|event| match event {
            AdapterEvent::FacetReady {
                value, provenance, ..
            } => (value, provenance.provider, provenance.confidence),
            other => panic!("expected FacetReady, got {other:?}"),
        })
        .collect();
    assert_eq!(
        readings,
        [
            (tempo(127.9, Basis::Signal), "detector".into(), Some(0.8)),
            (tempo(128.0, Basis::Name), "name".into(), None),
        ]
    );
}

struct Collect(Vec<Vec<f32>>, Option<AudioProps>);

impl BlockSink for Collect {
    fn begin(&mut self, props: &AudioProps) {
        self.1 = Some(props.clone());
    }
    fn block(&mut self, spec: usize, data: &[f32]) {
        self.0[spec].extend_from_slice(data);
    }
}

#[test]
fn fake_decoder_shapes_streams_per_spec_and_range() {
    let decoder = FakeDecoder::new("fake").with_block_frames(3);
    let signal = Signal {
        samples: (0..20).map(|i| i as f32).collect(),
        sample_rate: 8,
        channels: 2,
    };
    decoder.insert("/a.wav", DecodeScript::Audio(signal));
    let mono_half = AudioSpec {
        rate: Some(4),
        channels: Channels::Mono,
    };
    let mut sink = Collect(vec![vec![], vec![]], None);
    let range = Region::new(Frame(2), Frame(8));
    let props = decoder
        .decode(
            Path::new("/a.wav"),
            &[AudioSpec::NATIVE, mono_half],
            range.ok(),
            &mut sink,
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(props.frames, Some(10), "props describe the whole source");
    assert_eq!(props.codec, Codec::Wav);
    assert_eq!(
        sink.0[0],
        (4..16).map(|i| i as f32).collect::<Vec<_>>(),
        "native frames 2..8"
    );
    assert_eq!(
        sink.0[1],
        [4.5, 8.5, 12.5],
        "mono at half rate: frames 2, 4, 6"
    );
    assert_eq!(decoder.calls()[0].range, range.ok());
    assert!(!decoder.can_decode(Path::new("/other.wav")));
}

#[test]
fn fake_decoder_hang_returns_cancelled_once_cancelled() {
    let decoder = FakeDecoder::new("fake");
    decoder.insert("/slow.wav", DecodeScript::HangUntilCancelled);
    let token = CancelToken::new();
    let canceller = {
        let token = token.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            token.cancel();
        })
    };
    let mut sink = Collect(vec![vec![]], None);
    let result = decoder.decode(
        Path::new("/slow.wav"),
        &[AudioSpec::NATIVE],
        None,
        &mut sink,
        &token,
    );
    assert_eq!(result, Err(DecodeError::Cancelled));
    canceller.join().unwrap();
}

#[test]
fn fake_analyzer_factory_counts_frames_and_returns_its_script() {
    let factory =
        FakeAnalyzerFactory::new("peaks", FacetKind::Peaks, AudioSpec::MONO, Err("x".into()));
    let signal = signals::silence(8_000, 1, 1000);
    let result = signals::drive(factory.create().as_mut(), &signal.props(), &signal, 64);
    assert_eq!(result, Err("x".into()));
    assert_eq!(factory.frames_seen(), [1000]);
}

#[test]
fn fake_exporter_auto_completes_with_every_item_copied() {
    let (sink, queue) = channel();
    let exporter = FakeExporter::new(sink);
    let job = ExportJob {
        shelf: ShelfName::new("A").unwrap(),
        items: vec![ShelfItem::whole_file("/x.wav")],
        target_dir: "/out/A".into(),
    };
    exporter.export(job.clone());
    assert_eq!(queue.drain().count(), 0, "records only by default");
    exporter.set_auto_complete(true);
    exporter.export(job.clone());
    assert_eq!(exporter.jobs(), [job.clone(), job]);
    let last = queue.drain().last().unwrap();
    assert!(matches!(last, AdapterEvent::ExportDone { report, .. } if report.copied == 1));
}

#[test]
fn mem_stores_roundtrip_and_script_failures() {
    let store = MemShelfStore::new(ShelfSet::new());
    let mut set = ShelfSet::new();
    set.create(ShelfName::new("A").unwrap()).unwrap();
    store.save(&set).unwrap();
    assert_eq!(store.load().unwrap(), set);
    store.set_fail_saves(true);
    assert!(store.save(&ShelfSet::new()).is_err());
    assert_eq!(store.stored(), set, "failed save keeps the old value");
    assert_eq!(store.save_count(), 1);
    store.set_corrupt("/backup");
    assert!(matches!(store.load(), Err(StoreError::Corrupt { .. })));

    let settings = MemSettingsStore::new(Settings::default());
    assert_eq!(SettingsStore::load(&settings).unwrap(), Settings::default());
}

#[test]
fn mem_session_store_keeps_one_session_per_root_and_records_saves() {
    let kept = Session {
        focus: Pane::Shelves,
        ..Session::default()
    };
    let store = MemSessionStore::new().with("/a", kept.clone());
    assert_eq!(store.load(Path::new("/a")).unwrap(), Some(kept.clone()));
    assert_eq!(store.load(Path::new("/b")).unwrap(), None);

    let mut fresh = Session::default();
    fresh.tree.cursor = Some("/b/kick.wav".into());
    store.save(Path::new("/b"), &fresh).unwrap();
    assert_eq!(
        store.stored(Path::new("/a")),
        Some(kept),
        "other root untouched"
    );
    assert_eq!(store.saves(), [(PathBuf::from("/b"), fresh.clone())]);

    store.set_fail_saves(true);
    assert!(store.save(Path::new("/b"), &Session::default()).is_err());
    assert_eq!(
        store.stored(Path::new("/b")),
        Some(fresh),
        "failed save keeps the old value"
    );
    assert_eq!(store.saves().len(), 1);
    store.set_corrupt("/backup");
    assert!(matches!(
        store.load(Path::new("/a")),
        Err(StoreError::Corrupt { .. })
    ));
}

#[test]
fn manual_clock_moves_only_when_advanced() {
    let clock = ManualClock::new();
    let t0 = clock.now();
    assert_eq!(clock.now(), t0);
    clock.clone().advance(Duration::from_millis(80));
    assert_eq!(
        clock.now() - t0,
        Duration::from_millis(80),
        "clones share time"
    );
}

fn demo() -> (DemoApp, ManualClock) {
    let clock = ManualClock::new();
    (DemoApp::with_clock(Box::new(clock.clone())), clock)
}

fn key(c: char) -> Input {
    Input::Key(KeyPress::plain(Key::Char(c)))
}

#[test]
fn demo_starts_playing_and_the_playhead_advances_on_tick() {
    let (mut app, clock) = demo();
    let np = app.view().now_playing.clone().unwrap();
    assert_eq!(np.state, PlayState::Playing);
    assert!(app.view().animating);
    assert!(np.peaks.is_some() && np.properties.is_some());
    clock.advance(Duration::from_millis(100));
    assert!(app.tick(), "view changed");
    assert_eq!(
        app.view().now_playing.as_ref().unwrap().position,
        Frame(4_410)
    );
    app.dispatch(Input::Key(KeyPress::plain(Key::Space)));
    assert!(!app.view().animating, "paused");
    clock.advance(Duration::from_millis(100));
    assert!(!app.tick());
}

#[test]
fn demo_moves_the_cursor_and_seeks_to_fractions() {
    let (mut app, _clock) = demo();
    let start = app.view().tree.cursor.unwrap();
    app.dispatch(key('j'));
    app.dispatch(Input::Key(KeyPress::plain(Key::Down)));
    app.dispatch(key('k'));
    assert_eq!(app.view().tree.cursor, Some(start + 1));
    app.dispatch(Input::Action(Action::SeekToFraction(0.5)));
    let np = app.view().now_playing.as_ref().unwrap();
    assert_eq!(np.position.0, np.frames.unwrap() / 2);
    app.dispatch(Input::Action(Action::SelectRow {
        pane: Pane::Shelves,
        index: 2,
    }));
    assert_eq!(
        (app.view().focus, app.view().shelves.cursor),
        (Pane::Shelves, Some(2))
    );
}

#[test]
fn demo_picker_opens_on_s_filters_text_and_closes() {
    let (mut app, _clock) = demo();
    app.dispatch(key('s'));
    assert!(
        matches!(&app.view().modal, Some(Modal::ShelfPicker { items, .. }) if items.len() == 2)
    );
    app.dispatch(Input::Text("bass".into()));
    match &app.view().modal {
        Some(Modal::ShelfPicker { items, .. }) => {
            assert_eq!(
                items,
                &[PickerItem::NewShelf {
                    name: "bass".into()
                }]
            )
        }
        other => panic!("picker should be open: {other:?}"),
    }
    app.dispatch(Input::Key(KeyPress::plain(Key::Enter)));
    assert!(app.view().modal.is_none());
    assert!(app.view().status.as_ref().unwrap().text.contains("bass"));
    app.dispatch(key('s'));
    app.dispatch(Input::Key(KeyPress::plain(Key::Esc)));
    assert!(app.view().modal.is_none(), "Esc cancels");
}

#[test]
fn demo_help_toggles_and_q_quits() {
    let (mut app, _clock) = demo();
    app.dispatch(key('?'));
    assert!(
        app.view()
            .help
            .as_ref()
            .is_some_and(|rows| !rows.is_empty())
    );
    app.dispatch(key('q'));
    assert!(!app.should_quit(), "help takes all keys");
    app.dispatch(key('?'));
    assert!(app.view().help.is_none());
    app.dispatch(key('q'));
    assert!(app.should_quit());
}
