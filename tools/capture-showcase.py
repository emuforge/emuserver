#!/usr/bin/env python3
"""Takes the pictures of emuserver for emuforge.org and the guide: a whole browser window, in dark and
light, with the games of emuforge/homebrew. Run for each stable release, so that they are always of it.

    tools/capture-showcase.py --homebrew ../homebrew --cores FOLDER [--tarball FILE]

writes WebP pictures and manifest.json into --out. It needs the server and the page (tools/package.sh),
cores for browsers (<id>.wasm), and what tools/window.py names.
"""
import argparse
import json
import multiprocessing
import pathlib
import sys
import tarfile
import tempfile
import time

from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(HERE / "tools"))
import window  # noqa: E402
from homebrew import Server, free_port  # noqa: E402

SIZE = (1440, 900)
CORES = ["nesemu", "snesemu", "mdemu", "gbemu", "gbaemu", "msemu", "wsemu"]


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


def cores(s):
    s.click("Cores")
    s.wait(600)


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
    ("cores", "Emulators that stay new", "The server gets them, and an admin chooses Stable or Nightly.", cores),
]


def take(args, out, gpu, dark):
    """All scenes in one mode, with a server and a browser of their own."""
    mode = "dark" if dark else "light"
    with tempfile.TemporaryDirectory(prefix="emuserver-showcase-") as tmp:
        cert, key, home = window.certificate(tmp)
        https = free_port()
        server = Server(args.homebrew, args.server, args.web, args.cores, leave_out=("n64",),
                        tls=(https, cert, key, f"https://{window.HOST}"))
        scene = None
        try:
            server.has_cores(CORES)
            scene = Scene(server, home, https, dark, gpu)
            scene.sign_in()
            for name, _, _, do in SCENES:
                do(scene)
                png = pathlib.Path(tmp, "shot.png")
                scene.window.picture(png)
                Image.open(png).convert("RGB").save(out / f"{name}-{mode}.webp", quality=88, method=6)
                print(name, mode, flush=True)
                if name == args.only:
                    break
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
    args.add_argument("--only", help="up to this scene, for trying one out")
    args.add_argument("--software", action="store_true", help="draw on the CPU what a GPU would draw")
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
             for name, title, caption, _ in SCENES if (out / f"{name}-light.webp").exists()]
    manifest = {"generated_by": "tools/capture-showcase.py", "source": "emuforge/homebrew", "shots": shots}
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    if args.tarball:
        with tarfile.open(args.tarball, "w:gz") as tar:
            for file in sorted(out.iterdir()):
                tar.add(file, arcname=file.name)


if __name__ == "__main__":
    main()
