# MVP acceptance

Status of the first iteration against spec §11 (quality bar) and §12 (acceptance), as of
2026-12-20.

## Verdict

The user ran the app on their desktop against their own music library and judged it good enough
for the first iteration. They reported one defect, unequal padding between the tree and shelves
panes, which is fixed in `f3f585a`. The automated gates below are green, and the user confirmed
every remaining desktop check (see "Confirmed on a real desktop"). The MVP is accepted.

## Automated gates

`make check` (fmt, clippy with `-D warnings` on all targets and features, all tests) passes with
276 tests across the workspace.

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
| Walk files in a row, hearing each | confirmed by the user, including holding Down through many files |
| Seek by small and large steps | covered by the end-to-end test |
| Add files to two shelves, creating one inline, remove one | covered by the end-to-end test |
| Export both shelves; flat copies with clash suffixes on disk | covered by the end-to-end test |
| A looped drum loop repeats without an audible gap | confirmed by the user by ear, with a one-period 480 Hz sine (100 samples at 48 kHz) looped against a continuous reference; bit-exact in the conformance kit |
| A two-finger swipe over the waveform scrubs smoothly; a click jumps | confirmed by the user |
| Shelves, last-used shelf and root restored after a restart | covered by the end-to-end test |

## Confirmed on a real desktop

The user reported all of these as passing:

- The loop is gapless through the audio device.
- Touchpad scrubbing over the waveform works, and the mouse wheel steps by notches.
- Holding Down through many files starts one audition only after the cursor rests.
- Closing the window with the window manager's button saves settings.
- The shelves pane opens at its intended width.

## Known limits of this iteration

- The player keeps the whole decoded file in memory (ADR-0009): about 230 MB for a 10-minute
  48 kHz stereo file.
- Directory listings are cached for the session; new files appear after a restart.
- A range decode over a short region of a long file decodes the whole file.
- Failed analysis providers are not cached, so a provider that always fails runs again on every
  request before its fallback.
- The shelf picker is keyboard-only.

## Library index first slice — T13 (2026-12-23)

This section covers the volatile filename-index slice (ADR-0027…0029), not the historical MVP
measurements above. Persistent storage, whole-library search, metadata analysis, and watchers are
outside this slice.

### Functional acceptance

The real-`compose` test
`startup_scan_reports_status_and_nested_browsing_without_writing_to_the_media_root` passes. It
starts the real filesystem library and player capture over a generated tree, renders the root,
opens two nested levels, and reaches generation 1 as `Complete`, `Volatile`, with 5 directories,
251 audio files, and 0 errors. Non-audio files are excluded from the count.

A before/after snapshot of relative paths, entry kinds, lengths, and modification times is
unchanged, and `.samplebrowser` is absent. This final-state snapshot does not detect a transient
create-then-delete or access-time changes; no media-root write path was added, and the adapter
tests separately cover index-path exclusion.

### Scaling fix found by acceptance

The first 50,001-file release run exceeded its 15 s timeout. The cause was quadratic behavior in
`Arena::ensure_node`: every inserted file re-sorted all of its parent's children. Clean batch
application now uses the reading's existing order instead of sorting per insertion; ancestor
creation, dirty listings, and retained-subtree merges keep their ordering behavior.

The deterministic regression `a_clean_wide_listing_is_not_resorted_per_entry` failed before the
fix with 1,000 child sorts for 1,000 entries and now allows at most one sort for the whole listing.
All 37 `sb-library` tests pass after the fix.

### Release responsiveness and memory

Final single-run command:

```text
CARGO_TARGET_DIR=target/t13 cargo test --release -p samplebrowser --test perf \
  index_scan_large_library -- --ignored --nocapture --test-threads=1
```

