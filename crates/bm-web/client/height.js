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
  const LOWRES_PAD = 256;
  const LOWRES_SAMPLES = [[0.5, 0.5], [0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]];
  const heightPatched = new WeakSet();
  const lowresTexturesPatched = new WeakSet();
  const lowresTexturesEmpty = new WeakSet();
  const lowresTexturesFailed = new WeakSet();
  const lowresFallbackHeights = new WeakMap();
  const lowresRepresentativeHeights = new WeakMap();
  const lowresOriginalVisibility = new WeakMap();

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

  let pixelContext = null;
  function metaSample(image, x, y) {
    pixelContext ??= scope.document.createElement("canvas").getContext("2d", { willReadFrequently: true });
    pixelContext.clearRect(0, 0, 1, 1);
    const px = Math.floor(x);
    const py = Math.floor(y);
    const depth = image.height / 2;
    pixelContext.drawImage(image, px, py - depth, 1, 1, 0, 0, 1, 1);
    if (pixelContext.getImageData(0, 0, 1, 1).data[3] === 0) return null;
    pixelContext.drawImage(image, px, py, 1, 1, 0, 0, 1, 1);
    const [, g, b, a] = pixelContext.getImageData(0, 0, 1, 1).data;
    if (a === 0) return null;
    // the shaders' metaToHeight, quirk included
    const unsigned = g * 256 + b;
    return { g, b, height: unsigned >= 32768 ? -(65535 - unsigned) : unsigned };
  }

  // Empty columns have placeholder height 0; the lowres vertex shader still uses it and stretches terrain to y=0.
  function patchVoidHeights(texture, fallback = null) {
    if (lowresTexturesPatched.has(texture)) return true;
    if (lowresTexturesFailed.has(texture)) return false;
    if (lowresTexturesEmpty.has(texture) && !fallback) return false;
    const image = texture.image;
    if (!image || image.height % 2 !== 0) return false;

    try {
      const depth = image.height / 2;
      const canvas = scope.document.createElement("canvas");
      canvas.width = image.width;
      canvas.height = image.height;
      const context = canvas.getContext("2d", { willReadFrequently: true });
      if (!context) throw new Error("2D canvas context unavailable");
      context.drawImage(image, 0, 0);
      const pixels = context.getImageData(0, 0, image.width, image.height);
      const { data } = pixels;
      const size = image.width * depth;
      let empty = false;
      let seeds = 0;
      let changed = false;

      if (!lowresTexturesEmpty.has(texture)) {
        for (let i = 0; i < size; i++) {
          const colorAlpha = data[i * 4 + 3];
          if (colorAlpha === 0) {
            empty = true;
            continue;
          }
          seeds++;
          if (colorAlpha === 255) continue;

          const meta = (size + i) * 4;
          const unsigned = data[meta + 1] * 256 + data[meta + 2];
          const height = unsigned >= 32768 ? -(65535 - unsigned) : unsigned;
          const corrected = Math.max(-32767, Math.min(32767, Math.trunc(height * 255 / colorAlpha)));
          const encoded = corrected < 0 ? 65535 + corrected : corrected;
          data[meta + 1] = encoded >> 8;
          data[meta + 2] = encoded & 255;
          data[meta + 3] = 255;
          changed = true;
        }
        if (!empty) {
          if (changed) {
            context.putImageData(pixels, 0, 0);
            texture.image = canvas;
            texture.needsUpdate = true;
          }
          lowresTexturesPatched.add(texture);
          return true;
        }
        if (seeds === 0) lowresTexturesEmpty.add(texture);
      }

      // Height bytes live in metadata RGB; opaque metadata alpha keeps canvas uploads from dropping those bytes.
      if (lowresTexturesEmpty.has(texture)) {
        if (!fallback) return false;
        for (let i = 0; i < size; i++) {
          const meta = (size + i) * 4;
          data[meta + 1] = fallback.g;
          data[meta + 2] = fallback.b;
          data[meta + 3] = 255;
        }
        lowresFallbackHeights.set(texture, fallback.height);
        changed = true;
      } else {
        const visited = new Uint8Array(size);
        const queue = new Uint32Array(size);
        let head = 0;
        let tail = 0;
        for (let i = 0; i < size; i++) {
          if (data[i * 4 + 3] === 0) continue;
          visited[i] = 1;
          queue[tail++] = i;
        }
        const visit = (next, source) => {
          if (visited[next]) return;
          visited[next] = 1;
          const meta = (size + next) * 4;
          const sourceMeta = (size + source) * 4;
          data[meta + 1] = data[sourceMeta + 1];
          data[meta + 2] = data[sourceMeta + 2];
          data[meta + 3] = 255;
          queue[tail++] = next;
          changed = true;
        };
        while (head < tail) {
          const index = queue[head++];
          const x = index % image.width;
          if (x > 0) visit(index - 1, index);
          if (x + 1 < image.width) visit(index + 1, index);
          if (index >= image.width) visit(index - image.width, index);
          if (index + image.width < size) visit(index + image.width, index);
        }
      }

      if (changed) {
        context.putImageData(pixels, 0, 0);
        texture.image = canvas;
        texture.needsUpdate = true;
      }
      lowresTexturesEmpty.delete(texture);
      lowresTexturesPatched.add(texture);
      return true;
    } catch (error) {
      lowresTexturesFailed.add(texture);
      console.warn("bluemap-rs: could not correct empty low-res column heights", error);
      return false;
    }
  }

  function nearestLowresHeight(manager, mesh, loader) {
    const { x: sx, z: sz } = loader.tileSettings.tileSize;
    const origin = mesh.position;
    let nearest = null;
    let nearestDistance = Infinity;
    manager.tiles?.forEach((tile) => {
      const candidate = tile.model;
      if (!candidate || candidate === mesh) return;
      const texture = candidate.material?.uniforms?.textureImage?.value;
      const image = texture?.image;
      if (!texture || !image) return;
      let representative = lowresRepresentativeHeights.get(texture);
      if (representative === undefined) {
        const samples = [];
        for (let ix = 0; ix < 5; ix++) {
          for (let iz = 0; iz < 5; iz++) {
            const sample = metaSample(image, ((ix + 0.5) / 5) * sx, ((iz + 0.5) / 5) * sz + sz + 1);
            if (sample) samples.push(sample);
          }
        }
        samples.sort((a, b) => a.height - b.height);
        representative = samples.length ? samples[Math.floor(samples.length / 2)] : null;
        lowresRepresentativeHeights.set(texture, representative);
      }
      if (!representative) return;
      const distance = origin && candidate.position
        ? Math.hypot(candidate.position.x - origin.x, candidate.position.z - origin.z)
        : 0;
      if (distance >= nearestDistance) return;
      nearest = representative;
      nearestDistance = distance;
    });
    return nearest;
  }

  function setEmptyTilePending(mesh, pending) {
    if (pending) {
      if (!lowresOriginalVisibility.has(mesh)) lowresOriginalVisibility.set(mesh, mesh.visible);
      mesh.visible = false;
    } else if (lowresOriginalVisibility.has(mesh)) {
      mesh.visible = lowresOriginalVisibility.get(mesh);
      lowresOriginalVisibility.delete(mesh);
    }
  }

  // Lowres meshes share one flat geometry the shader lifts to the terrain; three.js culls them by its sphere about
  // y=0, which terrain far from 0 leaves. A mesh-level sphere (Frustum.intersectsObject prefers it) follows the tile.
  function fitLowresBounds(mesh, loader, manager) {
    const texture = mesh?.material?.uniforms?.textureImage?.value;
    if (!texture?.image) return;
    if (!patchVoidHeights(texture)) {
      const fallback = nearestLowresHeight(manager, mesh, loader);
      if (!fallback || !patchVoidHeights(texture, fallback)) {
        setEmptyTilePending(mesh, true);
        return;
      }
    }
    setEmptyTilePending(mesh, false);
    const image = texture.image;
    if (mesh.boundingSphere) return;
    const { x: sx, z: sz } = loader.tileSettings.tileSize;
    const fallbackHeight = lowresFallbackHeights.get(texture);
    const heights = fallbackHeight === undefined
      ? LOWRES_SAMPLES.map(([fx, fz]) => metaSample(image, fx * sx, fz * sz + sz + 1)?.height).filter((h) => h !== undefined)
      : [fallbackHeight];
    if (!heights.length) return;
    const [lo, hi] = [Math.min(...heights), Math.max(...heights)];
    if (lo >= -LOWRES_PAD && hi <= LOWRES_PAD) return;
    if (!loader.geometry.boundingSphere) loader.geometry.computeBoundingSphere();
    const sphere = loader.geometry.boundingSphere.clone();
    sphere.center.y = (lo + hi) / 2;
    sphere.radius = Math.hypot(sphere.radius, (hi - lo) / 2 + LOWRES_PAD);
    mesh.boundingSphere = sphere;
  }

  function patchLowres(manager) {
    const loader = manager?.tileLoader;
    if (!loader?.isLowresTileLoader) return;
    if (!heightPatched.has(loader)) {
      heightPatched.add(loader);
      const load = loader.load;
      loader.load = (...args) => load(...args).then((mesh) => {
        fitLowresBounds(mesh, loader, manager);
        return mesh;
      });
    }
    manager.tiles?.forEach((tile) => tile.model && fitLowresBounds(tile.model, loader, manager));
  }

  // a map switch brings a new map and new tile managers
  setInterval(() => {
    const app = scope.bluemap;
    patchHeightControls(app?.mapControls?.mapHeight);
    const map = app?.mapViewer?.map;
    if (!map?.isLoaded) return;
    patchTerrainProbe(map);
    (map.lowresTileManager ?? []).forEach(patchLowres);
  }, 100);
})();
