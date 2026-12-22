#!/usr/bin/env python3
"""Cameras and microphones between the native app and a browser in one room: the app sends its made
picture and tone (`--test-media`), Chromium its own fake devices, and each has to show the other's
picture and light up while the other is heard. No real camera or microphone is opened.

    tools/app-media-check.py --app PATH/emuforge --roms FOLDER --cores FOLDER [--shots FOLDER]

As tools/app-coop-check.py otherwise; it needs Pillow too.
"""

import argparse
import io
import pathlib
import shutil
import socket
import tempfile
import threading
import time

from PIL import Image
from playwright.sync_api import sync_playwright

stream_check = __import__("stream-check")
App = __import__("app-coop-check").App
wait = stream_check.wait
FAKE = ["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"]


def tile_of(picture, rect):
    x, y, w, h = rect
    return picture.crop((round(x), round(y), round(x + w), round(y + h))).convert("RGB")


def colours(tile):
    """Whether the four colours of the app's made picture are in the tile, in their order."""
    red, green, blue, grey = (tile.getpixel((int(tile.width * at), int(tile.height * 0.55))) for at in (0.18, 0.4, 0.6, 0.82))
    far = lambda a, b: a > b + 70
    return (far(red[0], red[1]) and far(red[0], red[2]) and far(green[1], green[0]) and far(green[1], green[2])
            and far(blue[2], blue[0]) and far(blue[2], blue[1]) and max(grey) - min(grey) < 40)


