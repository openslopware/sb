> **SUPERSEDED IN PART by ADR-0053** — Decision 5's sync sketch ("sync v1 =
> tempo-match when the master's reading is unambiguous, then the user nudges the
> absolute position") is replaced by [ADR-0053](0053-player-sync.md): follow chosen
> per follower with no master, automatic phase hold via temporary rate offsets, and
> quantized jump-align. The rate/phase math (effective BPM = source tempo × rate;
> phase = (position − grid origin) mod period / period) and both nudge mechanisms
> (temporary rate offset via `set_rate`, sample-exact `seek`) still stand and are
> built on unchanged. Body unchanged for history.

# ADR-0040: Manual playback rate (varispeed) first; pitch correction and beat sync reserved

- Status: accepted; decision 5's sync sketch superseded in part by ADR-0053 (the rate/phase math and nudge mechanisms stand)
- Date: 2026-12-26
- View: adr_0040 (`architecture/images/adr/adr_0040.png`)
- Extends: ADR-0008 (sample-frame timeline), ADR-0009 (in-memory deck), ADR-0023 (vinyl scrub),
  ADR-0037 (player process boundary, proposed), ADR-0039 (output engines)

## Context

The end goal is syncing two players to the same beat grid, with the player aware of the BPM it
is currently at after speed changes. That is deferred. The first iteration is deliberately
smaller: **manual playback speed as on a turntable** — varispeed, where pitch follows speed.

Two committed later features constrain today's API design:

1. **Pitch correction** — keeping pitch correct while speed changes (key-lock / master-tempo),
  and possibly independent pitch shift. It must be addable without redefining existing commands.
2. **Beat sync** — tempo-match plus position nudge between players, on the beat grids ADR-0034
  already analyzes. Bar-level sync is out of scope (no downbeat estimator exists; ADR-0034 is
  explicit that "bars" are every fourth beat, not a downbeat claim); manual beat/offbeat/bar
  quantization stays a user-controlled player feature.

## Decision

1. **`Player::set_rate(rate: f32)` with varispeed semantics.** Rate is source frames consumed
   per output frame: 1.0 normal, 0.5 half speed, 2.0 double speed. **Pitch follows speed** — the
   same semantics `scrub` already documents (ADR-0023), so the port vocabulary is consistent.
   Clamps to a supported range (0.25–4.0). Rate changes are **click-free by construction**: the
   read position stays continuous, only its velocity changes, so no crossfade is needed.
2. **Deck-internal implementation, one timeline.** The rate is threaded through all three push
   paths in `sb-audio`'s deck (`push`, `push_mixed`, `push_scrubbed`): output frame `i` reads the
   source at `cursor + i * rate` with **linear interpolation** (`Decoded::sample` truncates
   fractional frames today — fine for scrubbing, crunchy for sustained half speed). A fractional
   carry keeps the `u64` cursor exact for region/loop logic while reads stay continuous across
   blocks; `next_step` limits output frames per push so source consumption stays within decoded
   and loop bounds at any rate. The feed's spans already record non-1.0 speed (the vinyl scrub
   uses them), so `position()` mapping is unchanged in kind. Hold and loop crossfade math becomes
   rate-aware: fade lengths are source frames and stretch by 1/rate in output frames. **Output
   engines are untouched** — the feature is engine-agnostic, so the gst vs gst-free question does
   not affect it.
3. **Scrub suspends the global rate.** The vinyl model owns speed absolutely while scrubbing;
   `scrub_end` resumes the set rate. Both are varispeed, so the suspension is semantically
   consistent rather than a mode clash.
4. **Pitch correction lands later as orthogonal additions that never redefine `set_rate`:**
   - a **key-lock / master-tempo toggle**: when on, rate changes preserve pitch — this is the
     time-stretch feature, implemented as a DSP stage on the `BlockOutput` seam (ADR-0039) with
     time and pitch ratios, the pitch ratio fixed at unity until then;
   - **`set_pitch(semitones)`**: independent pitch shift at constant speed, if wanted.
   Both compose (key-lock on + pitch shift = shifted pitch held across rate changes). Domain
   vocabulary only in `sb-core`: pitch fader, key lock, semitones — no DSP terms.
