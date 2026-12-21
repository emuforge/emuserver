#!/usr/bin/env python3
"""Measures what a streamed game costs: the processor time of the browser that plays it, of the session
that runs it, and of the server, over a window of seconds once it plays.

    tools/stream-cpu.py --build CHECKOUT --roms FOLDER --cores FOLDER [--button Stream] [--seconds 10]

CHECKOUT is an emuserver checkout with its server, session and page built (this one, or an older one to
compare with). It reports each as percent of one core, which a person can compare between builds.
"""

import argparse
import os
import pathlib
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.request

from playwright.sync_api import sync_playwright

GPU = ["--ignore-gpu-blocklist", "--use-angle=vulkan", "--enable-features=Vulkan"]
TICKS = os.sysconf("SC_CLK_TCK")


def pids_where(match):
    found = []
    for entry in pathlib.Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            cmd = (entry / "cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace")
        except OSError:
            continue
        if match(cmd):
            found.append(int(entry.name))
    return found


def cpu_seconds(pids):
    total = 0
    for pid in pids:
        try:
            fields = pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        except OSError:
            continue
        total += int(fields[11]) + int(fields[12])
    return total / TICKS


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--build", required=True)
    args.add_argument("--roms", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--button", default="Stream")
    args.add_argument("--seconds", type=float, default=10)
    args.add_argument("--warm", type=float, default=6)
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    build = pathlib.Path(args.build).resolve()
    data = tempfile.TemporaryDirectory(prefix="emuserver-cpu-")
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    env = dict(os.environ, EMUSERVER_BIND=f"127.0.0.1:{port}", EMUSERVER_DATA_DIR=data.name,
               EMUSERVER_ROMS_DIR=os.path.abspath(args.roms), EMUSERVER_WEB_DIR=str(build / "web"),
               EMUSERVER_CORES_DIR=str(build / "cores"), EMUSERVER_CORE_DOWNLOADS="off",
               EMUSERVER_NATIVE_CORES_DIR=os.path.abspath(args.cores),
               EMUSERVER_SESSION_BIN=str(build / "session/target/release/emuserver-session"))
    server = subprocess.Popen([build / "target/release/emuserver"], env=env, cwd=build,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    url = f"http://127.0.0.1:{port}"
    for _ in range(200):
        try:
            urllib.request.urlopen(url + "/api/me")
            break
        except OSError:
            time.sleep(0.05)
    before = set(pids_where(lambda c: "chrom" in c))
    try:
        with sync_playwright() as play:
            browser = play.chromium.launch(executable_path=args.chromium, args=GPU,
                                           ignore_default_args=["--use-angle=swiftshader-webgl"])
            page = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            page.add_init_script("navigator.getGamepads = () => []")
            root = pathlib.Path(data.name, "root_key").read_text().strip()
            page.goto(f"{url}/#key={root}")
            page.wait_for_function("window.__emuserver?.connected()")
            page.wait_for_function("fetch('/api/games').then(r => r.json()).then(g => g.length && g.every(x => x.game || x.failed))", timeout=60000)
            page.wait_for_function(f"window.__emuserver.inspect().elements.some(e => e.label === {args.button!r})", timeout=20000)
            seen = page.evaluate("window.__emuserver.inspect()")
            x, y, w, h = next(e for e in seen["elements"] if e.get("label") == args.button)["rect"]
            page.mouse.click(x + w / 2, y + h / 2)
            page.wait_for_function("window.__emuserver.playing()?.core", timeout=30000)
            time.sleep(args.warm)
            browsers = [p for p in pids_where(lambda c: "chrom" in c) if p not in before]
            sessions = pids_where(lambda c: "emuserver-session" in c and data.name in c)
            groups = {"browser": browsers, "session": sessions, "server": [server.pid]}
            start = {name: cpu_seconds(p) for name, p in groups.items()}
            time.sleep(args.seconds)
            for name, p in groups.items():
                used = cpu_seconds(p) - start[name]
                print(f"{name:8s} {100 * used / args.seconds:6.1f}% of a core")
            browser.close()
    finally:
        server.terminate()
        server.wait()
        data.cleanup()


if __name__ == "__main__":
    main()