Measured on Linux with the tempdir on tmpfs. The fixture has 50,001 empty WAV files: 50,000 in one
wide directory and one below `alpha/nested`. It uses the real composition root, filesystem adapter,
and capture player. Both nested listings are asserted to return while coverage is still `Building`.
The terminal status is `Complete`, `Volatile`, 4 directories, 50,001 files, and 0 errors.

| Measurement | Final run (n=1) |
|---|---:|
| `Driver::start` (player + compose) | 14.8 ms |
| Root listing and initial status, after startup returns | 0.3 ms |
| `alpha` Enter to 3 rows, while `Building` | 0.3 ms |
| `nested` Enter to 4 rows, while `Building` | 0.3 ms |
| Startup through `Complete` | 110.9 ms |
| Slowest single core dispatch/tick | 0.005 ms |
| Process RSS baseline after fixture creation | 8.6 MiB |
| Process RSS at `Complete` | 71.7 MiB |
| Sampled peak process RSS | 71.7 MiB |
| Peak RSS delta from baseline | 63.1 MiB |

RSS is process-wide, including the test harness, player, and index; it is not an index-only
allocation measurement. Linux `VmRSS` is sampled around 0.2 ms polling intervals, so shorter
transient peaks can be missed. These are single-run core measurements, not cross-machine
benchmarks or egui frame-time measurements.

### Workspace gate

Final code passes `CARGO_TARGET_DIR=target/t13 make check`: formatting, workspace Clippy with
`-D warnings` on all targets/features, and all workspace tests. This includes the existing tree,
restore, playback, and real-composition end-to-end suites.

## Whole-library filename search — T14 (2026-12-23)

This slice implements ADR-0029 and ADR-0030; persistent snapshots and metadata facets remain T15
and T16. `f` searches visible rows, `/` searches the whole library, Backspace collapses/moves to
the parent, and the frontend owns `h` for hold loops. Index queries run only after confirmation.
Only a current `Complete` root/generation uses the index; `Building`, `Degraded`, and missing index
state use visible browser rows. Results are latest-wins, generation-checked, deterministic, and
capped at 64 hits.

### Functional acceptance

The real-`compose` test
`complete_index_search_reveals_ancestors_and_rescan_falls_back_to_visible_rows` passes. Its fixture
has the same term at `alpha/nested/deep-only.wav` and `z-deep-only.wav`. The Complete-index search
reveals the collapsed ancestors and selects the nested hit with the summary `2 library matches`.
It then collapses `alpha`, injects a newer `Building` generation through the test harness's event
sink, and confirms the same term. Only the visible root hit is selected; the older snapshot does
not re-expand `alpha/nested`. The before/after media-root snapshot is unchanged and
`.samplebrowser` is absent. The event injection is test-only; no production hook was added.

The sb-app suite covers source switching, query storms, rescan invalidation/reissue, bounded
wrapping, urgent reveal/audition, vanished hits, Unicode ranges, and user cursor movement before
results arrive, manual cursor movement rebases navigation, focus changes cancel auto-reveal, and
removing a vanished hit does not skip the next result. All sb-app tests and all 157 sb-egui tests
pass, including long Unicode prompts that retain the typed tail and source label. The independent sb-library
verification passes 33 unit and 23 integration tests, including deterministic bounded ordering,
duplicate-id rejection, and blocked-worker latest-wins proofs.

### Release search responsiveness

Final single-run command:

```text
CARGO_TARGET_DIR=target/t14-app cargo test --release -p samplebrowser --test perf \
  index_scan_large_library -- --ignored --nocapture --test-threads=1
```

Measured on Linux with the tempdir on tmpfs, using the same 50,001-empty-WAV fixture and real
composition as T13. Both nested opens again returned while `Building`.

