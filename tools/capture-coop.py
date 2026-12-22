#!/usr/bin/env python3
"""Takes the guide's and emuforge.org's pictures of a co-op room, in dark and light: four people play a
homebrew N64 game that the server runs. One hosts in a browser's window, two came in by the invite link in
browsers of their own, and one plays in the emuforge app on a phone. Another person's browser shows the live
rooms. The webcams are drawn (tools/faces.py): no camera and no microphone is opened.

    tools/capture-coop.py --app PATH/emuforge --native-cores FOLDER [--out docs/pictures]

As tools/capture-showcase.py --stream otherwise: it needs a GPU, and the server, the session and the page built.
FOLDER has n64emu's library, as <id>/<file> or in one folder. The system's Chromium is used, as the webcams are
H.264.
"""
import argparse
import io
import multiprocessing
import pathlib
import shutil
import sys
import tempfile
import time

from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(HERE / "tools"))
import faces  # noqa: E402
import window  # noqa: E402
from homebrew import LEFT_OUT, Server, free_port  # noqa: E402

room = __import__("media-cpu")
rooms = __import__("rooms-check")
until = room.until
SIZE = (1440, 900)
PHONE = (1864, 860)
# The GPU also on a hidden screen, and no strip that says which flags there are.
SHOWN = [*room.GPU, "--test-type"]
FAKE = ["--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream"]


def press(page, key, hold=0.12, after=0.4):
    page.keyboard.down(key)
    page.wait_for_timeout(hold * 1000)
    page.keyboard.up(key)
    page.wait_for_timeout(after * 1000)


def pointed(page, name):
    x, y, w, h = room.bar_place(page, name)
    page.mouse.click(x + w / 2, y + h / 2)
    page.wait_for_timeout(300)


def chat(page, text):
    pointed(page, "Chat")
    page.keyboard.type(text)
    page.keyboard.press("Enter")
    page.wait_for_timeout(200)
    page.keyboard.press("Escape")


def titled(host):
    """Whether the game shows its title, which is on yellow."""
    x, y, w, h = (host.evaluate("document.getElementById('game-canvas').getBoundingClientRect().toJSON()")[k]
                  for k in ("x", "y", "width", "height"))
    shot = host.screenshot(clip={"x": x + w / 2 - h / 2, "y": y + h / 2, "width": 2, "height": 2})
    red, green, blue = Image.open(io.BytesIO(shot)).convert("RGB").getpixel((0, 0))
    return min(red, green) > 150 and blue < 60


def start(host, people, app):
    """Through the menus of N64brew Game Jam 2024 to its games, with a controller for each."""
    for shown in (True, False):
        end = time.monotonic() + 30
        while titled(host) != shown:
            if time.monotonic() > end:
                raise SystemExit("the game does not come to its title" if shown else "the game does not start")
            if not shown:
                press(host, "Enter")
            host.wait_for_timeout(300)
    host.wait_for_timeout(2500)
    press(host, "z", after=2)
    for person in [host, *people]:
        press(person, "Enter")
    for buttons in (["start"], []):
        app.cmd(cmd="game_input", buttons=buttons)
        # The game runs on the server, at its own pace.
        for _ in range(6):
            app.cmd(cmd="step_frames", frames=1)
            time.sleep(0.03)
    host.wait_for_timeout(500)
    press(host, "z", hold=2, after=2)


