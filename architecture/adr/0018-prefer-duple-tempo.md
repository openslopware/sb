# ADR-0018: Tempo prefers the duple reading when a 3:2 ambiguity ties

- Status: accepted
- Date: 2026-12-21
- View: adr_0018 (`architecture/images/adr/adr_0018.png`)
- Amends: ADR-0012 (tempo algorithm), ADR-0017 (tempo map)

## Context

A track with a strong eighth-note grid at about 165 BPM ("Siu Mata – Deep Divers") reads 110 BPM.
Grouping its eighths in twos, threes and fours gives 166.7, 110 and 82 BPM, and the comb
filterbank scores all three about equally (0.636, 0.593, 0.643). The Rayleigh prior, centred on
120 BPM, then picks 110 by about 1 %. From onsets alone, 165 BPM in 4/4 and 110 BPM in 12/8 or a
shuffle look the same; the user hears 165.

## Decision

- After the beat period `T` is chosen and refined, the analyzer compares the comb output near
  `2T/3` with that near `T`, averaged over windows (the salience used for the confidence). When
  `2T/3` scores at least as high and is a candidate period, it becomes the period, refined again.
  The confidence is computed for the chosen period.
- The grouping is a property of the file, not of each window: within one window the tie tips
  either way by a few percent (deciding per window, the map of the track above flipped between 165
  and 110 on 85 of 235 spans). So when the file switched, each tempo-map window that reads the
  file's triple grouping (`3/2` of the chosen period, within 2 %) reads two thirds of it, refined
  within the window. Other windows, and every window of a file that did not switch, keep their
  reading.
- The loop snap runs after the rule. Provider version `3`.

## Consequences

- Tracks whose eighths group equally in twos and threes read at the duple (faster) tempo. The
  track above reads 165.0, its map 165 from 44 s on and about 82 in its half-time intro. On the
  76-file corpus the 30 matches stay; one file already wrong (named 79, read 120.3) reads 179.7
  below the confidence floor, so only its map is shown.
- The comb favours whole-sample lags: synthetic eighths at 165 BPM (beat 31.33 samples, triple
  grouping exactly 47) still read 110. Real music spreads its onsets enough for the rule to fire;
  tests use beats of whole samples (161.5 and 172.3 BPM).
- Real 12/8 and shuffle material whose comb ties the same way reads 1.5 times too fast. The
  corpus holds no such file, so that risk is untested.
- The rule only fires when the `2T/3` grid is present: a 4/4 eighth grid puts no onsets at
  `2T/3` or its odd multiples, so a plain 110 BPM track keeps reading 110.
- Half- and double-tempo errors (the bossanova loops) are unaffected.

## Alternatives considered

- **Manual correction per file** (keys for ×1.5, ×2/3, ×2, ×½, stored): always right, but a new
  feature and a stored setting for a problem the detector can mostly resolve.
- **Move the prior's mode above 120 BPM:** one constant, but it shifts every borderline file, not
  only 3:2 ties.
- **Meter detection from the same detection function:** decides how beats group into bars once
  the beat is known, from the same autocorrelation evidence, so it inherits the tie.
- **Accent patterns from banded onset functions** (low < 150 Hz, mid, high > 2 kHz): probed on the
  corpus. The full-band function already puts every file with a beat (comb ≥ 0.2) ahead of its
  3:2 alternative, 31 of 31, by 0.24 on average; the low band averages 0.19, mid 0.21, high 0.22,
  and carries less evidence on material without low end. It helps the track above (0.11 instead
  of 0.04) but improves nothing in general, and no band separates a tempo from its half. Kept as a
  possible extra vote in near-ties should more 3:2 misreads turn up.
