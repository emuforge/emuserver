#!/usr/bin/env python3
"""Checks the page in Chromium against a server of its own: metadata, two people, typing, playing,
saves. The folder of games is only read, and nothing is looked up online.

It needs Playwright for Python, the server (`cargo build -p emuserver`), the page's wasm in `web/`
and the cores in `cores/`.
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


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--roms", required=True, help="a folder with a folder for each system")
    args.add_argument("--game", help="a word of the name of the game to play (default: the first)")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args.add_argument("--draw", choices=["gpu", "cpu"],
                      help="draw the interface this way (default: as the page decides)")
    args = args.parse_args()
    Page.draw = f"?draw={args.draw}" if args.draw else ""
    data = tempfile.TemporaryDirectory(prefix="emuserver-check-")
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    url = f"http://127.0.0.1:{port}"
    env = dict(os.environ, EMUSERVER_BIND=f"127.0.0.1:{port}", EMUSERVER_DATA_DIR=data.name,
               EMUSERVER_ROMS_DIR=os.path.abspath(args.roms), EMUSERVER_CORES_DIR=str(HERE / "cores"),
               EMUSERVER_WEB_DIR=str(HERE / "web"))
    server = subprocess.Popen([HERE / "target/debug/emuserver"], env=env,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(100):
            try:
                urllib.request.urlopen(url + "/api/me")
                break
            except OSError:
                time.sleep(0.05)
        with sync_playwright() as play:
            browser = play.chromium.launch(executable_path=args.chromium)
            check(browser, url, pathlib.Path(data.name, "root_key").read_text().strip(), args.game)
            browser.close()
    finally:
        server.terminate()
        server.wait()
        data.cleanup()


class Page:
    draw = ""

    def __init__(self, browser, url, key):
        self.page = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
        # A gamepad that somebody holds on this machine is not for the check.
        self.page.add_init_script("navigator.getGamepads = () => []")
        self.errors = []
        self.page.on("pageerror", lambda e: self.errors.append(str(e)))
        self.page.goto(f"{url}/{self.draw}#key={key}")
        self.page.wait_for_function("window.__emuserver?.connected()")

    def see(self):
        return self.page.evaluate("window.__emuserver.inspect()")

    def texts(self):
        return [t["text"] for t in self.see()["texts"]]

    def click(self, name):
        seen = self.see()
        found = [e for e in seen["elements"] if name.lower() in (e.get("label") or "").lower()]
        found = found or [t for t in seen["texts"] if name.lower() in t["text"].lower()][::-1]
        assert found, f"there is no {name!r} on the screen"
        x, y, w, h = found[0]["rect"]
        self.page.mouse.click(x + w / 2, y + h / 2)
        self.page.wait_for_timeout(250)

    def api(self, method, path, body=None):
        return self.page.evaluate(
            """async ([method, path, body]) => (await fetch(path, {method,
                 headers: {"Content-Type": "application/json"},
                 body: body === null ? undefined : JSON.stringify(body)})).json()""",
            [method, path, body])

    def wait(self, what, done, seconds=10):
        end = time.time() + seconds
        while not (found := done()):
            if time.time() >= end:
                self.page.screenshot(path=str(pathlib.Path(tempfile.gettempdir(), "emuserver-check.png")))
                told = self.see()["state"].get("toast")
                raise AssertionError(f"it did not happen: {what} (the page says {told!r}, {self.errors})")
            self.page.wait_for_timeout(100)
        print("ok  ", what)
        return found


def check(browser, url, root, game):
    admin = Page(browser, url, root)
    admin.wait("the games are identified",
               lambda: (g := admin.api("GET", "/api/games")) and all(x["game"] or x["failed"] for x in g), 60)
    profile = admin.api("POST", "/api/server/profiles", {"name": "Guest"})["id"]
    key = admin.api("POST", "/api/server/keys", {"name": "guest", "profile_id": profile})["key"]
    guest = Page(browser, url, key)

    admin.wait("the library is shown", lambda: "Play" in json.dumps(admin.see()["elements"]))
    admin.click("Actions")
    admin.click("Edit Metadata")
    admin.page.keyboard.press("Control+Backspace")
    admin.page.keyboard.type("Checked Titlex")
    admin.page.keyboard.press("Backspace")
    admin.click("Save")
    for who, name in ((admin, "the admin"), (guest, "the guest")):
        who.wait(f"{name} sees the edit", lambda: "Checked Title" in who.texts())
    guest.click("Actions")
    guest.click("Edit Metadata")
    guest.click("Save")
    guest.wait("a guest is told that only an admin may",
               lambda: "admin" in (guest.see()["state"]["toast"] or ""))
    admin.page.reload()
    admin.page.wait_for_function("window.__emuserver?.connected()")
    admin.wait("the edit is there after a reload", lambda: "Checked Title" in admin.texts())

    if game:
        admin.page.keyboard.press("/")
        admin.page.keyboard.type(game)
        admin.page.wait_for_timeout(300)
        admin.page.keyboard.press("Enter")
        admin.page.wait_for_timeout(400)
    playing = "window.__emuserver.playing()"
    if not admin.page.evaluate(playing):
        admin.page.keyboard.press("Enter")
    admin.wait("a game plays", lambda: admin.page.evaluate(f"{playing}?.core"), 15)
    file = admin.page.evaluate(playing)["game_id"]
    tab = lambda: admin.page.evaluate("[document.title, document.getElementById('page-icon').href.split(':')[0]]")
    assert tab() == [admin.page.evaluate(playing)["title"], "blob"], f"the tab is the game's, and not {tab()}"
    admin.core = admin.page.evaluate(playing)["core"]["name"]
    admin.page.wait_for_timeout(1500)
    admin.page.keyboard.press("F2")
    states = lambda: [s for s in admin.api("GET", f"/api/games/{file}/saves") if s["kind"] == "state"]
    saved = admin.wait("a state is on the server", states)[0]
    assert saved["core"], "a state says which core wrote it"
    admin.page.keyboard.press("F4")
    toast = "document.getElementById('game-toast').textContent"
    admin.wait("and is loaded again", lambda: admin.page.evaluate(toast) == "State loaded")
    # The app's own menu is over the game, and what is chosen there is kept for the game.
    admin.page.keyboard.press("Escape")
    admin.wait("the app's menu is over the game", lambda: "Save States" in admin.texts())
    admin.click("Video")
    admin.click("Aspect")
    kept = lambda: [text for name, text in admin.api("GET", "/api/files").items()
                    if "core_settings" in name and "aspect" in text]
    admin.wait("a setting is kept on the server", kept)
    # The browser's Back closes the menu, ends the game, and goes out of the settings.
    menu = lambda: "PAUSED" in admin.texts()
    admin.page.go_back()
    admin.wait("Back goes from a page of the menu to the menu", lambda: "Return to the game" in admin.texts())
    admin.page.go_back()
    admin.wait("Back goes from the menu to the game", lambda: not menu() and admin.page.evaluate(playing))
    admin.page.go_back()
    admin.wait("and from the game to the library", lambda: not admin.page.evaluate(playing))
    assert tab() == ["emuserver", "http"], f"the tab is emuserver's again, and not {tab()}"
    admin.click("Settings")
    admin.click("Core Settings")
    admin.wait("the cores have their settings", lambda: "CORE PROFILES" in " ".join(admin.texts()))
    # The list is longer than the window.
    admin.page.mouse.move(900, 500)
    def listed():
        admin.page.mouse.wheel(0, 300)
        return any(admin.core in text for text in admin.texts())
    admin.wait(f"{admin.core} has settings", listed)
    admin.page.go_back()
    admin.wait("and Back goes out of them", lambda: "Back to Library" not in admin.texts())
    plays = [g["plays"] for g in admin.api("GET", "/api/games") if g["id"] == file]
    assert plays == [1], f"it was played once, and not {plays}"
    assert not admin.errors and not guest.errors, admin.errors + guest.errors
    print("ok   nothing failed on either page")


if __name__ == "__main__":
    main()
