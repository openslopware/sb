# ADR-0002: egui/eframe as the MVP frontend, no TUI prototype

- Status: accepted
- Date: 2026-12-20
- View: adr_0002 (`architecture/images/adr/adr_0002.png`)

## Context

The MVP needs keyboard-first navigation, a waveform preview with click-to-seek, and two-finger
touchpad scrolling that seeks smoothly. A TUI prototype was considered as a way to iterate faster.

## Decision

Use egui/eframe for the only MVP frontend (`sb-egui`). A ratatui frontend (`sb-tui`) stays
possible against the same `AppHandle`, but is post-MVP.

## Consequences

- Immediate mode maps 1:1 onto "render the ViewModel every frame", with no binding layer.
- winit reports touchpad scrolling as `PixelDelta` and wheel notches as `LineDelta`, so both
  can be told apart and mapped to fine and stepped seeking.
- The waveform is a custom painter, with no extra dependency.
- egui doesn't look native on GNOME; that's acceptable for a tool.

## Alternatives considered

- **TUI first** — terminals deliver scrolling only as discrete wheel events (no smooth touchpad
  seeking) and draw a coarse waveform; egui iterates about as fast, so nothing is gained.
- **GTK4 + libadwaita** — best native touchpad handling, but retained mode needs a binding layer
  from snapshot to widgets, which adds glue to every feature.
- **iced / Slint** — workable, but the waveform and tree need more custom widget work.
