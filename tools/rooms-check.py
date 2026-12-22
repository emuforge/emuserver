#!/usr/bin/env python3
"""Finds live co-op rooms and gets into them, with the native app and with browsers, each a person of
their own on one server:

- a browser hosts, and the app sees the red light, asks to play, is denied, may not ask again at once,
  and comes in by the host's link; another browser asks, stops waiting, asks to watch, and is let in;
- the app hosts, hears someone at the door while its menu is open, lets them in, and ends the room;
- the app hosts alone and is stopped, as a phone stops one behind a call: its game waits, and it comes back by itself;
  it is killed, and started again it goes back with Return;
- an app that is paired with nobody comes in by a link, on a certificate that it asks about.

    tools/rooms-check.py --app PATH/emuforge --roms FOLDER --cores FOLDER [--shots FOLDER]

With --themes it only takes pictures of the light and the rooms' screen in each theme and layout. As
tools/app-coop-check.py otherwise. The app has a clipboard of its own here, a file.
"""

import argparse
import contextlib
import json
import os
import pathlib
import shutil
import signal
import subprocess
import tempfile
import time
import urllib.request

from playwright.sync_api import sync_playwright

stream_check = __import__("stream-check")
app_coop = __import__("app-coop-check")
wait, click = stream_check.wait, stream_check.click
STYLES = ["deck", "kart", "folio", "forge01"]
LAYOUTS = ["showcase", "tiles", "list", "compact"]


def person(url, root, name):
    """A profile on the server, and a key of its device."""
    def post(path, body):
        ask = urllib.request.Request(url + path, json.dumps(body).encode(), {
            "Authorization": f"Bearer {root}", "Content-Type": "application/json"})
        return json.load(urllib.request.urlopen(ask))
    made = post("/api/server/profiles", {"name": name})
    return post("/api/server/keys", {"name": "check", "profile_id": made["id"]})["key"]


def get(url, path, key):
    ask = urllib.request.Request(url + path, headers={"Authorization": f"Bearer {key}"})
    return json.load(urllib.request.urlopen(ask))


class App(app_coop.App):
    """The app with a data folder and a clipboard of its own."""

    def __init__(self, exe, settings):
        self.folder = tempfile.TemporaryDirectory(prefix="emuforge-app-")
        pathlib.Path(self.folder.name, "settings.txt").write_text(settings)
        self.clipboard = pathlib.Path(self.folder.name, "clipboard")
        bin = pathlib.Path(self.folder.name, "bin")
        bin.mkdir()
        for name in ["xclip", "wl-copy", "wl-paste", "xsel"]:
            tool = bin / name
            tool.write_text(f'#!/bin/sh\ncase "$*" in *-o*|"") cat "{self.clipboard}";; *) cat > "{self.clipboard}";; esac\n')
            tool.chmod(0o755)
        before = dict(os.environ)
        os.environ["PATH"] = f"{bin}:{before['PATH']}"
        for name in ["WAYLAND_DISPLAY", "DISPLAY"]:
            os.environ.pop(name, None)
        try:
            super().__init__(exe, self.folder.name)
        finally:
            os.environ.clear()
            os.environ.update(before)

    def labels(self):
        self.cmd(cmd="settle")
        return [e.get("label") for e in self.cmd(cmd="snapshot")["ok"]["elements"]]

    def says(self, words):
        return lambda: any(words in (t or "") for t in self.texts())

    def bar(self):
        return self.cmd(cmd="bar")["ok"]

    def bar_click(self, name):
        x, y, w, h = next(h["rect"] for h in self.bar()["hits"] if h["name"] == name)
        self.cmd(cmd="bar_click", x=x + w / 2, y=y + h / 2)

    def plays(self):
        return "ok" in self.cmd(cmd="step_frames", frames=1)

    def shot(self, folder, name):
        if folder:
            self.cmd(cmd="render_png", path=str(pathlib.Path(folder, name).absolute()), annotate=False)

    def quit(self):
        self.process.send_signal(signal.SIGCONT)
        # It is closed as a window is: it has the time to say goodbye.
        with contextlib.suppress(Exception):
            self.cmd(cmd="quit")
            self.process.wait(5)
        super().quit()
        self.process.wait()
        try:
            self.process.stdin.close()
        except OSError:
            pass  # It is gone.
        self.folder.cleanup()


