# ADR-0042: The cursor stays at the centre unless in loop mode

- Status: accepted
- Date: 2026-12-26
- View: adr_0042 (`architecture/images/adr/adr_0042.png`)
- Supersedes: the follow-rule bullet of ADR-0014's Decision ("Frontend owns the view")
- Builds on: ADR-0014 (the frontend owns the view), ADR-0023 (vinyl scrubbing), ADR-0025 (hold
  loops), ADR-0041 (bindings are customization — this rule is not a binding)

## Context

ADR-0014 clamped the follow rule to the file: the view centred on the playhead but stopped at
the ends, where the cursor moved instead. In daily use that feels broken — the cursor is the
one thing on screen that should hold still, like a turntable needle, with the waveform moving
under it. The cursor should be a fixed reference at the centre, and the view should move.

This is a UX design choice and is deliberately **not open for customization**: unlike key and
gesture bindings (ADR-0041), there is one viewing model, now and later — no setting chooses it.

## Decision

- **Outside loop mode the view is always centred on the playhead, unclamped**
  (`start = position - span/2`). The file pads with blank past its ends; the cursor never leaves
  the centre, at any zoom.
- A track starts at the cursor and scrolls in from the right; past the end, blank follows. At
  whole-file zoom the view scrolls too — the file is fully visible only with the cursor
  mid-file.
- **While grabbed (scrubbing) the view centres on the hand's target**, so the cursor stays at
  the centre through the file's ends, resting over the blank padding; the audio target stays
  clamped to the file.
- **In loop mode the view follows clamped and loop views stand still**, so the cursor can move
  within the loop. Holds (the `h` key, shift+drag) likewise stand the view still while their
  loop plays — they are loop-playing states.
- Time labels and the minimap window mark the visible range whenever it does not cover the
  whole file; the minimap window clips to the file rather than shifting, and a view fully past
  an end collapses to a mark at that end.

## Consequences

- Whole-file zoom scrolls: the file is fully visible only with the cursor mid-file, blank on one
  side otherwise.
- Blank padding past the file's ends is normal presentation, not an error or loading state.
- The cursor is a fixed reference everywhere outside loop mode; only the view moves.
- No config key exists or is planned for this rule.

## Alternatives considered

- **Clamped follow (ADR-0014's original rule)** — rejected: the cursor jumping off centre at the
  ends feels broken; the view should move, not the cursor.
- **Centred but static at whole-file zoom** — rejected: inconsistent; the cursor rule holds at
  every zoom.
- **A setting choosing the follow rule** — rejected: this is a fixed UX design choice, not open
  for customization (unlike bindings, ADR-0041).
