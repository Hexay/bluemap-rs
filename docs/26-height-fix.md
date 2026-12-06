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
- Lowres: each loaded tile samples five heights from its texture; if any is beyond ±256, the mesh gets its own
  `boundingSphere` (three.js `Frustum.intersectsObject` prefers it) centred on that range, padded by 256.

The client also corrects a lowres geometry edge case: empty columns have transparent colour but placeholder height 0,
and the upstream vertex shader still uses that height. On each loaded lowres tile, `height.js` copies the encoded
height of the nearest populated column into empty columns in the in-memory texture. This prevents a terrain edge
from stretching to y=0; the height correction leaves stored PNGs, colour pixels, and populated-column heights
unchanged. A fully empty tile waits hidden until a populated tile at the same LOD is loaded, then uses that tile's
median sampled height for its void surface. Empty columns are excluded from the lowres bounds samples.

The lowres PNG stores height bytes in RGB channels of its transparent metadata pixels. When correcting empty columns,
`height.js` also sets the metadata alpha to 255: a canvas round-trip can clear RGB values of fully transparent pixels,
which would otherwise leave the height at zero and recreate a tall wall. This metadata alpha is not used by the
shader; the colour half of the texture remains unchanged and transparent as before.

Coarser LODs also contain partially covered pixels at terrain edges. Their color alpha records fractional coverage,
but BlueMap's downsampler averages height across the whole group, including empty columns as height zero. The resulting
edge height is therefore pulled toward zero (for example, height −289 at alpha 40/255). `height.js` scales such
heights back by `255 / alpha` before the shader uses them, while leaving the color alpha untouched. This keeps the
coarse terrain surface at the actual ground elevation instead of extruding a tall wall.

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
cargo run -p bm-golden --release -- shift-y <dir>/m3000/web --dy -3000
(cd <dir>/m3000 && bluemap -w) …
node tools/webperf/height_check.mjs <out> <orig url> <m3000 url> <p2000 url>
```

`height_check.mjs` screenshots each map at flat 100/600/1500/4000 and perspective 100/600/1500, upstream and fixed,
and prints the share of pixels that differ from the unshifted map. 2026-12-02, vanilla-512:

| view | −3000 upstream | −3000 fixed | +2000 upstream | +2000 fixed |
|---|---|---|---|---|
| flat 100 / 600 / 1500 / 4000 | 55 / 3.9 / 2.4 / 0.3 % | 0.5 / 0.1 / 0 / 0 % | 0.6 / 0.9 / 0 / 0 % | 0 / 0.1 / 0 / 0 % |
| perspective 100 / 600 / 1500 | 88 / 16 / 2.4 % | 21 / 8 / 0.9 % | 16 / 51 / 2.4 % | 17 / 31 / 1.8 % |

Flat views are height-independent, so ≈0 % is the pass. In perspective the fixed camera sits up to ~160 blocks
higher or lower relative to the terrain than on the vanilla map (`ref` vs 0), so the pictures differ in scale; the
screenshots show the whole map, where upstream shows a distant scrap without hires (−3000) or the camera under the
water surface (+2000). The unshifted map renders the same with and without the fix (identical PNGs wherever no
animated hires texture is on screen).
