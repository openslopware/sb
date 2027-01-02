use super::*;
use crate::analysis::{AudioSpec, Basis, Codec, FacetValue, Tempo};
use crate::event::{EntryTimes, EventQueue, event_channel};
use crate::index::{FileStamp, IndexNode};
use crate::input::{Action, Input, Key, KeyPress, Pane};
use crate::session::Session;
use crate::shelf::{ShelfItem, ShelfName};
use crate::signals;
use crate::state::{ShelvesState, StateStoreExt};
use crate::view::{AppHandle, Modal, PickerItem, PlayState};
use std::num::NonZeroUsize;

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
fn fake_library_scripts_and_holds_scan_replies() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::with_files(sink, root, &["a.wav", "drums/b.wav"]);
    let building = IndexStatus {
        root: root.into(),
        generation: 1,
        coverage: ScanCoverage::Building,
        persistence: IndexPersistence::Volatile,
        directories: 1,
        files: 0,
        errors: 0,
        skipped: 0,
        tempo_running: false,
        tempo_total: 0,
        tempo_completed: 0,
    };
    let complete = IndexStatus {
        coverage: ScanCoverage::Complete,
        directories: 2,
        files: 2,
        ..building.clone()
    };
    lib.script_scan(
        root,
        [
            IndexStatus {
                root: "/ignored".into(),
                generation: 99,
                ..building.clone()
            },
            IndexStatus {
                root: "/ignored".into(),
                generation: 99,
                ..complete.clone()
            },
        ],
    );
    lib.set_hold_replies(true);

    assert!(lib.scan(root));
    assert_eq!(lib.scan_requests(), [root]);
    assert_eq!(queue.drain().count(), 0, "held scan emits nothing");
    let pending = lib.pending();
    assert_eq!(pending.len(), 1);
    match &pending[0] {
        PendingLibraryReply::Scan {
            root: pending_root,
            statuses,
        } => {
            assert_eq!(pending_root, root);
            assert_eq!(statuses, &[building.clone(), complete.clone()]);
        }
        other => panic!("expected held scan, got {other:?}"),
    }

    lib.release(0);
    assert_eq!(
        queue.drain().collect::<Vec<_>>(),
        [
            AdapterEvent::IndexStatusChanged { status: building },
            AdapterEvent::IndexStatusChanged { status: complete },
        ]
    );
    assert!(lib.pending().is_empty());
}

#[test]
fn fake_library_assigns_fresh_generations_to_immediate_scripted_scans() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::new(sink);
    let status = |coverage| IndexStatus {
        root: "/ignored".into(),
        generation: 99,
        coverage,
        ..IndexStatus::default()
    };
    lib.script_scan(
        root,
        [
            status(ScanCoverage::Building),
            status(ScanCoverage::Complete),
        ],
    );
    lib.script_scan(
        root,
        [
            status(ScanCoverage::Building),
            status(ScanCoverage::Complete),
        ],
    );

    assert!(lib.scan(root));
    assert!(lib.scan(root));
    let statuses = queue
        .drain()
        .map(|event| match event {
            AdapterEvent::IndexStatusChanged { status } => status,
            other => panic!("expected index status, got {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.generation)
            .collect::<Vec<_>>(),
        [1, 1, 2, 2]
    );
    assert!(statuses.iter().all(|status| status.root.as_path() == root));
}

#[test]
fn fake_library_releases_listings_and_scans_in_any_order() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::with_files(sink, root, &["a.wav", "drums/b.wav"]);
    lib.set_hold_replies(true);
    lib.list(root);
    assert!(lib.scan(root));
    lib.list(&root.join("drums"));
    assert_eq!(lib.pending().len(), 3);

    lib.release(1);
    let first = queue.drain().collect::<Vec<_>>();
    assert!(matches!(
        first.as_slice(),
        [AdapterEvent::IndexStatusChanged { status }] if status.generation == 1
    ));
    lib.release_all();
    let remaining = queue.drain().collect::<Vec<_>>();
    assert_eq!(remaining.len(), 2, "both held listings arrive");
    assert!(matches!(
        &remaining[0],
        AdapterEvent::DirListed { dir, .. } if dir == root
    ));
    assert!(matches!(
        &remaining[1],
        AdapterEvent::DirListed { dir, .. } if dir == &root.join("drums")
    ));
}

