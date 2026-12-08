// bluemap-rs: maps whose terrain is far below y=0 or above ~1000 (BlueMap#805, docs/26). Patches the webapp's objects
// on window.bluemap once they exist; vanilla-height maps keep upstream's behaviour.
// A viewer turns it off with: localStorage.setItem("bluemap-rs-client-tuning", '{"heightFix":0}')
(() => {
  "use strict";
  const scope = globalThis;
  let enabled = true;
  try {
    enabled = JSON.parse(scope.localStorage.getItem("bluemap-rs-client-tuning"))?.heightFix !== 0;
  } catch {
    // storage blocked or nothing valid in it: on
  }
  if (!enabled) return;

  const TARGET_BELOW_TERRAIN = 330;
  const TARGET_ABOVE_TERRAIN = 100;
  const heightPatched = new WeakSet();

  // what upstream's y=0 becomes: 0 itself while the terrain is within vanilla build heights
  const referenceHeight = (terrain) =>
    Math.min(Math.max(0, terrain - TARGET_BELOW_TERRAIN), terrain + TARGET_ABOVE_TERRAIN);

  // MapControls.getMaxPerspectiveAngleForDistance
  const maxPerspectiveAngle = (distance) =>
    Math.min(Math.max((1 - Math.pow(Math.max(distance - 5, 0.001) * 0.0005, 0.5)) * (Math.PI / 2), 0), Math.PI / 2);

  // upstream lerps the target to 0 with zoom and floors it at 0 once the view is top-down only
  function patchHeightControls(controls) {
    if (!controls || heightPatched.has(controls) || typeof controls.updateHeights !== "function") return;
    heightPatched.add(controls);
    const upstream = controls.updateHeights;
    controls.updateHeights = function (delta, map) {
      upstream.call(this, delta, map);
      const ref = referenceHeight(this.targetHeight);
      if (ref === 0) return;
      this.distanceTagretHeight += Math.min(this.manager.distance / 500, 1) * ref;
      if (maxPerspectiveAngle(this.manager.distance) < 0.1) this.minCameraHeight = ref;
    };
  }

  // upstream casts from y=300 down to 0, missing hires terrain outside that band
  function patchTerrainProbe(map) {
    if (heightPatched.has(map) || typeof map.terrainHeightAt !== "function") return;
    heightPatched.add(map);
    const upstream = map.terrainHeightAt;
    map.terrainHeightAt = function (x, z) {
      return hiresTopAt(this, x, z) ?? upstream.call(this, x, z);
    };
  }

  // null where upstream's own probe sees the same thing
  function hiresTopAt(map, x, z) {
    if (!map.isLoaded) return null;
    const { tileSize, translate } = map.data.hires;
    const key = `x${Math.floor((x - translate.x) / tileSize.x)}z${Math.floor((z - translate.z) / tileSize.z)}`;
    const model = map.hiresTileManager?.tiles.get(key)?.model;
    if (!model?.geometry) return null;
    if (!model.geometry.boundingBox) model.geometry.computeBoundingBox();
    const box = model.geometry.boundingBox;
    const dy = model.matrixWorld.elements[13];
    const [bottom, top] = [box.min.y + dy, box.max.y + dy];
    if (bottom >= 0 && top <= 300) return null;
    const r = map.raycaster;
    r.ray.origin.set(x, top + 1, z);
    r.ray.direction.set(0, -1, 0);
    r.near = 0;
    r.far = top - bottom + 2;
    r.layers.enableAll();
    try {
      const hits = r.intersectObjects([model]);
      return hits.length ? hits[0].point.y : null;
    } catch {
      return null;
    }
  }
// __HEIGHT_LOWRES__

  // a map switch brings a new map and new tile managers
  setInterval(() => {
    const app = scope.bluemap;
    patchHeightControls(app?.mapControls?.mapHeight);
    const map = app?.mapViewer?.map;
    if (!map?.isLoaded) return;
    patchTerrainProbe(map);
    (map.lowresTileManager ?? []).forEach((manager) => patchLowres(map, manager));
    retryEmptyTiles();
  }, 100);
})();
