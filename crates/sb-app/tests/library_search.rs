mod common;

use std::path::PathBuf;

use common::*;
use sb_core::{
    AdapterEvent, EntryKind, IndexSearchHit, IndexSearchQuery, IndexSearchResults, Key,
    ScanCoverage, find_match,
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

/// Focuses the input with an empty term, types `term` and leaves the input for the list.
fn search(h: &mut H, term: &str) {
    h.ch('/');
    h.press(Key::Esc);
    h.ch('/');
    h.text(term);
    h.press(Key::Enter);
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

/// Directories only carry the hit badge; files never do.
fn badges(h: &H) -> Vec<(String, Option<usize>)> {
    h.view()
        .tree
        .rows
        .iter()
        .map(|r| (r.name.clone(), r.search_hits))
        .collect()
}

#[test]
fn typing_filters_the_loaded_rows_while_the_query_is_in_flight() {
    let mut h = setup(FILES).hold_search().build();
    h.ch('/');
    h.text("kick");
    assert!(h.view().search.focused);
    assert_eq!(
        h.tree(),
        ["big_KICK.wav", "sub_kick.wav"],
        "the loaded-row filter applies immediately, before any index answer"
    );
    assert_eq!(h.held_search().len(), 1);
    assert_eq!(h.held_search()[0].term, "kick");
}

#[test]
fn every_term_change_issues_a_fresh_query() {
    let mut h = setup(FILES).hold_search().build();
    h.ch('/');
    h.text("k");
    h.text("i");
    h.text("ck");
    let qs = queries(&h);
    assert_eq!(qs.len(), 3);
    assert_eq!(qs[0].term, "k");
    assert_eq!(qs[1].term, "ki");
    assert_eq!(qs[2].term, "kick");
    assert!(qs[0].query_id < qs[1].query_id && qs[1].query_id < qs[2].query_id);
}

#[test]
fn results_keep_hit_directories_visible_with_badges_and_n_reveals_on_demand() {
    let mut h = setup(FILES).hold_search().hold_listings().build();
    h.release("");
    h.ch('/');
    h.text("kick");
    assert_eq!(h.tree(), ["big_KICK.wav", "sub_kick.wav"]);
    h.release_search(
        0,
        results(
            vec![
                hit("drums/kicks/kick.wav", "kick"),
                hit("big_KICK.wav", "kick"),
            ],
            false,
        ),
    );
    // No auto-reveal: the cursor stays, and the hit's unlisted directories stay visible.
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    assert_eq!(h.tree(), ["drums/", "big_KICK.wav", "sub_kick.wav"]);
    assert_eq!(
        badges(&h),
        [
            ("drums".into(), Some(1)),
            ("big_KICK.wav".into(), None),
            ("sub_kick.wav".into(), None),
        ]
    );
    assert_eq!(h.status_text(), "2 library matches for \"kick\"");
    assert!(h.held().is_empty(), "nothing is listed until n reveals");

    h.press(Key::Enter);
    h.ch('n');
    assert_eq!(
        h.held(),
        [path("drums"), path("drums/kicks")],
        "n reveals the next hit through urgent ancestor listings"
    );
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    h.release("drums");
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    h.release("drums/kicks");
    assert_eq!(h.cursor_name(), "kick.wav");
    assert_eq!(
        h.tree(),
        [
            "drums/",
            "  kicks/",
            "    kick.wav",
            "big_KICK.wav",
            "sub_kick.wav"
        ]
    );
    h.settle();
    assert_eq!(h.loads(), [path("drums/kicks/kick.wav")]);
}

#[test]
fn building_and_degraded_issue_no_queries_and_filter_the_loaded_rows() {
    let mut h = setup(FILES).build();
    coverage(&mut h, 2, ScanCoverage::Building);
    search(&mut h, "kick");
    assert!(queries(&h).is_empty());
    assert_eq!(h.tree(), ["big_KICK.wav", "sub_kick.wav"]);
    h.ch('n');
    assert_eq!(
        h.cursor_name(),
        "sub_kick.wav",
        "n falls back to jumping between the loaded matches"
    );

    coverage(&mut h, 3, ScanCoverage::Degraded);
    search(&mut h, "loop");
    assert!(queries(&h).is_empty());
    assert_eq!(h.tree(), ["loop.wav"]);
}

#[test]
fn rescan_drops_late_results_and_reissues_the_term_for_the_new_generation() {
    let mut h = setup(FILES).hold_search().build();
    search(&mut h, "kick");
    assert_eq!(h.held_search().len(), 1);

    coverage(&mut h, 2, ScanCoverage::Building);
    h.release_search(0, results(vec![hit("big_KICK.wav", "kick")], false));
    assert!(
        h.view().tree.rows.iter().all(|r| r.search_hits.is_none()),
        "the old generation's results are dropped"
    );

    coverage(&mut h, 2, ScanCoverage::Complete);
    assert_eq!(
        h.held_search().len(),
        1,
        "the term is reissued at generation 2"
    );
    assert_eq!(queries(&h).last().unwrap().generation, 2);
    h.release_search(0, results(vec![hit("big_KICK.wav", "kick")], false));
    assert_eq!(h.status_text(), "1 library match for \"kick\"");
}

#[test]
fn out_of_order_query_storm_accepts_only_the_latest_id() {
    let files = &["first.wav", "second.wav", "third.wav"];
    let mut h = setup(files).hold_search().build();
    search(&mut h, "first");
    search(&mut h, "second");
    search(&mut h, "third");
    let qs = queries(&h);
    assert_eq!(qs.len(), 3);
    assert!(qs[0].query_id < qs[1].query_id && qs[1].query_id < qs[2].query_id);

    h.release_search(1, results(vec![hit("second.wav", "second")], false));
    assert!(
        h.view().tree.rows.iter().all(|r| r.search_hits.is_none()),
        "the middle answer is stale"
    );
    h.release_search(0, results(vec![hit("first.wav", "first")], false));
    assert!(
        h.view().tree.rows.iter().all(|r| r.search_hits.is_none()),
        "the oldest answer is stale too"
    );
    h.release_search(0, results(vec![hit("third.wav", "third")], false));
    assert_eq!(h.status_text(), "1 library match for \"third\"");
}

#[test]
fn results_are_capped_and_navigation_wraps_within_the_bounded_hits() {
    let files: Vec<&'static str> = (0..70)
        .map(|n| &*Box::leak(format!("kick{n:02}.wav").into_boxed_str()))
        .collect();
    let mut h = setup(&files).hold_search().build();
    search(&mut h, "kick");
    let hits = (0..70)
        .map(|n| hit(&format!("kick{n:02}.wav"), "kick"))
        .collect();
    h.release_search(0, results(hits, false));
    assert!(h.status_text().contains("64+"), "{}", h.status_text());
    assert_eq!(
        h.cursor_name(),
        "kick00.wav",
        "results never move the cursor"
    );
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
    search(&mut h, "missing");
    h.release_search(0, results(vec![hit("missing.wav", "missing")], false));
    assert!(
        h.tree().is_empty(),
        "the stale hit has no row and nothing loaded matches"
    );
    h.ch('n');
    assert!(h.status_text().contains("vanished"), "{}", h.status_text());
}

#[test]
fn a_vanished_hit_does_not_skip_the_next_navigation_hit() {
    let mut h = setup(&["a_kick.wav", "d/c_kick.wav", "d/e_kick.wav"])
        .hold_search()
        .hold_listings()
        .build();
    h.release("");
    search(&mut h, "kick");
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
    search(&mut h, "kick");
    h.release_search(0, results(vec![hit("drums/kicks/kick.wav", "kick")], false));
    h.ch('n');
    assert_eq!(h.held(), [path("drums"), path("drums/kicks")]);
    h.cursor_to("big_KICK.wav");
    h.release("drums");
    h.release("drums/kicks");
    assert_eq!(h.cursor_name(), "big_KICK.wav");
}

#[test]
fn results_filter_and_badge_but_never_move_the_cursor() {
    let mut h = setup(FILES).hold_search().build();
    h.cursor_to("big_KICK.wav");
    search(&mut h, "kick");
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    h.release_search(
        0,
        results(
            vec![
                hit("drums/kicks/kick.wav", "kick"),
                hit("sub_kick.wav", "kick"),
            ],
            false,
        ),
    );
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    assert_eq!(h.tree(), ["drums/", "big_KICK.wav", "sub_kick.wav"]);
    assert_eq!(
        badges(&h),
        [
            ("drums".into(), Some(1)),
            ("big_KICK.wav".into(), None),
            ("sub_kick.wav".into(), None),
        ]
    );
}

#[test]
fn manual_movement_rebases_navigation_on_the_actual_cursor_hit() {
    let mut h = setup(&["a_kick.wav", "b_kick.wav", "c_kick.wav"])
        .hold_search()
        .build();
    search(&mut h, "kick");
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
        "n wraps after the manually selected c, not after a stale cached hit"
    );
}

#[test]
fn library_terms_highlight_with_the_shared_unicode_matcher() {
    let mut h = setup(&["ẞASS_Kick.wav"]).hold_search().build();
    search(&mut h, "ßa");
    h.release_search(0, results(vec![hit("ẞASS_Kick.wav", "ßa")], false));
    let row = &h.view().tree.rows[0];
    let matched = row.matched.clone().unwrap();
    assert_eq!(&row.name[matched], "ẞA");
}
