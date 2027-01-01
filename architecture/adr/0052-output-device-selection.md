# ADR-0052: Per-instance output selection with channel-pair routing

- Status: accepted
- Date: 2027-01-01
- View: adr_0052 (`architecture/images/adr/adr_0052.png`)
- Extends: ADR-0039 (output-engine seam), ADR-0044 (second audio port pattern), ADR-0005
  (sync core, async adapters)

## Context

Each app instance owns exactly one `AudioPlayer`, whose PipeWire stream connects to the
daemon's default sink (ADR-0039). Two forces push on that:

1. **Per-instance routing.** A musician running several instances (main room, headphones,
   a second deck) needs each instance to play to a different output, chosen at runtime.
2. **Channel pairs without user-side scripting.** Multi-channel interfaces expose one
   multi-channel sink; splitting it into selectable stereo devices today requires per-user
   PipeWire loopback scripts. The app should offer the pairs itself.

Spike findings, 2027-01-01 (silent `pw-cat` probes on a live 4-channel rig, observed through
`pw-dump`; nothing audible reached hardware):

- A plain 2-channel playback stream with the stream properties `target.object = <sink node
  name>` and a format position of `[AUX2, AUX3]` negotiates **directly into a 4-channel
  sink** and runs: the sink's audioconvert maps by channel *position*, not index. The
  user's loopback scripts rely on exactly this mechanism on their playback side; the
  loopback's only unique job is creating a mixer-visible sink entity.
- `target.object` as a **numeric node id is ignored** by the session manager (the stream was
  routed to the default sink instead); the **node name is honored**.
- The sink's `EnumFormat` advertises only its native 4-channel format; the 2-channel subset
  still negotiates.

## Decision

1. **A new `OutputDevices` port in `sb-core`**, mirroring the `LiveInput` pattern
   (ADR-0044): domain vocabulary only — an *output target* is a device plus an optional
   channel pair. `refresh()` re-enumerates and reports `AdapterEvent::OutputsListed`;
   `select(target)` applies immediately (`None` = the daemon's default routing) and failures
   arrive as `AdapterEvent::OutputError`. Every call returns at once (ADR-0005).
2. **A flat target list.** Every output device contributes one target per channel pair
   (a stereo device contributes one); the app prepends a *Default* entry that selects
   `None`. The popup is a flat list, not grouped by device. Selection is **session-scoped**:
   plain app state, never `Settings`, never a `StateStore` slice; the next launch returns to
   the default routing.
3. **`sb-audio` implements the port on the same `AudioPlayer`** (a second handle sharing the
   worker's message channel, the way one adapter can front several ports). Enumeration is a
   registry roundtrip on the output thread, which already owns the leaked `CoreRc`; target
   ids are opaque strings encoding the sink node name plus the position pair.
4. **Routing is stream properties only**: `target.object` = the sink's node **name** (never
   a numeric id), and the format/position array set to the pair's channels. No virtual
   sinks, no filter-chains, no user scripts.
5. **Hot switch.** Selecting a target while playing drops the stream slot and reopens it
   with the new properties — the same tear-down/recreate the per-load `Start` already
   performs — but *without* resetting the deck, the feed cursor, the published heard/position
   atomics (kept monotonic) or the epoch; the stream-clock offset is re-based so
   `position()` stays continuous. A brief gap during the reconnect is accepted.
6. **UI**: a status-bar *output* pill showing the current target opens a popup above the bar
   listing the flat target list with the current entry marked. Popup state is core-owned
   (ViewModel-driven, like the command hints and modals); clicking a row selects, and Esc,
   click-away or the pill again dismiss.

## Consequences

- Crate span (coordinator sign-off 2027-01-01): `sb-core` (port, events, actions, ViewModel,
  fakes), `sb-audio` (enumeration, routing, hot reconnect), `sb-app` (selection state,
  event arms), `sb-egui` (pill + popup), `samplebrowser` (wiring). Stated in the PR
  description.
- Mono files play on the first channel of a selected pair (assumption, recorded here).
- A device disappearing mid-session surfaces as `OutputError`; the selection itself is not
  persisted, so the next launch is back on the default routing.
- Headless/fake builds get a stub port (the `NoLiveInput` pattern): an empty target list.
- Keyboard-only selection originally waited for a follow-up increment; it landed as
  described in the status note below (`:output` plus cursor/Enter/Esc navigation).

## Alternatives considered

- **User-side loopback scripts (status quo)** — rejected: per-user setup, not portable to
  other musicians' rigs; the spike showed the app needs only two stream properties.
- **Sink-only selection, no channel pairs** — rejected: does not solve multi-channel
  interfaces without scripts.
- **Persisting the selection in `Settings`** — rejected by the coordinator: session-scoped.
- **Numeric `target.object`** — rejected by spike evidence: ignored by the session manager.
- **Popup grouped by device** — rejected by the coordinator: flat list of targets.
- **Extending the `Player` port with output selection** — rejected: playback-of-one-file
  guarantees (ADR-0008) stay undiluted; a separate port mirrors `LiveInput`.

## Status note — keyboard selection landed (2027-01-01)

Recorded after the follow-up increment; the decision text above is unchanged.

- **Keyboard path — landed.** The command entry (ADR-0048) gained an `output` command:
  `:output` opens the same popup the pill opens, with the current target's row highlighted.
  While the popup is open a dedicated keymap context owns the keyboard (opening it
  unfocuses any text input): the cursor keys move the highlight — painted inverted like
  the command-completion rows (ADR-0051) — Enter selects the highlighted target, Esc
  closes. A fresh target list re-anchors the highlight on the current target's row. The
  popup is now fully keyboard-drivable; the consequence above is updated accordingly.
- **Still out of scope:** `:output <name>` arguments (the command registry has no argument
  concept) and mouse-hover highlighting.
