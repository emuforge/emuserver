#!/usr/bin/env python3
"""Takes the pictures of emuserver for emuforge.org and the guide: a whole browser window, in dark and
light, with the games of emuforge/homebrew. Run for each stable release, so that they are always of it.

    tools/capture-showcase.py --homebrew ../homebrew --cores FOLDER [--tarball FILE]

writes WebP pictures and manifest.json into --out. It needs the server and the page (tools/package.sh),
cores for browsers (<id>.wasm), and what tools/window.py names. With --stream it also takes a game streamed
from the server with its stats overlay, which needs what streaming needs (`EMUSERVER_SESSION_BIN`,
`EMUSERVER_NATIVE_CORES_DIR` with gbaemu's library, `EMUSERVER_SELKIES_WEB_DIR`) and a GPU to encode on.
"""
import argparse
import json
import multiprocessing
import os
import subprocess
import pathlib
import sys
import tarfile
import tempfile
import urllib.parse
import time

from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(HERE / "tools"))
import window  # noqa: E402
from homebrew import Server, free_port  # noqa: E402

SIZE = (1440, 900)
PHONE = (860, 1864)
CORES = ["nesemu", "snesemu", "mdemu", "gbemu", "gbaemu", "msemu"]


def played(server):
    """Saves of a game from a few devices, as a household has them."""
    game = next(g for g in server.ask("/api/games") if "nova" in g["file"].lower())["id"]
    day, now = 86_400, int(time.time())
    for number, (device, ago) in enumerate(
            [("Living room", 9 * day), ("Steam Deck", 3 * day), ("Pixel", day), ("Desktop", 4000)]):
        about = {"kind": "battery", "slot": 1, "note": "", "device": device, "core": "nesemu", "build": "0.1.1",
                 "session": f"shown-{number}", "at": now - ago, "use_it": "true"}
        server.bring(f"/api/games/{game}/saves?" + urllib.parse.urlencode(about), bytes([number]) * 8192)


class Scene:
    """The page in a window, and what a person does there."""

    def __init__(self, server, home, https, dark, gpu):
        self.server = server
        self.window = window.Window(home, SIZE, https, dark, gpu)
        self.page = self.window.page
        # The folder of the container, and not the one that this made.
        self.page.route("**/api/server/info", self.as_installed)

    def as_installed(self, route):
        said = self.server.ask("/api/server/info", raw=True).decode()
        route.fulfill(body=said.replace(str(self.server.roms), "/roms"), content_type="application/json")

    def sign_in(self):
        self.window.open(f"#key={self.server.key}")
        self.page.wait_for_function("window.__emuserver?.connected()", timeout=60_000)
        self.wait(2500)

    def wait(self, ms):
        self.page.wait_for_timeout(ms)

    def see(self):
        return self.page.evaluate("window.__emuserver.inspect()")

    def click(self, name, last=False):
        seen = self.see()
        found = [e for e in seen["elements"] if (e.get("label") or "").lower() == name.lower()]
        found = found or [e for e in seen["elements"] if name.lower() in (e.get("label") or "").lower()]
        found = found or [t for t in seen["texts"] if name.lower() in t["text"].lower()]
        if not found:
            raise SystemExit(f"there is no {name!r}: {[e.get('label') for e in seen['elements']]}")
        x, y, w, h = found[-1 if last else 0]["rect"]
        self.page.mouse.click(x + w / 2, y + h / 2)
        self.wait(500)

    def key(self, name, ms=350):
        self.page.keyboard.press(name)
        self.wait(ms)

    def play(self, title, seconds):
        self.key("/")
        self.page.keyboard.type(title)
        self.wait(700)
        self.key("Enter")
        end = time.time() + 60
        while not self.page.evaluate("window.__emuserver.playing()?.core || null"):
            if time.time() > end:
                raise SystemExit(f"{title} does not start")
            self.wait(200)
        self.wait(int(seconds * 1000))

    def leave(self):
        """Back to the library, as with the browser's own button."""
        for _ in range(4):
            if not self.page.evaluate("window.__emuserver.playing()"):
                break
            self.page.go_back()
            self.wait(700)
        self.wait(1500)

    def theme(self, style):
        """Another of the app's themes, as the person's settings have it."""
        settings = self.server.ask("/api/settings")["text"]
        lines = [line for line in settings.splitlines() if not line.startswith("style =")]
        self.server.ask("/api/settings", {"text": "\n".join([*lines, f"style = {style}", ""])}, "PUT")
        self.page.reload()
        self.page.wait_for_function("window.__emuserver?.connected()", timeout=60_000)
        self.wait(3000)


