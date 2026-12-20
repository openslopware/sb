# sb-library handoff (T1)

## Done

`FsLibrary::new(sink: EventSink)` implements `sb_core::Library`. `list(dir)` records `dir` as
pending, sends it to one worker thread (`sb-library`) and returns. The worker emits one
`DirListed { dir, result }` per request, with `dir` exactly as requested.

- `src/lib.rs` holds the worker, the request channel and the pending set.
- `src/listing.rs` holds `read_listing(dir)`, which reads, filters and sorts one directory.
- `tests/library.rs` runs 10 behaviour tests through the `Library` port and the `EventQueue`,
  on tempdir fixtures.

## Contract guarantees

| Guarantee (ports.rs, spec §2) | How |
|---|---|
| `list` returns at once | It does a set insert and a channel send. The 10k test asserts under 50 ms. |
| Directories first, then audio files | `display_order` sorts on kind, then `natord::compare_ignore_case`, then the exact name as tie-break, so names that differ only in case get a deterministic order. |
| Audio extensions | `wav wave aif aiff flac mp3 ogg oga opus m4a`, ASCII case-insensitive, on the final extension only (`x.wav.bak` is hidden). Directories are shown whatever their name. |
| Hidden entries excluded | The name starts with `.`, for files and directories alike. |
| Symlinked files followed, symlinked dirs not | A symlink resolves through `fs::metadata`. A link to a file is shown as `File` under the link's own path and name, and the link name's extension decides. A link to a directory is dropped. A broken link is dropped. |
| Per-entry I/O errors skipped | A failing `DirEntry` or a failing symlink target is logged at `debug` and skipped. |
| Whole-dir error becomes `Err(message)` | `read_dir` failure (missing, not a directory, permission denied) gives `Err(io_error.to_string())`. |
| A pending request is not listed twice | `list` sends only when the path was newly inserted into the pending set. The worker removes it when it dequeues it, so a request made after reading has started is served again and sees fresh contents. |

## Known gaps

- Dedup matches the path as given. `a/b` and `a/./b` are two requests. Callers use paths from
  earlier listings, so in practice they match.
- No test can hold the worker in the middle of a read through the public API. "A request made
  while the directory is being read is served again" therefore has no test. A mutation that
  removes the pending entry after the read instead of before it still passes.
- Special files (FIFOs, sockets, devices) are skipped even with an audio extension.
- Dropping `FsLibrary` detaches the worker. The worker finishes the queued directories, then
  exits when the channel closes. Nothing joins it.

## Deviations

None from the contract. Natural order comes from `natord`, which also ignores whitespace when it
compares, so `kick 2.wav` and `kick2.wav` compare equal and the exact-name tie-break orders them.

## Contract requests

None.

## New dependencies

None. It uses `sb-core`, `natord` and `log`, plus `tempfile` as a dev-dependency, all pre-declared.
`std::sync::mpsc` carries the worker queue, so there is no `crossbeam-channel` dependency.
