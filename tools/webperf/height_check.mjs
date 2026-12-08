// usage: node tools/webperf/height_check.mjs <out dir> <reference map url> <shifted map url>... [--cpus 2] [--max-rss 2500]
// Terrain far from y=0 (BlueMap#805, docs/26): the same map moved by `bm-golden shift-y` should look like the
// original. For upstream and the fixed client (TUNING.heightFix), in one capped Chrome (box.mjs) each, screenshots
// every map at the same views and prints, per view, the share of pixels that differ from the reference map's.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { connect } from "../../crates/bm-wasm/bench/devtools.mjs";
import { installTeardown, launch, preflight, QUIET_CHROME_FLAGS, waitForTurn } from "./box.mjs";

const args = process.argv.slice(2);
const option = (name, fallback) => {
  const at = args.indexOf(name);
  return at >= 0 ? args.splice(at, 2)[1] : fallback;
};
const cpus = Number(option("--cpus", "2"));
const maxRss = Number(option("--max-rss", "2500"));
const chrome = option("--chrome", join(homedir(), ".cache/ms-playwright/chromium-1248/chrome-linux64/chrome"));
// `--variants fixed`: one pass, for pages without our height.js (e.g. builds of the upstream webapp itself)
const variants = option("--variants", "upstream,fixed").split(",");
const [outDir, ...urls] = args;
if (urls.length < 2) throw new Error("usage: height_check.mjs <out dir> <reference url> <shifted url>...");
const log = (m) => process.stderr.write(`${m}\n`);
const VARIANTS = { upstream: { heightFix: 0 }, fixed: {} };
const VIEWS = [
  { name: "flat-100", flat: true, distance: 100 },
  { name: "flat-600", flat: true, distance: 600 },
  { name: "flat-1500", flat: true, distance: 1500 },
  { name: "flat-4000", flat: true, distance: 4000 },
  { name: "persp-100", flat: false, distance: 100, angle: 0.8 },
  { name: "persp-600", flat: false, distance: 600, angle: 0.5 },
  { name: "persp-1500", flat: false, distance: 1500, angle: 0.2 },
];
const W = 960, H = 600;

// in the page: switch to a view, then wait until no tile loads and the camera has stood still for 2 s
const SHOW = (v) => `new Promise((resolve) => {
  const app = window.bluemap, cm = app.mapViewer.controlsManager;
  ${v.flat ? "app.setFlatView(0);" : "app.setPerspectiveView(0);"}
  cm.position.x = 0; cm.position.z = 0; cm.rotation = 0; cm.distance = ${v.distance};
  ${v.flat ? "" : `cm.angle = ${v.angle};`}
  let last = null, still = 0;
  const t0 = performance.now();
  const poll = () => {
    const m = app.mapViewer.map;
    const loading = [m.hiresTileManager, ...m.lowresTileManager].reduce((n, t) => n + (t.currentlyLoading || 0), 0);
    // the hires count too: right after a page load, nothing is loading yet before the first hires tiles queue
    const cam = app.mapViewer.camera.position.toArray().map((x) => x.toFixed(1)).join() + "/" + m.hiresTileManager.tiles.size;
    const hiresDue = m.hiresTileManager.tiles.size > 0 || performance.now() - t0 > 10000;
    still = loading === 0 && cam === last && hiresDue ? still + 1 : 0;
    last = cam;
    if (still < 8 && performance.now() - t0 < 60000) return setTimeout(poll, 250);
    resolve({ targetY: Math.round(cm.position.y), cameraY: Math.round(app.mapViewer.camera.position.y), loading });
  };
  setTimeout(poll, 250);
})`;
const LOADED = `new Promise((resolve) => {
  const t0 = performance.now();
  const poll = () => window.bluemap?.mapViewer?.map?.isLoaded || performance.now() - t0 > 60000
    ? resolve(!!window.bluemap?.mapViewer?.map?.isLoaded) : setTimeout(poll, 250);
  poll();
})`;
// in the page: share of pixels whose RGB differs by more than 48 in sum between two PNG data URLs
const DIFF = (a, b) => `(async () => {
  const pixels = async (src) => {
    const img = new Image();
    img.src = src;
    await img.decode();
    const c = new OffscreenCanvas(img.width, img.height).getContext("2d");
    c.drawImage(img, 0, 0);
    return c.getImageData(0, 0, img.width, img.height).data;
  };
  const [p, q] = await Promise.all([pixels(${JSON.stringify(a)}), pixels(${JSON.stringify(b)})]);
  let off = 0;
  for (let i = 0; i < p.length; i += 4)
    if (Math.abs(p[i] - q[i]) + Math.abs(p[i + 1] - q[i + 1]) + Math.abs(p[i + 2] - q[i + 2]) > 48) off++;
  return off / (p.length / 4);
})()`;

async function variant(name, tuning) {
  preflight(maxRss);
  const profile = mkdtempSync(join(tmpdir(), "bm-webperf-"));
  const browser = launch(chrome, ["--headless=new", "--no-sandbox", "--remote-debugging-port=0",
    `--user-data-dir=${profile}`, "--enable-unsafe-swiftshader", `--window-size=${W},${H}`, "--no-first-run",
    ...QUIET_CHROME_FLAGS, "about:blank"], { cpus, maxRssMB: maxRss, maxSeconds: 900, tag: profile, log });
  try {
    const send = await connect(profile, () => {});
    const evaluate = async (expression) =>
      (await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true })).result.value;
    await send("Page.enable");
    await send("Runtime.enable");
    await send("Page.addScriptToEvaluateOnNewDocument",
      { source: `try { localStorage.setItem("bluemap-rs-client-tuning", ${JSON.stringify(JSON.stringify(tuning))}); } catch {}` });
    const shots = urls.map(() => ({}));
    const states = urls.map(() => ({}));
    for (const [i, url] of urls.entries()) {
      await send("Page.navigate", { url });
      await new Promise((r) => setTimeout(r, 2000));
      if (!(await evaluate(LOADED))) throw new Error(`${url}: map did not load`);
      for (const v of VIEWS) {
        states[i][v.name] = await evaluate(SHOW(v));
        const png = (await send("Page.captureScreenshot", { format: "png" })).data;
        writeFileSync(join(outDir, `${name}-${i}-${v.name}.png`), Buffer.from(png, "base64"));
        shots[i][v.name] = `data:image/png;base64,${png}`;
      }
    }
    await send("Page.navigate", { url: "about:blank" });
    await new Promise((r) => setTimeout(r, 500));
    for (let i = 1; i < urls.length; i++) {
      const row = { variant: name, map: urls[i] };
      for (const v of VIEWS) {
        const off = await evaluate(DIFF(shots[0][v.name], shots[i][v.name]));
        const s = states[i][v.name];
        row[v.name] = `${(off * 100).toFixed(1)}% (target y ${s.targetY}, camera y ${s.cameraY})`;
      }
      console.log(JSON.stringify(row));
    }
  } finally {
    browser.stop();
    rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }
}

installTeardown(log);
if (!(await waitForTurn(10 * 60e3, log))) throw new Error("another webperf run stayed live for 10 min");
for (const name of variants) await variant(name, VARIANTS[name]);
process.exit(0);
