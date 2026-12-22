# ADR-0020: The minimap draws low, mid and high band loudness in decibels

- Status: accepted; measured: the band split raises the analyzer's time for 8:33 of 44.1 kHz
  mono from 85 to 236 ms in release and from 5.0 to 5.2 s in debug, so it keeps the source rate.
  Amended: the minimap display. Overlaid envelopes on a fixed 24 dB window looked nearly full in
  every band, with the high band covering the others, and jittered from column to column. The
  bands now stack outwards from the centre line, mirrored, low innermost, each taking up to a third
  of the half-height. Each band is smoothed over two columns per side (RMS), then its decibel level
  is mapped from its floor to its loudest column onto its third; the floor is the 5th percentile
  of the band's columns within 40 dB of its loudest, so silent intros and outros do not set it.
  Colours are fixed, from the Kurzgesagt palette, the same on every flavour: low `#ed6109`
  (orange), mid `#b324cc` (magenta), high `#13abf7` (sky). The user chose both from mock-ups of
  the track's band data, over stacking from the bottom edge, a heat strip, colouring by the
  dominant band, and other palettes.
  Amended 2026-12-22: the minimap is shown at every zoom, not only while the waveform is zoomed in.
  The bands show the file's sections, which the min/max waveform above does not even when it shows
  the whole file, and the panes no longer change size on zooming. At whole-file zoom the minimap
  draws no window, since there is no part to mark. While no file is loaded its place stays, empty.
  A pane too short for both still shows only the waveform.
- Date: 2026-12-21
- View: adr_0020 (`architecture/images/adr/adr_0020.png`)
- Supersedes: ADR-0019 (minimap RMS)
- Extends: ADR-0006 (`Peaks` facet), ADR-0010 (theme palette)

## Context

ADR-0019 drew the full-band RMS on the minimap, scaled to the file's loudest column. On the
compressed track it was meant for ("Solar Fields – Swoosh") the strip still looked flat. Measured
over 120 slices of that track, mono:

| Measure | Variation across the main body (5th to 95th percentile) |
|---|---|
| Full-band RMS | 0.67 to 0.99 of the loudest, about 3 dB |
| Below 150 Hz | about 95 % of the energy throughout, 3 dB |
| 150 Hz to 2 kHz | 6.4 dB, 13 dB overall |
| Above 2 kHz | 15 dB, 22 dB overall |

The kick and bass are constant and carry nearly all the energy; the sections differ in the mids
and highs, which no scaling of one full-band value can show. Mock-ups of four displays from the
track's band energy were compared (overlaid bands linear and in dB, one column coloured by the
band mix, three stacked lanes); the user chose overlaid bands in dB.

## Decision

- `PeakBucket` replaces `rms` with `low`, `mid` and `high`: the RMS of the bucket's mono samples
  in each band. Adjacent buckets combine per band as the root of the unweighted mean of squares.
- `sb-analyzer-peaks` splits the mono signal at the source rate with 4th-order Linkwitz-Riley
  crossovers (two cascaded 2nd-order Butterworth biquads each) at 150 Hz and 2 kHz: `low` is the
  low-pass at 150 Hz, `high` the high-pass at 2 kHz, `mid` the high-pass at 150 Hz followed by the
  low-pass at 2 kHz. Filter state runs across blocks; min/max stay on the unfiltered signal.
  Provider version `3`.
- The minimap draws three envelopes symmetric about the centre line, low, then mid, then high on
  top. Each band is scaled on its own: a column's half-height is
  `clamp((20·log10(band / loudest) + 24) / 24, 0, 1)`, where `loudest` is that band's largest
  value among the drawn columns; a band that is silent throughout is not drawn.
- Colours are the palette's `Red` (low), `Green` (mid) and `Blue` (high), drawn at 90 % opacity, so
  they follow the configured Catppuccin flavour. No new config keys.
- The main waveform, overview and zoomed alike, keeps drawing min/max.

## Consequences

- On the track above, the bass entry, mid swells, breaks and the high-band section from 6:10 to
  7:42 are visible on the strip; the full-band version showed only the breaks.
- Each band fills the strip at its own loudest, so the strip shows where each band rises and falls
  within the file, not the balance between bands or the file's absolute level. A band 24 dB or more
  below its loudest is not drawn.
- The analyzer runs eight biquads per mono sample. For a 9-minute file at 44.1 kHz that is about
  200 million filter steps, a few hundred milliseconds in release and several times that in debug,
  delaying the overview by as much. To be measured; analyzing at a lower rate is the remedy if it
  shows.
- `PeakBucket` grows from 8 to 20 bytes; the overview holds 4096 buckets per file.
- The frontend's mid level and frame columns, built from the player's PCM, carry no bands: they
  feed only the main waveform, which draws min/max. Their band fields are zero.

## Alternatives considered

- **Full-band RMS (ADR-0019):** flat on bass-heavy compressed masters, as measured above.
- **Overlaid bands on a linear scale:** shows the same sections but the highs, 15 dB down in quiet
  passages, shrink to a sliver.
- **One column coloured by the band mix** (height from the loudest band): the colours wash out to
  near white, since every band is near its own maximum most of the time.
- **Three stacked lanes:** 9 px per lane on a 28 px strip leaves the envelopes flat.
- **Band energies by FFT per bucket:** exact band edges, but buckets of a few thousand frames make
  the FFT size vary per file, and the crossovers are cheaper and streaming.
