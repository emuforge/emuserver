#!/usr/bin/env python3
"""Plays the demo in Chromium from a server of plain files, in a folder of a site, as it is published:

    tools/demo-check.py FOLDER [--picture FILE]
"""
import argparse
import functools
import http.server
import pathlib
import shutil
import sys
import tempfile
import threading

from playwright.sync_api import sync_playwright

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from window import chromium  # noqa: E402


def main():
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("demo")
    args.add_argument("--picture")
    args = args.parse_args()
    with tempfile.TemporaryDirectory(prefix="emuserver-demo-") as site:
        shutil.copytree(args.demo, pathlib.Path(site, "server/demo"))
        missing = []

        class Files(http.server.SimpleHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def send_error(self, code, *more):
                missing.append(f"{code} {self.path}")
                super().send_error(code, *more)

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Files, directory=site))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        with sync_playwright() as play:
            browser = play.chromium.launch(executable_path=chromium())
            page = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            errors = []
            page.on("pageerror", lambda e: errors.append(str(e)))
            page.add_init_script("navigator.getGamepads = () => []")
            url = f"http://127.0.0.1:{server.server_address[1]}/server/demo/"
            try:
                check(page, url)
            finally:
                if args.picture:
                    page.screenshot(path=args.picture)
            browser.close()
        assert not errors, errors
        assert not missing, missing
        print("ok   every file is there, and nothing failed")


def check(page, url):
    playing = lambda: page.evaluate("window.__emuserver.playing()?.core || null")
    saves = lambda: page.evaluate("(async () => (await (await fetch('api/saves')).json()).flatMap((g) => g.saves))()")

    def start(title):
        page.keyboard.press("/")
        page.keyboard.type(title)
        page.wait_for_timeout(600)
        page.keyboard.press("Enter")
        page.wait_for_function("window.__emuserver.playing()?.core", timeout=30_000)
        page.wait_for_timeout(2500)

    page.goto(url)
    page.wait_for_function("window.__emuserver?.connected()", timeout=30_000)
    page.wait_for_timeout(1500)
    seen = page.evaluate("window.__emuserver.inspect()")
    assert any("Aevilia" in text["text"] for text in seen["texts"]), "the library is not there"
    print("ok   the library is there, with its facts, and nobody has to sign in")
    start("thwaite")
    print("ok   a game runs:", playing()["name"])
    page.keyboard.press("F2")
    page.wait_for_timeout(1500)
    kept = saves()
    assert len(kept) == 1 and kept[0]["kind"] == "state" and kept[0]["picture"], kept
    page.reload()
    page.wait_for_function("window.__emuserver?.connected()", timeout=30_000)
    assert [s["id"] for s in saves()] == [kept[0]["id"]], "the state is gone"
    print("ok   its state is kept in the browser")
    start("gothicvania")
    print("ok   another console:", playing()["name"])


if __name__ == "__main__":
    main()
