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


def open_room(page):
    """Opens the menu's Room page, from the game or from another page of the menu."""
    for _ in range(4):
        if "Player 1" in texts(page):
            return
        if "Room" in texts(page):
            click(page, "Room")
        else:
            page.keyboard.press("Escape")
            page.wait_for_timeout(400)
    raise AssertionError(f"the Room page did not open: {texts(page)}")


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
            host.keyboard.press("Escape")
            wait(host, "the menu has the room", "window.__emuserver.inspect().texts.some(t => t.text === 'Room')")
            click(host, "Room")
            click(host, "Invite Players")
            host.context.grant_permissions(["clipboard-read", "clipboard-write"])
            click(host, "Copy")
            link = wait(host, "the link to play is copied",
                        "navigator.clipboard.readText().then(t => t.includes('#room=') && t)")
            assert "&invite=" in link, link
            guest = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            guest.add_init_script("navigator.getGamepads = () => []")
            guest.errors = []
            guest.on("pageerror", lambda e: guest.errors.append(str(e)))
            guest.on("response", lambda r: r.status == 401 and print("     401 for the guest:", r.url.split("/", 3)[-1]))
            guest.on("console", lambda m: m.type in ("error", "warning") and guest.errors.append(m.text))
            guest.log = []
            guest.on("console", lambda m: guest.log.append(m.text))
            guest.on("websocket", lambda w: guest.log.append("ws " + w.url.split("?")[0]))
            guest.goto(link.replace("127.0.0.1", "127.0.0.1"))
            try:
                wait(guest, "the guest, with no profile, sees the game", "window.__emuserver.streamed()?.picture", 30)
            except AssertionError:
                print("\n".join(guest.log[-30:]))
                print(guest.evaluate("JSON.stringify([window.__emuserver.room(), window.__emuserver.streamed(), window.__emuserver.playing()])"))
                raise
            room = guest.evaluate("window.__emuserver.room()")
            assert room and not room["host"], room
            page_texts = "window.__emuserver.inspect().texts.map(t => t.text)"
            wait(host, "the game goes on for the host while the guest joins",
                 "window.__emuserver.streamed()?.frames > 0")
            open_room(host)
            wait(host, "the host sees the guest in a seat", f"{page_texts}.filter(t => t === 'Open').length === 2")
            shot(host, "host-room.png")
            guest.keyboard.press("Escape")
            guest.wait_for_timeout(400)
            wait(guest, "the guest's menu has the room and Leave Room",
                 "['Room', 'Leave Room'].every(n => window.__emuserver.inspect().texts.some(t => t.text === n))")
            assert not any(t in texts(guest) for t in ["Save States", "Soft Reset", "Change Game"]), texts(guest)
            print("ok   the guest's menu has none of the host's")
            shot(guest, "guest-menu.png")
            guest.keyboard.press("Escape")
            click(host, "Change Game")
            print("     the games offered:", [t for t in texts(host)][:12])
            others = [t for t in texts(host) if t not in ("Change Game",) and "Battle" not in t]
            target = "Lunch Break" if "Lunch Break" in texts(host) else others[-1]
            click(host, target)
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