fn search_query(root: &Path, term: &str, limit: usize) -> IndexSearchQuery {
    IndexSearchQuery {
        root: root.into(),
        generation: 3,
        query_id: 7,
        term: term.into(),
        limit: NonZeroUsize::new(limit).unwrap(),
    }
}

fn drain_searches(queue: &EventQueue) -> Vec<IndexSearchResults> {
    queue
        .drain()
        .map(|event| match event {
            AdapterEvent::IndexSearched { results } => results,
            other => panic!("expected IndexSearched, got {other:?}"),
        })
        .collect()
}

#[test]
fn fake_library_search_matches_its_tree_with_the_shared_matcher() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::with_files(
        sink,
        root,
        &["Kick_01.wav", "kicks/snare.wav", "kicks/kick_02.wav"],
    );
    lib.insert_dir(
        "/outside",
        vec![DirEntry {
            path: "/outside/kick_03.wav".into(),
            name: "kick_03.wav".into(),
            kind: EntryKind::File,
            times: EntryTimes::default(),
        }],
    );

    assert!(lib.search(search_query(root, "kick", 10)));
    let results = drain_searches(&queue);
    assert_eq!(results.len(), 1);
    let results = &results[0];
    assert_eq!(results.root, root);
    assert_eq!(results.generation, 3, "results carry the query identity");
    assert_eq!(results.query_id, 7);
    assert!(!results.truncated);
    let names: Vec<_> = results
        .hits
        .iter()
        .map(|hit| (hit.name.as_str(), hit.kind))
        .collect();
    assert_eq!(
        names,
        [
            ("kicks", EntryKind::Dir),
            ("Kick_01.wav", EntryKind::File),
            ("kick_02.wav", EntryKind::File),
        ],
        "directories first, then case-insensitive name; /outside is excluded"
    );
    for hit in &results.hits {
        assert!(
            hit.name[hit.matched.clone()].eq_ignore_ascii_case("kick"),
            "matched slices the display name: {hit:?}"
        );
        assert!(hit.path.starts_with(root));
        assert!(hit.path.as_path() != root, "the root itself is never a hit");
    }
    assert_eq!(
        &results.hits[1].name[results.hits[1].matched.clone()],
        "Kick"
    );
}

#[test]
fn fake_library_search_honours_the_limit_and_empty_terms() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::with_files(sink, root, &["kick_01.wav", "kick_02.wav"]);

    assert!(lib.search(search_query(root, "kick", 1)));
    let results = drain_searches(&queue);
    assert_eq!(results[0].hits.len(), 1);
    assert!(results[0].truncated, "one match was omitted");
    assert_eq!(results[0].hits[0].name, "kick_01.wav");

    assert!(lib.search(search_query(root, "kick", 2)));
    let results = drain_searches(&queue);
    assert_eq!(results[0].hits.len(), 2);
    assert!(!results[0].truncated);

    assert!(lib.search(search_query(root, "", 10)));
    let results = drain_searches(&queue);
    assert!(results[0].hits.is_empty(), "an empty term matches nothing");
    assert!(!results[0].truncated);
}

#[test]
fn fake_library_scripts_and_holds_search_replies() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::new(sink);
    let scripted = IndexSearchResults {
        root: root.into(),
        generation: 9,
        query_id: 42,
        hits: vec![IndexSearchHit {
            path: "/lib/x.wav".into(),
            name: "x.wav".into(),
            kind: EntryKind::File,
            matched: 0..1,
        }],
        truncated: true,
    };
    lib.script_search(root, scripted.clone());
    lib.set_hold_replies(true);

    assert!(lib.search(search_query(root, "x", 10)));
    assert_eq!(queue.drain().count(), 0, "held search emits nothing");
    assert_eq!(
        lib.pending(),
        [PendingLibraryReply::Searched {
            results: scripted.clone()
        }]
    );

    lib.release(0);
    assert_eq!(
        queue.drain().collect::<Vec<_>>(),
        [AdapterEvent::IndexSearched { results: scripted }],
        "scripted results are emitted verbatim, stale identity included"
    );
    assert!(lib.pending().is_empty());
}