def take(args, out, dark):
    mode = "dark" if dark else "light"
    with tempfile.TemporaryDirectory(prefix="emuserver-coop-") as tmp:
        cert, key, home = window.certificate(tmp)
        https = free_port()
        server = Server(args.homebrew, HERE / "target/release/emuserver", HERE / "web", HERE / "cores",
                        tls=(https, cert, key, f"https://{window.HOST}"),
                        left_out=[name for name in LEFT_OUT if name != "n64"],
                        EMUSERVER_NATIVE_CORES_DIR=str(pathlib.Path(args.native_cores).resolve()),
                        EMUSERVER_SESSION_BIN=str(HERE / "session/target/release/emuserver-session"))
        ends = [server.close]

        def camera(number):
            film = faces.camera(number, pathlib.Path(tmp, f"{number}.y4m"))
            return [*FAKE, f"--use-file-for-fake-video-capture={film}"]

        def save(name, png):
            Image.open(png).convert("RGB").save(out / f"{name}-{mode}.webp", quality=88, method=6)
            print(name, mode, flush=True)

        try:
            ann, kim, max_ = (rooms.person(server.url, server.key, name) for name in ("Ann", "Kim", "Max"))
            hosting = window.Window(home, SIZE, https, dark, [*SHOWN, *camera(0)], args.chromium)
            ends.append(hosting.close)
            host = hosting.page
            host.on("pageerror", lambda e: print("the host's page:", e, file=sys.stderr))
            host.on("console", lambda m: m.type == "error" and print("the host's page:", m.text, file=sys.stderr))
            hosting.open(f"#key={ann}")
            until(host, "signed in", "window.__emuserver?.connected()", 60)
            until(host, "the library is drawn", "window.__emuserver.inspect().elements.length > 8")
            host.wait_for_timeout(1500)
            # Along the library to the game. Searching for it would leave only it in the room's games menu.
            for _ in range(30):
                if host.evaluate(rooms.on_screen("Collaborative four-player")):
                    break
                press(host, "ArrowRight", hold=0.05, after=0.25)
            until(host, "Co-op is offered", "window.__emuserver.inspect().elements.some(e => e.label === 'Co-op')", 10)
            rooms.click(host, "Co-op")
            until(host, "the host's game", "window.__emuserver.streamed()?.picture", 60)
            until(host, "the bar", "window.__emuserver.bar().some(h => h.name === 'InviteFront')", 10)
            here = host.evaluate("fetch('/api/rooms').then(r => r.json()).then(l => l[0].id)")
            links = host.evaluate(f"fetch('/api/rooms/{here}').then(r => r.json()).then(r => r.links)")
            link = f"{server.url}/#room={here}&invite={links['play']}"
            play = hosting.play
            people = []
            for number, name in enumerate(["Sam", "Lou"], 1):
                browser = play.chromium.launch(executable_path=args.chromium, args=[*room.GPU, *camera(number)],
                                               ignore_default_args=["--use-angle=swiftshader-webgl"])
                ends.append(browser.close)
                page = browser.new_context(viewport={"width": 1100, "height": 700},
                                           permissions=["camera", "microphone"]).new_page()
                page.add_init_script("navigator.getGamepads = () => []")
                room.join(argparse.Namespace(page=page), link, name)
                people.append(page)
            looking = window.Window(home, SIZE, https, dark, SHOWN, args.chromium, play)
            ends.append(looking.close)
            looking.open(f"#key={kim}")
            until(looking.page, "Kim is signed in", "window.__emuserver?.connected() && window.__emuserver.inspect()", 60)
            until(looking.page, "Kim sees the light", rooms.has("LIVE"), 60)
            looking.page.wait_for_timeout(1000)
            save_window = lambda which, name: (which.picture(pathlib.Path(tmp, "shot.png")), save(name, pathlib.Path(tmp, "shot.png")))
            rooms.ask(looking.page, "LIVE")
            looking.page.wait_for_timeout(1200)
            save_window(looking, "coop-rooms")
            looking.page.goto("about:blank")

            app = rooms.App(args.app, f"style = deck\ntheme = {mode}\n" + rooms.paired(server.url, max_))
            ends.append(app.quit)
            app.cmd(cmd="resize", width=PHONE[0], height=PHONE[1], scale=2.0, touch=True, dark_mode=dark)
            app.clipboard.write_text(link)
            app.until("the app has the light", lambda: any((l or "").startswith("LIVE") for l in app.labels()), 40)
            app.press(next(l for l in app.labels() if (l or "").startswith("LIVE")))
            app.press("Join by link")
            app.until("the app is in the room", app.plays)
            until(host, "four are in, each with a controller", "window.__emuserver.room().seats.filter(Boolean).length === 4", 20)
            for page in [host, *people]:
                room.toggle(page, "CamToggle")
            until(host, "the three webcams", "window.__emuserver.media().seen.length === 3", 20)

            start(host, people, app)
            press(host, "Enter", hold=2.2, after=2)
            press(host, "ArrowDown", after=0.8)
            press(host, "z", after=1)
            # The game counts down, and everyone goes for the coins.
            host.wait_for_timeout(7500)
            ways = list(zip([host, *people], ["ArrowRight", "ArrowDown", "ArrowUp"]))
            for page, way in ways:
                page.keyboard.down(way)
            host.wait_for_timeout(700)
            for page, way in ways:
                page.keyboard.up(way)
            chat(people[0], "loser buys pizza")
            chat(people[1], "deal!")
            host.mouse.move(700, 300)
            host.wait_for_timeout(300)
            save_window(hosting, "coop")
            for _ in range(15):
                app.cmd(cmd="step_frames", frames=4)
                time.sleep(0.05)
            png = pathlib.Path(tmp, "phone.png")
            app.cmd(cmd="render_png", path=str(png), annotate=False)
            save("coop-phone", png)
            pointed(host, "Games")
            host.wait_for_timeout(1500)
            save_window(hosting, "coop-games")
        except BaseException:
            for end in ends:
                if isinstance(getattr(end, "__self__", None), window.Window):
                    end.__self__.picture(out / f"failed-{mode}.png")
                    print(end.__self__.page.evaluate("JSON.stringify([window.__emuserver.bar(), window.__emuserver.room()])")[:1500])
                    break
            raise
        finally:
            for end in reversed(ends):
                try:
                    end()
                except Exception as why:  # noqa: BLE001 - the others have to be closed too.
                    print(why, file=sys.stderr)


def main():
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("--app", required=True, help="the emuforge app's program")
    args.add_argument("--native-cores", required=True, help="a folder with n64emu's library")
    args.add_argument("--homebrew", default=str(HERE.parent / "homebrew"))
    args.add_argument("--out", default=str(HERE / "docs/pictures"))
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    both = [multiprocessing.Process(target=take, args=(args, out, dark)) for dark in (True, False)]
    for one in both:
        one.start()
    for one in both:
        one.join()
    if any(one.exitcode for one in both):
        raise SystemExit("not all pictures were taken")


if __name__ == "__main__":
    main()
