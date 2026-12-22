#!/usr/bin/env python3
"""Plays a room with the native app as its host and a browser as its guest: the app starts Co-op on a
server of its own, a page with no profile comes in by the link to play, the app's own menu shows them
in a seat, and the app changes the game from that menu while the guest stays.

    tools/app-coop-check.py --app PATH/emuforge --roms FOLDER --cores FOLDER [--shots FOLDER]

The app runs headless (`--agent`) with a temporary data folder that is paired with the server. As
tools/stream-check.py otherwise; the folder of games needs two games of a system whose core is there.
"""

import os
import argparse
import json
import pathlib
import queue
import shutil
import subprocess
import tempfile
import threading
import time
import urllib.request

from playwright.sync_api import sync_playwright

stream_check = __import__("stream-check")
wait = stream_check.wait


class App:
    """The native app, driven over its agent interface."""

    def __init__(self, exe, data, *options):
        # The cores keep their saves in the person's own folders unless these say otherwise.
        env = dict(os.environ, **{f"XDG_{what}_HOME": os.path.join(data, what.lower())
                                  for what in ("DATA", "CONFIG", "CACHE")})
        self.process = subprocess.Popen([exe, "--data-dir", data, "--agent", *options], env=env, stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=open(f"{data}/stderr.log", "w"),
                                        text=True, bufsize=1)
        self.lines = queue.Queue()
        threading.Thread(target=lambda: [self.lines.put(l) for l in self.process.stdout], daemon=True).start()
        self.lines.get(timeout=30)

    def cmd(self, **command):
        self.process.stdin.write(json.dumps(command) + "\n")
        self.process.stdin.flush()
        return json.loads(self.lines.get(timeout=60))

    def texts(self):
        self.cmd(cmd="settle")
        return [t.get("text") for t in self.cmd(cmd="snapshot", include_text=True)["ok"].get("texts", [])]

    def press(self, label):
        self.cmd(cmd="settle")
        snap = self.cmd(cmd="snapshot", include_text=True)["ok"]
        found = [e for e in snap["elements"] if e.get("label") == label]
        if found:
            return self.cmd(cmd="click_ref", ref=found[0]["id"])
        rects = [t for t in snap.get("texts", []) if t.get("text") == label]
        assert rects, f"the app has no {label!r}: {[t.get('text') for t in snap.get('texts', [])]}"
        x, y, w, h = rects[0]["rect"]
        return self.cmd(cmd="click", x=x + w / 2, y=y + h / 2)

    def until(self, what, check, seconds=30):
        end = time.time() + seconds
        while time.time() < end:
            self.cmd(cmd="tick")
            if found := check():
                print("ok  ", what)
                return found
            time.sleep(0.25)
        raise AssertionError(f"it did not happen: {what}: {self.texts()}")

    def quit(self):
        try:
            self.cmd(cmd="quit")
        except Exception:
            pass
        self.process.terminate()


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--app", required=True)
    args.add_argument("--roms", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--shots", help="a folder for screenshots")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    server, data, url = stream_check.start_server(args.roms, args.cores)
    root = pathlib.Path(data.name, "root_key").read_text().strip()
    app_data = tempfile.TemporaryDirectory(prefix="emuforge-app-")
    pathlib.Path(app_data.name, "settings.txt").write_text(
        f"server = check|Check|{url}|Admin|{root}\nactive_server = check\n")
    app = App(args.app, app_data.name)
    shot = lambda name: args.shots and str(pathlib.Path(args.shots, name))
    try:
        app.until("the app offers Co-op from the server", lambda: "Co-op" in app.texts(), 60)
        app.press("Co-op")
        app.until("the app plays the game from the server",
                  lambda: "ok" in app.cmd(cmd="step_frames", frames=1))
        with sync_playwright() as play:
            browser = play.chromium.launch(executable_path=args.chromium, args=stream_check.GPU,
                                           ignore_default_args=["--use-angle=swiftshader-webgl"])
            admin = stream_check.open_page(browser, url, root)
            room = admin.evaluate("fetch('/api/rooms').then(r => r.json()).then(l => l[0].id)")
            links = admin.evaluate(f"fetch('/api/rooms/{room}').then(r => r.json()).then(r => r.links)")
            guest = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            guest.add_init_script("navigator.getGamepads = () => []")
            guest.errors = []
            guest.on("pageerror", lambda e: guest.errors.append(str(e)))
            guest.goto(f"{url}/#room={room}&invite={links['play']}")
            wait(guest, "a browser guest comes in by the link and sees the game",
                 "window.__emuserver.streamed()?.picture", 30)
            bar = lambda: app.cmd(cmd="bar")["ok"]
            def app_bar_click(name):
                hits = [h for h in bar()["hits"] if h["name"] == name]
                assert hits, f"the app's bar has no {name!r}: {[h['name'] for h in bar()['hits']]}"
                x, y, w, h = hits[0]["rect"]
                return app.cmd(cmd="bar_click", x=x + w / 2, y=y + h / 2)["ok"]
            app.until("the app's room shows over the game", lambda: bar().get("shows"))
            app.until("the app's bar has the invite card", lambda: any(h["name"] == "InviteFront" for h in bar()["hits"]))
            app_bar_click("InviteFront")
            time.sleep(0.6)
            app.until("the card turns over to the two links", lambda: any(h["name"] == "InviteLink(true)" for h in bar()["hits"]))
            if args.shots:
                app.cmd(cmd="render_png", path=shot("app-bar-invite.png"), annotate=False)
            wait(admin, "the guest sits in the app's room", f"fetch('/api/rooms').then(r => r.json()).then(l => l.find(r => r.id === '{room}').players === 2)")
            me = guest.evaluate("window.__emuserver.room().members.find(m => m.role !== 'host').id")
            free = guest.evaluate("window.__emuserver.room().seats.findIndex(s => s === null)")
            tile = app.until("the app's bar has a tile for the guest",
                             lambda: next((h["rect"] for h in bar()["hits"] if h["name"] == f"Tile({me})"), None))
            pad = next(h["rect"] for h in bar()["hits"] if h["name"] == f"Pad({free})")
            centre = lambda r: (r[0] + r[2] / 2, r[1] + r[3] / 2)
            app.cmd(cmd="bar_pointer", what="move", x=centre(pad)[0], y=centre(pad)[1])
            app.cmd(cmd="bar_pointer", what="down", x=centre(pad)[0], y=centre(pad)[1])
            for step in range(1, 9):
                x = centre(pad)[0] + (centre(tile)[0] - centre(pad)[0]) * step / 8
                y = centre(pad)[1] + (centre(tile)[1] - centre(pad)[1]) * step / 8
                app.cmd(cmd="bar_pointer", what="move", x=x, y=y)
            app.cmd(cmd="bar_pointer", what="up", x=centre(tile)[0], y=centre(tile)[1])
            wait(guest, f"the app's host drags controller {free + 1} onto the guest",
                 f"window.__emuserver.room().seats[{free}] === {me}")
            app_bar_click("Chat")
            app.cmd(cmd="bar_text", text="hello from the app\r")
            wait(guest, "the app's typed line reaches the guest",
                 "window.__emuserver.room().chat.includes('hello from the app')")
            if args.shots:
                app.cmd(cmd="render_png", path=shot("app-bar-chat.png"), annotate=False)
            app_bar_click("Games")
            for _ in range(10):
                app.cmd(cmd="tick")
                time.sleep(0.2)
            if args.shots:
                app.cmd(cmd="render_png", path=shot("app-bar-games.png"), annotate=False)
            # The library as the landing shows it is in the games menu: the next game, and A.
            before = guest.evaluate("window.__emuserver.streamed().frames")
            for direction in ["right", "left"]:
                app.cmd(cmd="bar_press", button=direction)
                app.cmd(cmd="bar_press", button="south")
                time.sleep(2)
                if guest.evaluate("window.__emuserver.room()?.generation") == 2:
                    break
            wait(guest, "the app's change of game reaches the guest", "window.__emuserver.room()?.generation === 2", 40)
            # The next game's stream counts its pictures from none.
            wait(guest, "and its pictures come",
                 f"(n => n > 30 && n < {before})(window.__emuserver.streamed()?.frames || 0)", 30)
            log = pathlib.Path(app_data.name, "stderr.log")
            # Headless, the app's game runs only as far as it is stepped.
            app.until("the app plays the next game", lambda: app.cmd(cmd="step_frames", frames=2) and
                      "the room plays " in log.read_text())
            for _ in range(20):
                app.cmd(cmd="step_frames", frames=6)
                time.sleep(0.1)
            app.cmd(cmd="key_press", key="F3")
            for _ in range(30):
                app.cmd(cmd="step_frames", frames=6)
                time.sleep(0.1)
            app.until("the app's stats overlay shows over the game", lambda: app.cmd(cmd="bar")["ok"].get("shows"))
            if args.shots:
                app.cmd(cmd="render_png", path=shot("app-next-game.png"), annotate=False)
                guest.screenshot(path=shot("guest-of-app.png"))
            assert not guest.errors, guest.errors
            print("ok   nothing failed on the page")
            browser.close()
    finally:
        app.quit()
        server.terminate()
        server.wait()
        data.cleanup()
        app_data.cleanup()


if __name__ == "__main__":
    main()