#[test]
fn fake_library_can_reject_searches() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::with_files(sink, root, &["a.wav"]);
    lib.set_search_enabled(false);

    assert!(!lib.search(search_query(root, "a", 10)));
    assert_eq!(lib.search_requests(), [search_query(root, "a", 10)]);
    assert_eq!(queue.drain().count(), 0);

    lib.set_search_enabled(true);
    assert!(lib.search(search_query(root, "a", 10)));
    assert_eq!(lib.search_requests().len(), 2);
    assert_eq!(drain_searches(&queue).len(), 1);
}

#[test]
fn fake_library_can_reject_scans() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::new(sink);
    lib.script_scan(root, [IndexStatus::default()]);
    lib.set_scan_enabled(false);

    assert!(!lib.scan(root));
    assert_eq!(lib.scan_requests(), [root]);
    assert_eq!(queue.drain().count(), 0);

    lib.set_scan_enabled(true);
    assert!(
        lib.scan(root),
        "the disabled call did not consume the script"
    );
    assert_eq!(lib.scan_requests(), [root, root]);
    let events = queue.drain().collect::<Vec<_>>();
    assert!(matches!(
        events.as_slice(),
        [AdapterEvent::IndexStatusChanged { status }]
            if status.coverage == ScanCoverage::Building && status.generation == 1
    ));
}

