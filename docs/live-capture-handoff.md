# Handoff: live-capture beat detection (ADR-0043 iteration 2)

Feature: the **default audio input device** as a DSP-based beat-detection tempo source of the
tempo dialog (ADR-0043 iteration 2), with a mode toggle in the dialog. Status: **landed
2026-12-26** (ADR-0044 accepted and implemented; see its landing status note for the contract
revision and verification). This brief is now historical — kept for the design rationale and
technical intel. Open follow-ups: the ADR-0044 review checkpoint (beat-phase sync scheduling),
and exercising the mid-capture error path against a live daemon.

## Settled in ADR-0044 (do not reopen without amending the ADR)

1. **Three tempo sources in one dialog.** Tap (ADR-0043 unchanged), Live (detect and display,
   Enter accepts = snapshot apply), Live-apply (auto-apply: rate continuously follows the
   detected BPM). The dialog always opens in tap mode; the mode toggle moves tap → live and
   toggles live ↔ live-apply; the tap key returns to tap from any state. Switch presses never
   record taps; tap series survive switches. Mode switches are also clickable (mode-selector
   row; keyboard first, mouse must work; both paths send the same Action). Capture runs only
   while a live mode is active.
2. **One new sb-core port (`LiveInput`, sketched name)**: start/stop with domain error
   messages; **no raw audio crosses the port** — the adapter owns capture + DSP and emits
   level-peak and tempo-reading (bpm + confidence) `AdapterEvent`s. Format negotiation is
   adapter-internal (mono 44.1 kHz via rubato). Scriptable `FakeLiveInput` for hermetic tests.
   Coordinator-owned; entry in `docs/contract-requests.md` (Open).
3. **Backend**: PipeWire input stream in sb-audio (`pipewire_input.rs` sketched, new
   `pipewire-input` feature), mirroring `PipeWireOutput`'s dedicated-thread pattern,
   `Direction::Input`, default source. No GStreamer input fallback; no PipeWire → modal
   notice, user stays in tap mode. Live-daemon tests behind an env flag (like
   `SB_PIPEWIRE_TEST=1`).