| Measurement | T14 run (n=1) |
|---|---:|
| `Driver::start` (player + compose) | 13.9 ms |
| Root listing and initial status | 0.3 ms |
| `alpha` Enter to 3 rows, while `Building` | 0.3 ms |
| `nested` Enter to 4 rows, while `Building` | 0.3 ms |
| Startup through `Complete` | 115.1 ms |
| Slowest single dispatch/tick through `Complete` | 0.011 ms |
| Process RSS baseline / at `Complete` | 8.6 / 71.5 MiB |
| Sampled peak RSS through `Complete` / delta | 71.5 MiB / 63.0 MiB |
| `/ kick` to an already-visible indexed hit | 5.6 ms |
| `/ s49999` to a hit revealed in the 50,000-file directory | 61.1 ms |
| Slowest single search dispatch/tick | 18.628 ms |

RSS is process-wide and sampled before the searches, so revealing 50,004 core rows does not
contaminate the startup/index comparison. The 61.1 ms wide-hit figure includes the index query,
urgent wide-directory listing, cursor reveal, and core view derivation; it is not pure query
latency. The 5.6 ms visible-hit figure isolates the query/result path much more closely. All
figures are single-run core measurements, not cross-machine benchmarks or egui frame times.

### Workspace gate

Final code passes `CARGO_TARGET_DIR=target/t14 make check`: formatting, workspace Clippy with
`-D warnings` on all targets/features, and all workspace tests, including the four real-composition
end-to-end tests. `git diff --check` and LikeC4 validation are clean. Independent follow-up review
found no remaining blocking or medium issues in the cursor-navigation, auto-reveal, duplicate-id,
and prompt-elision fixes.

## Persistent filename snapshots — T15 (2026-12-23)

T15 adds root-relative SQLite snapshots while preserving T14's current-`Complete` search rule. The
primary is `.samplebrowser/index.sqlite`; XDG fallback is canonical-root-keyed with relative nodes,
and writer locks remain outside the media root. The original browse-root bytes are retained in app
state, settings, sessions, status events, and search reveal. Generations are monotonic per selected
store, not distributed across root-local and XDG. Metadata facets remain T16.

### Functional acceptance

The real-composition startup test now expects `RootLocal` and an actual database; media comparisons
exclude only the exact app-owned `.samplebrowser` directory. The nine tests in
`crates/samplebrowser/tests/persistence.rs` (including the subprocess helper) pass and cover:

- generation 1 → 2 across a real process restart, and a second writer reporting `Locked` before the
  root-local lock is released;
- a real SQLite `Building` checkpoint resuming generation 2 with exact `(directories, files, errors)
  = (1, 1, 0)`, retained nodes, and restored search;
- a real `Degraded` checkpoint retrying as generation 3 with fresh `(2, 2, 0)` counters and no retained
  subtree deletion;
- ancestor reveal and `2 library matches` from the restored generation-2 tree after process restart;
- relative/`.` and symlink root aliases, including exact raw root bytes, settings/session save and
  restore, and search reveal;
- user-owned index-directory collision fallback without overwriting user data.

The targeted suites pass 97 `sb-core`, 54 `sb-index`, and 40 `sb-library` unit + 23 integration tests,
plus 20 real-application tests with two performance measurements ignored. They cover public-worker
cancellation with the in-flight root at the checkpoint queue front and exact resume counters, urgent
overlays with retained subtrees, publish failure with in-memory Complete search, raw non-UTF-8 paths
and stamps, relocation, WAL/SHM crash-state bypass without side effects, symlinked DB/marker/sidecar collisions,
missing/malformed generation metadata, v1 migration, stale-write suppression, runtime health failover,
live backup consistency, and root/XDG lock pairing.

The loaded-snapshot latest-wins/bounded deterministic/Unicode/stale-identity matrix is an sb-library
state test using the fake store. Real SQLite search evidence is the Building and Degraded resume tests
and process-restart ancestor reveal above; the full T14 frontend/source-switching matrix is not rerun
against SQLite. Equal-generation replacement is now restricted to a matching unpublished `Building`
checkpoint, so late writes cannot turn terminal `Degraded` state back into a resumable generation.

