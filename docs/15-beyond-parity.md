# 15 — Beyond parity: render pausing, memory limit, CPU throttling, resumable renders

Upstream BlueMap's only render knobs are `render-thread-count`, `render-thread-priority` and `player-render-limit`
(docs/06). bluemap-rs adds three, all through hidden keys (absent from the generated templates, so existing configs
and Java BlueMap are unaffected).

## 1. Pause reasons

`RenderQueue` (`crates/bm-engine/src/queue.rs`, `queue/pause.rs`) is paused by a set of `PauseReason`s; it runs
only when none is set:

| Reason | Set by | Cleared by |
|---|---|---|
| `Stopped` | `/bluemap stop`, `RenderManager.stop()`, persisted `renderThreadsEnabled: false` | `/bluemap start`, `RenderManager.start()` |
| `PlayerLimit` | `player-render-limit` reached (checked 1 s after a join/leave) | fewer players, or `/bluemap start` until the next check (upstream) |
| `Memory` | core RSS above `memory-limit` (§2) | RSS below 90 % of it |
| `ServerLoad` | 10 s average MSPT above `render-pause-mspt` (§3) | average below `render-resume-mspt` |

- The first reason cancels the running task (it stops after its current region) and, once it has wound down,
  queues it again in front without its finished regions (§4); later reasons only add to the set. A running job
  (`storages … delete`) finishes.
- `take(exit_when_idle)` (CLI `-r`) no longer ends the run while the queue is paused with work left; it waits for
  the resume.
- `/bluemap start` clears `Stopped` and `PlayerLimit`, as upstream's restarts the threads. If `Memory` or
  `ServerLoad` remain it says so ("...but they stay paused:" plus one line per reason); with only those set it
  answers "Render-Threads are paused:" and the reasons.
- `/bluemap` status keeps upstream's stopped wording; when paused it lists each reason: "there are N or more players
  online", "core memory is above the memory-limit of N MiB", "server is lagging (MSPT x)". `troubleshoot` reports
  the first reason. `RenderStatus.running`, `StateInfo.renderThreadsRunning` = no reason set.

## 2. `memory-limit` (core.conf)

```hocon
memory-limit: "2G"    # 512M, 1.5GiB, 2GB, 1048576 (bytes); unset or 0 = no limit
```

Units as typesafe-config's `getBytes`: `K`/`k`/`Ki`/`KiB`/`kibibytes` = 1024, `kB`/`KB`/`kilobytes` = 1000, likewise
M, G, T, P, E; fractions allowed. Garbage is a config error naming the key (`MemorySizeError`,
`crates/bm-config/src/de/size.rs`).

