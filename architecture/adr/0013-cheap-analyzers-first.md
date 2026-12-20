# ADR-0013: Cheap stream analyzers get their own decode first

- Status: accepted
- Date: 2026-12-20
- View: adr_0013 (`architecture/images/adr/adr_0013.png`)
- Amends: ADR-0007 (stage 2: one decode for all stream analyzers)

## Context

ADR-0007 feeds every stream analyzer from one decode and reports their facets when the decode
ends. That was free while `peaks` was the only stream analyzer. Since ADR-0012 the tempo analyzer
shares the decode, and its FFT work runs inside the decode loop, so it sets the pace for everyone:
the waveform appears only when tempo is done.

Measured on a 6-minute FLAC: waveform alone 245 ms, waveform with tempo 271 ms in a release build;
832 ms against more than 5 s in a debug build. The waveform is what the user needs at once to
audition and seek; tempo can come a moment later.

## Decision

- The planner groups the picked stream analyzers by `ProviderInfo.cost` and runs **one decode per
  cost tier, cheapest tier first**. Analyzers with the same cost still share one decode.
- Each tier's facets are reported as soon as its decode and its analyzers finish, before the next
  tier starts.
- Stage order becomes: cheap file analyzers (alongside the first decode, as today), one decode
  per stream-analyzer cost tier in ascending order, expensive file analyzers.
- Cancellation and latest-wins apply between tiers: selecting another file before the slower tier
  starts skips it.
- Decoder fallback works per tier, as it did for the single decode.

With today's providers that means `peaks` (`Cheap`) decodes and reports first, then `tempo`
(`Moderate`) decodes again.

## Consequences

- The waveform appears as fast as before tempo existed, in any build; a slower analyzer added
  later cannot delay it either.
- A file with analyzers of two cost tiers is decoded twice. For a 6-minute FLAC in release that is
  about 250 ms more CPU, spent after the waveform is shown; for a loop a few ms.
- Skimming through files quickly no longer pays for tempo on files the cursor only passed over.
- Same-cost analyzers (say tempo and a later key detector, both `Moderate`) still share a decode.

## Alternatives considered

- **Report each analyzer as soon as its own `finish` returns, one decode:** does not help, because
  the slow work happens in `process` during the shared decode, which is what holds the waveform up.
- **One decode, slow analyzers on their own threads fed through a queue:** keeps one decode, but
  either the queue grows to the whole file's PCM when an analyzer is slower than the decoder
  (about 60 MB for 6 minutes of mono at 44.1 kHz) or back-pressure slows the decode again. More
  moving parts than a second decode.
- **Optimise the tempo code in debug builds only:** fixes the slowness seen during development
  but not the ordering; any slower analyzer would hold the waveform up again.