Deterministic crash fixtures cover a crash-left WAL whose newer schema exists only in the WAL with no
SHM, and a genuine hot rollback journal verified by SQLite magic and a nonzero record count. The
rollback helper forces cache spill and is killed only after an uncommitted-write readiness handshake;
arbitrary kill timing is not used. Both cases preserve the root DB and sidecar bytes and names, create
no SHM, and remain writable through XDG fallback. Missing-main creation also preserves orphaned WAL
and hot-journal artifacts. Automatic root-local recovery from WAL/SHM or a hot
journal is intentionally not attempted. A corrupt main DB with a hot journal is likewise left
untouched; corrupt stores that can be classified without recovery are quarantined with their sidecars.

Acceptance testing and the first independent review found a retained-tree publication bug and
persistence edge cases. The retained merge now runs before both Complete and Degraded outcomes. Follow-up fixes cover read-only
probing, `NOFOLLOW` path handling, generation-floor reconciliation and runtime health, stale writes,
raw-path aliases, checked Windows UTF-16LE, and XDG lock-health priority. Known limits are documented
in `crates/sb-index/HANDOFF.md`: independent per-store generation histories, runtime memory-only
failover, preserved crash-left WAL/SHM/hot journals requiring external recovery before root-local
reuse, cooperative rather than joined lock release, no watcher/facets yet, and no guarantee against
hostile parent-directory races or hard-linked DB files.

### Release responsiveness and memory

Final single-run command:

```text
CARGO_TARGET_DIR=target/t15-release cargo test --release -p samplebrowser --test perf \
  index_scan_large_library -- --ignored --nocapture --test-threads=1
```

Measured on Linux with the tempdir on tmpfs, using the same 50,001-empty-WAV fixture and real
composition as T14, now with root-local SQLite enabled. Both nested opens returned while `Building`.
Terminal status was generation 1, `Complete`, `RootLocal`, 4 directories, 50,001 files, and 0 errors.

| Measurement | Final T15 run (n=1) |
|---|---:|
| `Driver::start` (player + compose) | 14.6 ms |
| Root listing and initial status | 0.3 ms |
| `alpha` Enter to 3 rows, while `Building` | 0.3 ms |
| `nested` Enter to 4 rows, while `Building` | 0.3 ms |
| Startup through `Complete` | 282.1 ms |
| Slowest single dispatch/tick through `Complete` | 0.015 ms |
| Process RSS baseline / at `Complete` | 9.0 / 84.0 MiB |
| Sampled peak RSS through `Complete` / delta | 84.0 MiB / 74.9 MiB |
| `/ kick` to an already-visible indexed hit | 6.3 ms |
| `/ s49999` to a hit revealed in the 50,000-file directory | 116.2 ms |
| Slowest single search dispatch/tick | 17.168 ms |

RSS is process-wide and sampled before the searches, so revealing 50,004 core rows does not
contaminate the startup/index comparison. The wide-hit figure includes the index query, urgent
wide-directory listing, cursor reveal, and core view derivation; it is not pure query latency. These
are single-run core measurements, not cross-machine benchmarks or egui frame times. Sampling uses
approximately 0.2 ms polling and can miss shorter transient peaks.

### Workspace gate and independent review

Final code passes `CARGO_TARGET_DIR=target/t15 make check` with exit code 0: formatting, workspace
Clippy with `-D warnings` on all targets/features, and all workspace tests. The focused acceptance run
passes 234 tests with two performance measurements ignored: 97 `sb-core`, 54 `sb-index`, 40 `sb-library`
unit + 23 integration, and 20 real-application tests. `git diff --check` is clean and LikeC4 reports
`Valid (31 files)`.

The final independent review reports no blocking or medium issues. It verified the terminal-`Degraded`
write rule, narrowed search evidence, newer crash-left WAL without SHM, genuine hot-journal fallback,
and missing-main orphaned WAL/journal preservation. T15 is accepted within the documented limits; T16
has not been started.