def find_colours(picture):
    """The place of the app's made picture on a page, whose bar names no tiles to a guest."""
    picture = picture.convert("RGB")
    is_red = lambda p: p[0] > p[1] + 70 and p[0] > p[2] + 70
    is_green = lambda p: p[1] > p[0] + 30 and p[1] > p[2] + 30
    for y in range(picture.height - 60, picture.height // 2, -20):
        row = [picture.getpixel((x, y)) for x in range(picture.width)]
        # The green beside the red: a browser's fake camera is green too.
        start = next((x for x in range(30, len(row)) if is_green(row[x]) and is_red(row[x - 5]) and is_red(row[x - 25])), None)
        if start is None:
            continue
        quarter = next((at for at, p in enumerate(row[start:]) if not is_green(p)), 0)
        if quarter < 30:
            continue
        column, top, bottom = start + quarter // 2, y, y
        while top > 0 and is_green(picture.getpixel((column, top - 1))):
            top -= 1
        while bottom < picture.height - 1 and is_green(picture.getpixel((column, bottom + 1))):
            bottom += 1
        rect = (start - quarter, top, quarter * 4, bottom - top + 1)
        if colours(tile_of(picture, rect)):
            return rect
    return None


def greens(tile):
    """How much of the tile is the green of Chromium's fake camera."""
    pixels = list(tile.resize((40, 30)).getdata())
    return sum(g > r + 50 and g > b + 50 for r, g, b in pixels) / len(pixels)


def lit(tile):
    """Whether the ring around someone who speaks is there: its colour, down both of a tile's sides."""
    ring = lambda p: 70 < p[0] < 150 and p[1] > 190 and 130 < p[2] < 215
    w, h = tile.size
    sides = [[*range(6)], [*range(w - 6, w)]]
    # Below the badges.
    found = [any(ring(tile.getpixel((x, int(h * y)))) for x in side) for side in sides for y in (0.35, 0.45, 0.55, 0.65, 0.75)]
    return sum(found) >= 7


def lights(look, seconds=6):
    """Whether a tile lights up and goes dark again."""
    seen, end = set(), time.time() + seconds
    while time.time() < end and len(seen) < 2:
        seen.add(lit(look()))
        time.sleep(0.05)
    return len(seen) == 2


class Relay:
    """Stands between the app and the server, so that the app's connections can be lost."""

    def __init__(self, port):
        self.to, self.open = port, []
        self.door = socket.create_server(("127.0.0.1", 0))
        self.url = f"http://127.0.0.1:{self.door.getsockname()[1]}"
        threading.Thread(target=self.listen, daemon=True).start()

    def listen(self):
        while True:
            near, _ = self.door.accept()
            far = socket.create_connection(("127.0.0.1", self.to))
            self.open += [near, far]
            for a, b in ((near, far), (far, near)):
                a.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                threading.Thread(target=self.carry, args=(a, b), daemon=True).start()

    @staticmethod
    def carry(a, b):
        try:
            while data := a.recv(65536):
                b.sendall(data)
        except OSError:
            pass
        for end in (a, b):
            try:
                end.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def cut(self):
        lost, self.open = self.open, []
        for end in lost:
            try:
                end.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--app", required=True)
    args.add_argument("--roms", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--shots", help="a folder for screenshots")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    server, data, url = stream_check.start_server(args.roms, args.cores)
    relay = Relay(int(url.rsplit(":", 1)[1]))
    root = pathlib.Path(data.name, "root_key").read_text().strip()
    app_data = tempfile.TemporaryDirectory(prefix="emuforge-app-")
    pathlib.Path(app_data.name, "settings.txt").write_text(
        f"server = check|Check|{relay.url}|Admin|{root}\nactive_server = check\n")
    app = App(args.app, app_data.name, "--test-media")
    shots = pathlib.Path(args.shots or app_data.name)
    try:
        app.until("the app offers Co-op from the server", lambda: "Co-op" in app.texts(), 60)
        app.press("Co-op")
        app.until("the app plays the game from the server",
                  lambda: "ok" in app.cmd(cmd="step_frames", frames=1))
        with sync_playwright() as play:
            browser = play.chromium.launch(executable_path=args.chromium, args=stream_check.GPU + FAKE,
                                           ignore_default_args=["--use-angle=swiftshader-webgl"])
            admin = stream_check.open_page(browser, url, root)
            room = admin.evaluate("fetch('/api/rooms').then(r => r.json()).then(l => l[0].id)")
            links = admin.evaluate(f"fetch('/api/rooms/{room}').then(r => r.json()).then(r => r.links)")
            admin.context.close()
            guest = browser.new_context(viewport={"width": 1280, "height": 800},
                                        permissions=["camera", "microphone"]).new_page()
            guest.add_init_script("navigator.getGamepads = () => []")
            guest.errors = []
            guest.on("pageerror", lambda e: guest.errors.append(str(e)))
            guest.goto(f"{url}/#room={room}&invite={links['play']}")
            wait(guest, "a browser guest comes in and sees the game", "window.__emuserver.streamed()?.picture", 30)
            member = lambda host: guest.evaluate(
                f"window.__emuserver.room().members.find(m => (m.role === 'host') === {str(host).lower()})")
            host_id, guest_id = member(True)["id"], member(False)["id"]

            wait(guest, "the page asks their name", "window.__emuserver.bar().some(h => h.name === 'NameJoin')")
            guest.keyboard.press("Enter")
            wait(guest, "and shows the bar", "window.__emuserver.bar().some(h => h.name === 'SelfTile')")

            app_hits = lambda: {h["name"]: h["rect"] for h in app.cmd(cmd="bar")["ok"].get("hits", [])}
            page_hits = lambda: {h["name"]: h["rect"] for h in guest.evaluate("window.__emuserver.bar()")}
            middle = lambda r: (r[0] + r[2] / 2, r[1] + r[3] / 2)

            def app_toggle(name, over="SelfTile"):
                """Presses a button of the bar's, some of which show while their tile is pointed at."""
                if over:
                    x, y = middle(app_hits()[over])
                    app.cmd(cmd="bar_pointer", what="move", x=x, y=y)
                app.until(f"the app's bar has {name}", lambda: name in app_hits(), 5)
                x, y = middle(app_hits()[name])
                app.cmd(cmd="bar_click", x=x, y=y)

            def page_toggle(name):
                guest.mouse.move(*middle(page_hits()["SelfTile"]))
                app.until(f"the page's bar has {name}", lambda: name in page_hits(), 5)
                guest.mouse.click(*middle(page_hits()[name]))

            def app_tile(member):
                path = shots / "app.png"
                app.cmd(cmd="render_png", path=str(path), annotate=False)
                return tile_of(Image.open(path), app_hits()[f"Tile({member})"])

            def page_shot():
                return Image.open(io.BytesIO(guest.screenshot(path=str(shots / "page.png"))))

            app.until("the app's bar has a tile for each", lambda: {f"Tile({host_id})", f"Tile({guest_id})"} <= set(app_hits()))
            assert not member(True)["camera"] and not member(True)["mic"], "the app starts with both off"
            app_toggle("CamToggle")
            app.until("the app shows its own camera", lambda: colours(app_tile(host_id)), 10)
            app.until("the room knows of the app's camera", lambda: member(True)["camera"], 10)
            rect = app.until("the browser shows the app's camera", lambda: find_colours(page_shot()), 10)
            page_tile = lambda: tile_of(page_shot(), rect)
            assert not lights(page_tile, 2), "nobody speaks yet"
            app_toggle("MicToggle")
            app.until("the room knows of the app's microphone", lambda: member(True)["mic"], 10)
            assert lights(page_tile), "the browser never lit up for the app's sound"
            print("ok   the browser lights up while the app is heard")
            assert lights(lambda: app_tile(host_id)), "the app never lit up for its own sound"
            print("ok   the app lights up for its own sound")

            page_toggle("CamToggle")
            app.until("the app shows the browser's camera", lambda: greens(app_tile(guest_id)) > 0.3, 15)
            page_toggle("MicToggle")
            assert lights(lambda: app_tile(guest_id), 10), "the app never lit up for the browser's sound"
            print("ok   the app lights up while the browser is heard")

            app_toggle(f"MuteVoice({guest_id})", f"Tile({guest_id})")
            assert not lights(lambda: app_tile(guest_id), 4), "the browser is muted in the app"
            app_toggle(f"HideCam({guest_id})", f"Tile({guest_id})")
            app.until("the app hides the browser's camera", lambda: greens(app_tile(guest_id)) < 0.05, 5)
            app_toggle(f"HideCam({guest_id})", f"Tile({guest_id})")
            app.until("and shows it again", lambda: greens(app_tile(guest_id)) > 0.3, 10)
            app_toggle(f"MuteVoice({guest_id})", f"Tile({guest_id})")
            assert lights(lambda: app_tile(guest_id), 10), "the browser is heard in the app again"

            app_toggle("MediaSettings")
            app_toggle("CamPick(2)", None)
            other = lambda: colours(app_tile(host_id).transpose(Image.Transpose.FLIP_LEFT_RIGHT))
            app_toggle("SettingsClose", None)
            app.until("the app's other camera takes over while it runs", other, 10)
            app.until("and is kept", lambda: "room_camera = second colours" in
                      pathlib.Path(app_data.name, "settings.txt").read_text(), 5)
            app_toggle("MediaSettings")
            app_toggle("CamPick(1)", None)
            app_toggle("SettingsClose", None)
            app.until("and back", lambda: colours(app_tile(host_id)), 10)

            # A second browser, after the app's first key frame.
            late = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            late.add_init_script("navigator.getGamepads = () => []")
            late.goto(f"{url}/#room={room}&invite={links['play']}")
            start = time.time()
            wait(late, "someone comes in later", "window.__emuserver.room()?.members.length === 3", 30)

            wait(late, "is asked their name", "window.__emuserver.bar().some(h => h.name === 'NameJoin')")
            late.keyboard.press("Enter")

            late_sees = lambda: find_colours(Image.open(io.BytesIO(late.screenshot(path=str(shots / "late.png")))))
            app.until("and sees the app's camera", late_sees, 10)
            print(f"     {time.time() - start:.1f} s after the link was opened")
            late.context.close()

            before = member(True)["id"]
            relay.cut()
            app.until("the app comes back after its connection was lost",
                      lambda: app_hits() and member(True) and member(True)["id"] != before, 20)
            app.until("and the room knows that its camera and microphone still run",
                      lambda: app_hits() and member(True)["camera"] and member(True)["mic"], 10)
            app.until("and the browser sees it again", lambda: find_colours(page_shot()), 10)

            app_toggle("CamToggle")
            app_toggle("MicToggle")
            app.until("the app's camera and microphone go off for everyone",
                      lambda: app_hits() and not member(True)["camera"] and not member(True)["mic"], 10)
            app.until("and its picture goes", lambda: not colours(page_tile()), 10)
            assert not guest.errors, guest.errors
            print("ok   nothing failed on the page")
            browser.close()
    except BaseException:
        print(pathlib.Path(app_data.name, "stderr.log").read_text()[-3000:])
        raise
    finally:
        app.quit()
        server.terminate()
        server.wait()
        data.cleanup()
        app_data.cleanup()


if __name__ == "__main__":
    main()
