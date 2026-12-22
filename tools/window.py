"""A real browser window on a hidden screen, for pictures of all of it: its tabs, its address and the
page. Needs Xvfb, certutil (libnss3-tools), openssl, ImageMagick's `import` and Playwright's Chromium."""
import os
import pathlib
import shutil
import subprocess
import tempfile
import time

from playwright.sync_api import sync_playwright

HOST = "emuserver.home"


def chromium():
    """The browser: Playwright's own, or the system's."""
    own = sorted(pathlib.Path.home().glob(".cache/ms-playwright/chromium-*/chrome-linux*/chrome"))
    found = str(own[-1]) if own else shutil.which("chromium") or shutil.which("google-chrome")
    if not found:
        raise SystemExit("there is no Chromium: playwright install chromium")
    return found


def certificate(folder):
    """One for `emuserver.home`, and the browser's home where it is trusted."""
    folder = pathlib.Path(folder)
    run = lambda *a: subprocess.run(a, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    cert, key, home = folder / "cert.pem", folder / "cert.key", folder / "home"
    run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "30", "-subj", f"/CN={HOST}",
        "-addext", f"subjectAltName=DNS:{HOST}", "-keyout", str(key), "-out", str(cert))
    store = home / ".pki/nssdb"
    store.mkdir(parents=True)
    run("certutil", "-N", "--empty-password", "-d", f"sql:{store}")
    run("certutil", "-A", "-d", f"sql:{store}", "-t", "C,,", "-n", HOST, "-i", str(cert))
    return cert, key, home


class Window:
    """The browser's window, `size` large, at the server that listens for https on `port`."""

    def __init__(self, home, size, port, dark=True, gpu=(), browser=None, play=None):
        self.size = size
        read, write = os.pipe()
        self.screen = subprocess.Popen(
            ["Xvfb", "-displayfd", str(write), "-screen", "0", f"{size[0]}x{size[1]}x24"],
            pass_fds=[write], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        os.close(write)
        with os.fdopen(read) as number:
            self.display = ":" + number.readline().strip()
        self.profile = tempfile.TemporaryDirectory(prefix="emuserver-window-")
        # Only the hidden screen, also where somebody's own desktop is there.
        env = {k: v for k, v in os.environ.items() if not k.startswith(("WAYLAND", "XDG_", "DBUS_"))}
        # Two windows share one Playwright: the first one's `play`.
        self.own = None if play else sync_playwright().start()
        self.play = play or self.own
        self.context = self.play.chromium.launch_persistent_context(
            self.profile.name, executable_path=browser or chromium(), headless=False, no_viewport=True,
            color_scheme="dark" if dark else "light",
            ignore_default_args=["--enable-automation", "--no-sandbox"],
            env=env | {"DISPLAY": self.display, "HOME": str(home)},
            args=[f"--window-size={size[0] + 4},{size[1] + 4}", "--window-position=0,0",
                  f"--host-resolver-rules=MAP {HOST} 127.0.0.1:{port}", "--disable-infobars", "--ozone-platform=x11",
                  "--autoplay-policy=no-user-gesture-required", "--mute-audio", "--password-store=basic",
                  *(["--force-dark-mode"] if dark else []), *gpu])
        self.page = self.context.pages[0]
        self.page.add_init_script("navigator.getGamepads = () => []")

    def open(self, path):
        self.page.goto(f"https://{HOST}/{path}")

    def picture(self, to):
        self.page.wait_for_timeout(150)
        subprocess.run(["import", "-display", self.display, "-window", "root", str(to)], check=True)

    def close(self):
        self.context.close()
        if self.own:
            self.own.stop()
        self.screen.terminate()
        self.screen.wait()
        self.profile.cleanup()