def library(s):
    s.click("ANNALOG")
    s.key("ArrowRight", 1600)


def playing(s):
    s.play("gothicvania", 9)


def menu(s):
    s.key("F1", 900)
    s.key("ArrowDown", 500)


def streaming(s):
    """Apotris streamed from the server, its stats overlay detailed (F3 twice), from a fresh library."""
    s.leave()
    s.page.reload()
    s.page.wait_for_function("window.__emuserver?.connected()", timeout=60_000)
    s.wait(3000)
    s.click("GBA")
    s.wait(1500)
    s.click("apotris")
    s.wait(1500)
    s.click("Stream")
    s.wait(15000)
    s.key("F3", 800)
    s.key("F3", 4000)


def states(s):
    s.click("Save States")
    s.key("Enter", 1500)


def controls(s):
    s.key("Escape")
    s.key("F1", 900)
    s.click("Controls")


def themes(s):
    s.leave()
    s.theme("forge01")


def server(s):
    s.theme("deck")
    s.server.ask("/api/server/profiles", {"name": "Sam"})
    sam = [p for p in s.server.ask("/api/server/info")["profiles"] if p["name"] == "Sam"][0]
    s.server.ask("/api/server/keys", {"name": "Living room TV", "profile_id": sam["id"]})
    s.click("Settings")
    s.click("Server")
    s.wait(1200)


def pairing(s):
    s.click("+ Create Key")
    s.page.keyboard.type("Sam's phone")
    s.key("Enter", 500)
    # It does not end by itself.
    s.key("Enter", 1200)
    s.click("Enlarge QR")
    s.wait(900)


def saves(s):
    s.key("Escape", 500)
    s.click("Saves")
    s.wait(1200)
    s.click("Nova the Squirrel")
    s.wait(1200)


def console(s):
    s.click("Core Settings")
    s.wait(900)
    s.click("Super Nintendo")
    s.wait(700)
    s.click("Edit")
    s.wait(900)


def cores(s):
    s.click("Cores")
    s.wait(600)


def phone(app, server, tmp, dark, to):
    """The app as a phone shows it, paired with the same server by a key of its own."""
    data = pathlib.Path(tmp, "phone")
    data.mkdir()
    key = server.ask("/api/server/keys", {"name": "Phone", "profile_id": "admin"})["key"]
    settings = ["view = tiles", "style = deck", "ambient_hero = on", "online = off", "mobile_mode = on",
                f"server = home|Home|{server.url}|Admin|{key}", "active_server = home"]
    (data / "settings.txt").write_text("\n".join(settings) + "\n", encoding="utf-8")
    env = dict(os.environ, XDG_DATA_HOME=str(data / "cores"), EMUFORGE_SOFTWARE_UI="1")
    agent = subprocess.Popen([app, "--cpu", "--data-dir", str(data), "--agent"], env=env, text=True, bufsize=1,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)

    def tell(**what):
        agent.stdin.write(json.dumps(what) + "\n")
        agent.stdin.flush()
        said = json.loads(agent.stdout.readline())
        if "error" in said:
            raise SystemExit(f"the app: {said['error']}")
        return said["ok"]

    try:
        agent.stdout.readline()
        tell(cmd="resize", width=PHONE[0], height=PHONE[1], scale=2.0, touch=True, dark_mode=dark)
        png = pathlib.Path(tmp, "phone.png")
        # The list and its pictures come, and what the app said of it goes.
        for _ in range(20):
            tell(cmd="render_png", path=str(png), annotate=False)
            tell(cmd="tick")
            time.sleep(0.35)
        seen = {e["label"].lower() for e in tell(cmd="snapshot", grid=False, include_text=True)["elements"]}
        if not {g["title"].lower() for g in server.games} & seen:
            raise SystemExit("the app does not show the server's games")
        Image.open(png).convert("RGB").save(to, quality=88, method=6)
    finally:
        agent.kill()
        agent.wait()


