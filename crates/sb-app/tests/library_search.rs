mod common;

use std::path::PathBuf;

use common::*;
use sb_core::{
    AdapterEvent, EntryKind, IndexSearchHit, IndexSearchQuery, IndexSearchResults, Key, Modal,
    ScanCoverage, SearchKind, find_match,
};

const FILES: &[&str] = &[
    "drums/kicks/kick.wav",
    "drums/snare.wav",
    "big_KICK.wav",
    "loop.wav",
    "sub_kick.wav",
];

fn coverage(h: &mut H, generation: u64, coverage: ScanCoverage) {
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: scan_status(generation, coverage),
    });
    h.tick();
}

fn confirm(h: &mut H, key: char, term: &str) {
    h.ch(key);
    h.text(term);
    h.press(Key::Enter);
    h.tick();
}

fn queries(h: &H) -> Vec<IndexSearchQuery> {
    h.library_calls()
        .into_iter()
        .filter_map(|call| match call {
            LibraryCall::Search(query) => Some(query),
            _ => None,
        })
        .collect()
}

fn hit(rel: &str, term: &str) -> IndexSearchHit {
    let path = path(rel);
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let matched = find_match(&name, term).expect("test hit matches its term");
    IndexSearchHit {
        path,
        name,
        kind: EntryKind::File,
        matched,
    }
}

fn results(hits: Vec<IndexSearchHit>, truncated: bool) -> IndexSearchResults {
    IndexSearchResults {
        root: PathBuf::from(ROOT),
        generation: 0,
        query_id: 0,
        hits,
        truncated,
    }
}

#[test]
fn f_and_slash_open_distinct_search_prompts() {
    let mut h = setup(FILES).build();
    h.ch('f');
    assert_eq!(
        h.view().modal,
        Some(Modal::Search {
            text: String::new(),
            kind: SearchKind::Visible,
        })
    );
    h.press(Key::Esc);
    h.ch('/');
    assert_eq!(
        h.view().modal,
        Some(Modal::Search {
            text: String::new(),
            kind: SearchKind::Library,
        })
    );
}

#[test]
fn building_and_degraded_use_visible_rows_without_index_queries() {
    let mut h = setup(FILES).build();
    h.cursor_to("drums");
    h.press(Key::Enter);
    h.tick();
    coverage(&mut h, 2, ScanCoverage::Building);
    confirm(&mut h, '/', "kick");
    assert_eq!(h.cursor_name(), "kicks");
    assert!(queries(&h).is_empty());

    coverage(&mut h, 3, ScanCoverage::Degraded);
    confirm(&mut h, '/', "loop");
    assert_eq!(h.cursor_name(), "loop.wav");
    assert!(queries(&h).is_empty());
}

#[test]
fn complete_hit_reveals_ancestors_urgently_then_auditions() {
    let mut h = setup(FILES).hold_search().hold_listings().build();
    h.release("");
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "kick");
    assert_eq!(h.cursor_name(), "drums");
    assert_eq!(queries(&h).len(), 1);
    assert_eq!(h.held_search().len(), 1);

    h.release_search(0, results(vec![hit("drums/kicks/kick.wav", "kick")], false));
    assert_eq!(h.held(), [path("drums"), path("drums/kicks")]);
    h.release("drums");
    assert_eq!(h.cursor_name(), "drums");
    h.release("drums/kicks");
    assert_eq!(h.cursor_name(), "kick.wav");
    assert!(h.tree().iter().any(|row| row == "  kicks/"));
    h.settle();
    assert_eq!(h.loads(), [path("drums/kicks/kick.wav")]);
}

#[test]
fn out_of_order_query_storm_accepts_only_the_latest_id() {
    let files = &["first.wav", "second.wav", "third.wav"];
    let mut h = setup(files).hold_search().build();
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "first");
    confirm(&mut h, '/', "second");
    confirm(&mut h, '/', "third");
    let queries = queries(&h);
    assert_eq!(queries.len(), 3);
    assert!(queries[0].query_id < queries[1].query_id);
    assert!(queries[1].query_id < queries[2].query_id);

    h.release_search(1, results(vec![hit("second.wav", "second")], false));
    h.release_search(0, results(vec![hit("first.wav", "first")], false));
    assert_eq!(
        h.cursor_name(),
        "first.wav",
        "stale results do not move the cursor"
    );
    h.release_search(0, results(vec![hit("third.wav", "third")], false));
    assert_eq!(h.cursor_name(), "third.wav");
}

#[test]
fn rescan_drops_late_results_and_reissues_for_the_new_complete_generation() {
    let mut h = setup(FILES).hold_search().build();
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "kick");
    assert_eq!(h.held_search().len(), 1);
    let before = h.cursor_name();

    coverage(&mut h, 2, ScanCoverage::Building);
    h.release_search(0, results(vec![hit("big_KICK.wav", "kick")], false));
    assert_eq!(h.cursor_name(), before, "the old generation is dropped");

    coverage(&mut h, 2, ScanCoverage::Complete);
    assert_eq!(
        h.held_search().len(),
        1,
        "the term is reissued at generation 2"
    );
    assert_eq!(queries(&h).last().unwrap().generation, 2);
    h.release_search(0, results(vec![hit("big_KICK.wav", "kick")], false));
    assert_eq!(h.cursor_name(), "big_KICK.wav");
}