def later(what, check, seconds=40):
    """Waits for what is so without the app, which is stopped or gone."""
    end = time.time() + seconds
    while not check():
        assert time.time() < end, f"it did not happen: {what}"
        time.sleep(0.2)
    print("ok  ", what)


def paired(url, key):
    return f"server = check|Home|{url}|Bob|{key}\nactive_server = check\n"


def bar_has(name):
    return f"window.__emuserver.bar().some(h => h.name === {json.dumps(name)})"


def bar_click(page, name):
    wait(page, f"the bar has {name}", bar_has(name))
    x, y, w, h = page.evaluate(f"window.__emuserver.bar().find(h => h.name === {json.dumps(name)}).rect")
    page.mouse.click(x + w / 2, y + h / 2)
    page.wait_for_timeout(250)


def on_screen(words):
    return f"window.__emuserver.inspect().texts.some(t => t.text.includes({json.dumps(words)}))"


def has(label):
    return f"window.__emuserver.inspect().elements.some(e => (e.label || '').startsWith({json.dumps(label)}))"


def ask(page, label):
    """Presses the place of the home screen or the rooms' screen whose name starts so."""
    wait(page, f"the page has {label!r}", has(label))
    x, y, w, h = page.evaluate("window.__emuserver.inspect().elements"
                               f".find(e => (e.label || '').startsWith({json.dumps(label)})).rect")
    page.mouse.click(x + w / 2, y + h / 2)
    page.wait_for_timeout(200)


PLAY, WATCH, DENY = "Admit(0, Some(Player))", "Admit(0, Some(Viewer))", "Admit(0, None)"
PICTURE = "window.__emuserver.streamed()?.picture"


def seated(name, seat=1):
    """Whether someone is in a page's room as a player, with this controller."""
    return (f"(r => {{ const m = r?.members.find(m => m.name === {json.dumps(name)});"
            f" return m?.role === 'player' && r.seats[{seat}] === m.id; }})(window.__emuserver.room())")