5. **Beat sync builds on this API later, unchanged in kind:**
   - effective BPM = source tempo under the playhead (ADR-0017 tempo-map lookup) × rate;
   - beat phase is **rate-independent**: the ADR-0034 grid and `position()` are both in source
     frames, so phase = `(position − grid origin) mod period / period`;
   - sync v1 = tempo-match when the master's reading is unambiguous, then the user nudges the
     absolute position (a temporary rate offset via `set_rate`, or a sample-exact `seek`);
   - prerequisite fork to resolve when sync starts: how the source tempo facet enters the player
     (pushed at load in today's architecture vs pulled per ADR-0037 decision 4; local analysis in
     the player conflicts with ADR-0003's independent-decode rule);
   - loop snapping — ADR-0034's deferred follow-up — pulls in when sync starts, because a loop
     wrap jumps `position()` and therefore the phase.

## Consequences

- The `Player` port gains a method; `sb-core` is coordinator-owned, so task crates route the
  contract change through `docs/contract-requests.md`. All implementors update, fakes included.
- The conformance kit keeps its bit-exact checks at rate 1.0; rate ≠ 1 needs tolerance-based
  checks (duration ratio, position mapping, loop wrap at rate), runnable headless on the fake
  output engine.
- The hold/crossfade paths becoming rate-aware is the most intricate part of the increment.
- No output-engine change, no new dependencies, no packaging impact.

## Alternatives considered

- **Pitch-preserving `set_rate` from the start** — rejected: turntable semantics are wanted now,
  and a command whose meaning changes between versions is a contract lie. Varispeed now,
  key-lock later keeps every command's meaning stable.
- **Varispeed as a resampler stage on the `BlockOutput` seam** — rejected: the deck's output
  timeline (`feed.out`) would diverge from pushed frames, moving span and tail accounting into
  the stage. Deck-internal rate keeps one timeline.
- **A GStreamer `scaletempo`/`soundtouch` element** — rejected as in the ADR-0039 discussion: an
  opaque re-timing element breaks position mapping, flush and gapless-loop guarantees, and says
  nothing about varispeed anyway (those elements preserve pitch).

## Review checkpoint

Once the rate MVP works end-to-end (port → worker → deck → UI control, tests green), review this
ADR and refactor if needed. Only then schedule pitch correction and the tempo-facet feed fork
that BPM awareness and beat sync depend on. The door for those features stays open by decisions
4 and 5 above.

## Status note — rate MVP landed (2026-12-26)

Recorded after the increment that implemented decisions 1-3; the decision text above is
unchanged. Landed: `Player::set_rate` (ports.rs) with `Action::SetRate` and `NowPlaying.rate`;
`Command::SetRate` handled in both worker phases; the deck's rate (fractional read position with
a carry, Catmull-Rom interpolation via `vinyl::interpolate`, rate-aware `next_step` and
crossfades, spans recording the rate); a Technics-1210-style vertical rate fader at the right
edge of the waveform pane (slower up, faster down as on the 1210, linear travel with a
±25%/±50% range switch, center detent at 1.00x, reset button, recomputed BPM above the slider)
with the drawn playhead advancing
at the rate. Verified: workspace tests green (sb-audio 19 unit +
18 player incl. 4 new rate tests, conformance kit bit-exact at rate 1.0), gst-free build clean.

Decisions made on the way, to confirm at review:

- **Rate persists across stop/pause/seek and resets per load** (turntable fader semantics):
  `Deck::reset` restores 1.0; the app mirror resets in `start()`, not `stop()`.
- **Point-sampling aliases at integer rates above 1x**: at exactly 2.0x from a whole-frame
  origin only even source frames are read, so a single-frame impulse on an odd frame is
  inaudible. Turntable-faithful (a real deck skips samples), but the future conformance-kit
  rate scenarios must not assert impulse audibility at integer rates > 1 without an
  anti-aliasing decision.
- **Open review items**: conformance-kit rate scenarios are pending (RefPlayer stores the rate
  but does not render it); the egui playhead snap threshold does not scale with rate and can
  jump at 4.0x (frontend `SNAP_SECONDS`); commands sent while the worker is Idle are dropped,
  so `set_rate` before `load` does nothing.
- Pre-existing, unrelated to this increment: `make check`'s fmt and clippy steps are red on
  master (workspace-wide rustfmt drift; 9 clippy errors in `pipewire_output.rs`/`lib.rs:251`).
