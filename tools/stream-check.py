#!/usr/bin/env python3
"""Streams a game from a server of its own to Chromium on this machine's GPU, and says what came.

    tools/stream-check.py --roms FOLDER --cores FOLDER [--game WORD] [--seconds N] [--shot FILE]

FOLDER of games has a folder for each system; --cores has the native cores (`<emulator>/<file>.so`, as
the server downloads them). It needs `cargo build --release -p emuserver`, the session built
(`session/target/release/emuserver-session`), the page's wasm in `web/` (docs/development.md), and
Playwright for Python. The server has a temporary data folder, and looks nothing up online.
"""

import argparse
import json
import os
import pathlib
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.request

from playwright.sync_api import sync_playwright

HERE = pathlib.Path(__file__).resolve().parent.parent
# The GPU, not SwiftShader: the stream is decoded by the browser's own decoder.
GPU = ["--ignore-gpu-blocklist", "--use-angle=vulkan", "--enable-features=Vulkan,PlatformHEVCDecoderSupport"]


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def start_server(roms, cores, **settings):
    data = tempfile.TemporaryDirectory(prefix="emuserver-stream-")
    port = free_port()
    env = dict(os.environ, EMUSERVER_BIND=f"127.0.0.1:{port}", EMUSERVER_DATA_DIR=data.name,
               EMUSERVER_ROMS_DIR=os.path.abspath(roms), EMUSERVER_WEB_DIR=str(HERE / "web"),
               EMUSERVER_CORES_DIR=str(HERE / "cores"), EMUSERVER_CORE_DOWNLOADS="off",
               EMUSERVER_NATIVE_CORES_DIR=os.path.abspath(cores),
               EMUSERVER_SESSION_BIN=str(HERE / "session/target/release/emuserver-session"), **settings)
    log = open(pathlib.Path(data.name, "server.log"), "w")
    server = subprocess.Popen([HERE / "target/release/emuserver"], env=env, stdout=log, stderr=log)
    url = f"http://127.0.0.1:{port}"
    for _ in range(200):
        try:
            urllib.request.urlopen(url + "/api/me")
            break
        except OSError:
            time.sleep(0.05)
    return server, data, url


def open_page(browser, url, key):
    page = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
    page.add_init_script("navigator.getGamepads = () => []")
    page.errors = []
    page.on("pageerror", lambda e: page.errors.append(str(e)))
    page.on("console", lambda m: m.type == "error" and page.errors.append(m.text))
    page.log = []
    page.on("console", lambda m: page.log.append(m.text))
    page.on("websocket", lambda w: page.log.append("ws " + w.url.split("?")[0]) or w.on("close", lambda _: page.log.append("closed " + w.url.split("?")[0])))
    page.goto(f"{url}/#key={key}")
    page.wait_for_function("window.__emuserver?.connected()")
    return page


def wait(page, what, check, seconds=20):
    end = time.time() + seconds
    while not (found := page.evaluate(check)):
        if time.time() >= end:
            labels = page.evaluate("window.__emuserver.inspect().elements.map(e => e.label)")
            told = page.evaluate("document.getElementById('game-toast')?.textContent")
            print("\n".join(getattr(page, "log", [])[-20:]))
            raise AssertionError(f"it did not happen: {what} ({page.errors}; told {told!r}; on the screen: {labels})")
        page.wait_for_timeout(100)
    print("ok  ", what)
    return found


def click(page, name):
    seen = page.evaluate("window.__emuserver.inspect()")
    found = [e for e in seen["elements"] if name.lower() == (e.get("label") or "").lower()]
    found = found or [t for t in seen["texts"] if name.lower() == t["text"].lower()]
    assert found, f"there is no {name!r} on the screen"
    x, y, w, h = found[0]["rect"]
    page.mouse.click(x + w / 2, y + h / 2)
    page.wait_for_timeout(250)


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--roms", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--game", help="a word of the name of the game (default: the first)")
    args.add_argument("--seconds", type=float, default=5)
    args.add_argument("--shot", help="a screenshot of the page while it streams")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    server, data, url = start_server(args.roms, args.cores)
    try:
        with sync_playwright() as play:
            browser = play.chromium.launch(executable_path=args.chromium, args=GPU,
                                           ignore_default_args=["--use-angle=swiftshader-webgl"])
            root = pathlib.Path(data.name, "root_key").read_text().strip()
            page = open_page(browser, url, root)
            wait(page, "the games are identified",
                 "fetch('/api/games').then(r => r.json()).then(g => g.length && g.every(x => x.game || x.failed))", 60)
            if args.game:
                page.keyboard.press("/")
                page.keyboard.type(args.game)
                page.wait_for_timeout(300)
                page.keyboard.press("Enter")
                page.wait_for_timeout(400)
            labels = "JSON.stringify(window.__emuserver.inspect().elements.map(e => e.label))"
            wait(page, "the library offers to stream", f"{labels}.includes('\"Stream\"')", 20)
            click(page, "Stream")
            wait(page, "the stream's first picture is shown", "window.__emuserver.streamed()?.picture", 30)
            first = page.evaluate("window.__emuserver.streamed().frames")
            page.wait_for_timeout(args.seconds * 1000)
            last = page.evaluate("window.__emuserver.streamed()")
            rate = (last["frames"] - first) / args.seconds
            print(f"ok   {rate:.1f} pictures a second at {last['picture'][0]}x{last['picture'][1]}")
            page.keyboard.press("F3")
            page.keyboard.press("F3")
            hud = "document.getElementById('mango-hud').innerText"
            wait(page, "the stats overlay has every figure: server load, frame rate, bitrate, round trip",
                 f"!({hud}).includes('--')", 15)
            print("     " + " | ".join(page.evaluate(hud).split()))
            print("     ", json.dumps({k: v for k, v in page.evaluate("window.__emuserver.streamed()").items() if k in ("server", "rtt")}))
            if args.shot:
                page.screenshot(path=args.shot)
            assert rate > 50, f"the stream is too slow: {rate:.1f} a second"
            assert not page.errors, page.errors
            print("ok   nothing failed on the page")
            browser.close()
    finally:
        server.terminate()
        server.wait()
        data.cleanup()


if __name__ == "__main__":
    main()
