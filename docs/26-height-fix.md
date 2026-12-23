# 26 — Terrain far from y=0 (BlueMap#805)

Upstream's webapp (5.29) breaks on maps whose terrain sits far below 0 or above ~1000 (BuildTheEarth worlds with
height offsets: ground at y≈-2000…-4000). Zoomed in it looks right; zoomed out the map shrinks, loses hires and
the finest lowres, or the camera ends up inside the terrain. Upstream's answer is "wait for the webapp rewrite".

## Causes (webapp source, `common/webapp/src/js`)

1. `MapHeightControls.updateHeights`: the camera target is `lerp(terrain + 3, 0, distance / 500)`, and once only
   top-down is allowed (`distance > ~1760`) it is floored at `minCameraHeight = 0`. Zoomed out the target is y=0, thousands
   of blocks from the terrain, past the far plane (`ControlsManager`: perspective `max(2000, 2·d)`, flat `d + 300`).
   `BlueMapApp.setPerspectiveView` lerps to 0 the same way.
2. `Map.terrainHeightAt` casts from y=300 down 300 blocks: hires terrain outside 0..300 is never hit, and the probe
   falls back to the lowres height.
3. Lowres tiles share one flat `PlaneGeometry` at y=0 that the vertex shader lifts to the terrain; three.js culls
   each mesh by that geometry's sphere (radius ≈ 354 × lod scale around y=0), so tiles far from 0 count as off-screen.

## Fix: `crates/bm-web/client/height.js`

Runtime patches on `window.bluemap`, applied by polling (a map switch brings new objects):

- Height controls: upstream runs, then the "0" it lerps to and floors at becomes
  `ref = clamp(0, terrain − 330, terrain + 100)`. For terrain within vanilla build heights `ref` is 0, i.e. upstream
  exactly. Elsewhere the target stays ≤ 100 above or ≤ 330 below the terrain, the same envelope vanilla maps get.
- Terrain probe: where the hires tile's bounding box leaves 0..300, cast from its top through its full height;
  otherwise upstream's probe.
- Lowres (`client/height_lowres.js`, included into `height.js`'s scope by `client_script.rs`), below.

### Lowres

Empty lowres columns keep height 0, and the vertex shader lifts every column to its height; the fragment shader only
discards empty pixels within 800 blocks (`LowresFragmentShader.js:91`) and draws them opaque beyond. On a map far
from y=0 that is a floor at y=0 and walls from the terrain edge up (or down) to it. Coarser LODs add more: the
downsampler (`bm-map` `lowres/downsample.rs`, as Java) averages height over each group with empty columns as 0, while
colour alpha keeps the covered share, so edge pixels are pulled toward 0.

Each lowres tile is handled once, as it loads (tiles whose load began before the script are picked up on its next
tick):

- A map stays upstream's, untouched, while every tile's heights lie within vanilla's build limits (−64..320), judged
  from every 8th height in each direction (an exact nearest-neighbour downscale, 1/64 of a full read). The first tile
  outside makes the map "far"; from then on every tile of it, loaded before or after, is read in full and patched.
- Patching, in the in-memory texture only: on LOD > 1 a partially covered pixel's height is scaled by 255/alpha,
  clamped to the tile's fully covered heights (LOD 1 has partial alpha only for translucent tops, never rescaled);
  then every empty column takes the nearest written column's height (BFS). "Written" is colour alpha > 0 on every
  LOD, never the height pixel's alpha: the renderer marks the height of every column it renders written, void ones
  (no visible block) at a placeholder 0, so on LOD 1 height alpha left void inside rendered chunks as walls to y=0
  (b15f505, reported on PR #34). Height pixels get alpha 255: a canvas drops the RGB of fully transparent pixels.
- A tile with no written column is hidden until a tile of its LOD has a height for it (that tile's mean).
- Each patched tile gets its own `boundingSphere` from its exact height range (three.js
  `Frustum.intersectsObject` prefers it), so tiles far from y=0 aren't culled while on screen.

Not fixed: the view-switch animation (`setPerspectiveView`) still swings toward y=0 for its ~½ s; lowres heights
below 0 read one block high (`-(65535 - u)`, upstream's quirk in the shaders, kept).

## Delivery

A second client script (`client_script.rs`): `index.html` loads the height script on every site our webserver serves,
the unpack script only while a map packs hires tiles (docs/18). `client-unpack: false` turns off both (the conformance
test runs so, to compare `index.html` with Java's). A viewer turns the fix off with
`localStorage.setItem("bluemap-rs-client-tuning", '{"heightFix":0}')`. Sites served by nginx/Apache from the webroot
don't get it.

## Check

```
cp -a work/bluemap/vanilla-512 <dir>/m3000    # and orig, p2000; give each its own webserver.conf port
cargo run -p bm-golden --release -- shift-y <dir>/m3000/web --dy=-3000
(cd <dir>/m3000 && bluemap -w) …
node tools/webperf/height_check.mjs <out> <orig url> <m3000 url> <p2000 url>
node tools/webperf/lowres_check.mjs <orig url>=64 <m3000 url>=-2936 <p2000 url>=2064
```

`shift-y` moves hires and LOD 1 and rebuilds the coarser LODs from LOD 1 with `bm-map`'s downsampler, so their edges
average in empty columns as a render's would (`--dy=0` reproduces the original tiles pixel for pixel). Columns
without colour keep their placeholder 0, as a render far from 0 leaves them. The `structures` fixture shifted the same
way adds LOD-1 pixels with translucent tops; `end` (ground −2936 at `--dy=-3000`) adds void inside rendered chunks.

`height_check.mjs` screenshots each map at flat 100/600/1500/4000 and perspective 100/600/1500 and prints the share
of pixels that differ from the unshifted map; flat views are height-independent, so ≈0 % is the pass. In perspective
the fixed camera sits up to ~160 blocks higher or lower relative to the terrain than on the vanilla map (`ref` vs 0),
so those pictures differ in scale. 2026-12-08, vanilla-512, before and after the lowres fix:

| view | −3000 before | −3000 after | +2000 before | +2000 after |
|---|---|---|---|---|
| flat 100 / 600 / 1500 / 4000 | 23.8 / 3.4 / 0 / 0 % | 0 / 0 / 0 / 0 % | 0 / 1.1 / 0 / 0 % | 0 / 0 / 0 / 0 % |
| perspective 100 / 600 / 1500 | 40 / 11 / 2.5 % | 20 / 7.9 / 0.9 % | 45 / 32 / 1.8 % | 14 / 33 / 1.8 % |

`lowres_check.mjs`, same day: before, 67 % of LOD-1 and 93–100 % of LOD-2/3 heights on the shifted maps lay more than
400 blocks from the ground, and only 5 of 28 tiles had a fitted bounding sphere; after, none on any LOD of either map
or the shifted `structures`, every tile patched and fitted; on vanilla no texture replaced and no sphere set.

Cost (`tools/webperf/run.mjs --scenario initial-load --cpu-profile`, `height.js` self time for the 28 lowres tiles,
contended box): vanilla 46 ms (unfixed 43 ms: only the 1/64 sample per tile); −3000 about 420 ms, ~15 ms per tile
once on load; nothing per frame or per tick after that.
