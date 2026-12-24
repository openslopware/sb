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

## Persistent background tempo facets — T16 (2026-12-23)

T16 implements ADR-0032 for tempo only. A shared root-bound store persists filename snapshots and
tempo facets, one analysis engine serves interactive and background requests, and available file BPM
appears in browser rows without auditioning each file. Tags, artwork, watchers, peaks/properties
persistence, and multi-writer facet merging remain later work.

### Functional acceptance

The real-composition tests in `crates/samplebrowser/tests/tempo.rs` pass with autoplay disabled. They
prove that background signal-derived and filename-derived BPM reach actual browser rows without
auditioning those files, and that the real `tempo`/`4` and `filename`/`1` provider rows survive
shutdown and whole-library relocation. The ten tests in `tests/persistence.rs` include a seeded real
SQLite tempo facet removed by `--reindex` while traversal rebuilds from the root, plus the existing
process-restart, checkpoint, lock, and root-alias coverage. CLI parsing covers `--reindex`.

The library and analysis suites prove the boundary conditions:

- Only a zero-error `Complete` publication prunes missing facets and enumerates tempo work;
  `Building` and `Degraded` enumerate nothing. Submission uses 64-file worker chunks, O(1) background
  dedupe, and `Priority::Background`, preserving search responsiveness and interactive preemption.
- Facet identity is root-relative path + exact size/mtime + provider id/version/kind. Ordinary reopen
  keeps the facet generation for restart hits; `--reindex` clears on the index worker and advances a
  reindex-only floor. Clear failure degrades the current scan separately from traversal errors, so it
  does not poison later checkpoints.
- The planner re-stats before cache and provider emissions. Changed results are neither emitted nor
  cached. A continuously changing file gets the initial attempt plus at most three restarts, then
  unresolved kinds fail with `file keeps changing` and later background work proceeds. Neither cap
  exhaustion nor a clean post-restart provider failure emits a contradictory terminal failure for a
  kind already reported.
- Schema v4 migrates v1/v2/v3 after a consistent backup. An intermediate v3 table without
  `facets.generation` is rebuilt transactionally with its rows preserved at generation 0 behind floor
  1; a compatible v3 table and a newer existing floor are preserved. A corrupt stored facet is
  deleted and treated as a miss rather than disabling the store.

The app/UI suites cover Signal-first path-keyed readings, newer-generation invalidation, static row
formatting without a playhead-map suffix, and bounded frontend draining. The 600-event regression
drains as 512 + 88 with zero-based payloads 511 and 599.

### Release responsiveness and memory

Final command, run three times against the final code:

```text
CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/t16-release cargo test --release -p samplebrowser \
  --test perf index_scan_large_library -- --ignored --nocapture --test-threads=1
```

The fixture is the same 50,001-empty-WAV tree through real `compose` and filesystem adapters. Every
run opened `alpha` and `nested` while coverage was `Building`/`Building`, then reached generation 1,
`Complete`, `RootLocal`, 4 directories, 50,001 files, and 0 errors. The table gives ranges across the
three invocations; each individual measurement inside the test has n=1.

| Measurement | Three-run range |
|---|---:|
| `Driver::start` (player + compose) | 14.5–24.8 ms |
| Root listing and initial status | 0.3 ms |
| `alpha` Enter to 3 rows, while `Building` | 0.3 ms |
| `nested` Enter to 4 rows, while `Building` | 0.3 ms |
| Startup through `Complete` | 377.8–384.8 ms |
| Slowest single dispatch/tick through `Complete` | 0.014–0.023 ms |
| `/ kick` to an already-visible indexed hit | 5.8–6.2 ms |
| `/ s49999` to a hit revealed in the 50,000-file directory | 118.7–129.7 ms |
| Slowest single search dispatch/tick | 17.137–17.491 ms |
| Process RSS baseline / at `Complete` | 8.8–8.9 / 88.3–89.3 MiB |
| Sampled peak RSS / delta from baseline | 88.2–89.3 / 79.3–80.5 MiB |

