# ADR-0033: Completed low-confidence tempo estimates are cacheable successes

- Status: accepted (amended 2027-01-02 — one consumer exception for the fit, see amendment below)
- Date: 2026-12-24
- View: adr_0033 (`architecture/images/adr/adr_0033.png`)
- Amends: ADR-0017 (only its low-confidence steady-window gate), ADR-0012 (provider versioning)
- Builds on: ADR-0032 (persistent background tempo facets)

## Context

ADR-0017's amendment turned an overall tempo confidence below 0.1 into an error unless eight
consecutive map windows held a steady tempo. That preserved the live map for mixed-tempo files, but
it also made deterministic noise, drones, and vocals fail on every fresh scan. ADR-0032 added
persistent background facets, so these errors now cause repeated decoding and repeated warnings on
every application run even when the file has not changed. Errors bypass the successful-facet cache.

A completed estimate is different from a genuine failure. The existing facet and SQLite formats
already store its confidence, and the app/frontend already suppress unreliable values. The caching
policy should distinguish those cases instead of introducing a negative-result format.

## Decision

- Tempo provider version `4` returns `Ok(Facet)` for every completed estimate, including confidence
  below 0.1, with its BPM, confidence, and tempo map. The steady-window error gate and its now-unused
  constants are removed. Onset detection, period decoding, confidence calculation, loop snap, and map
  construction are otherwise unchanged. ADR-0012 requires the provider-version bump for this
  algorithm/constant change.
- The analysis engine and stores keep their existing successful-facet path. Cache identity remains
  root-relative path + exact size/mtime + provider id/version/kind. An unchanged low-confidence facet
  is therefore served without provider calls, including by a new engine after restart. Stamp and
  provider-version changes still invalidate it.
- Genuine failures remain errors and are not negatively cached: too-short audio, silence/no onsets,
  onsets that never repeat at a beat period, decode/I/O failures, and files that keep changing remain
  retryable. This decision does not cache every error.
- Consumers keep their existing confidence floor. `sb-egui` hides static file BPM and live map spans
  below 0.1, and `sb-app` does not use them for beat-based hold loops. The static row projection
  prefers a displayable reading, so a hidden Signal reading falls back to a Name claim rather than
  masking it; `NowPlaying` still retains both readings Signal-first. No SQLite schema change is needed.

## Consequences

- A deterministic low-confidence file is analyzed once per unchanged file stamp and provider version,
  rather than once per application run. It no longer emits a provider-failure warning because the
  analysis completed successfully.
- Version `3` tempo rows become unreachable and are rebuilt once under version `4`; `--reindex`
  behavior is unchanged. Existing schema v4 confidence serialization and validation are reused.
- Stored low-confidence BPM can still be wrong. It remains hidden and excluded from beat-based hold
  logic, while a valid Name claim remains visible as the static-row fallback. Any future BPM search,
  filter, or sort must apply the same confidence policy rather than treating every stored value as
  reliable. Confident map spans remain available.
- Genuine failures can still warn again on a later run. That is intentional: retrying preserves
  recovery from transient decoder/I/O problems and avoids permanently caching a transient failure.

## Alternatives considered

- **Cache every failure as a negative result:** rejected for this request. It would suppress retries
  of transient I/O/decoder failures and requires new persistence semantics; the requested case is a
  completed, non-failure estimate.
- **Keep provider version `3`:** rejected because ADR-0012 requires a bump when algorithm behavior or
  constants change, and the bump makes the new result semantics explicit in cache identity.
- **Show low-confidence BPM now that it is cached:** rejected because persistence does not make an
  unreliable estimate reliable; existing UI and hold filtering stays in force.
- **Add a separate low-confidence/negative facet representation:** rejected because `Facet.confidence`
  and the existing tempo row already represent the completed result without a migration.
- **Remove the whole ADR-0017 live-map decision:** rejected as out of scope. Only its low-confidence
  steady-window gate is amended; map construction and playhead lookup remain valid.

## Amendment 2027-01-02 — fit consumer exception (ADR-0057, PR #31)

The decision "consumers keep their existing confidence floor" now has one
exception: the fitted phase signal (ADR-0054). Per ADR-0057 (accepted
2027-01-02, implemented in PR #31),  admits sub-0.1 votes at
down-weighted weight in a rescue pass that runs only when the confident pass
fails. Display (sb-egui), hold and sync consumers are unchanged and keep the
0.1 floor. Bodies unchanged.
