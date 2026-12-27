# ADR-0010: One user-edited config file, with a theme for the frontend

- Status: accepted
- Date: 2026-12-20
- View: adr_0010 (`architecture/images/adr/adr_0010.png`)
- Amends: the settings-persistence behavior (later consolidated by ADR-0035/0036)

## Context

The user wants to set the font and colour palette in a TOML file, at `--config <path>` or
`$XDG_CONFIG_HOME/samplebrowser/config.toml`, with Catppuccin Mocha as the default palette.

The app already writes its settings (seek steps, autoplay, loop, last root, export root) to that
same path. It rewrote the whole file on every save and moved a file it could not parse aside as
`*.corrupt-<timestamp>`. Both are fine for a file only the app touches. For a file the user edits,
they delete the user's `[theme]` table and comments, and one typo moves the whole file aside.

Separating app state from user configuration is a separate topic, deferred by the user.

## Decision

There is one config file, edited by both the user and the app.

- The settings store updates only its own keys, in place, with `toml_edit`. Every other table, key
  and comment survives a save. Writes stay atomic.
- A config file that does not parse is left in place. The store reports it as invalid
  (`StoreError::Invalid`), the app starts with default settings, warns in the status line and does
  not save settings for that session. `shelves.json`, which only the app writes, keeps its
  quarantine behaviour.
- The `[theme]` table belongs to the frontend. The composition root reads it once at startup and
  hands a parsed `Theme` to `sb-egui`. `sb-core` and `sb-app` never see it. A bad theme falls
  back to the default with a warning.
- The theme names a Catppuccin flavour (`mocha` by default), an accent colour, optional per-colour
  overrides, and font families with a size. Families are resolved against installed fonts with
  `fontdb`, so any name from `fc-list` works.
- The palette values come from Catppuccin's official `palette.json`, vendored in `sb-egui` and
  checked by a test.

## Consequences

- The user edits one file, and the app never destroys their edits.
- The settings store depends on `toml_edit` and must merge rather than serialise. Its tests check
  that a theme table and comments survive.
- A TUI frontend would define its own theme mapping; the palette data could move to a shared
  crate then.
- Two new dependencies: `toml_edit` (sb-shelves) and `fontdb` (sb-egui).
- When app state moves to its own file later, the merge logic shrinks, but the invalid-file rule
  stays.

## Alternatives considered

- **Separate user config and app state files:** cleaner ownership, but the user deferred it.
- **Theme inside `Settings` in `sb-core`:** puts presentation concerns into the core contracts,
  which a TUI would not share.
- **Font by file path:** no new dependency, but harder to type than a family name from `fc-list`.
