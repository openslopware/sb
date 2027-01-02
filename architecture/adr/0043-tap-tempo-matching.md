> **SUPERSEDED IN PART by ADR-0053** — Decision 4's statement that beat-phase sync
> remains a future iteration is replaced by [ADR-0053](0053-player-sync.md), which
> designs beat-phase sync between instances (the live-capture detector part of
> Decision 4 was already landed by ADR-0044). The tap-matching mechanism stands.
> Body unchanged for history.
>
> **SUPERSEDED IN PART by ADR-0047** — the tempo dialog's modal presentation is replaced:
> Decision 3's `Modal::TapTempo` contract (modal context takes all keyboard input, framed
> modal presentation) and Decision 1's modal opening now describe a toggleable pane inside
> the player region per [ADR-0047](0047-toggleable-view-panes.md). The tap-matching
> mechanism (Decisions 1, 2 and 4: tap series, estimate, matching through the rate port,
> scope) stands. Body unchanged for history.

# ADR-0043: Tap tempo matches the loaded track's rate to an external beat

- Status: superseded in part by ADR-0047 (modal presentation) and ADR-0053 (decision 4's beat-phase-sync deferral); the tap-matching mechanism stands (decision 2 amended 2027-01-02 by user product decision, with ADR-0053's decision 4 amendment: the applied rate is tapped_bpm·k ÷ track_bpm at the metrical ratio k in {1, 1/2, 2} minimizing |tapped_bpm·k − track_bpm| — the tapped beat heard at the closest of 1:1, half-time and double-time, not forced 1:1 — clamped to the port range after the choice, which the clamp cannot change)
- Date: 2026-12-26
- View: adr_0043 (`architecture/images/adr/adr_0043.png`)
- Builds on: ADR-0040 (manual playback rate — this lands its reserved tempo-match),
  ADR-0017 and ADR-0034 (tempo readings and beat grids), ADR-0041 (bindings are
  customization — the binding itself lives in code, tests and the README, not here)

## Context

Live performance wants the loaded track to match an external beat. ADR-0040 reserved beat
sync as the follow-up to the rate MVP: "sync v1 = tempo-match when the master's reading is
unambiguous", with effective BPM = source tempo under the playhead × rate. Two iterations
are planned for the master's reading: tap tempo first, then live capture with realtime DSP
beat detection. This ADR lands the first.

## Decision

1. **Tap series as the tempo source.** The bound key in browse mode opens the tap-tempo modal;
   the opening press only opens it. Each further press records a tap on the app clock. Taps
   closer than 100 ms count as one (key repeats arrive faster than any human tap, and
   `Input::Key` carries no repeat flag to filter them by); a gap over 2 s starts a new
   series. The estimate is 60 / the mean inter-tap interval, available from two taps.
2. **Matching through the existing rate port.** The track's tempo is its source tempo
   under the playhead — the confident Signal reading's tempo-map span there, else its
   global BPM, else the Name reading's BPM; the same preference the tempo pill and hold
   widths use. The applied rate is tapped ÷ track, clamped to the port range (ADR-0040:
   0.25–4.0), sent as the existing `Action::SetRate`. Varispeed semantics stay: pitch
   follows speed; pitch correction remains reserved per ADR-0040 decision 4.
3. **Modal contract.** `Modal::TapTempo` carries the tap count, the estimated BPM, the
   track's BPM, the rate the confirm key would apply, and the key labels. The confirm key
   applies the rate and closes; without a computable rate (fewer than two taps, or no usable
   track tempo) it closes without applying. The cancel key closes without applying. Playback continues while the
   modal is open, and the modal context takes all keyboard input. Presentation: title
   above, the estimated BPM as a pill of at least 4x the body text in the middle (tempo
   sky, dimmed placeholder until an estimate exists), track/rate info and the key hints
   below, sections padded inside a framed margin so nothing touches the border. Keyboard
   shortcuts render as compact hotkey-peach pills (the stddev pill's color) everywhere
   they are mentioned — modal hint lines, the confirm dialog, the help overlay — while
   BPM readouts stay tempo sky and status buttons status green.
4. **Scope.** Tempo-match only. Beat-phase sync (position nudge) and the live-capture DSP
   detector remain future iterations; the tempo-facet feed fork ADR-0040 decision 5 lists
   is untouched — the app computes the rate from the readings it already holds.

## Consequences

- The applied rate resets per load, like every rate change (ADR-0040 status note); the
  rate fader pins outside its ±25 %/±50 % travel while the BPM pill stays correct.
- `Input::Key` carries no repeat flag, so the 100 ms floor guards key repeats rather
  than the frontend filtering them; holding the tap key down can still register a stray tap
  after the platform's repeat delay.
- No port changes: `set_rate` already existed, so the conformance kit is untouched.

## Alternatives considered

- **The opening press counts as the first tap** — rejected: the window should be open
  before tapping starts, so a mispress while opening costs nothing.
- **Pitch-correct matching (key-lock) from the start** — rejected per ADR-0040: varispeed
  now, key-lock later keeps every command's meaning stable.
- **Estimating from the last interval only** — rejected: one mistimed tap would swing the
  rate; the mean over the series is steadier on stage.
- **Filtering key repeats in the frontend** — rejected: `Event::Text` carries no repeat
  flag either, and the app-side floor also covers other frontends.