#[test]
fn fake_library_default_scan_reports_counts_generation_and_soft_failures() {
    let (sink, queue) = channel();
    let root = Path::new("/lib");
    let lib = FakeLibrary::with_files(sink, root, &["a.wav", "drums/b.wav"]);
    lib.insert_error(root.join("bad"), "denied");
    lib.insert_dir(
        "/outside",
        vec![DirEntry {
            path: "/outside/other.wav".into(),
            name: "other.wav".into(),
            kind: EntryKind::File,
            times: EntryTimes::default(),
        }],
    );

    assert!(lib.scan(root));
    assert!(lib.scan(root));
    let statuses = queue
        .drain()
        .map(|event| match event {
            AdapterEvent::IndexStatusChanged { status } => status,
            other => panic!("expected index status, got {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(statuses.len(), 2);
    for (index, status) in statuses.iter().enumerate() {
        assert_eq!(status.generation, index as u64 + 1);
        assert_eq!(
            status.coverage,
            ScanCoverage::Complete,
            "an unreadable subdirectory is a soft skip, not a degradation"
        );
        assert_eq!(status.persistence, IndexPersistence::Volatile);
        assert_eq!(status.directories, 3);
        assert_eq!(status.files, 2);
        assert_eq!(status.errors, 0);
        assert_eq!(status.skipped, 1);
    }

    assert!(lib.scan(Path::new("/missing")));
    let events = queue.drain().collect::<Vec<_>>();
    assert!(matches!(
        events.as_slice(),
        [AdapterEvent::IndexStatusChanged { status }]
            if status.coverage == ScanCoverage::Degraded
                && status.directories == 0
                && status.files == 0
                && status.errors == 1
                && status.skipped == 0
    ));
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
    assert_eq!(
        player.output_latency(),
        Duration::ZERO,
        "zero until scripted"
    );
    handle.set_output_latency(Duration::from_millis(20));
    assert_eq!(player.output_latency(), Duration::from_millis(20));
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
            priority: Priority::Interactive,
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
fn mem_state_store_keeps_one_value_per_key_and_records_saves_and_flushes() {
    let key_a = StateKey::RootSession(PathBuf::from("/a"));
    let key_b = StateKey::RootSession(PathBuf::from("/b"));
    let kept = toml::Value::try_from(&Session {
        focus: Pane::Shelves,
        ..Session::default()
    })
    .unwrap();
    let store = MemStateStore::new().with(key_a.clone(), kept.clone());
    assert_eq!(store.load_value(&key_a).unwrap(), Some(kept.clone()));
    assert_eq!(store.load_value(&key_b).unwrap(), None);

    let mut fresh_session = Session::default();
    fresh_session.tree.cursor = Some("/b/kick.wav".into());
    let fresh = toml::Value::try_from(&fresh_session).unwrap();
    store.save_value(&key_b, &fresh).unwrap();
    assert_eq!(store.stored(&key_a), Some(kept), "other key untouched");
    assert_eq!(store.saves(), [(key_b.clone(), fresh.clone())]);
    store.flush().unwrap();
    assert_eq!(store.flushes(), 1);

    store.set_fail_saves(true);
    assert!(store.save_value(&key_b, &fresh).is_err());
    assert_eq!(
        store.stored(&key_b),
        Some(fresh.clone()),
        "failed save keeps the old value"
    );
    assert_eq!(store.saves().len(), 1);
    store.set_fail_flushes(true);
    assert!(store.flush().is_err());
    assert_eq!(store.flushes(), 2, "the failed flush is recorded too");
    store.set_corrupt("/backup");
    assert!(matches!(
        store.load_value(&key_a),
        Err(StoreError::Corrupt { .. })
    ));
}

#[test]
fn mem_state_store_round_trips_typed_slices() {
    let store = MemStateStore::new();
    let key = StateKey::RootSession(PathBuf::from("/a"));
    let session = Session {
        focus: Pane::Shelves,
        ..Session::default()
    };
    store.save_slice(&key, &session).unwrap();
    assert_eq!(store.load_slice::<Session>(&key).unwrap(), session);
    assert_eq!(
        store
            .load_slice::<Session>(&StateKey::RootSession(PathBuf::from("/b")))
            .unwrap(),
        Session::default(),
        "a missing slice loads the default"
    );

    let shelves = ShelvesState {
        last_used: Some(ShelfName::new("Kicks").unwrap()),
    };
    store.save_slice(&StateKey::Shelves, &shelves).unwrap();
    assert_eq!(
        store
            .load_slice::<ShelvesState>(&StateKey::Shelves)
            .unwrap(),
        shelves
    );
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
fn demo_exposes_every_index_state() {
    let (mut app, _clock) = demo();
    for coverage in [
        ScanCoverage::Building,
        ScanCoverage::Complete,
        ScanCoverage::Degraded,
    ] {
        for persistence in [
            IndexPersistence::Volatile,
            IndexPersistence::RootLocal,
            IndexPersistence::XdgFallback,
            IndexPersistence::Locked,
            IndexPersistence::Unavailable,
        ] {
            let status = IndexStatus {
                root: "/lib".into(),
                generation: 9,
                coverage,
                persistence,
                directories: 3,
                files: 2,
                errors: 0,
                skipped: 0,
                tempo_running: false,
                tempo_total: 0,
                tempo_completed: 0,
            };
            app.set_index_status(status.clone());
            assert_eq!(app.view().index_status.as_ref(), Some(&status));
        }
    }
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

fn checkpoint(generation: u64) -> ScanCheckpoint {
    ScanCheckpoint {
        generation,
        coverage: ScanCoverage::Building,
        working: vec![IndexNode::new(
            "drums/kick.wav".into(),
            EntryKind::File,
            FileStamp::default(),
        )],
        retained: Vec::new(),
        remaining: vec!["drums".into()],
        visited: vec![PathBuf::new()],
        authoritative: vec![PathBuf::new()],
        directories: 1,
        files: 1,
        errors: 0,
        skipped: 0,
    }
}

#[test]
fn fake_snapshot_store_round_trips_resume_and_publish_state() {
    let store = FakeIndexSnapshotStore::default();
    let checkpoint = checkpoint(7);
    store.save_checkpoint(&checkpoint).unwrap();
    assert_eq!(store.generation(), 7);
    assert_eq!(store.resume_generation(), Some(7));
    assert_eq!(store.stored().checkpoint, Some(checkpoint.clone()));
    assert_eq!(store.checkpoints(), [checkpoint]);

    let snapshot = LibrarySnapshot {
        generation: 8,
        nodes: vec![IndexNode::new(
            "drums/kick.wav".into(),
            EntryKind::File,
            FileStamp::default(),
        )],
    };
    store.publish(&snapshot).unwrap();
    assert_eq!(store.generation(), 8);
    assert_eq!(store.resume_generation(), None);
    assert_eq!(store.stored().active, Some(snapshot.clone()));
    assert_eq!(store.stored().checkpoint, None);
    assert_eq!(store.publications(), [snapshot]);
}

#[test]
fn fake_snapshot_store_ignores_stale_replacement_state() {
    let store = FakeIndexSnapshotStore::default();
    let current = LibrarySnapshot {
        generation: 5,
        nodes: Vec::new(),
    };
    store.publish(&current).unwrap();
    store.save_checkpoint(&checkpoint(3)).unwrap();
    assert!(store.stored().checkpoint.is_none());
    store
        .publish(&LibrarySnapshot {
            generation: 4,
            nodes: Vec::new(),
        })
        .unwrap();
    assert_eq!(store.stored().active, Some(current));
    assert_eq!(store.generation(), 5);
}

#[test]
fn fake_snapshot_store_allows_resume_but_not_late_equal_generation_writes() {
    let store = FakeIndexSnapshotStore::default();
    store
        .publish(&LibrarySnapshot {
            generation: 1,
            nodes: Vec::new(),
        })
        .unwrap();
    store.save_checkpoint(&checkpoint(2)).unwrap();
    store.save_checkpoint(&checkpoint(2)).unwrap();
    assert_eq!(store.resume_generation(), Some(2));
    store
        .publish(&LibrarySnapshot {
            generation: 2,
            nodes: vec![IndexNode::new(
                "drums/kick.wav".into(),
                EntryKind::File,
                FileStamp::default(),
            )],
        })
        .unwrap();
    let published = store.stored().active.unwrap();

    store.save_checkpoint(&checkpoint(2)).unwrap();
    assert_eq!(store.resume_generation(), None);
    store
        .publish(&LibrarySnapshot {
            generation: 2,
            nodes: Vec::new(),
        })
        .unwrap();
    assert_eq!(store.stored().active, Some(published));
    assert!(store.stored().checkpoint.is_none());
}

#[test]
fn fake_snapshot_store_rejects_late_writes_after_degraded_checkpoint() {
    let store = FakeIndexSnapshotStore::default();
    store
        .publish(&LibrarySnapshot {
            generation: 1,
            nodes: Vec::new(),
        })
        .unwrap();
    let mut degraded = checkpoint(2);
    degraded.coverage = ScanCoverage::Degraded;
    store.save_checkpoint(&degraded).unwrap();
    store.save_checkpoint(&checkpoint(2)).unwrap();
    assert_eq!(store.stored().checkpoint, Some(degraded.clone()));
    store
        .publish(&LibrarySnapshot {
            generation: 2,
            nodes: Vec::new(),
        })
        .unwrap();
    let stored = store.stored();
    assert_eq!(stored.active.unwrap().generation, 1);
    assert_eq!(stored.checkpoint, Some(degraded));
    assert_eq!(store.resume_generation(), None);

    store.save_checkpoint(&checkpoint(3)).unwrap();
    assert_eq!(store.resume_generation(), Some(3));
}

#[test]
fn fake_snapshot_store_scripts_failures_and_rejects_invalid_paths() {
    let store = FakeIndexSnapshotStore::default();
    store.set_persistence(IndexPersistence::XdgFallback);
    store.set_failures(true, true);
    assert!(store.load().is_err());
    assert!(store.save_checkpoint(&checkpoint(1)).is_err());
    assert!(
        store
            .publish(&LibrarySnapshot {
                generation: 1,
                nodes: Vec::new(),
            })
            .is_err()
    );
    assert_eq!(store.persistence(), IndexPersistence::XdgFallback);

    store.set_failures(false, false);
    let mut invalid = checkpoint(2);
    invalid.working[0].path = "../escape.wav".into();
    assert!(matches!(
        store.save_checkpoint(&invalid),
        Err(IndexStoreError::Corrupt(_))
    ));
    assert!(store.checkpoints().is_empty());
}

#[test]
fn fake_live_input_records_calls() {
    let mut input = FakeLiveInput::new();
    input.start();
    input.stop();
    assert_eq!(
        input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop]
    );
    assert!(input.take_calls().is_empty());
    input.start();
    assert_eq!(input.calls(), [LiveInputCall::Start]);
}
