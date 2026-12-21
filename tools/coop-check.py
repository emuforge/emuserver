#!/usr/bin/env python3
"""Plays a room in two browsers on this machine's GPU: the host starts Co-op, a guest with no profile on
the server comes in by the link to play from the host's menu, both see the game, and the host changes the
game from the menu while the guest stays in their seat.

    tools/coop-check.py --roms FOLDER --cores FOLDER [--shots FOLDER]

As tools/stream-check.py; the folder of games needs two games of a system whose native core is there.
"""

import argparse
import pathlib
import shutil

from playwright.sync_api import sync_playwright

stream_check = __import__("stream-check")
wait, click = stream_check.wait, stream_check.click


def texts(page):
    return [t["text"] for t in page.evaluate("window.__emuserver.inspect()")["texts"]]


def bar_click(page, name):
    """Clicks the place of the co-op bar that is called `name`."""
    found = [h for h in page.evaluate("window.__emuserver.bar()") if h["name"] == name]
    assert found, f"the bar has no {name!r}: {[h['name'] for h in page.evaluate('window.__emuserver.bar()')]}"
    x, y, w, h = found[0]["rect"]
    page.mouse.click(x + w / 2, y + h / 2)
    page.wait_for_timeout(250)


def bar_has(name):
    return f"window.__emuserver.bar().some(h => h.name === {name!r})"


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--roms", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--shots", help="a folder for screenshots of both pages")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    server, data, url = stream_check.start_server(args.roms, args.cores)
    shot = lambda page, name: args.shots and page.screenshot(path=str(pathlib.Path(args.shots, name)))
    try:
        with sync_playwright() as play:
            browser = play.chromium.launch(executable_path=args.chromium, args=stream_check.GPU,
                                           ignore_default_args=["--use-angle=swiftshader-webgl"])
            root = pathlib.Path(data.name, "root_key").read_text().strip()
            host = stream_check.open_page(browser, url, root)
            wait(host, "the games are identified",
                 "fetch('/api/games').then(r => r.json()).then(g => g.length > 1 && g.every(x => x.game || x.failed))", 60)
            wait(host, "the library offers Co-op",
                 "window.__emuserver.inspect().elements.some(e => e.label === 'Co-op')")
            click(host, "Co-op")
            wait(host, "the host's game is shown", "window.__emuserver.streamed()?.picture", 30)
            wait(host, "the co-op bar shows its pill over the game", bar_has("Pill"))
            bar_click(host, "Pill")
            wait(host, "a click opens the bar", bar_has("Open(Invite)"))
            bar_click(host, "Open(Invite)")
            host.context.grant_permissions(["clipboard-read", "clipboard-write"])
            bar_click(host, "Copy(true)")
            link = wait(host, "the bar copies the link to play",
                        "navigator.clipboard.readText().then(t => t.includes('#room=') && t)")
            assert "&invite=" in link, link
            guest = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            guest.add_init_script("navigator.getGamepads = () => []")
            guest.errors = []
            guest.on("pageerror", lambda e: guest.errors.append(str(e)))
            guest.on("response", lambda r: r.status == 401 and guest.errors.append("401 " + r.url))
            guest.goto(link)
            wait(guest, "the guest, with no profile, sees the game", "window.__emuserver.streamed()?.picture", 30)
            wait(host, "the game goes on for the host while the guest joins", "window.__emuserver.streamed()?.frames > 0")
            wait(host, "the host's bar has the guest in the second seat",
                 "(r => r && r.seats[1] !== null && r.seats[0] !== null)(window.__emuserver.room())")
            shot(host, "host-bar.png")
            wait(guest, "the guest's bar shows", bar_has("Pill"))
            guest.keyboard.press("F8")
            wait(guest, "the bar's hotkey opens it", bar_has("Open(Social)"))
            assert not guest.evaluate(bar_has("Open(Invite)")) and not guest.evaluate(bar_has("Open(Games)")), "a guest neither invites nor changes the game"
            bar_click(guest, "Open(Social)")
            bar_click(guest, "Type")
            guest.keyboard.type("hello from the guest")
            guest.keyboard.press("Enter")
            wait(host, "the guest's typed line reaches the host",
                 "window.__emuserver.room().chat.includes('hello from the guest')")
            shot(guest, "guest-social.png")
            bar_click(host, "Open(Games)")
            target = [h["name"] for h in host.evaluate("window.__emuserver.bar()") if h["name"].startswith("Game(")][-1]
            bar_click(host, target)
            wait(guest, "the room's next game reaches the guest", "window.__emuserver.room()?.generation === 2", 40)
            first = guest.evaluate("window.__emuserver.streamed()?.frames || 0")
            wait(guest, "and its pictures come", f"(window.__emuserver.streamed()?.frames || 0) > {first} + 30", 30)
            wait(host, "and the host's", "window.__emuserver.streamed()?.frames > 30", 30)
            shot(guest, "guest-next-game.png")
            assert not host.errors and not guest.errors, host.errors + guest.errors
            print("ok   nothing failed on either page")
            browser.close()
    finally:
        server.terminate()
        server.wait()
        data.cleanup()


if __name__ == "__main__":
    main()
