# ADR-0051: Command launcher matching and selection refinements

- Status: accepted
- Date: 2026-12-30
- View: adr_0051 (`architecture/images/adr/adr_0051.png`)
- Amends: ADR-0048 (the completion matching, highlight and popup placement decisions only; everything else in ADR-0048 stands)

## Context

ADR-0048's command entry matched candidates by prefix only, cleared the highlight on every
edit, opened the completion list at the bar's left edge, and remembered nothing between
invocations. In use this made the launcher feel like a filter box rather than a launcher:
mid-name substrings did not match, the highlight vanished while typing, the list could cover
the typed input, and reopening the entry started from zero every time.

## Decision

- **Substrings match, case-insensitively** (ADR-0048 amendment): a command is a candidate when
  the typed text appears anywhere in its name, using the shared case-insensitive substring
  matcher. An empty text still offers every command. **An exact match ranks first**: a command
  whose name equals the text (ignoring case) leads the candidate list, so typing a full command
  name highlights that command rather than an earlier command that merely contains it (typing
  `play` must not highlight `toggle-play-next`).
- **The highlight follows the first match while typing** (ADR-0048 amendment): every text
  change — typing, delete, completion — moves the highlight to the first candidate, or clears
  it when nothing matches. The cursor bindings still move the highlight manually, wrapping.
- **The last selection is remembered** (ADR-0048 amendment): the last command highlighted with
  the cursor keys or executed is remembered in memory (not persisted) and highlighted when the
  entry reopens, when it is still among the candidates; otherwise the first candidate is
  highlighted. Editing the text does not overwrite the memory — only cursor moves and
  executions do.
- **The completion list opens right of the text cursor** (ADR-0048 amendment): its left edge
  anchors at the painted cursor's x position, opening upward from the status bar, so the typed
  input stays visible instead of being overlaid.
- **Tab completion is guarded** (ADR-0048 amendment): it extends the text to the candidates'
  longest common prefix only when that prefix still starts with the typed text. With substring
  matching the candidates may share no prefix with the text, and replacing the text with an
  unrelated prefix would destroy what the user typed; in that case Tab does nothing.

## Consequences

- `commands::completing` ranks an exact match first and matches substrings; `ViewModel` is
  unchanged (`command_selected` already existed). The app stores one more in-memory field
  (`last_selected`); nothing new is persisted.
- `:` + Enter on a fresh entry runs the highlighted first command (or the remembered one)
  instead of warning about an empty text; Enter with no candidates still warns and keeps the
  entry open.
- ADR-0048's status line notes the amendment; its body stays unchanged for history.

## Alternatives considered

- **Persisting the remembered command to disk** — rejected: a highlight is transient UI state;
  the sort mode already persists where persistence matters.
- **Replacing the typed text with the longest common prefix unconditionally on Tab** —
  rejected: with substring matching the common prefix can be unrelated to the typed text.
- **Ranking candidates by match position or fuzzy score** — rejected for this increment:
  exact-first then registry order is predictable and keeps the completion list stable while
  typing.