def story(args, play, url, https, root):
    ann, bob, cat = (person(url, root, name) for name in ["Ann", "Bob", "Cat"])
    browser = play.chromium.launch(executable_path=args.chromium, args=stream_check.GPU,
                                   ignore_default_args=["--use-angle=swiftshader-webgl"])
    shot = lambda page, name: args.shots and page.screenshot(path=str(pathlib.Path(args.shots, name)))
    host = stream_check.open_page(browser, url, ann)
    # Counts the chimes: two notes each.
    host.evaluate("""() => { window.rung = 0; const make = AudioContext.prototype.createOscillator;
        AudioContext.prototype.createOscillator = function () { window.rung++; return make.call(this); }; }""")
    wait(host, "the games are identified",
         "fetch('/api/games').then(r => r.json()).then(g => g.length > 1 && g.every(x => x.game || x.failed))", 90)
    other = stream_check.open_page(browser, url, cat)
    app = App(args.app, paired(url, bob))
    try:
        app.until("the app has the server's games", lambda: "Co-op" in app.texts(), 60)
        assert not any((l or "").startswith("LIVE") for l in app.labels()), "no light while nobody plays"
        assert not other.evaluate(has("LIVE"))
        wait(host, "the library offers Co-op", has("Co-op"))
        click(host, "Co-op")
        wait(host, "a browser hosts", PICTURE, 40)

        app.until("the light is on in the app", lambda: "LIVE 1" in app.labels())
        wait(other, "and in another page", has("LIVE 1"))
        wait(host, "the host's own page has no light over the game", "!" + has("LIVE"))
        app.shot(args.shots, "app-light.png")
        app.press("LIVE 1")
        play_it = app.until("the room is offered", lambda: next((l for l in app.labels() if (l or "").startswith("Ask to play")), None))
        app.shot(args.shots, "app-rooms.png")
        app.press(play_it)
        app.until("the app waits for the host", app.says("Waiting for Ann to let you in"))
        app.shot(args.shots, "app-waits.png")
        wait(host, "the host has a card", bar_has(PLAY))
        shot(host, "host-nag.png")
        bar_click(host, DENY)
        app.until("the app says that the host said no", app.says("The host said no this time"))
        app.shot(args.shots, "app-denied.png")
        app.press("OK")
        app.press(play_it)
        app.until("and may not ask again at once", app.says("You can ask again"))
        app.press("OK")

        ask(other, "LIVE")
        shot(other, "page-rooms.png")
        ask(other, "Ask to play")
        wait(host, "another page asks", bar_has(PLAY))
        wait(other, "and waits", on_screen("Waiting for Ann"))
        shot(other, "page-waits.png")
        ask(other, "Cancel")
        wait(host, "it stops waiting: the card goes", "!" + bar_has(PLAY))
        host.keyboard.press("Escape")
        wait(host, "the host opens the menu", on_screen("Resume"))
        rung = host.evaluate("window.rung")
        ask(other, "Ask to watch")
        wait(host, "the open menu says who asks", on_screen("Cat asks to watch"))
        shot(host, "host-menu-nag.png")
        wait(host, "and the chime comes, and comes again", f"window.rung >= {rung} + 4", 30)
        host.keyboard.press("Escape")
        wait(host, "it asks to watch", bar_has(WATCH))
        bar_click(host, WATCH)
        wait(other, "it watches", PICTURE, 30)
        assert other.evaluate("window.__emuserver.room().seats.filter(Boolean).length") == 1, "a viewer has no seat"

        room = host.evaluate("window.__emuserver.room().id")
        # Who was let in to watch does not become a player by asking for it: the host is asked again.
        first = other.evaluate("""room => new Promise((said, failed) => {
            window.more = new WebSocket(`${location.origin.replace("http", "ws")}/api/rooms/${room}/ws?wants=player`);
            window.more.onmessage = (e) => said(JSON.parse(e.data).type);
            window.more.onerror = () => failed(new Error("no socket"));
        })""", room)
        assert first == "waiting", first
        wait(host, "a viewer who would play has to ask", bar_has(PLAY))
        assert not host.evaluate(seated("Cat"))
        other.evaluate("window.more.close()")
        wait(host, "and is still a viewer", "!" + bar_has(PLAY))
        links = host.evaluate(f"fetch('/api/rooms/{room}').then(r => r.json()).then(r => r.links)")
        app.clipboard.write_text(f"{url}/#room={room}&invite={links['play']}")
        app.press("Join by link")
        app.until("the app comes in by the host's link", app.plays)
        wait(host, "with a controller", "window.__emuserver.room().seats.filter(Boolean).length === 2")
        assert host.evaluate("window.__emuserver.room().members.some(m => m.name === 'Bob')"), "as its profile"
        for _ in range(20):
            app.cmd(cmd="step_frames", frames=6)
            time.sleep(0.1)
        app.shot(args.shots, "app-plays.png")

        # The app's connection goes: it comes back from the list, without asking.
        app.process.kill()
        wait(host, "the app is gone", "window.__emuserver.room().seats.filter(Boolean).length === 1")
        app = App(args.app, paired(url, bob))
        app.until("the light is on", lambda: "LIVE 1" in app.labels(), 60)
        app.press("LIVE 1")
        back = app.until("the app may return", lambda: next((l for l in app.labels() if (l or "").startswith("Return")), None))
        app.shot(args.shots, "app-returns.png")
        app.press(back)
        app.until("and is back", app.plays)
        wait(host, "with the same controller", seated("Bob"))
        assert not host.evaluate(bar_has(PLAY))
        app.quit()

        # A guest: an app that is paired with nobody.
        app = App(args.app, "")
        app.clipboard.write_text(f"{https}/#room={room}&invite={links['play']}")
        app.cmd(cmd="pad_press", button="start")
        app.press("Live Rooms")
        app.shot(args.shots, "app-no-server.png")
        app.press("Join by link")
        app.until("an app without a server asks about the certificate", lambda: "Trust it and come in" in app.labels())
        app.shot(args.shots, "app-certificate.png")
        app.press("Trust it and come in")
        app.until("and comes in as a guest", app.plays)
        wait(host, "whom the host sees", "window.__emuserver.room().members.length === 3")
        app.quit()

        wait(host, "the guest is gone", "window.__emuserver.room().members.length === 2")
        host.evaluate(f"fetch('/api/rooms/{room}', {{ method: 'DELETE' }})")
        wait(other, "the host ends the room: the page is home again", "!window.__emuserver.room()")
        shot(other, "page-ended.png")
        wait(other, "and no light is left", "!" + has("LIVE"))

        # The app hosts.
        app = App(args.app, paired(url, bob))
        app.until("the app has its games again", lambda: "Co-op" in app.texts(), 60)
        app.press("Co-op")
        app.until("the app hosts", app.plays, 40)
        ask(other, "LIVE 1")
        app.cmd(cmd="open_game_menu")
        ask(other, "Ask to play")
        wait(other, "the page waits for the app", on_screen("Waiting for Bob"))
        app.until("the app's open menu says who asks", app.says("Cat asks to play"))
        app.shot(args.shots, "app-menu-nag.png")
        app.cmd(cmd="close_game_menu")
        app.until("the app's bar has the card", lambda: any(h["name"] == PLAY for h in app.bar()["hits"]))
        app.shot(args.shots, "app-nag.png")
        app.bar_click(PLAY)
        wait(other, "the app's host lets the page in", PICTURE, 30)
        assert other.evaluate(seated("Cat"))
        other.reload()
        other.wait_for_function("window.__emuserver?.inspect()")
        ask(other, "LIVE 1")
        ask(other, "Return")
        wait(other, "a page that was loaded again returns", PICTURE, 30)
        wait(other, "with its controller", seated("Cat"))
        app.quit()
        # The app is gone, and its room with it, when it did not come back in time.
        wait(other, "the room ends with its host", "!window.__emuserver.room()", 90)
        shot(other, "page-host-gone.png")

        # The app hosts alone, and a phone stops it while another app is in front.
        app = App(args.app, paired(url, bob))
        app.until("the app has its games once more", lambda: "Co-op" in app.texts(), 60)
        app.press("Co-op")
        app.until("the app hosts alone", app.plays, 40)
        rooms = lambda: get(url, "/api/rooms", bob)
        before, stream = rooms()[0], get(url, "/api/streams", bob)[0]["id"]
        app.process.send_signal(signal.SIGSTOP)
        later("its game is paused", lambda: rooms()[0]["paused"])
        assert get(url, "/api/rooms", cat) == [], "nobody else sees it"
        wait(other, "and its light is off for others", "!" + has("LIVE"))
        app.process.send_signal(signal.SIGCONT)
        app.until("the app is back by itself", lambda: not rooms()[0]["paused"], 40)
        app.until("and plays", app.plays, 40)
        wait(other, "and the light is on again", has("LIVE 1"))
        # The phone ends the app.
        app.process.kill()
        later("its game is paused again", lambda: rooms()[0]["paused"])
        app = App(args.app, paired(url, bob))
        app.until("the app, started again, has the light", lambda: "LIVE 1" in app.labels(), 60)
        app.press("LIVE 1")
        app.until("and its room to return to", lambda: any((l or "").startswith("Return") for l in app.labels()))
        app.shot(args.shots, "app-own-room-paused.png")
        app.press(next(l for l in app.labels() if (l or "").startswith("Return")))
        app.until("it is back in it", app.plays, 40)
        now = rooms()[0]
        assert now["id"] == before["id"] and not now["paused"], now
        assert [s["id"] for s in get(url, "/api/streams", bob)] == [stream], "it is the same game"
        app.quit()
        later("and ends when its host leaves", lambda: rooms() == [], 10)
        failed = [e for e in host.errors + other.errors if "404" not in e]
        assert not failed, failed
        print("ok   nothing failed on the pages")
    finally:
        try:
            app.quit()
        except OSError:
            pass
        browser.close()


