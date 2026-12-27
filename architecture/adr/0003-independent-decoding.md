> **SUPERSEDED by ADR-0045** (partial): the MVP implementation note naming `playbin3` and
> `sb-decode-gst`, and the GStreamer examples in Consequences and Alternatives, are
> retracted — GStreamer was removed entirely. The independent-decode contract stands.

# ADR-0003: Playback and analysis decode independently

- Status: accepted; MVP implementation note amended by ADR-0009 (the player renders from its
  own in-memory decode instead of `playbin3`); "share no code" consequence amended by ADR-0038
  (playback and analysis decode through the shared `sb-decode` support crate); GStreamer
  implementation notes superseded by ADR-0045 (the contract stands)
- Date: 2026-12-20
- View: adr_0003 (`architecture/images/adr/adr_0003.png`)

## Context

Auditioning must start immediately when the cursor lands on a file, while analysis (waveform
peaks, later tempo and key) needs the whole file. Analysis that waits for playback, or playback
that waits for analysis, adds latency proportional to the file's length, and breaks as soon as
the user seeks or skips.

## Decision

Playback and analysis are separate ports (`Player`, `Analysis`) and never share a decode or any
state. Each file under the cursor is decoded twice, independently: once by the `Player`
adapter for output, and once by the analysis engine through its `Decoder` providers (ADR-0007).
Neither side waits for the other, and the app core is the only place their results meet (the
playhead from `Player`, the facets from `Analysis`). Both number positions identically,
guaranteed by ADR-0008 and its conformance kit.

**MVP implementation (adapter-internal, not part of any contract):** `sb-audio` uses one
long-lived `playbin3` and maps it onto the `Player` guarantees. `sb-decode-gst` runs its own
short-lived decode pipelines. Both are free to change without touching other crates.

## Consequences

- Playback starts before any analysis results exist; the frontend shows placeholders until the
  `FacetReady` events arrive.
- Each file is decoded at least twice. That's cheap for samples, and it keeps the player free of
  analysis concerns.
- The player and the analysis backends can be replaced independently (for example, a
  non-GStreamer decoder for analysis while playback stays on GStreamer).
- `sb-audio` and `sb-decode-gst` share no code beyond backend initialisation, so two agents can
  build them in parallel.

## Alternatives considered

- **Analyse from the playback stream (tee off the player)** — analysis would run at playback
  speed and stop or break on seek or skip, which is useless when skimming.
- **Decode once into memory, then play and analyse from the buffer** — playback would wait for
  the full decode, and the app would have to own an audio output path. That moves backend work
  into our code for no gain on short samples.