RSS is process-wide, including the harness, player, and index, and is sampled at approximately
0.2 ms intervals, so shorter transients can be missed. The wide-hit figure includes the index query,
urgent wide-directory listing, cursor reveal, and core view derivation. These are core measurements,
not cross-machine benchmarks or egui frame-time measurements.

### Workspace gate, architecture, and independent review

The final required target/t16 gate, rerun as
`CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/t16 make check`, exits 0. An earlier attempt stopped at
a linker bus error with 141 MiB free; removing only generated T16 release/incremental artifacts and
disabling incremental compilation allowed the rerun to complete. Formatting, workspace Clippy with
`-D warnings` on all targets/features, and all tests pass: **813 passed, 0 failed, 5 ignored** across 59 unit, integration,
and doc-test suites. The ignored tests are the two release measurements and three documentation
tests. The directly affected crates account for 675 passing tests: 108 `sb-core`, 46 `sb-analysis`,
62 `sb-index`, 45 `sb-library` unit + 23 integration, 206 `sb-app`, 162 `sb-egui`, and 23
`samplebrowser` tests.

`git diff --check` is clean. LikeC4 reports `Valid (32 files)`; `runtime`, `crates`, `adr_0028`, and
`adr_0032` were exported and visually checked. ADR-0032 is accepted.

The final independent re-review reports no blocking, medium, or unaddressed low findings. Two
residuals are explicitly accepted and documented:

- If both facet-floor metadata writes **and** the subsequent deletion fail during reindex, the local
  floor still fences old rows in the current process and the clear reports an error, but the persisted
  floor can remain unchanged and old rows can become reachable after reopen.
- Restarts can emit a facet more than once. Current consumers tolerate this: tempo readings dedupe by
  basis, and peaks/properties overwrite. Exactly-once emission across restarts is not claimed.

## Tempo status and diagnostics follow-up

A running application exposed two reporting gaps after filename traversal reached `Complete`.

- `IndexStatus.tempo_running` now independently tracks background BPM work for the current generation.
  It remains true after the last file is submitted until `Analysis::background_idle()` confirms that no
  Background request is running or queued. Interactive audition work does not count, empty Complete
  snapshots start no work, and newer scans clear the previous generation's flag. The index worker uses
  a 250 ms queue timeout while waiting rather than busy-spinning. The status bar renders
  `index complete · BPM indexing · …` while the flag is true; the progress follow-up below adds
  completed/total counts. Complete filename search remains available, and same-generation completion
  does not clear row BPM. Provider failures are normal empty results and
  do not leave the status running after the engine drains.
- Provider-failure warnings now include the full request path, for example
  `tempo failed for Tempo on /lib/one shots/kick.wav: no onsets to detect a tempo from: the audio is silent or steady`.
  Completed low-confidence estimates no longer use this warning path; see the follow-up below.

The follow-up suites cover running after final submission, all providers failing, engine idle versus
Interactive work, newer scans, same-generation app updates, exact frontend text, and real-composition
drain. The persistence subprocess helpers also wait for `!tempo_running` before exiting so detached
workers cannot leave WAL/SHM state for the next process; that suite passed three consecutive runs. The
final default `CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/t16 make check` exits 0 with **819 passed,
0 failed, 5 ignored** across 59 suites. Independent review found no open findings and verified that the
scheduler mutex orders the last warm-up facet event before the final false status. A hung analysis
worker keeps `tempo_running` true because work really is pending; there is no watchdog timeout.

The release table above is the original T16 baseline. This reporting follow-up was verified with the
workspace gate and real-composition tests, not a new release performance run.

## Low-confidence tempo caching follow-up (2026-12-24)

ADR-0033 is accepted. Tempo provider `4` returns every completed estimate as `Ok(Facet)`, including
confidence below 0.1, so the existing engine and schema v4 store cache it with its BPM, confidence,
and map. Version 3 rows are invalidated by the provider key; no schema migration was added. Genuine
too-short, no-onset, non-repeating-onset, decode/I/O, and changing-file failures remain retryable
errors and are not negatively cached.

The static row now selects a displayable reading: confident Signal keeps priority, while a hidden
low-confidence Signal falls back to a valid Name claim instead of masking it. `NowPlaying` retains
both readings Signal-first, and the existing egui/hold confidence floors are unchanged.