#[test]
fn results_are_capped_and_navigation_wraps_within_the_bounded_hits() {
    let files: Vec<&'static str> = (0..70)
        .map(|n| &*Box::leak(format!("kick{n:02}.wav").into_boxed_str()))
        .collect();
    let mut h = setup(&files).hold_search().build();
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "kick");
    let hits = (0..70)
        .map(|n| hit(&format!("kick{n:02}.wav"), "kick"))
        .collect();
    h.release_search(0, results(hits, false));
    assert_eq!(h.cursor_name(), "kick00.wav");
    assert!(h.status_text().contains("64+"), "{}", h.status_text());
    h.ch('n');
    assert_eq!(h.cursor_name(), "kick01.wav");
    h.ch('N');
    assert_eq!(h.cursor_name(), "kick00.wav");
    h.ch('N');
    assert_eq!(h.cursor_name(), "kick63.wav", "wraps within the cap");
}

#[test]
fn a_hit_that_is_not_in_the_listing_never_moves_the_cursor() {
    let mut h = setup(FILES).hold_search().build();
    coverage(&mut h, 1, ScanCoverage::Complete);
    h.cursor_to("loop.wav");
    confirm(&mut h, '/', "missing");
    h.release_search(0, results(vec![hit("missing.wav", "missing")], false));
    assert_eq!(h.cursor_name(), "loop.wav");
    assert!(h.status_text().contains("vanished"), "{}", h.status_text());
}

#[test]
fn a_vanished_hit_does_not_skip_the_next_navigation_hit() {
    let mut h = setup(&["a_kick.wav", "d/c_kick.wav", "d/e_kick.wav"])
        .hold_search()
        .hold_listings()
        .build();
    h.release("");
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "kick");
    h.release_search(
        0,
        results(
            vec![
                hit("a_kick.wav", "kick"),
                hit("d/b_kick.wav", "kick"),
                hit("d/c_kick.wav", "kick"),
                hit("d/e_kick.wav", "kick"),
            ],
            false,
        ),
    );
    assert_eq!(h.cursor_name(), "a_kick.wav");

    h.ch('n');
    assert_eq!(h.held(), [path("d")], "b needs an urgent listing");
    h.release("d");
    assert_eq!(h.cursor_name(), "a_kick.wav", "the vanished b never lands");
    assert!(h.status_text().contains("vanished"), "{}", h.status_text());

    h.ch('n');
    assert_eq!(
        h.cursor_name(),
        "c_kick.wav",
        "removing b does not make n skip c"
    );
}

#[test]
fn user_cursor_movement_cancels_a_reveal_in_flight() {
    let mut h = setup(FILES).hold_search().hold_listings().build();
    h.release("");
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "kick");
    h.release_search(0, results(vec![hit("drums/kicks/kick.wav", "kick")], false));
    h.cursor_to("loop.wav");
    h.release("drums");
    h.release("drums/kicks");
    assert_eq!(h.cursor_name(), "loop.wav");
}

#[test]
fn moving_before_results_arrive_prevents_auto_reveal_but_not_explicit_navigation() {
    let mut h = setup(FILES).hold_search().build();
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "kick");
    h.cursor_to("loop.wav");
    h.release_search(0, results(vec![hit("big_KICK.wav", "kick")], false));
    assert_eq!(h.cursor_name(), "loop.wav");
    h.ch('n');
    assert_eq!(
        h.cursor_name(),
        "big_KICK.wav",
        "n explicitly reveals the first hit"
    );
}

#[test]
fn manual_movement_rebases_navigation_on_the_actual_cursor_hit() {
    let mut h = setup(&["a_kick.wav", "b_kick.wav", "c_kick.wav"])
        .hold_search()
        .build();
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "kick");
    h.release_search(
        0,
        results(
            vec![
                hit("a_kick.wav", "kick"),
                hit("b_kick.wav", "kick"),
                hit("c_kick.wav", "kick"),
            ],
            false,
        ),
    );
    assert_eq!(h.cursor_name(), "a_kick.wav");

    h.cursor_to("c_kick.wav");
    h.ch('n');
    assert_eq!(
        h.cursor_name(),
        "a_kick.wav",
        "n wraps after the manually selected c, not after the stale cached a"
    );
}

#[test]
fn changing_focus_before_results_arrive_prevents_auto_reveal() {
    let mut h = setup(FILES).hold_search().build();
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "kick");
    let before = h.cursor_name();
    h.press(Key::Tab);
    h.release_search(0, results(vec![hit("big_KICK.wav", "kick")], false));
    assert_eq!(h.view().focus, sb_core::Pane::Shelves);
    assert_eq!(h.cursor_name(), before);
}

#[test]
fn n_follows_the_most_recent_confirmed_kind() {
    let mut h = setup(FILES).hold_search().build();
    confirm(&mut h, 'f', "kick");
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "loop");
    h.release_search(0, results(vec![hit("loop.wav", "loop")], false));
    assert_eq!(h.cursor_name(), "loop.wav");
    confirm(&mut h, 'f', "kick");
    assert_eq!(
        h.cursor_name(),
        "sub_kick.wav",
        "visible confirmation again"
    );
    h.ch('n');
    assert_eq!(h.cursor_name(), "big_KICK.wav", "visible n wraps again");
}

#[test]
fn library_terms_highlight_with_the_shared_unicode_matcher() {
    let mut h = setup(&["ẞASS_Kick.wav"]).hold_search().build();
    coverage(&mut h, 1, ScanCoverage::Complete);
    confirm(&mut h, '/', "ßa");
    h.release_search(0, results(vec![hit("ẞASS_Kick.wav", "ßa")], false));
    let matched = h.view().tree.rows[0].matched.clone().unwrap();
    assert_eq!(&h.view().tree.rows[0].name[matched], "ẞA");
}
