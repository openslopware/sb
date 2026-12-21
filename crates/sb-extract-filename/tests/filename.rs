use std::path::Path;

use sb_core::{Basis, CancelToken, Cost, Facet, FacetKind, FacetValue, FileAnalyzer, Tempo};
use sb_extract_filename::FileNameTempo;

fn claimed(path: &str) -> Option<f32> {
    let facets = FileNameTempo
        .analyze(Path::new(path), &CancelToken::new())
        .unwrap_or_else(|e| panic!("{path}: {e}"));
    match facets.as_slice() {
        [] => None,
        [
            Facet {
                value:
                    FacetValue::Tempo(Tempo {
                        bpm,
                        basis: Basis::Name,
                        map: None,
                    }),
                confidence: None,
            },
        ] => Some(*bpm),
        other => panic!("{path}: unexpected facets {other:?}"),
    }
}

fn check(cases: &[(&str, Option<f32>)]) {
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|&(path, expected)| {
            let got = claimed(path);
            (got != expected).then(|| format!("{path:?}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn info() {
    let info = FileNameTempo.info();
    assert_eq!(info.id, "filename");
    assert_eq!(info.version, "1");
    assert_eq!(info.produces, vec![FacetKind::Tempo]);
    assert_eq!(info.cost, Cost::Cheap);
}

#[test]
fn marker_spellings() {
    check(&[
        ("/s/128bpm.wav", Some(128.0)),
        ("/s/128 BPM.wav", Some(128.0)),
        ("/s/128_bpm.wav", Some(128.0)),
        ("/s/128-Bpm.wav", Some(128.0)),
        ("/s/bpm128.wav", Some(128.0)),
        ("/s/BPM_128.wav", Some(128.0)),
        ("/s/bPm 128.wav", Some(128.0)),
        ("/s/Bpm-128.wav", Some(128.0)),
        ("/s/( F - 142 bpm ).wav", Some(142.0)),
        ("/s/bass_124bpm_Am.wav", Some(124.0)),
        ("/s/Kick_01_128bpm.wav", Some(128.0)),
        ("/s/128bpm", Some(128.0)),
    ]);
}

#[test]
fn decimals() {
    check(&[
        ("/s/loop 127.5bpm.wav", Some(127.5)),
        ("/s/loop_bpm_93.25.wav", Some(93.25)),
        ("/s/loop 128.0 BPM.wav", Some(128.0)),
        ("/s/loop 128. BPM.wav", None),
        ("/s/loop .5bpm.wav", None),
    ]);
}

#[test]
fn separators_other_than_one_joiner_break_the_claim() {
    check(&[
        ("/s/128  bpm.wav", None),
        ("/s/128__bpm.wav", None),
        ("/s/128 - bpm.wav", None),
        ("/s/128.bpm.wav", None),
        ("/s/128,bpm.wav", None),
        ("/s/bpm: 128.wav", None),
        ("/s/bpm=128.wav", None),
    ]);
}

#[test]
fn number_must_be_a_whole_token() {
    check(&[
        ("/s/a1128bpm.wav", None),
        ("/s/v2128bpm.wav", None),
        ("/s/v128bpm.wav", None),
        ("/s/1128bpm.wav", None),
        ("/s/8bpm.wav", None),
        ("/s/bpm1280.wav", None),
        ("/s/bpm128x.wav", None),
        ("/s/take2 128bpm.wav", Some(128.0)),
    ]);
}

#[test]
fn bpm_must_be_a_whole_word() {
    check(&[
        ("/s/128bpms.wav", None),
        ("/s/128bpmx.wav", None),
        ("/s/128 xbpm.wav", None),
        ("/s/xbpm128.wav", None),
        ("/s/128bpm01.wav", None),
        ("/s/01bpm128.wav", None),
        ("/s/128 bpm 01.wav", Some(128.0)),
    ]);
}

#[test]
fn bare_numbers_and_bare_markers_claim_nothing() {
    check(&[
        ("/s/kick 128.wav", None),
        ("/s/bpm.wav", None),
        ("/s/loop bpm.wav", None),
        ("/s/101-high_contrast-return_of_forever-bpm.mp3", None),
        ("/s/2024-05-01 session.wav", None),
        ("", None),
        ("/", None),
    ]);
}

#[test]
fn range_is_40_to_300() {
    check(&[
        ("/s/39bpm.wav", None),
        ("/s/39.9bpm.wav", None),
        ("/s/40bpm.wav", Some(40.0)),
        ("/s/300bpm.wav", Some(300.0)),
        ("/s/300.5bpm.wav", None),
        ("/s/301bpm.wav", None),
        ("/s/999bpm.wav", None),
    ]);
}

#[test]
fn first_plausible_claim_wins() {
    check(&[
        ("/s/120bpm 140bpm.wav", Some(120.0)),
        ("/s/bpm 90 120bpm.wav", Some(90.0)),
        ("/s/500bpm 120bpm.wav", Some(120.0)),
        ("/s/110 BPM 01.wav", Some(110.0)),
    ]);
}

#[test]
fn parent_folder_is_the_fallback() {
    check(&[
        ("/lib/Loops 128BPM/kick 01.wav", Some(128.0)),
        ("/lib/Loops 128BPM/kick 120bpm.wav", Some(120.0)),
        ("/lib/Loops 128BPM/kick 500bpm.wav", Some(128.0)),
        ("/lib/90bpm/Loops/kick.wav", None),
        ("Loops 128BPM/kick.wav", Some(128.0)),
        ("kick.wav", None),
    ]);
}

#[test]
fn only_the_stem_is_searched_not_the_extension() {
    check(&[
        ("/s/kick.128bpm", None),
        ("/s/SY L Contact 01 110 BPM.wav.wav", Some(110.0)),
    ]);
}

#[test]
fn real_library_names() {
    check(&[
        (
            "/SoundtrackLoops/SL Ambient Drones/SY L Caverns 01 110 BPM.wav",
            Some(110.0),
        ),
        (
            "/SoundtrackLoops/SL Ambient Drones/SY L Caverns 12 E.wav 110 BPM.wav",
            Some(110.0),
        ),
        (
            "/SoundtrackLoops/SL Ambient Drones/SY L Caverns 29 B 110 BPM.wav",
            Some(110.0),
        ),
        (
            "/SoundtrackLoops/SL Ambient Drones/SY L Dark Matter 11 110 BPM.wav.wav",
            Some(110.0),
        ),
        (
            "/SoundtrackLoops/SL Ambient Drones/SY L Drone Synth 03 120 BPM.wav",
            Some(120.0),
        ),
        (
            "/SoundtrackLoops/SL Bossanova Kit/DR L Drum Kit 70BPM Part A.wav",
            Some(70.0),
        ),
        (
            "/SoundtrackLoops/SL Brazilian Lounge/PC  L Brazilian Cuica  105 BPM 01.wav",
            Some(105.0),
        ),
        (
            "/SoundtrackLoops/SL Chillwave/KI L Chillwave Kick C 79BPM 01.wav",
            Some(79.0),
        ),
        (
            "/SoundtrackLoops/SL Soul Vocals/VO L Soul Vocal 110BPM B 01.wav",
            Some(110.0),
        ),
        (
            "/music/Chillaholic/chillaholic_-_ich_will-beat_93bpm.mp3",
            Some(93.0),
        ),
        (
            "/music/high contrast - true colours - CD 1/101-high_contrast-return_of_forever-bpm.mp3",
            None,
        ),
        (
            "/music/high contrast - true colours - CD 1/110-high_contrast-mermaid_scar-bpm.mp3",
            None,
        ),
        (
            "/music/jazzanova soon 2002/01-jazzanova-soon_-_a_touch_of_jazz_mix-bpm.mp3",
            None,
        ),
        (
            "/music/Spacey Koala - Brocoliptus Rex/Spacey Koala - Brocoliptus Rex - 01 Avocadosaur ( E - 136 bpm ).flac",
            Some(136.0),
        ),
        (
            "/music/Spacey Koala - Brocoliptus Rex/Spacey Koala - Brocoliptus Rex - 02 Brocoliptus Rex ( D# -142 bpm ).flac",
            Some(142.0),
        ),
        (
            "/music/Spacey Koala - Eucapocalyptus/Spacey Koala - Eucapocalyptus - 02 Spacey Koala & Narkotik - Les Orgues Oeilleux ( G - 142 bpm ).flac",
            Some(142.0),
        ),
        (
            "/music/Spacey Koala - Eucapocalyptus/Spacey Koala - Eucapocalyptus - 05 Spacey Koala - Vibe Rating (D# - 148 bpm ).flac",
            Some(148.0),
        ),
        (
            "/music/Spacey Koala - Eucapocalyptus/Spacey Koala & Formationz - Eucapocalyptus - 04 Spacey Koala & Formationz - Your blood is harsh (F - 142 bpm ).flac",
            Some(142.0),
        ),
    ]);
}