### Functional and workspace verification

- The analyzer passes 29 tests (12 unit + 17 integration). Pure noise without a steady section
  returns a finite positive BPM, confidence below 0.1, and a nonempty map; too-short, silence, and
  steady-tone fixtures still fail.
- `sb-analysis` passes 50 tests. A counting provider at confidence 0.03 runs once in a cold engine
  and zero times in a fresh engine sharing the same store. This engine/store-port test is the
  zero-provider-call proof; generic stamp and provider-version invalidation tests remain in force.
- `sb-app` passes 208 tests, including confident Signal priority and low-Signal Name fallback in
  both arrival orders. The real-composition suite passes 24 tests. Its deterministic 60 s
  `noise_128bpm.wav` scenario runs two complete application compositions, waits for
  `Complete && !tempo_running`, sees Name 128 on the row, and reads the same low-confidence Signal
  facet and nonempty map from real SQLite after each shutdown. The composition test does not itself
  count provider invocations.
- The final required `CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/t16 make check` exits 0:
  **822 passed, 0 failed, 5 ignored** across 59 suites. Affected totals are 108 `sb-core`, 50
  `sb-analysis`, 29 `sb-analyzer-tempo`, 208 `sb-app`, 163 `sb-egui`, 62 `sb-index`, 69 `sb-library`,
  and 24 `samplebrowser` tests. Formatting and `git diff --check` are clean.
- The changed-file restart test now waits for the post-event cache write with the existing bounded
  `eventually` helper because `announce()` precedes `absorb()`; it passed 20/20 isolated runs and
  the final gate. An earlier parallel attempt also hit the unrelated `sb-index` lock-selection
  flake once; its isolated test, all 62 single-threaded `sb-index` tests, and the final gate passed,
  with no `sb-index` files changed.

Final independent review reports no blocking, medium, or low findings. LikeC4 reports
`Valid (33 files)`; `adr_0033` and `runtime` were exported and visually checked. ADR-0033 and its
model relationships are accepted. No new release performance run was made; the release table above
remains the original T16 baseline.

## BPM indexing progress (2026-12-24)

While `tempo_running` is true, the status bar now renders
`index complete · BPM indexing <completed>/<total> · …`. `tempo_total` comes from the active tempo
enumeration, independently of filename traversal's `files` count. `tempo_completed` is
`submitted - Analysis::background_pending()` and updates through the existing 250 ms throttle.
Successes and failures count as settled; Interactive auditions are excluded, and a superseded attempt
and its requeue are not double-counted. `background_idle()` still waits for cancellation-requested
work to clean up, and the final status resets both counts to zero. An older generation's cleanup can
therefore briefly keep the flag true after a new generation's count reaches its total.

### Verification

- `sb-analysis` passes 51 tests, covering running/queued pending counts, Interactive exclusion,
  failure cleanup, and preemption without double-counting or moving progress backward.
- `sb-library` passes 47 unit + 23 integration tests. The progress regression proves initial `0/3`,
  throttled `1/3` and `2/3` updates, and final reset. Independent fake idle/progress controls also
  pin the final wait when pending is zero but cancellation cleanup is still running.
- `sb-egui` passes 164 tests, including exact `BPM indexing 7/34` text and the earlier cross-row BPM
  column-alignment regression. Real-composition tempo tests pass 24 tests; they verify draining, not
  intermediate `n/N` text, which is pinned with a hand-built status.
- The final required `CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/t16 make check` exits 0:
  **825 passed, 0 failed, 5 ignored** across 59 suites. Affected totals are 108 `sb-core`, 51
  `sb-analysis`, 29 `sb-analyzer-tempo`, 208 `sb-app`, 164 `sb-egui`, 62 `sb-index`, 70 `sb-library`,
  and 24 `samplebrowser` tests. Formatting and `git diff --check` are clean.
- Independent review found no blocking or medium issues. Its fake-adapter finding was addressed by
  separating the idle gate from the progress count; focused re-review then reported no blocking,
  medium, or low findings. An earlier parallel attempt hit an unrelated `sb-index` lock-selection
  flake; the isolated test, all 62 single-threaded `sb-index` tests, and the final gate passed, with
  no `sb-index` files changed.

