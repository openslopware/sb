# Contract requests

Requests for `sb-core` changes from Phase 1 agents. Append one entry per need; the coordinator
batches them into an `sb-core` change and marks each entry resolved.

Format: `- [ ] <crate>: <what> — <why>`

## Open

None.

## Resolved

- [x] sb-export, sb-app: shelf-name sanitising in `sb-core` — `ShelfName::dir_name`; both copies
  deleted.
- [x] sb-analysis: duplicate analyzer version — `Analyzer::version` removed; `ProviderInfo.version`
  is the only version.
- [x] sb-analyzer-peaks: exact `Peaks` bucket rule — documented as `floor(k * len / frames)`, with
  `len <= frames`.
- [x] sb-analysis: outcome for a facet the policy skips — reported as `FacetFailed`; no new event.
- [x] sb-egui: confirm dialog names its answer keys — `Modal::Confirm { text, yes, no }`, filled by
  sb-app from its keymap table.
- [x] sb-audio, sb-app: player behaviour after the end, for a seek outside the loop, `position()`
  before `Loaded`, and estimated `Loaded.frames` — documented on `Player` as sb-audio implements
  it.
- [x] sb-audio, sb-app: `seek()` after `PlaybackEnded` — the player is paused at the end; a seek
  keeps it paused and `play` resumes from the target. Checked by `check_player`; sb-app's
  workaround deleted.

## Declined

- sb-analysis: `Provenance.confidence` source — nothing consumes it yet; revisit with tempo and key
  detection.
- sb-app: file-exists port — the closure in sb-app's `Ports` is already at the boundary; a TUI can
  pass the same closure.
- samplebrowser: `ViewModel` next-wake deadline — `animating` covers pending timers with about
  80 ms of extra repaints per cursor move; no user-visible gain.