**Automatic in containers (plugins).** The shim (`platforms/common/.../core/ContainerMemory.java`, whose docstring
justifies the estimate) reads the smallest cgroup memory limit from its cgroup up to the mount root (v2
`memory.max`, v1 `memory/memory.limit_in_bytes`; `max` and v1's page-rounded `LONG_MAX` = none; off Linux = none)
and sends `Hello.memoryBudget` = limit − `Runtime.maxMemory()` − (256 MiB + heap / 10). The core
(`crates/bm-cli/src/plugin/memory_budget.rs`) applies it at each load, logging one line, nothing without a
container limit:
- `memory-limit` set in core.conf: it wins (INFO naming both); `auto-memory-limit: false` (hidden plugin.conf key):
  no limit (INFO).
- budget ≥ 184 MiB (`BASE_BYTES + PER_THREAD_BYTES`, one render thread): it becomes `memory-limit` (INFO).
- smaller (e.g. Pterodactyl's `-XX:MaxRAMPercentage=95.0`): `memory-limit` 184 MiB and a WARNING with the
  `MaxRAMPercentage`/`-Xmx` that would leave 184 MiB (heap lowered by the deficit) or the container limit to raise to.

**At load** the render pool (`crates/bm-cli/src/throttle/mod.rs`, CLI and plugin) gets
`min(render-thread-count, max(1, (limit − base) / per_thread))` threads and logs at INFO when that lowered it:
`Using 1 instead of 8 render threads to stay within the memory-limit of 100 MiB`. A limit below the base still gets
one thread; the runtime guard handles the rest.

**At runtime** a guard (`throttle/memory.rs`; CLI: a thread during `-r`/`-u`, plugin: the 1 Hz timer) samples RSS
every second:
- RSS > limit → `pause(Memory)`, WARNING `Core memory (102 MiB) is above the memory-limit (100 MiB): pausing
  rendering`. RSS < 90 % → resume, INFO. The webserver keeps serving.
- Paused, nothing running and still above the limit for 60 s → WARNING that the limit is below the core's idle
  footprint; it resumes and stays warn-only until the next start.

**Measured** (Windows peak working set, release build of this branch, whose render path is b58745d's; fixture
`structures`, compat file storage, 2 runs each):

```
py -3 tools/bench.py mem-structures-t<N> -n 2 --clean <dir>/web --cwd <dir> -- \
    target/release/bluemap.exe -c config -v 26.3 -r -f
```
(`<dir>` = a copy of `work/bluemap/structures/config` + the client jar, paths rewritten as `tools/accept.py`'s
`prepare`; `render-thread-count: N`.)

| Threads | 1 | 2 | 4 | 8 |
|---|---|---|---|---|
| Peak RSS (MiB) | 120 | 132 | 163 | 215 |
| Wall (s) | 23.5 | 13.4 | 8.4 | 7.0 |

Least-squares fit: 106 MiB + 13.7 MiB/thread. The constants are deliberately higher, **base 160 MiB, 24 MiB per
thread** (`BASE_BYTES`, `PER_THREAD_BYTES`): larger worlds keep bigger caches, and glibc's per-thread malloc arenas
raise Linux RSS (the perf session measured ~440 MB at 12 threads with optimized storage on Linux glibc;
160 + 12 × 24 = 448).

**Checked** with `memory-limit: "100M"`, `render-thread-count: 8`, `-r -f` on `structures`: 1 thread used; pause at
102 MiB, resume at 66 MiB one second later; the render completed (exit 0, 1153 tiles, same as without a limit) and `bm-golden diff-render` against an unlimited
render found all 16,467,480 hires faces identical.

## 3. CPU throttling (plugins)

**Low priority.** Plugin mode: render threads always run below normal OS priority. CLI: `render-thread-priority`
(Java 1–10, default 5) ≤ 4 lowers them the same way, ≥ 5 leaves them alone (never raised). Applied in rayon's
`start_handler` via `bm_ipc::lower_thread_priority()`: Linux nice +10 on the thread (capped at 19), macOS QoS class
utility, Windows `THREAD_PRIORITY_BELOW_NORMAL`. A failure is logged once at WARNING and rendering continues.

**Pause on MSPT.** IPC protocol 2 adds shim → core `ServerLoad{mspt}` (crate docs of `bm-ipc`): the shared
`ServerLoadReporter` (`platforms/common/.../shim/load/`) sends `Platform.averageTickMillis()` once a second,
latest-wins: Paper `Server.getAverageTickTime()`, Fabric `MinecraftServer.getAverageTickTimeNanos() / 1e6` (last 100
ticks, as `/tick query`), Folia nothing (no global tick). The core (`throttle/load.rs`, `plugin/ops.rs`) keeps a 10 s
rolling average (pausing needs ≥ 5 samples) with hysteresis:

```hocon
# plugin.conf
render-pause-mspt: 45     # pause while the 10 s average is above; <= 0 disables
render-resume-mspt: 40    # resume below; outside (0, pause] means = pause
```

Logs: once per core process `Rendering pauses while the server's average tick time is above 45 ms` (first sample);
WARNING `The server is lagging (MSPT 48.0, limit 45): pausing rendering`; INFO `The server recovered (MSPT 31.1):
resuming rendering`. The state lives on the core, not the session, so it survives `/bluemap reload` (a new
session starts paused while lagging).

**Tests**: `bm-engine` queue tests (independent reasons, idle exit while paused), `bm-cli` throttle unit tests
(fit, hysteresis, idle give-up, MSPT window), `bm-config` `hidden_throttle_keys` + size parser, `bm-ipc` framing of
`ServerLoad`, `crates/bm-cli/tests/plugin_ipc.rs::server_load_pauses_and_resumes` (scripted shim), and one check per
`tools/e2e_paper.py` / `tools/e2e_fabric.py` run that the core received `ServerLoad`.

## 4. Resumable renders

A task remembers the regions it finished (`RenderTask.done`, fed by `UpdateStats.last_region` on every
`Progress`), so an interruption costs at most the region in flight:
- **Pause** (any reason, §1): the task is queued again once it has wound down, minus its done regions. Before, a
  forced task restarted from its first region on every pause, so MSPT pausing could stall `-f` forever.
- **Plugin `tasks.dat`** (`crates/bm-cli/src/tasks_dat.rs`): a partly done task is written as upstream's
  `map-update` with the done regions first and `currentTaskIndex` past them, which Java BlueMap also resumes from.
  Fully done tasks are left out.
- **CLI `-f`** (`crates/bm-cli/src/resume.rs`): when Ctrl+C stops a forced render, the cut-short forced tasks go to
  `<data>/tasks.dat` (`Saved the forced render's progress; run with -f again to resume it.`). The next `-f` on that map
  continues (`Resuming the interrupted forced render of map 'x': N regions left (--restart starts over)`) and the
  file is removed once nothing is left. `--restart` ignores the saved progress. Plain `-r`/`-e` never read or write
  it, and entries for other maps (or a plugin's) are carried over unchanged.
- A tile shared by a done and a remaining region is rendered again on resume (both regions own it), so totals add
  up to slightly more than one uninterrupted run.

**Checked** on testbox: `structures`, 1 render thread, `-r -f` interrupted after 3 s (3 of 31 regions done,
`tasks.dat` 3544 bytes), then `-r -f` (28 regions left, file gone afterwards). `bm-golden compare-webroots` against
an uninterrupted render: IDENTICAL (16,467,480 hires faces, all lowres LODs pixel-identical, rstate identical).
**Tests**: `bm-engine` task (`done_regions_are_skipped_and_limit_containment`) and queue
(`finished_regions_survive_pause_and_stop`), `bm-cli` `tasks_dat` (`partly_done_tasks_resume_past_their_done_regions`)
and `resume` (resume once, `--restart`, carried entries, plain `-r` untouched).

## 5. Upgrading from an older BlueMap without the manual steps

Upstream's release notes ask for two hand edits that fail silently when skipped. We do them:

- **Stale webapp** (`crates/bm-web/src/webapp.rs`, `install_webapp`): upstream only writes the webapp when
  `index.html` is missing, so release after release says "delete `<webroot>/index.html`". Ours also replaces an
  `index.html` that doesn't reference the bundled entry script (`assets/index-<hash>.js`), after moving it to
  `index.html.bak[.N]`, and warns. An edited current `index.html` still references the script and is kept. The
  `settings.json` version can't tell this: it names the BlueMap that last ran, not the webapp on disk, and
  `update-settings-file: false` freezes it. It matters more for us: the client script we add hooks into the bundled
  webapp.
- **Moved update keys** (`crates/bm-config/src/moved_keys.rs`): 5.21 moved `update-cooldown` and
  `full-update-interval` from `plugin.conf` to `core.conf`. A `plugin.conf` value is used while `core.conf` lacks the
  key, and each leftover key is warned about (`BlueMapConfig::warnings`).

## 6. Half-upgraded chunks after moving a world to 26.4 (BlueMap#932)

26.4 fully upgrades the chunks it loads and saves their old neighbours as retrogen-pending. BlueMap counts those as
unlit and deletes every tile touching one, which leaves black rings around each visited place ("works as intended";
its cure is Chunky's `world` pattern with `force-load-existing-chunks: true`). We render them
(`crates/bm-world/src/chunk/modern.rs` has the format). Only chunks whose `retrogen.target_status` is `full` count:
unfinished ones stay unrendered.

- **Biomes** come from `noise_biomes`; `biomes` is a `plains` placeholder.
- **Light**: vanilla keeps it (`isLightOn: 1`) and it is used as is. Paper strips it, so sky light is estimated as
  15 minus the depth below `MOTION_BLOCKING_NO_LEAVES`. Plain open sky would defeat cave removal (12.47 MB instead of
  4.65 MB below). Block light (torches) is missing on Paper until the chunk is fully loaded once.
- Tiles deleted earlier, by BlueMap or an older bluemap-rs, only return on a forced render: their chunks' timestamps
  no longer change.

**Checked** on `vanilla` (26.3, 81 hires tiles) after a 26.4 server force-loaded 4×4 chunks, over Java's webroot:

| Server | Tiles before the fix | Tiles now | Size (original 4.59 MB) | Faces identical to the 26.3 render |
|---|---|---|---|---|
| Vanilla 26.4 | 25 | 81 | 4.66 MB | 99.96%; rest is water tint from 26.4's new biome borders |
| Paper 26.4-53 | 9 | 81 | 4.65 MB | 99.31%; none missing, 2818 extra |

To repeat: copy the fixture world, delete its `chunk_tickets.dat` files (saved force-loads would upgrade everything),
then `tools/resave_world.py <world> --area=-32,-32,31,31 --mc 26.4`.