No new release performance run was made; the release table above remains the original T16 baseline.

## Latest-activity status bar (2026-12-24)

The status bar no longer retains a terminal filetree label beside newer work. `Building` renders one
`indexing · N dirs · N files · N errors` activity; once coverage is Complete, tempo work replaces it
with only `BPM indexing <completed>/<total>`. A newer traversal takes precedence over an older
generation's tempo cleanup. A healthy drained Complete index renders no label, while degraded coverage
and locked/unavailable persistence remain visible as warnings. Routine persistence and counter sections
are no longer appended to BPM progress.

### Verification

- `sb-egui` passes 165 tests, including latest-activity replacement, the rescan/tempo-cleanup edge case,
  healthy idle and warning states, and absence of stale filename/persistence text during BPM progress.
- The final required `CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/t16 make check` exits 0:
  **826 passed, 0 failed, 5 ignored** across 59 suites. Formatting and `git diff --check` are clean.
- Two earlier parallel attempts hit unrelated `sb-index` lock-selection flakes. The affected tests and
  all 62 `sb-index` tests passed single-threaded, the complete workspace passed with libtest's CLI
  single-thread flag, and the final standard parallel gate also passed. No `sb-index` files changed.

## Direct-child folder tempo statistics (2026-12-24)

Folder rows show `min-max BPM · avg N · stddev N` for displayable direct-child audio readings.
A nonempty folder shows exactly `indexing...` until its first displayable Background reading while an
accepted index is pending, Building, or still running tempo work. That reading makes the folder ready
independently and immediately exposes live partial stats; later readings update them, and global tempo
progress never hides an available folder summary. Standard deviation is the population statistic over
the values currently present. Membership comes from Background/index `FacetReady` paths' direct
parents, so collapsed folders work and grandchildren never recurse. Interactive readings still appear
on file rows but never change folder totals. Missing, low-confidence without Name fallback, and invalid
BPM values are excluded using the file-row selection rules. Known empty listings, Degraded indexes,
and unsupported adapters show nothing. Settled folders without direct displayable readings, including
subdirectory-only folders, also show nothing; before settle, a listed subdirectory-only folder can
still show `indexing...` because urgent listings do not prove direct-child absence in the index snapshot.

Aggregates are scoped to an index generation and update live as Background readings arrive. The
library calls `Analysis::cancel_background` before publishing a newer generation; the real reporter
holds the lane lock through emission, making cancellation a barrier that queues older events ahead of
the status or suppresses them. External file additions and changes are reflected only by a later
generation, not by urgent listings or Interactive auditions. Per-file replacements update an ordered
BPM distribution, sum, sum of squares, and count incrementally; rendering performs no directory
listing, library regrouping, decoding, or SQLite query. Variance is `E[x²] - mean²`, clamped at zero.

### Verification

- `sb-analysis` passes 53 tests, including real-engine Interactive/Background priority tagging and
  running-Background cancellation at the emission barrier. `sb-app` tempo integration passes 20 tests,
  covering direct/collapsed membership, shared-BPM and same-file replacement, population variance
  before and after replacement, confidence/Name fallback, invalid values, Interactive exclusion,
  independent per-folder partial readiness during pending/Building/tempo-running states, readiness
  reversing when the last displayable reading hides, listed subdirectory-only folders, other
  availability states, and generation reset with an already-queued old reading.
- `sb-egui` passes 167 tests, including exact `indexing...` and `120-140 BPM · avg 130 · stddev 10`
  text and trailing-column placement beside shelf badges. The real-composition test proves a collapsed
  folder summary after the real Background drain and proves a newly auditioned, not-yet-indexed file
  appears on its file row without changing the folder snapshot, including stddev.
- The final required `CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/t16 make check` exits 0:
  **842 passed, 0 failed, 5 ignored** across 59 suites. Formatting and `git diff --check` are clean.