# Each goes on from where the one before it is.
SCENES = [
    ("library", "Your library in any browser",
     "The same screens as the app, drawn by the same code on your GPU.", library),
    ("playing", "Playing in the page", "The emulator runs in your browser, and is the one that the app has.",
     playing),
    ("menu", "The menu over a game", "Volume, savestates, controls and every setting, kept for each game.", menu),
    ("states", "Savestates with pictures", "They are on the server, so each of your devices has them.", states),
    ("controls", "Gamepads and keys", "Every button can be changed, for one game or for a whole console.", controls),
    ("themes", "The app's themes", "The same four, in dark and light.", themes),
    ("server", "People and devices", "A profile for each person, and a key for each device.", server),
    ("pairing", "A key for a phone",
     "Scan it with the app, or open it in a browser. The server shows it once, and ends it when you say so.", pairing),
    ("saves", "Every save, from every device", "Each with its date. An older one is taken into use again here.", saves),
    ("console", "Settings for a console", "The emulator's own settings, with profiles that games share.", console),
    ("cores", "Emulators that stay new", "The server gets them, and an admin chooses Stable or Nightly.", cores),
]


STREAMING = ("streaming", "Streamed from the server",
             "Selkies sends the picture, encoded on the server's GPU without a copy, at your screen's size.",
             streaming)


def take(args, out, gpu, dark):
    """All scenes in one mode, with a server and a browser of their own."""
    mode = "dark" if dark else "light"
    with tempfile.TemporaryDirectory(prefix="emuserver-showcase-") as tmp:
        cert, key, home = window.certificate(tmp)
        https = free_port()
        server = Server(args.homebrew, args.server, args.web, args.cores,
                        tls=(https, cert, key, f"https://{window.HOST}"))
        scene = None
        try:
            server.has_cores(CORES)
            played(server)
            scene = Scene(server, home, https, dark, gpu)
            scene.sign_in()
            for name, _, _, do in [*SCENES, *([STREAMING] if args.stream else [])]:
                do(scene)
                png = pathlib.Path(tmp, "shot.png")
                scene.window.picture(png)
                Image.open(png).convert("RGB").save(out / f"{name}-{mode}.webp", quality=88, method=6)
                print(name, mode, flush=True)
                if name == args.only:
                    break
            if args.app and not args.only:
                phone(args.app, server, tmp, dark, out / f"phone-{mode}.webp")
                print("phone", mode, flush=True)
        finally:
            if scene:
                scene.window.close()
            server.close()


def main():
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("--homebrew", default=str(HERE.parent / "homebrew"))
    args.add_argument("--server", default=str(HERE / "target/release/emuserver"))
    args.add_argument("--web", default=str(HERE / "web"))
    args.add_argument("--cores", default=str(HERE / "cores"))
    args.add_argument("--out", default=str(HERE / "showcase"))
    args.add_argument("--tarball")
    args.add_argument("--app", help="the emuforge app's program, for a picture of it with this server")
    args.add_argument("--only", help="up to this scene, for trying one out")
    args.add_argument("--software", action="store_true", help="draw on the CPU what a GPU would draw")
    args.add_argument("--stream", action="store_true", help="also a game streamed from the server")
    args = args.parse_args()
    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    for old in out.glob("*.webp"):
        old.unlink()
    gpu = ["--use-angle=swiftshader", "--enable-unsafe-swiftshader", "--ignore-gpu-blocklist"] if args.software else []
    both = [multiprocessing.Process(target=take, args=(args, out, gpu, dark)) for dark in (True, False)]
    for mode in both:
        mode.start()
    for mode in both:
        mode.join()
    if any(mode.exitcode for mode in both):
        raise SystemExit("not all pictures were taken")
    shots = [{"id": name, "title": title, "caption": caption, "kind": "desktop", "dark": f"{name}-dark.webp",
              "light": f"{name}-light.webp", "width": SIZE[0], "height": SIZE[1]}
             for name, title, caption, _ in [*SCENES, STREAMING] if (out / f"{name}-light.webp").exists()]
    if (out / "phone-light.webp").exists():
        shots.append({"id": "phone", "title": "The app, with the same server",
                      "caption": "The same library and the same saves, with native emulators.", "kind": "mobile",
                      "dark": "phone-dark.webp", "light": "phone-light.webp", "width": PHONE[0], "height": PHONE[1]})
    manifest = {"generated_by": "tools/capture-showcase.py", "source": "emuforge/homebrew", "shots": shots}
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    if args.tarball:
        with tarfile.open(args.tarball, "w:gz") as tar:
            for file in sorted(out.iterdir()):
                tar.add(file, arcname=file.name)


if __name__ == "__main__":
    main()
