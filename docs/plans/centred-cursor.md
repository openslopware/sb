# Plan: keep context rows around the list cursor (scrolloff)

Hand-off brief. Read `CLAUDE.md` and `docs/plans/tree-search.md` first. Frontend only: everything
lives in `crates/sb-egui`, no `sb-core` contract change, no ADR.

## Problem

`list()` in `frontend.rs` scrolls with `keep_in_view`, which scrolls minimally: a cursor that
leaves the viewport downwards lands on the bottom row. A search jump (`n`/`N`) therefore shows no
rows after the match, so there is no context for what comes next.

## Behaviour

- Vim-style `scrolloff`: the list keeps `SCROLLOFF = 5` rows of context above and below the
  cursor. Moving with `j`/`k` scrolls only once the cursor would enter that margin, by the minimum
  that restores it.
- A move that lands outside the viewport (typically search jumps `n`/`N`, PageUp/PageDown,
  Home/End, `h` to a far parent, session restore) centres the cursor row instead.
- In a short viewport the margin shrinks to `(rows_visible - 1) / 2`, so it never forces the
  cursor past the middle.
- Near either end the offset clamps: the first rows stay at the top, the last rows at the bottom,
  and the cursor may sit inside the margin there. No blank space past the ends. A list shorter
  than the viewport never scrolls.
- A mouse click on a row selects it without scrolling, so the row does not move away from the
  pointer. Wheel or scrollbar scrolling leaves the cursor where it is and is not undone until the
  cursor next moves (as today).
- Resizing the window or dragging the waveform pane does not rescroll; the next cursor move does.
- Applies to the tree and the shelves pane alike (both use `list()`).
- Hard-wired, no setting.

## Decisions (user, 2026-12-21)

- A. Scroll style: `scrolloff` margin, centring on jumps that leave the viewport.
- B. Shelves pane: same behaviour as the tree.
- C. Configurable: no, hard-wired.

## Implementation notes

- Replace `keep_in_view` with a pure function, e.g.
  `follow_offset(cursor, rows, pitch, offset, viewport) -> Option<f32>`:
  - `margin = min(SCROLLOFF, (rows_visible - 1) / 2) * pitch`.
  - Cursor row fully outside `[offset, offset + viewport]` → centre:
    `cursor * pitch + pitch / 2 - viewport / 2`.
  - Otherwise minimal: if `top - margin < offset` → `top - margin`; if
    `bottom + margin > offset + viewport` → `bottom + margin - viewport`; else keep `offset`.
  - Clamp to `[0, max(0, rows * pitch - viewport)]`; return `None` when equal to `offset`.
  Clamp in our code rather than relying on egui's `clamped_offset`, so the function is testable
  and the comparison is like with like.
- `ListScroll::target` calls it with the row count, which `list()` has (`rows.rows.len()`). Keep
  the `followed` and `viewport <= 0` guards; the latter makes a restored cursor centre on the
  first frame that knows its viewport (it starts outside the zero-offset view, or inside the
  margin of it).
- Mouse clicks: when `list()` emits `SelectRow { index }`, set `scroll.followed = Some(index)` so
  the cursor change that comes back next frame is treated as already followed.
- `rows_visible` / `SetPageSize` are unchanged.

## Tests (`frontend/tests.rs`)

- `follow_offset`, pure:
  - cursor inside the view and outside the margin → `None`;
  - `j` into the bottom margin → scrolls by one pitch so `SCROLLOFF` rows stay below;
  - same at the top;
  - cursor far below the view → row centred;
  - near the top → 0; near the bottom → `rows * pitch - viewport`;
  - list shorter than the viewport → `None`;
  - viewport of 4 rows → margin shrinks to 1, no oscillation.
- Harness: a search jump (`n`) to a row far below lands with its row centre within one pitch of
  the viewport centre.
- Harness: holding `ArrowDown` from the top keeps `SCROLLOFF` rows visible below the cursor once
  the list starts scrolling.
- Harness: clicking a row leaves the scroll offset unchanged.
- Adapt `cursor_moving_out_of_view_scrolls_the_tree` (last row still fully visible above the
  transport) and replace `keep_in_view_scrolls_minimally`.

## Done when

`make check` green, then the user checks by eye with `cargo run --release -- <sample dir>`:
search with `/`, step with `n`/`N`, hold `j`/`k` through the tree to both ends, page with
PageUp/PageDown, and click rows near the edges.