- Independent re-review verified that the readiness, subdirectory wording, cancellation-barrier, and
  test-gap findings were resolved; its only remaining note was the stale verification counts updated
  above. Earlier gate attempts exposed the known unrelated `sb-index` lock-selection flake and an
  existing cache-test emit-before-absorb race. The affected index test passed in isolation and all 62
  passed single-threaded; the cache assertion now waits with the existing bounded `eventually` helper
  and passed 20/20 isolated runs. The final standard parallel gate passed. No `sb-index` files changed.
- No new release performance run was made; aggregate updates are O(log n) per Background reading and
  summary lookup is O(1) per visible folder row.

## Folder statistic pills (2026-12-24)

Folder summaries now render as three compact rounded pills—`min-max BPM`, `avg N`, and `σ N`—with
Sky, Green, and Peach text over translucent palette backgrounds. `indexing...` remains one neutral
pill. Representative monospace measurements align the three columns; text is optically centered
horizontally and uses logical line metrics for shared vertical baselines. Tight mesh bounds and
overhang-aware height keep long values and descenders inside the pills, while row pitch grows for
large configured fonts. T19 extends the same renderer to file BPM and shelf badges.

`[theme]` adds `pill_font` and `pill_font_size`, defaulting to built-in monospace and 10 points.
They are independent of `font`, `mono_font`, and UI `font_size`. Missing families name the config key
and fall back to the appropriate built-in chain, and invalid pill sizes name `pill_font_size`.

### Verification

- `sb-egui` passes 171 tests. Headless shape checks cover rounded geometry, colors, optical
  centering, shared baselines, text containment, column right edges and widths, badge placement,
  exact-sample and long-value expansion, 32-point row containment, and default-font sigma coverage.
  Font resolution/fallback, field-specific config errors, and UI/pill size independence are covered.
- The composition-root config suite passes 7 tests, including preservation of both new keys and the
  surrounding hand-edited `[theme]` table.
- The final required `CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/t18 make check` exits 0:
  **847 passed, 0 failed, 5 ignored** across 59 suites. Formatting and `git diff --check` are clean.
- Three independent review rounds report no remaining findings. They prompted logical-baseline
  alignment, field-specific diagnostics, large-font and sigma coverage, and direct width assertions
  that close the leftmost-column sample-drift blind spot. Clippy argument-count findings were fixed
  structurally without suppressions.
- No release performance run was made. Representative font metrics are measured once per tree pass,
  and row virtualization still paints only visible rows. The current rustfmt also required one
  mechanical line wrap in `crates/sb-library/src/lib.rs`; it has no behavioral effect.

## File BPM and shelf badge pills (2026-12-24)

Regular file-row BPM now uses the shared rounded pill renderer with Sky text and a translucent
background. Separate representative widths cover Signal (`000.0 BPM`) and Name (`000.0 BPM (name)`)
readings while preserving the existing confidence floor, suffix, and right-aligned tempo column.
Every tree shelf badge is an independent Blue pill; right-to-left painting preserves the original
left-to-right visual order, fixed gaps prevent overlap, and measured bounds keep badges left of the
file or folder tempo pills without moving those columns. The now-playing header, shelves pane,
shelf membership, and input behavior are unchanged.

### Verification

- `sb-egui` passes 173 tests. Headless shape checks cover Signal/Name geometry, sample-boundary
  widths and right edges, long file-BPM expansion, independent badge geometry and visual ordering,
  badge/tempo separation, mixed-row pill identity, default-font sigma and badge-glyph coverage, and
  32-point containment for folder, file, and shelf pills.
- The final required `CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=target/t18 make check` exits 0:
  **849 passed, 0 failed, 5 ignored** across 59 suites. Formatting and `git diff --check` are clean.
- Two earlier parallel attempts hit the known unrelated `sb-index` lock-selection flake. Both
  affected tests passed individually, all 62 `sb-index` tests passed single-threaded, and the final
  standard parallel gate passed. No `sb-index` files changed.
- Independent review finally reports “No concrete findings remain.” Its last two low test findings
  were resolved by disambiguating mixed-row Sky pills by both fill and contained text and by pinning
  the shelf-badge glyph in the dedicated pill font.
- No release performance run was made. Representative font metrics are measured once per tree pass,
  and row virtualization still paints only visible rows.
