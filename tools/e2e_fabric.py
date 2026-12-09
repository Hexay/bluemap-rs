"""End-to-end test of the Fabric mod (docs/16) on a real Fabric 26.4 dedicated server.

    python3 tools/e2e_fabric.py [--skip-build | --core BIN | --jar JAR] [--keep]

Windows or Linux. Builds the core and the mod jars (or stages a prebuilt `--core`, or tests a given `--jar`), installs
Fabric Loader into work/e2e-paper/cache (Fabric's installer; the vanilla jar from work/downloads), starts the server with
our jar + Fabric API on the 26.4 `context` fixture world (`python3 tools/make_world.py context --mc 26.4`), then checks:
the core becomes ready, `/bluemap` commands answer on the console, the webserver serves the webapp and rendered tiles,
`live/players.json` is empty, `/bluemap reload` works, a killed core is respawned, stopping the server leaves no core
process, neither does killing the JVM, and next to upstream BlueMap's Fabric jar at most one BlueMap runs. Results go
to work/e2e-fabric/out/.
"""
import argparse
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

from build_core import build_jars, host_jar, stage_host_core
from e2e_server import (CACHE, JAVA, Server, check, fetch, fixture_world, get, json_get, kill, pid_alive, poll, prepare,
                        report, rss_mib)
from paths import DOWNLOADS, WORK

# the mod targets one Minecraft version (platforms/fabric fabric.mod.json); Paper's default MC differs
MC = "26.4"
LOADER = "0.20.1"
E2E = WORK / "e2e-fabric"
OUT = E2E / "out"
CLOCK = re.compile(r"\[(\d+):(\d+):(\d+)")


def build(core: Path | None, jobs: int | None) -> Path:
    stage_host_core(core, jobs)
    build_jars(("fabric",))
    return host_jar("fabric")


def fabric_launcher() -> Path:
    """fabric-server-launch.jar (+ libraries/) for MC, installed once into the cache."""
    home = CACHE / f"fabric-{MC}-{LOADER}"
    launcher = home / "fabric-server-launch.jar"
    if not launcher.is_file():
        home.mkdir(parents=True, exist_ok=True)
        subprocess.run([str(JAVA), "-jar", str(fetch("fabric-installer")), "server", "-dir", str(home),
                        "-mcversion", MC, "-loader", LOADER], check=True)
    return launcher


class Fabric(Server):
    def __init__(self, folder: Path):
        # the launcher's manifest class path is relative to its own folder; the vanilla jar is shared
        server_jar = DOWNLOADS / f"minecraft-server-{MC}.jar"
        (folder / "fabric-server-launcher.properties").write_text(f"serverJar={server_jar.as_posix()}\n")
        super().__init__(folder, fabric_launcher())


def secs(m: re.Match) -> int:
    h, mi, se = map(int, CLOCK.search(m.string).groups())
    return h * 3600 + mi * 60 + se


def core_pid(server: Path) -> int | None:
    try:
        return int((server / "config" / "bluemap" / ".core.pid").read_text().strip())
    except (OSError, ValueError):
        return None


def first_map() -> str | None:
    settings = json_get("settings.json")
    return settings["maps"][0] if settings and settings.get("maps") else None


def live(map_id: str, name: str):
    return json_get(f"maps/{map_id}/live/{name}.json")


