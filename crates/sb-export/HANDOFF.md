# sb-export handoff (T5)

## Done

- `plan(&[ShelfItem]) -> Vec<Planned>` (pure, `src/plan.rs`). `Planned::Copy { source, name }` or
  `Planned::Reject(ExportFailure)`, one per member, in shelf order.
- `sanitise_shelf_name(&ShelfName) -> String`: `/`, `\0` and each leading `.` become `_`.
- `FsExporter::new(sink)` implements `Exporter`. One worker thread runs jobs in submission order.
  It creates `target_dir`, copies per plan, emits `ExportProgress` at least 50 ms apart and
  one `ExportDone` per job. The worker exits when the exporter is dropped and the queue is empty.

## Behaviour decisions

- **Clash rule.** The first member with a name keeps it. A later clash gets the smallest `-k`
  (k >= 2, before the last extension) that is neither already taken nor the natural name of any
  member. So `x.wav, x.wav, x-2.wav` plans `x.wav, x-3.wav, x-2.wav`, and a member's own name is
  never stolen by an earlier suffixed clash. No extension: `kick-2`. Dotfile: `.hit-2`.
- **Case-insensitive clashes.** `Kick.WAV` and `kick.wav` clash (second becomes `kick-2.wav`),
  because exports often go to case-insensitive filesystems (exFAT/FAT USB sticks). Spelling is kept.
- **Region items are rejected**, as `docs/tasks.md` T5 specifies, with reason
  "region export is not supported yet". They reserve no name. Copying the whole file instead
  would silently export the wrong audio.
- **Skip check** compares size only (spec §7). A same-size target with different content is kept.
- A source that is not a regular file, a path without a file name, or an uncreatable target dir
  fails the affected members. `ExportDone` is always emitted.
- Progress: `done` counts processed members (copied, skipped or failed), `total = items.len()`.
  The throttle may drop the final `done == total` event; `ExportDone` follows it anyway.
- Copies are not atomic. An interrupted copy leaves a short file, which the next export overwrites
  because its size differs.

## Known gaps

- No cancellation (the port has none).
- The same path listed twice in one job (not producible through `ShelfSet`) is copied twice,
  under two names.
- Non-UTF-8 file names are converted lossily for the target name.

## Dependencies

None added.

## Contract requests

- **`sanitise_shelf_name` belongs in `sb-core`.** `ExportJob.target_dir` is documented as
  `<export_root>/<sanitised name>`, so `sb-app` builds it, but `sb-app` may depend only on
  `sb-core` and cannot reach `sb_export::sanitise_shelf_name`. Move the function (and its test
  table from `src/plan.rs`) into `sb-core`, next to `ShelfName`, then delete it here. Until then
  `sb-app` would have to duplicate it.
