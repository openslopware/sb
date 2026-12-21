# Bug: session, layout and zoom are lost when the app is stopped with Ctrl+C or SIGTERM

**Status: fixed as suggested below, awaiting a by-hand check on the desktop.**

Crates: `samplebrowser` (signal handling), `sb-core` (one event variant, coordinator), `sb-app`
(handle it). ADR-0016's "Consequences" wording is the coordinator's.

## Before you start

- **Another agent is working on the code at the same time.** Run `git status` and
  `git diff crates/` first and leave alone any hunk you didn't write. Don't revert, reformat or
  stage it.
- Code is referred to by **function name**, not line number.
- Build with your own target dir: `CARGO_TARGET_DIR=target/bugfix cargo test -p <crate>`.
  `make check` must be green before handing back.
- Commits: run plain `git commit` from the repo root, as its own command. Stage files by path,
  never `git add -A`. No `Signed-off-by`. Only commit when the user asks.

## Symptom

1. Start `samplebrowser` from a terminal, open some directories, move the cursor, zoom the
   waveform, resize the transport pane.
2. Press Ctrl+C in the terminal (SIGINT), or `kill <pid>` (SIGTERM).
3. Start it again in the same root.

The tree comes back collapsed with the cursor at the top, the shelves pane cursor is reset, the
waveform zoom is back to whole file and the transport pane has its old height.

Closing the window (or `q`) instead restores everything.

Not affected: settings and shelves, which `sb-app` saves on every change (`save_settings`, the
`shelf_store.save` call).

## Cause

All three are saved only on the window-close path:

| State | Saved by | Runs when |
|---|---|---|
| session (`[[roots]]` in `state.toml`) | `App::close` (`sb-app/src/app.rs`) | `Frontend::on_exit` (`sb-egui/src/frontend.rs`), called by eframe as the event loop ends |
| `[layout]` in `config.toml` | `save_layout` | in `run` (`samplebrowser/src/main.rs`), after `sb_egui::run` returns |
| `[waveform]` in `state.toml` | `save_waveform` | same |

Nothing in the process installs a handler for SIGINT, SIGTERM or SIGHUP. eframe and winit don't
either. The default action for those signals terminates the process at once, so the event loop
never ends, `on_exit` never runs and `sb_egui::run` never returns.

ADR-0016 accepts this for crashes ("state is saved only on a clean close. A crash loses the
session"), but a Ctrl+C or a `kill` from a session manager is a normal way to stop the app.

## Suggested fix

Turn SIGINT, SIGTERM and SIGHUP into the same quit the `q` key does, so all three saves run on
the existing path and no save logic is duplicated.

1. **`sb-core`** (contract request, coordinator): add `AdapterEvent::QuitRequested`, documented
   as "the host asked the app to quit, for example by a termination signal". It is domain
   vocabulary, so a TUI frontend gets the same behaviour.
2. **`sb-app`**: in the `AdapterEvent` match, handle `QuitRequested` like `Action::Quit` (save
   settings, set `quit`). Easiest is `self.apply(Action::Quit)`.
3. **`samplebrowser`** (composition root, in `run` before `sb_egui::run`): spawn a thread that
   waits on the signals and emits the event through a clone of the `EventSink`:

   ```rust
   use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
   use signal_hook::iterator::Signals;

   let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])
       .map_err(|e| format!("cannot install signal handlers: {e}"))?;
   let quit_sink = sink.clone();
   std::thread::spawn(move || {
       let mut pending = signals.forever();
       if pending.next().is_some() {
           quit_sink.emit(AdapterEvent::QuitRequested);
       }
       // A second signal while the clean quit is stuck exits at once.
       if pending.next().is_some() {
           std::process::exit(130);
       }
   });
   ```

   `EventSink::emit` already calls the wake function, which is `request_repaint`, so the UI runs
   a pass, `tick` drains the event, `Frontend::show` sees `should_quit()` and sends
   `ViewportCommand::Close`. eframe then calls `on_exit` → `App::close` (session), and `run`
   returns so `save_layout` and `save_waveform` run.

   An event emitted before the frontend has called `WakeSlot::set` stays queued and is handled on
   the first frame, so a signal during startup also quits cleanly.

New dependency for `crates/samplebrowser/Cargo.toml`: `signal-hook = "=0.3.18"` (default features
include `iterator`). `signal-hook-registry` is already in `Cargo.lock`. Note it in `HANDOFF.md` for
T8. `signal-hook`'s iterator does the signal-safe work in the handler and runs our code on a
normal thread, so nothing unsafe happens inside the handler.

### Things to check

- **Minimised or hidden window.** On Wayland a hidden surface may get no frame callbacks, so the
  repaint may not come until the window is shown again. Check that Ctrl+C quits with the window
  minimised. If it doesn't, the second-signal exit above is the fallback. A firmer fix is a short
  timer on the signal thread that calls `std::process::exit` if the process is still alive after
  about 2 s, which loses the state in that case only.
- **Exit status.** The clean path returns `ExitCode::SUCCESS`. If a non-zero status after a
  signal matters to the user (shell scripts, `systemd`), keep a flag and return 130/143 from
  `main`. Ask the user. The default suggestion is to keep `SUCCESS`.
- SIGKILL and crashes still lose the session. That's ADR-0016's accepted consequence.

### Alternative considered

Saving the session on every change (like settings and shelves) would also cover crashes and
SIGKILL. But it writes `state.toml` on every cursor move, which needs debouncing, and it doesn't
cover `[layout]` and `[waveform]`, which live in the frontend and are only returned when `run`
ends. The signal handler fixes all three with one small change.

## Tests

- `sb-app`: emitting `AdapterEvent::QuitRequested` and calling `tick` sets `should_quit()` and
  saves settings, the same as `Action::Quit` (use the fakes in `tests/common`). Then `close()`
  writes the session to the fake `SessionStore`.
- `samplebrowser`: no automated test for the signal itself. Verify by hand: start in a root,
  expand a directory, zoom, Ctrl+C, restart, and check all three come back. Repeat with
  `kill -TERM <pid>` and with the window minimised.

## Docs

- ADR-0016, Consequences: "state is saved only on a clean close" should also say that SIGINT,
  SIGTERM and SIGHUP count as a clean close. That's the coordinator's edit, or a short follow-up
  ADR if the user prefers.
