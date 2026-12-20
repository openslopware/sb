# MVP acceptance

Status of the first iteration against spec §11 (quality bar) and §12 (acceptance), as of
2026-12-20.

## Verdict

The user ran the app on their desktop against their own music library and judged it good enough
for the first iteration. They reported one defect, unequal padding between the tree and shelves
panes, which is fixed in `f3f585a`. The automated gates below are green. Everything listed under
"Not yet confirmed" still needs a deliberate check on a real desktop.

## Automated gates

`make check` (fmt, clippy with `-D warnings` on all targets and features, all tests) passes with
274 tests across the workspace.

The end-to-end test `crates/samplebrowser/tests/end_to_end.rs` runs the real adapters through
the binary's own `compose`, with the player rendering into the test capture instead of a device.
Driven by scripted keys over a generated fixture tree, it:

1. expands a nested directory;
2. auditions a file and checks the loaded length and rate, the properties, the peaks, and that
   real samples were rendered;
3. seeks by small and large steps to exact frames;
4. toggles the loop on (the file keeps playing past its end) and off (it ends);
5. creates a shelf inline, adds files to two shelves and removes one;
6. exports both shelves and compares the flat copies byte for byte, including a `-2` clash
   suffix;
7. restarts and checks that the root, autoplay, both shelves and the last-used shelf are
   restored.

A second test covers a vanished `last_root` (falls back to `$HOME`) and a corrupt `shelves.json`
(the app starts and warns).

Every `Player` and `Decoder` implementation passes the `sb-core` conformance kit (ADR-0008),
including bit-exact gapless loops, a loop enabled while playing, and a loop enabled in the last
16 ms of a file.

## Performance (spec §11)

Measured headless in a release build:
`cargo test --release -p samplebrowser --test perf -- --ignored --nocapture`. Two runs over 10
distinct files each, so the analysis cache never hits. Times start at the tick that fires the
audition, after the 80 ms debounce. The player renders into the real-time test capture, so device
output latency is not included.

| Target | Measured | Result |
|---|---|---|
| Audition starts within 50 ms (local WAV) | median 2.0 ms, range 1.5 to 5.5 | pass |
| Properties within 30 ms | median 2.0 ms, range 1.5 to 4.5 | pass |
| Peaks for a 10 s WAV within 150 ms | 4.1 to 5.2 ms | pass |
| Expanding a 10k-entry directory does not stall the UI | 4.6 ms to 10,001 rows; slowest core dispatch or tick 0.7 ms | pass for the core |

Not measured: device output latency, and egui frame time with 10k visible rows.

## Acceptance walk-through (spec §12)

| Step | Status |
|---|---|
| Open a nested library with the mouse untouched | confirmed by the user |
| Walk files in a row, hearing each | confirmed by the user in general; the 50-file walk not done deliberately |
| Seek by small and large steps | covered by the end-to-end test |
| Add files to two shelves, creating one inline, remove one | covered by the end-to-end test |
| Export both shelves; flat copies with clash suffixes on disk | covered by the end-to-end test |
| A looped drum loop repeats without an audible gap | confirmed by the user by ear, with a one-period 480 Hz sine (100 samples at 48 kHz) looped against a continuous reference; bit-exact in the conformance kit |
| A two-finger swipe over the waveform scrubs smoothly; a click jumps | not yet confirmed |
| Shelves, last-used shelf and root restored after a restart | covered by the end-to-end test |

## Not yet confirmed on a real desktop

- Touchpad scrubbing sends pixel deltas and feels right; the mouse wheel steps by notches.
- Holding Down through many files starts one audition only after the cursor rests.
- Closing the window with the window manager's button saves settings (the code path is tested,
  the real close event is not).
- The shelves pane opens at its intended width. In the user's first screenshot it took about 60%
  of the window, against a 300 px default.

## Known limits of this iteration

- The player keeps the whole decoded file in memory (ADR-0009): about 230 MB for a 10-minute
  48 kHz stereo file.
- Directory listings are cached for the session; new files appear after a restart.
- A range decode over a short region of a long file decodes the whole file.
- Failed analysis providers are not cached, so a provider that always fails runs again on every
  request before its fallback.
- The shelf picker is keyboard-only.
