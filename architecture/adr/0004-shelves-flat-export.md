# ADR-0004: Named shelves instead of marks; flat export per shelf

- Status: accepted
- Date: 2026-12-20
- View: adr_0004 (`architecture/images/adr/adr_0004.png`)

## Context

Files picked while browsing must be collected for export. A single "marked" set doesn't fit how
samples are organised (drum loops, one-shots, instruments).

## Decision

Files are added to named **shelves**. Adding a file opens a shelf picker with the last-used
shelf preselected; a new shelf can be created from the picker. A file may sit on several
shelves. Shelves are global, not tied to a browse root, and store absolute paths, persisted
in `$XDG_DATA_HOME/samplebrowser/shelves.json` with atomic writes. Export copies one shelf
flat into `<export_root>/<shelf name>/`: name clashes get deterministic `-2`, `-3` suffixes in
the order files were added, and a target that already exists with the same size is skipped, so
re-exporting is idempotent.

## Consequences

- One store file, readable and diffable by hand.
- Shelf members whose source file has disappeared show as missing, and export reports them
  as failed.
- Renaming a shelf changes its export directory name; old exports are not moved.

## Alternatives considered

- **Single mark set, preserve relative paths** — the original idea, superseded by shelves at the
  user's request.
- **Shelves per browse root** — shelf categories cut across libraries, so they are global.
