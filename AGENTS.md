# samplebrowser — agent rules

Read `CLAUDE.md` at the repo root before starting any task. It holds the binding project
conventions: crate ownership, dependency rule, contract requests, ADR lifecycle, the build
gate (`make check`), and debugging playbooks. This file only adds the workflow rules below
and makes sure they are loaded automatically.

## Git workflow

- New feature work always starts on a fresh branch cut from `master`, named
  `<type>/<short-name>` (e.g. `feat/waveform-zoom`). Never commit feature work directly to
  `master` or onto an unrelated branch.
- Every branch ends with a GitHub PR against `master` (`gh pr create`), opened by the agent
  that did the work. Do not merge locally; the PR is the handoff.
- All commits follow Conventional Commits: `<type>(<scope>): <summary>`, types `feat`, `fix`,
  `docs`, `style`, `refactor`, `test`, `chore`, `build`, `ci`. Scope is the crate or area
  (`sb-index`, `appimage`, ...). Breaking changes add `!` and a `BREAKING CHANGE` footer.
  Version bumps commit as `chore(release): bump to x.y.z`.
- UX decisions (layout, workflows, key/gesture bindings, visual design) are proposed as a
  mockup — ASCII, SVG, or generated image — and iterated on until agreed *before*
  implementation starts. Only the decision they led to is recorded (PR description, ADR, or
  doc text).
- Agent working artifacts — bug briefs, spikes, plans, task breakdowns, handoff notes,
  mockups — are temporary: never commit them. Leave them untracked or gitignored (as
  `HANDOFF.md` already is); only decisions and their records are versioned.
- Docs describe current behavior, not history or plans: when a change alters behavior,
  update or delete the affected docs in the same PR. Never frame landed features as future
  work; remove or tombstone stale specs instead of letting them drift.
