# sb-extract-filename handoff

## Done

- `FileNameTempo` (unit struct) implements `FileAnalyzer`. Provider id `filename`, version `1`,
  `Cost::Cheap`, produces `[FacetKind::Tempo]`.
- `analyze` returns one `Tempo { bpm, basis: Basis::Name }` facet with `confidence: None`, or no
  facet when the name claims nothing. It never fails and never touches the file system, so the
  path need not exist. `cancel` is ignored: the work is a few string scans.
- Search order. The file stem (`Path::file_stem`, so only the last extension is dropped), then
  the immediate parent directory's name. Non-UTF-8 names are read lossily.
- Grammar. The name is tokenized into maximal runs: `Number` (ASCII digits, optionally `.` and
  more digits), `Word` (alphabetic characters), and single-character `Sep` for everything else.
  A claim is

  ```
  edge-or-Sep  Number [joiner] Word("bpm")  Sep-or-edge
  edge-or-Sep  Word("bpm") [joiner] Number  Sep-or-edge
  ```

  where `joiner` is exactly one of space, `_`, `-`, and `bpm` matches in any ASCII case. The
  number needs 2 or 3 integer digits and a value in 40–300 inclusive. Claims failing the range
  are skipped and the scan continues; the first remaining claim in the name wins.

## Tests

`tests/filename.rs` drives the analyzer through the trait with constructed paths. Table-driven
cases cover every marker spelling, decimals, separators that break a claim, numbers glued to
letters or longer digit runs, `bpm` glued to letters or digits, bare numbers and bare `bpm`, the
40–300 boundaries, first-claim-wins, the parent-folder fallback (and stem winning over it), and
18 real names from the tempo corpus.

Corpus check (91 paths, `target/tempo-corpus/files.txt`, not committed as a test): 76 yield a
BPM, all matching the name. The 15 without are the `high contrast - true colours` and
`jazzanova soon 2002` files ending in a bare `-bpm`.

## Decisions

- `128bpms`, `128bpmx` and `128bpm01` claim nothing. Both outer ends of a claim must be a
  separator or the name's edge, mirroring the rule for the number. No plural appears in the
  corpus, and the symmetric rule keeps the grammar to one check.
- `01.128bpm` claims nothing: `01.128` tokenizes as one decimal number, 1.128, which is out of
  range. A dot glued to a number reads as a decimal point, which is the common case.
- Comma decimals (`127,5bpm`) are not decimals: `5bpm` has one digit, so nothing is claimed.
- Only the immediate parent is consulted; a claim two folders up is ignored.

## Known gaps

- Non-ASCII digits are separators, so a claim written in them is not found.

## Deviations

None. No new dependencies.

## Contract requests

None.