def themes(args, play, url, root):
    """The light and the screen, in each theme and layout, at three sizes."""
    ann, bob = (person(url, root, name) for name in ["Ann", "Bob"])
    browser = play.chromium.launch(executable_path=args.chromium, args=stream_check.GPU,
                                   ignore_default_args=["--use-angle=swiftshader-webgl"])
    hosts = []
    for name, key in [("Ann", ann), ("Root", root)]:
        host = stream_check.open_page(browser, url, key)
        wait(host, "the games are identified",
             "fetch('/api/games').then(r => r.json()).then(g => g.length > 1 && g.every(x => x.game || x.failed))", 90)
        if name == "Root":
            host.keyboard.press("ArrowRight")
            host.wait_for_timeout(300)
        click(host, "Co-op")
        wait(host, f"{name} hosts", PICTURE, 40)
        hosts.append(host)
    for style in STYLES:
        for layout in LAYOUTS:
            for scheme in ["dark", "light"] if layout == "showcase" else ["dark"]:
                app = App(args.app, f"view = {layout}\nstyle = {style}\ntheme = {scheme}\n" + paired(url, bob))
                try:
                    app.until(f"{style} {layout} {scheme} has the light", lambda: "LIVE 2" in app.labels(), 60)
                    for preset in ["desktop-1080p", "mobile-portrait", "mobile-landscape"]:
                        app.cmd(cmd="resize", preset=preset)
                        app.cmd(cmd="resize", dark_mode=scheme == "dark")
                        app.cmd(cmd="settle")
                        name = f"{style}-{layout}-{scheme}-{preset}"
                        app.shot(args.shots, f"light-{name}.png")
                        if layout == "showcase":
                            app.press("LIVE 2")
                            app.cmd(cmd="settle")
                            app.shot(args.shots, f"rooms-{name}.png")
                            app.press("Close")
                finally:
                    app.quit()
    browser.close()


