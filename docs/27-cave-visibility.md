# 27 — Cave visibility: sightlines vs light (rejected)

Question: can real visibility (sightlines from the sky) replace BlueMap's light-based cave removal
(`remove-caves-below-y` + sky light 0) to cut storage or render time? **No.** Keep the light test.

## What was tried (2026-12)

Per tile, a ±16-block window of 64-blocks-per-word column bitmasks (culling, sky-lit); rays traced down from the
sky (`up`, `axis`, `diagonal`, optionally `+horizontal`) mark visible air; a cave face survives only if seen
(optionally `and-light`: seen *and* lit). Absent chunks count as opaque (else world edges leak).

## Results — vanilla-512, 289 tiles

| variant | faces | BMQ3 bytes | meshing thread-s |
|---|---|---|---|
| light (BlueMap) | 4.03 M | 1.613 MB | 4.6 |
| caves off | 9.22 M | 5.413 MB (+236%) | 8.4 |
| up / axis / diagonal | 4.04–4.19 M | 1.613–1.732 MB (0 to +7%) | 7.0–9.0 |
| diagonal+horizontal | 4.23 M | 1.758 MB (+9%) | 10.7 |
| and-light (any) | 4.03 M | 1.610–1.612 MB (−0.2%) | 8.3–9.4 |

Timings: 16 threads on a loaded devbox — noisy, but every variant was 1.5–2.3× slower.

## Why it loses

- Light already removes nearly all cave geometry; what leaks through is ~0.2% of bytes.
- Sightlines keep lit-but-unseen faces the light test drops, so pure sightlines *grow* tiles.
- Tracing costs more than reading light that is already in the chunk.

Render speed came from the opposite direction instead: skipping buried runs with the same column bitmasks
(`crates/bm-render/src/occupancy.rs`), −8 to −13% whole-process instructions, output byte-identical.