4. **Realtime DSP**: reuse sb-analyzer-tempo stages via a new public realtime API (sketched
   `live` module): export `OnsetDetector` (streaming, block-size independent, hard-coded
   44.1 kHz mono), incremental scoring on the existing lattice (adaptive threshold, comb
   filterbank per 512-value window every 128 values ≈ 1.5 s, sliding Viterbi over recent
   windows, fractional refine). Range 60–235 BPM; first reading ~4–6 s; confidence =
   salience × stability, emitted at any confidence (ADR-0033 semantics). Constraint:
   `OnsetDetector`'s values `Vec` is never drained — track a consumed index or drain it.
   sb-audio gains a dependency edge on sb-analyzer-tempo (mirrored in model.c4 as #proposed).
5. **Visualizations**: scrolling min/max capture-waveform ring (~30 s, app-owned ring, `Arc`
   snapshot in the modal; copy the `Picture`/`MidCache` pattern, not the code) + BPM-over-time
   plot (detected BPM history line + horizontal track-tempo reference line; raw `Painter`
   primitives, no egui_plot). Modal gains a mode-selector row and live sections; grows beyond
   420 pt in live modes.
6. **Apply semantics**: tap unchanged; live = Enter snapshots detected ÷ track (clamped
   `MIN_RATE..=MAX_RATE`, via `Action::SetRate`), closes without applying when no confident
   reading; live-apply = continuous `SetRate` per confident reading, dropouts hold last rate,
   **Esc reverts to the pre-dialog rate, Enter keeps the current rate**. Loop-station resume
   rule unaffected; rate still resets per load.

## What the user asked for (their words)

- "a new mode for the tempo dialog. instead of tap in i want the default audio device to be used
  for a dsp based beat detection."
- "the dialog is the same, changes mode after pressing **l** for live instead of **t** for tap."
- "it shows a **waveform of the capture audio** and a **plot of detected bpm/speed over time**."
- On apply semantics: "it is a toggle. default detect and display, enter accepts. auto-apply
  mode behind a second l press. … need also a gui element as well. it is keyboard first, but
  mouse must work here too."
- "next feature will toggle the tapping as a source to external input. this dialog is going to
  get a bit more busy." (the modal layout was built with separated, padded sections for this)

## What has landed (commit a7c95f2, ADR-0043 — iteration 1, tap tempo)

- `t` in browse mode opens the tap-tempo modal; the opening press only opens it. Each further
  `t` records a tap on the app clock. Taps < 100 ms apart count as one (key-repeat guard;
  `Input::Key` carries no repeat flag); a gap > 2 s starts a new series. Estimate =
  60 / mean inter-tap interval, from ≥ 2 taps.
- Enter applies rate = tapped ÷ source tempo under the playhead (confident Signal reading's
  tempo-map span there → its global BPM → Name reading), clamped to the port range
  `MIN_RATE..=MAX_RATE` (0.25–4.0, new constants in `sb_core::ports`), via the existing
  `Action::SetRate`. Without an estimate or a usable track tempo, Enter closes without
  applying. Esc closes without applying. Playback continues while the modal is open; the
  modal context takes all keyboard input.
- Contracts added in sb-core: actions `OpenTapTempo` / `TapTempo` / `ApplyTapTempo`
  (`input.rs`), `Modal::TapTempo { taps, tapped_bpm, track_bpm, rate, tap, apply, cancel }`
  (`view.rs`), `MIN_RATE`/`MAX_RATE` (`ports.rs`, re-exported in `lib.rs`).
- sb-app: `Mode::TapTempo { taps: Vec<Instant> }`, `Context::TapTempo` keymap context
  (`t` tap, Enter apply, Esc cancel; Global `t` opens), pure math in `crates/sb-app/src/tap_tempo.rs`
  (`push_tap`, `estimate_bpm`, `matching_rate`), `hold::bpm_at` made `pub(crate)` for reuse.
- sb-egui: modal rendering with a big tempo-sky BPM pill (≥ 4× body text, dimmed placeholder
  until an estimate exists), info line (taps · track BPM → rate · effective BPM), help line;
  content wrapped in a `egui::Frame` with 20 pt inner margin; sections padded 12 pt apart.
  Keyboard shortcuts render as hotkey-**peach** pills (`key_pill`) in the modal hints, the
  confirm dialog and the help overlay; BPM readouts stay tempo-**sky**, status buttons green.
- Also landed earlier this arc (commits 323339c, 1f27a5b): Shift+scroll holds stand the view
  still (ADR-0042 amendment); right-drag holds a loop like Shift+drag (ADR-0025 amendment);
  Enter locks in any active hold as loop points (ADR-0026 amendment); resuming from pause in
  loop mode seeks to the loop's beginning (ADR-0026 amendment).

## Technical intel (verified during the design pass)

- `sb-core/src/ports.rs`: `Player` is output-only; no capture port exists. `Clock` port +
  `ManualClock` fake (advance(Duration)) for deterministic time in tests. Ports struct in
  `sb-app/src/app.rs:28-40` is the injection point for a new port.
- `sb-core/src/event.rs`: `AdapterEvent` variants + `EventSink.emit`; the app drains
  `MAX_EVENTS_PER_TICK = 512` per tick — new live-input events flow through here.
- `sb-audio`: worker thread + `Deck` behind a Mutex; `OutputEngine` trait
  (start/set_playing/flush/heard_frames/stop/block_output/decoder_output); `PipeWireOutput`
  runs its own thread with a process callback (`pipewire_output.rs`, the pattern to mirror
  for input); `fake-output` engine is the hermetic default in tests (`SB_AUDIO_OUTPUT=fake`);
  `AudioPlayer::with_capture` + `Capture` give bit-exact render capture for tests (needs
  feature `test-capture`; renamed from `GstPlayer` by ADR-0045) — render capture only, NOT
  device input; no input code exists anywhere.
- `sb-analyzer-tempo`: `onset.rs` `OnsetDetector` — `push(&mut self, samples: &[f32])`
  accepts any block size, emits one value per 512 samples (86.13 Hz at 44.1 kHz), values
  depend only on samples; all items `pub(crate)`, modules private. `period.rs`: periods
  22..=86 (60.1–234.9 BPM), window 512 values (5.9 s), hop 128 (1.5 s), comb reach 347;
  `comb_filterbank(window)` is a pure per-window function. `viterbi.rs` `decode` is batch
  over a likelihood matrix (runnable on a recent slice). `lib.rs`: `RATE = 44_100`,
  `MIN_ONSETS = 172` (2.0 s). Mono/44.1 kHz conversion happens in sb-decode for the batch
  SPI (channel mean + rubato `SincFixedIn`) — the capture adapter must do the same.
- sb-egui: tap-tempo modal at `frontend.rs:2011-2073` (arm in `fn modals`, `:1979`);
  `tap_bpm_pill` at `:919`; the layout comment at `:2025-2026` already anticipates the
  source toggle. `Picture`/`MidCache` in `detail.rs:75/:170` are file-source-typed and
  `pub(crate)`. No plot helpers exist; all drawing is raw `Painter` primitives; sb-egui has
  no egui_plot dep. Headless test harness in `crates/sb-egui/src/frontend/tests.rs`
  (`rendered_text` captures `Shape::Text` incl. pill text via `painter.galley`).
- sb-app test harness `H` (`crates/sb-app/tests/common/mod.rs`): `h.ch(c)`, `h.press(key)`,
  `h.act(action)`, `h.advance_ms(ms)` (ManualClock), `h.sink.emit(AdapterEvent::FacetReady…)`
  for tempo readings, `h.player.take_calls()`; `Setup::build` wires `Ports` at `:331-341`.
- Workspace `Cargo.toml`: `pipewire = "0.10"`, `spa-sys = "0.10"` (no version features),
  `rubato = "0.15.0"` already present.
- LikeC4 PNG export (verified reproducible): `npx -y likec4 export png architecture -o
  architecture/images/adr --flat -f adr_NNNN` (byte-differs from committed PNGs only in
  metadata; geometry identical). **Gotcha found this session**: an apostrophe inside a
  single-quoted `title '…'` breaks the view silently (blank 112×112 PNG) — this was why
  `adr_0043.png` was pending; fixed by rewording the title in `0043-tap-tempo-matching.c4`.

## Repo conventions to follow

- ADR lifecycle: new mechanism → new ADR (0044 exists, proposed); tombstone, never silently
  rewrite; mirror state in the LikeC4 model; each ADR has a `.c4` view file and a generated
  `architecture/images/adr/adr_NNNN.png`. ADR-0044's model edges are in as `#proposed`;
  flip them to `#accepted` when the increment lands. Review checkpoint per ADR-0044: review
  after the first end-to-end increment, ADR-0040 lifecycle.
- ADR-0041: key/gesture bindings live in code + tests + README key table, never in ADRs.
- Contract vocabulary: domain terms only in sb-core/sb-app; no backend/toolkit terms outside
  the adapter crate.
- sb-core is coordinator-owned: the ADR-0044 contract additions are planned at coordinator
  level (docs/contract-requests.md Open entry); exact names settled in the contract review.
- Update per-crate `HANDOFF.md` files for touched crates; README key table for bindings
  (mode-toggle bindings land with the code, not before).
- Gate: `make check` (fmt, clippy `-D warnings`, all tests). Known pre-existing drift on
  HEAD with the pinned toolchain: rustfmt diff in `crates/sb-core/src/fakes/mod.rs:537` and
  clippy errors in sb-audio — do not "fix" these; scope `cargo fmt` to touched crates only
  (never `cargo fmt --all`: it reformats the drift and creates huge unrelated diffs).

## Session hygiene lessons (from the tap-tempo session)

- Count test totals on **stdout only** (`cargo test … > file 2>err`); merging stderr into the
  pipe after rebuilds corrupts line-based counts (saw phantom 865 vs real 973). Verify no
  dropped tests with `cargo test --workspace --all-features -- --list` diffed against HEAD
  (tap-tempo session: 978 listed vs 957 at HEAD = exactly +21 new, 5 ignored perf tests).
- Stage with explicit `git add <paths>`, never `git add -A`.
- `git stash`/`checkout` between builds can make the next cargo run look short for the same
  counting reason — re-run before concluding anything.
- Background/long commands via the process tools, not `&`.
