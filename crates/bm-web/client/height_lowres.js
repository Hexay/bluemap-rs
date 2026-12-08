  // Lowres tiles on maps far from y=0 (docs/26 "Lowres"); client_script.rs includes this into height.js's scope.

  // a map whose lowres heights all lie within vanilla's build limits keeps upstream's lowres exactly
  const VANILLA_BOTTOM = -64;
  const VANILLA_TOP = 320;
  const LOWRES_PAD = 256;
  const SAMPLE_STRIDE = 8;
  const farMaps = new WeakSet();
  const lowresScanned = new WeakSet();
  const lowresPatched = new WeakSet();
  const tileHeights = new WeakMap();
  const pendingEmpty = new Map();

  // the shaders' metaToHeight, quirk included
  function heightAt(data, i) {
    const unsigned = data[i + 1] * 256 + data[i + 2];
    return unsigned >= 32768 ? -(65535 - unsigned) : unsigned;
  }

  // alpha 255: a canvas drops the RGB (where the height lives) of fully transparent pixels
  function setHeight(data, i, height) {
    const unsigned = height < 0 ? 65535 + height : height;
    data[i + 1] = unsigned >> 8;
    data[i + 2] = unsigned & 255;
    data[i + 3] = 255;
  }

  // colour in the top half, height in the bottom half; pixel i's height is at meta + 4i
  function readTile(image, lod) {
    const canvas = scope.document.createElement("canvas");
    canvas.width = image.width;
    canvas.height = image.height;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    context.drawImage(image, 0, 0);
    const pixels = context.getImageData(0, 0, image.width, image.height);
    const size = image.width * Math.floor(image.height / 2);
    return { canvas, context, pixels, data: pixels.data, width: image.width, size, meta: size * 4, lod };
  }

  // Every SAMPLE_STRIDE-th height of each row and column (nearest-neighbour, so exact), at 1/64 of a full read: enough
  // to tell a far map, as one far tile flips it and every tile of a far map gets the full read.
  let sampleContext = null;
  function sampledHeightRange(image) {
    const depth = Math.floor(image.height / 2);
    const [w, h] = [Math.ceil(image.width / SAMPLE_STRIDE), Math.ceil(depth / SAMPLE_STRIDE)];
    sampleContext ??= scope.document.createElement("canvas").getContext("2d", { willReadFrequently: true });
    const canvas = sampleContext.canvas;
    if (canvas.width < w || canvas.height < h) [canvas.width, canvas.height] = [w, h];
    sampleContext.imageSmoothingEnabled = false;
    sampleContext.clearRect(0, 0, w, h);
    sampleContext.drawImage(image, 0, depth, w * SAMPLE_STRIDE, h * SAMPLE_STRIDE, 0, 0, w, h);
    const data = sampleContext.getImageData(0, 0, w, h).data;
    let lo = Infinity, hi = -Infinity;
    for (let p = 0; p < data.length; p += 4) {
      if (data[p + 3] === 0) continue;
      const height = heightAt(data, p);
      lo = Math.min(lo, height);
      hi = Math.max(hi, height);
    }
    return { lo, hi };
  }

  // LOD 1 may carry heights for columns it has no colour for; coarser LODs write every pixel, empty groups at 0
  const written = (tile, i) => tile.data[(tile.lod === 1 ? tile.meta : 0) + i * 4 + 3] !== 0;

  function heightRange(tile) {
    const { data, size, meta } = tile;
    let lo = Infinity, hi = -Infinity, opaqueLo = Infinity, opaqueHi = -Infinity;
    for (let i = 0; i < size; i++) {
      if (!written(tile, i)) continue;
      const h = heightAt(data, meta + i * 4);
      lo = Math.min(lo, h);
      hi = Math.max(hi, h);
      if (data[i * 4 + 3] === 255) {
        opaqueLo = Math.min(opaqueLo, h);
        opaqueHi = Math.max(opaqueHi, h);
      }
    }
    return { lo, hi, opaqueLo, opaqueHi };
  }

  // Coarser LODs average height over whole groups, empty columns counting as 0, while colour alpha keeps the covered
  // share: an edge pixel's height is pulled toward 0 by that share. LOD 1 is never averaged (partial alpha there is a
  // translucent top block), and the clamp to the tile's opaque heights keeps translucent groups from overshooting.
  function undoEdgeAveraging(tile, range) {
    if (tile.lod <= 1) return;
    const { data, size, meta } = tile;
    const [lo, hi] = range.opaqueLo <= range.opaqueHi ? [range.opaqueLo, range.opaqueHi] : [-32767, 32767];
    for (let i = 0; i < size; i++) {
      const alpha = data[i * 4 + 3];
      if (alpha === 0 || alpha === 255 || !written(tile, i)) continue;
      const h = Math.trunc((heightAt(data, meta + i * 4) * 255) / alpha);
      setHeight(data, meta + i * 4, Math.min(hi, Math.max(lo, h)));
    }
  }

  // Empty columns keep height 0, which the shader still lifts them to: give each the nearest column's height.
  function fillEmptyColumns(tile) {
    const { data, size, meta, width } = tile;
    const queue = new Uint32Array(size);
    const seen = new Uint8Array(size);
    let head = 0, tail = 0, sum = 0;
    for (let i = 0; i < size; i++) {
      if (!written(tile, i)) continue;
      seen[i] = 1;
      queue[tail++] = i;
      sum += heightAt(data, meta + i * 4);
    }
    const mean = Math.round(sum / tail);
    const visit = (next, from) => {
      if (seen[next]) return;
      seen[next] = 1;
      data.copyWithin(meta + next * 4, meta + from * 4, meta + from * 4 + 4);
      data[meta + next * 4 + 3] = 255;
      queue[tail++] = next;
    };
    while (head < tail) {
      const i = queue[head++];
      const x = i % width;
      if (x > 0) visit(i - 1, i);
      if (x + 1 < width) visit(i + 1, i);
      if (i >= width) visit(i - width, i);
      if (i + width < size) visit(i + width, i);
    }
    return mean;
  }

  function fillWith(tile, height) {
    for (let i = 0; i < tile.size; i++) setHeight(tile.data, tile.meta + i * 4, height);
  }

  function upload(texture, tile) {
    tile.context.putImageData(tile.pixels, 0, 0);
    texture.image = tile.canvas;
    texture.needsUpdate = true;
  }

  // Lowres meshes share one flat geometry the shader lifts to the terrain; three.js culls them by its sphere about
  // y=0, which terrain far from 0 leaves. A mesh-level sphere (Frustum.intersectsObject prefers it) follows the tile.
  function fitBounds(mesh, loader, lo, hi) {
    if (lo >= -LOWRES_PAD && hi <= LOWRES_PAD) return;
    if (!loader.geometry.boundingSphere) loader.geometry.computeBoundingSphere();
    const sphere = loader.geometry.boundingSphere.clone();
    sphere.center.y = (lo + hi) / 2;
    sphere.radius = Math.hypot(sphere.radius, (hi - lo) / 2 + LOWRES_PAD);
    mesh.boundingSphere = sphere;
  }

  function lowresTexture(mesh) {
    const texture = mesh?.material?.uniforms?.textureImage?.value;
    return texture?.image ? texture : null;
  }

  // An empty tile on a far map would float at y=0: hidden until a loaded tile of its LOD gives it a height.
  function fillEmptyTile(manager, mesh) {
    let nearest = null, best = Infinity;
    manager.tiles?.forEach((t) => {
      const height = t.model ? tileHeights.get(t.model) : undefined;
      if (height === undefined) return;
      const d = Math.hypot(t.model.position.x - mesh.position.x, t.model.position.z - mesh.position.z);
      if (d < best) [nearest, best] = [height, d];
    });
    if (nearest === null) return false;
    const texture = lowresTexture(mesh);
    const tile = readTile(texture.image, manager.tileLoader.lod);
    fillWith(tile, nearest);
    upload(texture, tile);
    fitBounds(mesh, manager.tileLoader, nearest, nearest);
    mesh.visible = true;
    return true;
  }

  function patchTile(manager, mesh) {
    if (lowresPatched.has(mesh)) return;
    lowresPatched.add(mesh);
    try {
      const texture = lowresTexture(mesh);
      const tile = readTile(texture.image, manager.tileLoader.lod);
      const range = heightRange(tile);
      if (range.lo > range.hi) {
        mesh.visible = false;
        if (!fillEmptyTile(manager, mesh)) pendingEmpty.set(mesh, manager);
        return;
      }
      undoEdgeAveraging(tile, range);
      tileHeights.set(mesh, fillEmptyColumns(tile));
      upload(texture, tile);
      const { lo, hi } = heightRange(tile);
      fitBounds(mesh, manager.tileLoader, lo, hi);
    } catch (error) {
      console.warn("bluemap-rs: could not fix a lowres tile's heights", error);
    }
  }

  // one read of the tile decides: within vanilla limits it stays upstream's, unless its map turns out far
  function scanTile(map, manager, mesh) {
    if (lowresScanned.has(mesh) || !lowresTexture(mesh)) return;
    lowresScanned.add(mesh);
    if (farMaps.has(map)) return patchTile(manager, mesh);
    let range;
    try {
      range = sampledHeightRange(lowresTexture(mesh).image);
    } catch (error) {
      return console.warn("bluemap-rs: could not read a lowres tile's heights", error);
    }
    if (range.lo > range.hi || (range.lo >= VANILLA_BOTTOM && range.hi <= VANILLA_TOP)) return;
    farMaps.add(map);
    patchTile(manager, mesh);
    for (const m of map.lowresTileManager ?? []) {
      m.tiles?.forEach((t) => t.model && lowresScanned.has(t.model) && patchTile(m, t.model));
    }
  }

  // per tick; scanTile returns at once for a scanned tile, so only new tiles cost a read
  function patchLowres(map, manager) {
    const loader = manager?.tileLoader;
    if (!loader?.isLowresTileLoader) return;
    if (!heightPatched.has(loader)) {
      heightPatched.add(loader);
      const load = loader.load;
      // before the mesh is shown; loads already under way when this runs are caught below on a later tick
      loader.load = (...args) => load(...args).then((mesh) => {
        scanTile(map, manager, mesh);
        return mesh;
      });
    }
    manager.tiles?.forEach((tile) => tile.model && scanTile(map, manager, tile.model));
  }

  function retryEmptyTiles() {
    pendingEmpty.forEach((manager, mesh) => {
      let loaded = false;
      manager.tiles?.forEach((t) => (loaded ||= t.model === mesh));
      try {
        if (!loaded || fillEmptyTile(manager, mesh)) pendingEmpty.delete(mesh);
      } catch (error) {
        pendingEmpty.delete(mesh);
        console.warn("bluemap-rs: could not fill an empty lowres tile", error);
      }
    });
  }
