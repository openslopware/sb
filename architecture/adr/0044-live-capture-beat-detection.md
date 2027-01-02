> **SUPERSEDED IN PART by ADR-0047** — replaced: (a) the modal presentation aspects (Decision
> 1's "closing the dialog", Decision 5's modal layout and 420 pt max width, Decision 6's
> dialog-open/dialog-closed conditions) — the tempo dialog is now a toggleable pane inside
> the player region; and (b) the three-source model (Decision 1's Tap/Live/Live-apply sources
> and Decision 6's per-source apply semantics) — [ADR-0047](0047-toggleable-view-panes.md)
> replaces it with two sources (Tap, Ext) plus an independent auto-apply flag. The live
> capture mechanism (Decisions 2–4) stands; the revert mechanism no longer stands — stopping
> tracking keeps the current rate (ADR-0047's status-line amendment, 2027-01). Body unchanged
> for history.

# ADR-0044: Live input beat detection as a tempo source for the rate match

- Status: superseded in part by ADR-0047 (modal presentation and the three-source model; the live capture mechanism stands — the revert mechanism no longer stands, stopping tracking keeps the current rate per ADR-0047's 2027-01 status-line amendment; decision 6's rate match amended 2027-01-02 by user product decision, with ADR-0053's decision 4 amendment: the detected beat is matched at the closest metrical ratio k in {1, 1/2, 2}, clamped to the port range after the choice)
- Date: 2026-12-26
- View: adr_0044 (`architecture/images/adr/adr_0044.png`)
- Builds on: ADR-0043 (tap tempo — iteration 1 of the tempo match, this is iteration 2),
  ADR-0040 (manual playback rate), ADR-0039 (PipeWire output engines, gst-free direction),
  ADR-0017 and ADR-0034 (tempo readings, beat grids), ADR-0033 (confidence semantics),
  ADR-0005 (sync core, asynchronous adapters), ADR-0041 (bindings live in code, tests and
  the README key table, never in ADRs)

## Context

ADR-0043 planned two iterations for the master's reading in the tempo match: tap tempo
first, then live capture with realtime DSP beat detection. This ADR designs the second:
the **default audio input device** as a DSP beat-detection tempo source inside the same
tempo dialog, with a capture waveform and a detected-BPM-over-time plot.

Product decisions were settled with the user on 2026-12-26: the dialog always opens in tap
mode; live mode defaults to detect-and-display with confirm-to-accept; auto-apply is a
separate explicit mode behind a second press of the mode toggle; the cancel key in auto-apply
reverts the rate; the plot shows detected BPM plus the track-tempo reference; mode switches must
also be clickable (keyboard first, mouse must work). The technical shape below is the
design-pass recommendation and is pending review; status stays proposed until the
implementation review checkpoint (the ADR-0040 lifecycle).

## Decision

1. **Three tempo sources in one dialog.** The tempo dialog (ADR-0043's modal) gains two
   live modes alongside tap:
   - **Tap** — unchanged from ADR-0043.
   - **Live** — detect and display: capture runs, the detected BPM, the capture waveform
     and the BPM plot are shown; the confirm key accepts (decision 6).
   - **Live-apply** — auto-apply: the rate continuously follows the detected BPM while
     the mode is active (decision 6).
   Mode switching: the dialog always opens in tap mode. The mode toggle moves tap → live;
   inside the live modes the same toggle switches between live and live-apply; the tap-mode
   binding returns to tap mode from any state. A switch press never records a tap, and a tap series
   survives mode switches (ADR-0043's 2 s gap rule still resets a stale series). Every mode
   switch is also clickable in the dialog (a mode-selector row); both paths send the same
   `Action`. Capture runs only while a live mode is active — leaving the live modes or
   closing the dialog stops it. The key bindings themselves live in `crates/sb-app/src/keymap.rs`,
   the sb-egui frontend, tests and the README key table per ADR-0041, not here.
2. **One new sb-core port: the live input as a beat source** (coordinator-owned; planned
   here at coordinator level rather than through a task-crate request). A new port trait
   (sketched `LiveInput`) in `sb-core/src/ports.rs` next to `Player`:
   `start() -> Result<(), String>` / `stop()`. Start errors carry a domain message (no
   input device, device busy, permission denied); the dialog shows the notice and stays
   usable — tap mode is unaffected.
   **No raw audio crosses the port.** The implementing adapter owns capture *and* beat
   detection and reports through two new `AdapterEvent` variants: level peaks for the
   waveform (min/max per captured block) and tempo readings (`bpm` + `confidence`) at the
   estimator's cadence. Rationale: ~86 blocks/s of raw f32 would flood the sync core's
   event queue and the ViewModel and put DSP on the UI thread; ADR-0005's async-adapter
   pattern carries readings, not streams (precedent: `FacetReady`). Format negotiation is
   adapter-internal — the contract says nothing about device rate or channels; the adapter
   downmixes to mono and resamples to the analyzer's 44.1 kHz (rubato, already a workspace
   dependency; the same conversion sb-decode applies for the Analyzer SPI). Fakes: a
   scriptable `FakeLiveInput` in sb-core fakes (start/stop call log, injectable start
   failure, scripted level/tempo emissions) keeps sb-app tests hermetic through the
   existing `H` harness and `sink.emit`. Contract additions sketched: the port, the two
   event variants, a tempo-source mode enum, and `Modal::TapTempo` live fields (mode,
   waveform-ring snapshot, BPM-history snapshot, notice); exact names are settled in the
   contract review.
3. **Backend: a PipeWire input stream in sb-audio; no second backend.** A new module
   (sketched `pipewire_input.rs`) behind a new `pipewire-input` feature (`dep:pipewire`,
   `dep:spa-sys` — the same deps as `pipewire-output`), mirroring `PipeWireOutput`'s
   dedicated-thread pattern (pipewire-rs 0.10 types are `!Send`): own thread, `MainLoopRc`,
   command timer, process callback, `Direction::Input`, media category Capture, auto-connect
   to the default source. No quantum/buffer negotiation work: the estimator's ~1.5 s update
   lattice (decision 4) dwarfs buffer latency. **Fallback story: none in this iteration** —
   no GStreamer input fallback (gst-free direction, ADR-0039; a second capture backend is a
   maintenance cost with no demand yet). When the feature is off or start fails, the live
   modes show the decision-2 notice and the user stays in tap mode. Live-daemon tests sit
   behind an env flag, mirroring `SB_PIPEWIRE_TEST=1`.
4. **Realtime DSP: reuse sb-analyzer-tempo's stages through a new public realtime API.**
   The batch analyzer's stages are reused, not reimplemented (provenance:
   ADR-0012's appendix — clean-room from Duxbury et al. 2003, Bello et
   al. 2004, Davies & Plumbley 2007, Stark et al. 2009):
   - **Onset stage**: `OnsetDetector` is already streaming and block-size independent; it
     is hard-coded to 44.1 kHz mono (hence decision 2's adapter-internal conversion).
     Export it through a new public module (sketched `live`).
   - **Scoring**: incremental on the existing lattice — adaptive threshold with its ±8-value
     context, comb filterbank per completed 512-value window every 128 values (~1.5 s), a
     sliding Viterbi decode over the recent window sequence (the batch decode runs on the
     recent slice each update — cheap at this size), fractional refine on the recent onset
     buffer.
   - **Reading semantics**: tempo range 60–235 BPM (periods 22..=86; octave ambiguity
     resolved by the 120 BPM prior and ADR-0018's duple preference, as in batch); first
     reading after roughly 4–6 s of capture (the first scorable window), updates every
     ~1.5 s; confidence = salience × stability as in batch, emitted at any confidence with
     presentation filtering per ADR-0033's lesson.
   - Implementation constraint recorded: `OnsetDetector`'s values `Vec` is never drained —
     the realtime API must track a consumed index or drain it. The estimator state lives on
     the capture thread inside the adapter; sb-audio gains a dependency edge on
     sb-analyzer-tempo (mirrored in the model). Batch analyzer behavior must not change;
     if it does, the provider version bumps per ADR-0032's caching rules.
5. **Visualizations: capture waveform + BPM-over-time plot, both new frontend widgets.**
   - **Waveform**: a scrolling min/max peak ring of the last ~30 s of capture, fed by the
     level events; the app keeps the bounded ring and the ViewModel carries an `Arc`
     snapshot in the modal. `Picture`/`MidCache` (sb-egui `detail.rs`) are typed to file
     sources — copy the pattern, not the code.
   - **Plot**: the detected BPM history over the same ~30 s window as a line, plus a
     horizontal reference line at the track's tempo under the playhead (settled with the
     user: detected + track reference). Drawn with raw `Painter` primitives like the
     existing waveform/spectrogram widgets — no `egui_plot` dependency. Update cadence =
     reading cadence (~1.5 s).
   - **Layout**: the modal's framed, padded sections (ADR-0043) gain a mode-selector row
     (clickable, with key pills) and, in live modes, the waveform and plot sections; the
     modal grows beyond its current 420 pt max width in live modes.
6. **Apply semantics per mode** (settled with the user):
   - **Tap**: unchanged (ADR-0043).
   - **Live**: the confirm key snapshots the current detected BPM — rate = detected ÷ track
     tempo under the playhead (the `hold::bpm_at` preference), clamped to `MIN_RATE..=MAX_RATE`,
     via the existing `Action::SetRate`; without a confident reading or a usable track
     tempo it closes without applying, like tap mode without an estimate.
   - **Live-apply**: each confident reading updates the rate continuously via `SetRate`
     (click-free by construction, ADR-0040); dropouts and low-confidence readings hold the
     last rate. The cancel key reverts the rate to the value held when the dialog opened; the
     confirm key closes keeping the current rate. Tracking stops when the mode or the dialog closes.
   - The loop-station resume rule (ADR-0026 amendment) is unaffected: the rate persists
     across pause/resume, and auto-apply only runs while the dialog is open. The rate still
     resets per load (ADR-0040).

## Consequences

- sb-core gains the decision-2 contract additions (coordinator-owned, planned here); the
  Player port and the conformance kit are untouched.
- sb-audio gains the `pipewire-input` feature, the input module and a dependency edge on
  sb-analyzer-tempo; the output engines are untouched.
- sb-analyzer-tempo gains visibility changes and a public realtime API; the batch analyzer
  is unchanged.
- sb-app gains the three-mode state machine, bounded rings for levels and BPM history,
  auto-apply tracking with revert-on-cancel (it stores the pre-dialog rate), and a
  mode-selector `Action` reachable from both the keymap and pointer input.
- sb-egui gains the mode selector, the waveform ring widget and the BPM plot widget.
- Latency budget: first reading ~4–6 s, updates ~1.5 s — acceptable for a tempo-match tool
  (tap mode needs human-tap time anyway). Beat-phase sync remains out of scope (ADR-0040's
  sync future).
- Tests stay hermetic via the fakes; a live PipeWire input test sits behind an env flag;
  the README key table gains the mode-toggle bindings at implementation time (ADR-0041).

## Alternatives considered

- **A raw-block capture port with the app routing blocks to a separate DSP port** —
  rejected: ~86 blocks/s would flood the sync core's event queue and the ViewModel, put FFT
  DSP on the UI thread, and add a second port; readings-only events keep the core
  deterministic (ADR-0005 pattern).
- **A GStreamer input fallback** — rejected: gst-free direction (ADR-0039); the notice +
  tap mode covers systems without PipeWire.
- **Continuous tracking as the only live mode** — rejected by product decision:
  detect-and-display with confirm-to-accept is the default; auto-apply is an explicit
  separate mode.
- **A new realtime estimator from scratch** — rejected: the in-house stages are reusable;
  provenance and constants live in ADR-0012's appendix.
- **egui_plot for the BPM plot** — rejected: raw `Painter` primitives match the existing
  widgets and add no dependency.
- **cpal for capture** — rejected per ADR-0039's output reasoning: no quantum/latency
  control, and native PipeWire fits the gst-free direction.
- **Opening the dialog directly in live mode** — rejected by product decision: the dialog
  always opens in tap mode.

## Review checkpoint

Once the first increment works end-to-end (port → adapter → modal → apply, tests green),
review this ADR and refactor if needed — the ADR-0040 lifecycle. Only then schedule
beat-phase sync and any second input backend.

## Status note — accepted at design review (2026-12-26)

Recorded after the user reviewed the design pass; the decision text above is unchanged.
The product decisions in Context are settled and the technical shape is accepted as the
implementation plan, superseding Context's "pending review" sentence. The review
checkpoint above still stands. The LikeC4 model edges stay `#proposed` until the
increment lands — the model mirrors landed state (ADR-0040 precedent).

## Status note — landed (2026-12-26)

Recorded after the implementation increments; the decision text above is unchanged except
where noted. Landed: the sb-core contracts (decision 2), the sb-analyzer-tempo realtime
API and the sb-audio PipeWire input adapter (decisions 3–4), the sb-app three-source state
machine (decisions 1, 6), the sb-egui mode selector, capture waveform and BPM plot
(decision 5), and the composition-root wiring with the unavailable stub as fallback.

Contract revision during integration (decision 2): `LiveInput::start` returns `()` and
never blocks — failures arrive as the new `AdapterEvent::LiveInputError { message }`
event, keeping the port inside ADR-0005's "calls return immediately, results arrive as
events" rule (the first draft's `Result` return needed a bounded negotiation wait that
would have frozen the UI thread). `start` while started and `stop` while not started are
documented no-ops; the app starts capture only when crossing from tap into a live source,
and the adapter also reports mid-capture stream failures through the same event.
sb-audio's `sb-analyzer-tempo` and `rubato` dependencies are optional under the
`pipewire-input` feature.

Verified: workspace tests 1019 passed / 0 failed / 5 ignored (1024 listed vs 979 at the
contract commit = +46 new, one renamed 1:1, none dropped); clippy shows only the 9
pre-existing sb-audio errors; fmt drift only in pre-existing regions; the live PipeWire
input test passed against the session daemon (`SB_PIPEWIRE_TEST=1`); all four build
configurations compile (default, all-features, gst-free with and without the input
feature). The review checkpoint above stays open for beat-phase sync scheduling.
