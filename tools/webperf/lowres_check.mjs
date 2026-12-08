// usage: node tools/webperf/lowres_check.mjs <map url>=<expected ground y>...
// Lowres terrain far from y=0 (docs/26 "Lowres"), in one capped Chrome (box.mjs). Per map, after zooming out so every
// LOD loads, prints per LOD: tiles loaded, tiles whose texture height.js replaced, tiles with their own bounding
// sphere, hidden tiles, and heights (every column, empty ones included, as the shader reads them) more than 400 blocks
// from the expected ground: the walls and the y=0 floor. Page warnings go to stderr.
import { mkdtempSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { connect } from "../../crates/bm-wasm/bench/devtools.mjs";
import { installTeardown, launch, preflight, QUIET_CHROME_FLAGS, waitForTurn } from "./box.mjs";

const maps = process.argv.slice(2).map((a) => a.split("="));
const chrome = join(homedir(), ".cache/ms-playwright/chromium-1248/chrome-linux64/chrome");
const log = (m) => process.stderr.write(`${m}\n`);
const SETTLE = (distance) => `new Promise((resolve) => {
  const app = window.bluemap, cm = app.mapViewer.controlsManager;
  app.setFlatView(0);
  cm.position.x = -256; cm.position.z = -256; cm.distance = ${distance};
  let still = 0;
  const t0 = performance.now();
  const poll = () => {
    const m = app.mapViewer.map;
    const loading = [m.hiresTileManager, ...m.lowresTileManager].reduce((n, t) => n + (t.currentlyLoading || 0), 0);
    still = loading === 0 ? still + 1 : 0;
    if (still < 12 && performance.now() - t0 < 30000) return setTimeout(poll, 250);
    resolve(true);
  };
  setTimeout(poll, 500);
})`;
const INSPECT = (ground) => `(() => {
  const m = window.bluemap.mapViewer.map;
  const canvas = document.createElement("canvas");
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  return m.lowresTileManager.map((manager, i) => {
    const out = { lod: i + 1, tiles: 0, replaced: 0, spheres: 0, hidden: 0, columns: 0, off: 0 };
    manager.tiles.forEach((t) => {
      const mesh = t.model;
      if (!mesh) return;
      out.tiles++;
      const image = mesh.material.uniforms.textureImage.value.image;
      if (image instanceof HTMLCanvasElement) out.replaced++;
      if (mesh.boundingSphere) out.spheres++;
      if (!mesh.visible) out.hidden++;
      canvas.width = image.width; canvas.height = image.height;
      ctx.clearRect(0, 0, image.width, image.height);
      ctx.drawImage(image, 0, 0);
      const d = ctx.getImageData(0, image.height / 2, image.width, image.height / 2).data;
      let off = 0;
      for (let p = 0; p < d.length; p += 4) {
        const u = d[p + 1] * 256 + d[p + 2];
        const h = u >= 32768 ? -(65535 - u) : u;
        out.columns++;
        if (Math.abs(h - ${ground}) > 400) off++;
      }
      out.off += off;
      if (!(image instanceof HTMLCanvasElement))
        (out.unpatched ??= []).push(t.x + "," + t.z + " off " + off + " visible " + mesh.visible + " " + image.constructor.name);
    });
    return out;
  });
})()`;

installTeardown(log);
if (!(await waitForTurn(10 * 60e3, log))) throw new Error("another webperf run stayed live");
preflight(2500);
const profile = mkdtempSync(join(tmpdir(), "bm-webperf-"));
const browser = launch(chrome, ["--headless=new", "--no-sandbox", "--remote-debugging-port=0", `--user-data-dir=${profile}`,
  "--enable-unsafe-swiftshader", "--window-size=960,600", "--no-first-run", ...QUIET_CHROME_FLAGS, "about:blank"],
  { cpus: 2, maxRssMB: 2500, maxSeconds: 600, tag: profile, log });
try {
  const send = await connect(profile, (method, params) => {
    if (method === "Runtime.consoleAPICalled" && /warn|error/.test(params.type))
      log(`console.${params.type}: ${params.args.map((a) => a.value ?? a.description).join(" ").slice(0, 300)}`);
    if (method === "Runtime.exceptionThrown") log(`exception: ${params.exceptionDetails.exception?.description?.slice(0, 300)}`);
  });
  const evaluate = async (expression) =>
    (await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true })).result.value;
  await send("Page.enable");
  await send("Runtime.enable");
  for (const [url, ground] of maps) {
    await send("Page.navigate", { url });
    await new Promise((r) => setTimeout(r, 3000));
    for (const d of [600, 2000, 6000]) await evaluate(SETTLE(d));
    console.log(JSON.stringify({ url, ground: Number(ground), lods: await evaluate(INSPECT(ground)) }));
  }
} finally {
  browser.stop();
  rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
process.exit(0);
