# Plan: visible-row search in the file tree, `n`/`N` to step between matches

> ADR-0030 moved this mode's opening key from `/` to `f`; new `/` is whole-library search. The
> visible-row behavior below is unchanged for T14. True row filtering on `f` is a later feature.

Hand-off brief. Read `CLAUDE.md`, spec §4 (keys) and §6 (auditioning) first. No ADR needed: no new
port or adapter, only `sb-core` view/input contract additions.

## Behaviour

- `f` in the tree pane opens a one-line search prompt (a modal, like the shelf picker).
- Typing edits the term; matches highlight live. `Enter` confirms: the term becomes the active
  term and the cursor jumps to the first match at or after the cursor (wrapping). `Esc` closes the
  prompt and leaves the previous active term untouched. `Backspace` deletes a character.
- Matching: case-insensitive substring on the row's display name, files and directories alike.
- Scope: only the tree's **visible rows**. Collapsed directories are not searched. Expanding a
  directory (or a listing arriving) re-applies the active term to the new rows, because matches
  are derived from `rows` on every `derive_view`, never cached.
- `n` / `N`: cursor to the next / previous matching row, wrapping. No active term or no match → a
  status message ("no match for …"), cursor stays.
- A jump is a normal cursor move: it goes through `select` → `landed`, so play-on-select auditions
  the file as for `j`/`k`.
- The term lives in `App` for the session (not persisted).

## Open decisions (defaults in bold)

- A. Clearing the highlight: **`f` then `Enter` on an empty prompt clears the term** · or `Esc` in
  the tree clears it (but `Esc` is "stop playback" today).
- B. Highlight style: **matched substring drawn in the selection/accent colour** · or whole row
  tinted.
- C. Search also in the shelves pane: **no, tree only** (per request) · or same mechanism there.

## Steps

1. **`sb-core` contract (coordinator)**
   - `Action`: `OpenSearch`, `SearchNext`, `SearchPrev`, `SearchConfirm`.
   - `Modal::Search { text: String, kind: SearchKind }` (the kind field was added by ADR-0030).
   - `TreeRow`: `matched: Option<std::ops::Range<usize>>`, byte range of the match in `name`
     (UTF-8 safe: compute on the lowercased name only if lowercasing keeps byte offsets, otherwise
     match with a char-index walk; add a test with a non-ASCII name).
   - Update `fakes`/`conformance` if they construct these types.
2. **`sb-app`**
   - `Mode::Search { draft, kind }`; `App.search` holds the confirmed term and optional index results.
   - `keymap.rs`: `Context::Search` (`Enter` → `SearchConfirm`, `Esc` → `Cancel`, `Backspace` →
     `Delete`); `Tree`: `f` → `OpenSearch`, `n` → `SearchNext`, `N` → `SearchPrev`. Keep the
     "each key once per context" test green; help rows come for free.
   - `contexts()`: `Mode::Search` → `&[Context::Search]`. `Input::Text` appends to the draft
     (mirror the picker branch in `dispatch`).
   - While `Mode::Search`, highlight from the draft; otherwise from `App.search`.
   - Tests (headless, via fakes): visible-only matching, expand re-applies, wrap both ways,
     `Esc` keeps the old term, no-match status, jump triggers an audition.
3. **`sb-egui`**
   - `take_keyboard`: `text_mode` true for `Modal::Search` too, so `-`, `0`, `+` go into the term
     instead of the waveform zoom.
   - Draw the prompt (bottom-anchored `f{text}_` line, or a small modal like the picker).
   - Tree row: paint `matched` per decision B.
   - Frontend tests in `frontend/tests.rs`: `f` opens the prompt, typed `0` lands in the term.
4. Spec §4 key table and `docs/tasks.md` backlog line (`f` true visible-row filtering) updated by the coordinator.

`make check` green before hand-back.
