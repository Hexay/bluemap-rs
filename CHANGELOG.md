# Changelog

Versions follow `<crate version>`; the plugin and mod jars report `<BlueMap version>+rs.<crate version>`, the
BlueMap version they replace.

## Unreleased

- Worlds upgraded to Minecraft 26.4: chunks the server has only half-upgraded are rendered instead of having their
  tiles deleted, so no more black rings around visited places (BlueMap#932). No Chunky run needed. On Paper such
  chunks have no torch light until they are fully loaded once. Holes already in a map need one forced render
  (`/bluemap force-update <map>`, or `-f` on the CLI) (docs/15 §6).

## 0.4.1 — 2026-12-23

- Webapp: low-res terrain far below y=0 or above build height no longer shows walls down (or up) to y=0 where the map
  has empty columns (void between islands, unbuilt parts of rendered chunks). A regression in 0.4.0's fix.
- Paper/Fabric: maps whose configured `marker-sets` add up to over 1 MiB no longer cut the plugin off from its core
  (no more readiness, commands or logs while rendering went on). They load up to 64 MiB in all; past that they are
  left out with an error, and any message too large to send is logged and skipped instead of closing the connection
  (#43, thanks Zoriot).

## 0.4.0 — 2026-12-09

- **Fabric: Minecraft 26.4 only**, as BlueMap 5.31 (26.1–26.3: stay on 0.3.x). Permissions go through Fabric API's
  permission API instead of lucko's fabric-permissions-api; your permission mod must support it (LuckPerms does).
- Drop-in target is now BlueMap 5.31: its webapp (all free tile-loading slots filled at once, Polish language fix,
  free-flight mouse lock working in Chromium browsers), BlueMapAPI 2.8.4; jars report `5.31+rs.<crate version>`.
  Config templates are unchanged.
- Paper: 26.4 listed as supported, as 5.31.
- Upgrades from older BlueMap need no manual steps: a webroot `index.html` from an older webapp is replaced (the old
  one kept as `index.html.bak`, `.bak.2`, …), and `plugin.conf`'s pre-5.21 `update-cooldown`/`full-update-interval`
  apply until `core.conf` sets them, with a warning (docs/15).
- Minecraft 26.4 worlds: lower-case `status` and per-block biomes (DataVersion 5116+), and 26.4's default block
  states, as 5.30.
- Hires: liquid faces sit 0.001 blocks inside the block, so water no longer z-fights with waterlogged blocks (5.30
  #892). Tiles change only where water is drawn; re-render to see it, as with Java.
- Webserver, as 5.30: request heads over 32 KiB get 431; malformed request targets, methods and `Content-Length` get
  400; transfer codings other than `chunked` get 501; at most 5000 open connections; idle connections close after
  60 s; paths keep their raw form for routing, redirects and the access log, and repeated leading slashes are
  collapsed. Kept stricter than 5.30: request bodies are capped at 64 KiB (5.30: 1 MiB; no route reads a body).
- Webapp: terrain far below y=0 or above build height renders when zoomed out (BlueMap#805, docs/26), including
  low-res tiles: no more walls down to y=0 at sparse edges.
- Webserver: custom headers and the server name may contain non-ASCII characters again after the http 1.6 update
  (as 0.3.x).
- `optimized` storage, browser: shape markers are drawn in batches (BlueMap#904): with 9,300 shape markers, draw calls
  drop from 10.5k to under 80 and main-thread time per frame by 70–80%. Unchanged `markers.json` polls are skipped;
  live JSON is served with an ETag and answers 304 when unchanged.
- Hires rendering skips runs of fully buried blocks: about 8–13% fewer instructions per render, tiles byte-identical.

## 0.3.2 — 2026-11-01

- `optimized` storage, browser: a reload checks all cached tiles against one version list instead of one request per
  tile (new `tile-versions` route, used only by the client script; any failure falls back to normal requests). On a real
  GPU, reload takes 1.3 / 1.4 s instead of 1.8 / 3.1 s at 50 / 10 Mbit/s.
- `optimized` storage, browser: the script fetches tiles ahead of the camera while panning, at most 16 held at once, for
  about 11% more hires data. New tiles appear in 33 / 30 ms instead of 103 / 142 ms when panning in one direction.
- Fixed: a live tile update arriving while that tile was loading could leave the old tile on screen.
- libz-sys 1.1.31 (RUSTSEC-2026-0418: its build script saved the build environment under `target/`). Only affects
  building from source; zlib is unchanged.

## 0.3.1 — 2026-10-28

- `optimized` storage, serving: browsers without zstd as a content coding (Safari before 26.3, Safari 26 on macOS
  before Tahoe, clients behind proxies that strip it) now get the stored zstd frame too, and the client script
  decodes it in WASM (zstd's C decoder, +39 KB to the module, +20 KB to the script on the wire). Server CPU per
  hires tile for them falls from 0.24–0.39 ms to 0.02–0.03 ms; tiles/s at 32 connections from 32k to 299k
  (docs/18). Pages still running the 0.3.0 script keep the gzip path.
- `server-unpack: limited` shares its queue fairly per client address (round-robin slots, at least 64 places for a
  client when another floods), and new `webserver.conf` setting `trusted-proxies` takes the client from
  `X-Forwarded-For`/`X-Real-IP` behind a reverse proxy. A viewer without the script loading a view next to a
  600-connection flood went from 16 of 65 tiles to 65 of 65 (docs/18, docs/reverse-proxy.md).
- Releases: tags without a `-rc` style suffix are full releases (shown as the repo's Latest); the Docker image is
  smoke-tested on amd64 and arm64 after each release; Modrinth/Hangar publishing on release
  (`docs/release-publishing.md`).

## 0.3.0 — 2026-10-28

- Drop-in target is now BlueMap 5.29: its webapp, `core.conf` template (`region-file-check-interval`) and
  BlueMapAPI 2.8.2; jars report `5.29+rs.<crate version>`. Hires and lowres output is unchanged (5.29 renders
  the same tiles as 5.28).
- Webserver: error responses carry 5.29's `<code> - <message>` body; `Accept-Encoding` honours `*` and treats an
  unparsable `q` as 0, like 5.29.
- `optimized` storage, serving: hires tiles go out packed and the browser unpacks them (a WASM script added to
  `index.html`, negotiated by `Accept`; docs/18), so the server spends 0.02 ms of CPU per tile instead of rebuilding
  PRBM. Clients without the script still get PRBM; new `webserver.conf` setting `server-unpack`
  (`limited` default, `never`, `always`) bounds that work, so they can't use all the cores. `index.html` now
  revalidates, so it always loads the current script.
- `optimized` storage: a sidecar index per bundle, so a reader's first touch reads 2 KB instead of scanning the
  bundle; finest-first shape discovery makes hires data 3% smaller (format unchanged).
- Memory stays flat as the map grows: lowres tiles spill to storage past a 128 MB budget and render-state cells
  leave memory once no remaining region needs them (docs/22).
- Faster renders and updates: chunk parsing, palette reads, region headers read once per update, zlib through
  libdeflate, encoder and mesher hot paths (docs/20, 21, 23).
- Plugins: under a container memory limit (Pterodactyl and other panels) the core's `memory-limit` is set from the
  limit left after the JVM heap, and the decision is logged; a `memory-limit` in `core.conf` still wins.
- Docker image `ghcr.io/hexay/bluemap-rs` for amd64 and arm64, a drop-in for `ghcr.io/bluemap-minecraft/bluemap`:
  same mounts, arguments and port. `--help` honours `BLUEMAP_COMMAND` like upstream.
- musl cores use their own `memset` (zig's is a byte loop); glibc builds return freed memory when the render queue
  runs dry.
- Fixes: ARM and macOS builds (lanes.rs re-export, memfns transmute); dependency updates for RustSec advisories.

## 0.2.0 — 2026-10-09

- `optimized` storage: hires tiles are stored as BMQ3, which models how the renderer builds a tile. Hires data is
  about 0.4× the size of 0.1.0's, and tiles encode faster. An optimized storage written by 0.1.0 is not readable:
  render it again, or convert it to `compat` with 0.1.0 first and back with this version.
- World reads: an area's chunks are read from each region file up front, instead of chunk by chunk from every
  render thread on one file handle (which Windows serialises).

## 0.1.0 — 2026-10-09

First release: a drop-in replacement for BlueMap 5.28.

- `bluemap` CLI with BlueMapCLI's flags, exit codes and log format; renders byte-identical to Java BlueMap's hires
  output, from every chunk format since Minecraft 1.13.
- File and SQL storage (SQLite, MySQL/MariaDB, PostgreSQL) in BlueMap's layout; opt-in `optimized` storage format and
  `--convert-storage` between the two.
- Paper plugin and Fabric mod (dedicated servers, 26.1–26.3) running the core as a child process, with BlueMapAPI 2.8
  for marker plugins and addons.
- Beyond BlueMap: render pausing on server lag, `memory-limit`, low-priority render threads, resumable forced renders
  (`--restart` to start over). See `docs/15-beyond-parity.md`.
