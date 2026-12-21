# ADR-0011: The frontend's pane layout is saved in the config file

- Status: accepted; amended 2026-12-21: `[layout]` also holds `minimap_height`, the height of the
  whole-file strip under a zoomed waveform, in logical pixels, clamped to 28 to 320 (default 28).
  The user sets it by dragging the gap between the waveform and the strip; the strip takes its
  room from the waveform, which keeps at least 28 px, so the pane height does not change.
- Date: 2026-12-20
- View: adr_0011 (`architecture/images/adr/adr_0011.png`)
- Extends: ADR-0010

## Context

The waveform pane can be resized by dragging its top edge. The user wants the height to survive a
restart, stored with the settings. ADR-0010 keeps presentation out of `Settings` in `sb-core`
(the theme lives in a frontend-owned `[theme]` table), and it lets only the settings store write to
the config file. Separating app state from user configuration is still deferred.

## Decision

- A `[layout]` table in the config file belongs to the frontend, like `[theme]`.
  It holds `waveform_pane_height` in logical pixels, clamped to 80 to 640.
- `sb-egui` defines `Layout`. `run` takes the starting layout in `Options` and returns the layout
  as the user left it when the window closes.
- The composition root reads `[layout]` at startup and, if it changed, writes it back on exit
  through `TomlSettingsStore::save_table`. That uses the same in-place merge as the settings
  keys, so other tables, keys and comments survive.
- A config file that does not parse is not written, so the ADR-0010 invalid-file rule also covers
  the layout.

## Consequences

- The height comes back after a restart. `sb-core` and `sb-app` never see it.
- The config file now has two app-written parts, the settings keys and `[layout]`. Both go
  through one merge function in `sb-shelves`.
- The layout is saved only on a clean exit. A crash loses the last drag.
- More panes (shelves width, for example) become extra `Layout` fields.
- When app state moves to its own file, `[layout]` moves with it.

## Alternatives considered

- **Height in `Settings` in `sb-core`:** puts a pixel size into the core contracts, which a TUI
  could not use. ADR-0010 rejected the theme there for the same reason.
- **eframe's own persistence (`persistence` feature):** stores egui memory in a separate RON file
  outside the config, which the user cannot read or edit and which ADR-0010's single file rules
  out.
- **Save on every drag:** a write per frame while dragging, for a value only needed at the next
  start.