def killed(server, url, root):
    """A server that is killed leaves no game behind."""
    game = get(url, "/api/games", root)[0]["id"]
    ask = urllib.request.Request(f"{url}/api/rooms", json.dumps({"game_id": game}).encode(),
                                 {"Authorization": f"Bearer {root}", "Content-Type": "application/json"})
    urllib.request.urlopen(ask)
    children = lambda: [int(pid) for task in pathlib.Path(f"/proc/{server.pid}/task").iterdir()
                        for pid in (task / "children").read_text().split()]
    games = children()
    assert games, "its game runs"
    server.kill()
    server.wait()
    runs = lambda pid: pathlib.Path(f"/proc/{pid}").exists()
    later("a server that is killed leaves no game behind", lambda: not any(map(runs, games)), 10)


def main():
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("--app", required=True)
    args.add_argument("--roms", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--shots", help="a folder for screenshots")
    args.add_argument("--themes", action="store_true", help="only pictures of each theme")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    with tempfile.TemporaryDirectory(prefix="emuserver-cert-") as cert:
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=check",
                        "-addext", "subjectAltName=IP:127.0.0.1", "-keyout", f"{cert}/key", "-out", f"{cert}/cert"],
                       check=True, stderr=subprocess.DEVNULL)
        port = stream_check.free_port()
        server, data, url = stream_check.start_server(
            args.roms, args.cores, EMUSERVER_HTTPS_BIND=f"127.0.0.1:{port}", EMUSERVER_CERT=f"{cert}/cert",
            EMUSERVER_KEY=f"{cert}/key", EMUSERVER_ROOM_TIMES="120,60,600,15,2,10,60")
        try:
            root = pathlib.Path(data.name, "root_key").read_text().strip()
            with sync_playwright() as play:
                if args.themes:
                    themes(args, play, url, root)
                else:
                    story(args, play, url, f"https://127.0.0.1:{port}", root)
                    killed(server, url, root)
        finally:
            server.terminate()
            server.wait()
            data.cleanup()


if __name__ == "__main__":
    main()