def run_ours(jar: Path, fresh: bool) -> Path:
    folder = E2E / "rs"
    # TODO: re-add Carpet (players.json bot) and Offline Player Markers (BlueMapAPI addon) once they ship for 26.4
    prepare(folder, [jar, fetch("fabric-api")], fresh, world_from=fixture_world("context", MC), addons_dir="mods",
            mc=MC)
    server = Fabric(folder)
    try:
        spawned = server.wait_for(r"BlueMap core \S+ started", 600, since_start=True)
        loaded = server.wait_for(r"\bLoaded!", 600, since_start=True)
        check("core ready", True, f"{secs(loaded) - secs(spawned)} s from core spawn to Ready")
        check("mod jar", True, f"{jar.name} {jar.stat().st_size / 2**20:.1f} MiB")
        server.wait_for(r"Done \(", 300, since_start=True)

        server.command("bluemap", r"BlueMap Status|render-threads", 30)
        check("/bluemap status", True)
        server.wait_for(r"Rendering pauses while the server's average tick time", 30, since_start=True)
        check("core receives ServerLoad (MSPT)", True)
        server.command("bluemap version", r"bluemap-rs Fabric shim \d+\.\d+\+rs\.", 30)
        check("/bluemap version names the Fabric shim", True)
        server.command("bluemap maps", r"BlueMap Maps", 30)
        check("/bluemap maps", True)

        status, index = get("index.html")
        check("webserver serves webapp", status == 200 and b"<html" in index.lower(), f"HTTP {status}")
        map_id = poll(first_map, 30)
        check("settings.json lists maps", map_id, str(map_id))
        check("players.json (no players)", poll(lambda: live(map_id, "players") == {"players": []}, 15),
              json.dumps(live(map_id, "players")))

        server.command(f"bluemap force-update {map_id}", r"Created new update-task", 120)
        check("/bluemap force-update", True)
        check("map renders (lowres tile 1/x0/z0)",
              poll(lambda: get(f"maps/{map_id}/tiles/1/x0/z0.png")[0] == 200, 600, 5))
        around = [f"maps/{map_id}/tiles/0/x{x}/z{z}.prbm" for x in range(-9, 10) for z in range(-9, 10)]
        hires = poll(lambda: next((p for p in around if get(p)[0] == 200), None), 300, 5)
        check("hires tile served", hires, str(hires))

        pid = core_pid(folder)
        rss = rss_mib(pid) if pid else None
        check("core RSS", rss is not None, f"{rss:.0f} MiB" if rss else "")

        server.command("bluemap reload", r"BlueMap reloaded!", 300)
        check("/bluemap reload", True)

        old = core_pid(folder)
        kill(old)
        new = poll(lambda: (p := core_pid(folder)) and p != old and pid_alive(p) and p, 60)
        check("killed core respawns", new, f"pid {old} -> {new}")
        check("webserver back after respawn", poll(lambda: get("index.html")[0] == 200, 120))
    finally:
        last = core_pid(folder)
        code = server.stop()
        check("server stopped", code == 0, f"exit {code}")
        if last:
            check("no orphan core process", poll(lambda: not pid_alive(last), 30), f"pid {last}")
    check("tasks.dat written on stop", any((folder / "bluemap").rglob("tasks.dat")))
    return folder


def run_jvm_kill(folder: Path) -> None:
    """Restart on the same folder, kill the JVM: the core must exit by itself (stdin EOF / parent watchdog)."""
    server = Fabric(folder)
    try:
        server.wait_for(r"\bLoaded!", 600, since_start=True)
        pid = poll(lambda: (p := core_pid(folder)) and pid_alive(p) and p, 30)
    finally:
        server.kill()
    check("core exits after JVM kill", pid and poll(lambda: not pid_alive(pid), 30), f"pid {pid}")


def run_duplicate(jar: Path) -> None:
    """Upstream's Fabric jar next to ours: both are mod id `bluemap` and Fabric Loader silently loads one of them.
    Either upstream runs alone, or ours stands down (Coexistence) — never both on the same maps."""
    folder = E2E / "duplicate"
    prepare(folder, [jar, fetch("upstream-fabric"), fetch("fabric-api")], True, addons_dir="mods", mc=MC)
    server = Fabric(folder)
    try:
        m = server.wait_for(r"BlueMap loaded!|bluemap-rs stays inactive", 300, since_start=True)
        server.wait_for(r"Done \(", 300, since_start=True)
        winner = "upstream" if "loaded" in m.group(0) else "bluemap-rs (stood down)"
    finally:
        code = server.stop()
    spawned = (folder / "config" / "bluemap" / ".core.pid").exists()
    check("upstream Fabric jar next to ours: one BlueMap at most", not spawned, f"loader picked {winner}; exit {code}")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--skip-build", action="store_true")
    ap.add_argument("--keep", action="store_true", help="reuse the server folder (world, configs) of the last run")
    ap.add_argument("--core", type=Path, help="stage this prebuilt core binary instead of building one")
    ap.add_argument("--jar", type=Path, help="test this mod jar (no build)")
    ap.add_argument("--jobs", "-j", type=int, help="cargo jobs")
    args = ap.parse_args()
    jar = args.jar or (host_jar("fabric") if args.skip_build else build(args.core, args.jobs))
    if OUT.exists():
        shutil.rmtree(OUT)
    OUT.mkdir(parents=True)
    folder = run_ours(jar, fresh=not args.keep)
    run_jvm_kill(folder)
    run_duplicate(jar)
    sys.exit(report(OUT))


if __name__ == "__main__":
    main()
