#!/usr/bin/env python3
"""Plays a room in two browsers on this machine's GPU, through the room's bar: the host starts Co-op and
copies the link to play from the invite card, a guest with no profile on the server comes in by it and
chooses a name, the host drags a controller onto the guest, names them the speaker, mutes them, looks at
their own tile's buttons and has the whole screen, the guest writes in the chat, and the host changes the
game from the games menu while the guest keeps their controllers. Then a phone comes in, whose touch
controls have to lie over the game, and the host ends the room: the link says so from then on.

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
            wait(host, "the room's bar shows under the game", bar_has("InviteFront"))
            wait(host, "the game is fitted above the bar",
                 "document.getElementById('game-canvas').getBoundingClientRect().height < innerHeight - 150")
            bar_click(host, "InviteFront")
            host.wait_for_timeout(500)
            wait(host, "the invite card turns over to its two links", bar_has("InviteLink(true)"))
            host.context.grant_permissions(["clipboard-read", "clipboard-write"])
            bar_click(host, "InviteLink(true)")
            link = wait(host, "the card copies the link to play",
                        "navigator.clipboard.readText().then(t => t.includes('#room=') && t)")
            assert "&invite=" in link, link
            guest = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            guest.add_init_script("navigator.getGamepads = () => []")
            guest.errors = []
            guest.on("pageerror", lambda e: guest.errors.append(str(e)))
            guest.on("response", lambda r: r.status == 401 and guest.errors.append("401 " + r.url))
            guest.goto(link)
            wait(guest, "the guest, with no profile, sees the game", "window.__emuserver.streamed()?.picture", 30)
            wait(guest, "the guest is asked their name", bar_has("NameJoin"))
            for _ in range(30):
                guest.keyboard.press("Backspace")
            guest.keyboard.type("Sam")
            guest.keyboard.press("Enter")
            wait(host, "the guest's name reaches the host",
                 "window.__emuserver.room().members.some(m => m.name === 'Sam')")
            wait(host, "the game goes on for the host while the guest joins", "window.__emuserver.streamed()?.frames > 0")
            guest_id = host.evaluate("window.__emuserver.room().members.find(m => m.name === 'Sam').id")
            wait(host, f"the host's bar has a tile for the guest", bar_has(f"Tile({guest_id})"))
            free = host.evaluate("window.__emuserver.room().seats.findIndex(s => s === null)")
            pad = [h for h in host.evaluate("window.__emuserver.bar()") if h["name"] == f"Pad({free})"][0]["rect"]
            tile = [h for h in host.evaluate("window.__emuserver.bar()") if h["name"] == f"Tile({guest_id})"][0]["rect"]
            host.mouse.move(pad[0] + pad[2] / 2, pad[1] + pad[3] / 2)
            host.mouse.down()
            host.mouse.move(tile[0] + tile[2] / 2, tile[1] + tile[3] / 2, steps=8)
            host.mouse.up()
            wait(host, f"the host drags controller {free + 1} onto the guest",
                 f"window.__emuserver.room().seats[{free}] === {guest_id}")
            bar_click(host, f"Star({guest_id})")
            for who, page in [("host", host), ("guest", guest)]:
                wait(page, f"the {who} is told that the guest is the speaker",
                     f"window.__emuserver.room().speaker === {guest_id}")
            bar_click(host, f"MuteVoice({guest_id})")
            shot(host, "host-bar.png")
            bar_click(host, f"MuteVoice({guest_id})")
            # The buttons on one's own tile are there while it is pointed at, and what they do is asked of the page.
            x, y, w, h = [h for h in host.evaluate("window.__emuserver.bar()") if h["name"] == "MediaSettings"][0]["rect"]
            host.mouse.move(x + w / 2, y + h / 2)
            host.wait_for_timeout(250)
            shot(host, "host-own-tile.png")
            bar_click(host, "MediaSettings")
            wait(host, "the settings of the room open", bar_has("SettingsClose"))
            host.wait_for_timeout(500)
            shot(host, "host-settings.png")
            bar_click(host, "SettingsClose")
            bar_click(host, "Fullscreen")
            wait(host, "the whole page has the screen, with the bar",
                 "document.fullscreenElement === document.documentElement && " + bar_has("Fullscreen"))
            host.wait_for_timeout(300)
            shot(host, "host-fullscreen.png")
            bar_click(host, "Fullscreen")
            wait(host, "the button gives the screen back", "!document.fullscreenElement")
            bar_click(host, "Fullscreen")
            wait(host, "the whole screen again", "document.fullscreenElement")
            # As a browser does when Escape is pressed: the page is only told.
            host.evaluate("document.exitFullscreen()")
            wait(host, "leaving it the browser's way keeps the room", "!document.fullscreenElement && " + bar_has("Fullscreen"))
            wait(guest, "the guest's bar shows", bar_has("Chat"))
            assert not any(guest.evaluate(bar_has(n)) for n in ["InviteFront", "Games", "Box"]), \
                "a guest neither invites, changes the game nor hands out controllers"
            bar_click(guest, "Chat")
            guest.keyboard.type("hello from the guest")
            guest.keyboard.press("Enter")
            wait(host, "the guest's typed line reaches the host",
                 "window.__emuserver.room().chat.includes('hello from the guest')")
            shot(guest, "guest-chat.png")
            bar_click(host, "Games")
            host.wait_for_timeout(1500)
            shot(host, "host-games.png")
            # The library as the landing shows it is in the games menu: the next game, and Enter.
            before = guest.evaluate("window.__emuserver.streamed().frames")
            for key in ["ArrowRight", "ArrowLeft"]:
                host.keyboard.press(key)
                host.wait_for_timeout(300)
                host.keyboard.press("Enter")
                host.wait_for_timeout(2000)
                if guest.evaluate("window.__emuserver.room()?.generation") == 2:
                    break
            wait(guest, "the room's next game reaches the guest", "window.__emuserver.room()?.generation === 2", 40)
            # The next game's stream counts its pictures from none.
            wait(guest, "and its pictures come",
                 f"(n => n > 30 && n < {before})(window.__emuserver.streamed()?.frames || 0)", 30)
            wait(host, "and the host's", "window.__emuserver.streamed()?.frames > 30", 30)
            assert guest.evaluate(f"window.__emuserver.room().seats[{free}]") == guest_id, "the guest keeps the controller"
            shot(guest, "guest-next-game.png")
            # A phone in the room: its touch controls are over the game and not over the bar.
            phone = browser.new_context(viewport={"width": 915, "height": 412}, has_touch=True, is_mobile=True).new_page()
            phone.add_init_script("navigator.getGamepads = () => []")
            phone.errors = []
            phone.on("pageerror", lambda e: phone.errors.append(str(e)))
            phone.goto(link)
            wait(phone, "a phone comes in and sees the game", "window.__emuserver.streamed()?.picture", 30)
            wait(phone, "the phone is asked a name", bar_has("NameJoin"))
            phone.keyboard.press("Enter")
            wait(phone, "its touch controls have the game's place and size, above the bar", """(() => {
                const [game, touch] = ["game-canvas", "touch-canvas"].map((id) => document.getElementById(id));
                const [a, b] = [game, touch].map((c) => c.getBoundingClientRect());
                return !touch.classList.contains("hidden") && a.height < innerHeight - 50
                    && ["left", "top", "width", "height"].every((k) => Math.abs(a[k] - b[k]) < 1)
                    && game.width === touch.width && game.height === touch.height;
            })()""")
            shot(phone, "phone-touch.png")
            assert not host.errors and not guest.errors, host.errors + guest.errors
            # The host ends the room: those in it are told, and so is whoever opens the link later.
            ended = "!document.getElementById('ended-overlay').classList.contains('hidden')"
            room = host.evaluate("window.__emuserver.room().id")
            host.evaluate(f"fetch('/api/rooms/{room}', {{ method: 'DELETE' }})")
            wait(guest, "the guest is told that the room ended", ended)
            late = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            late.errors = []
            late.on("pageerror", lambda e: late.errors.append(str(e)))
            late.goto(link)
            wait(late, "a guest who comes too late is told", ended + """ &&
                document.getElementById('ended-reason').textContent.includes('This room has ended')""")
            shot(late, "late-guest.png")
            member = stream_check.open_page(browser, url, root)
            # The server's refusal of the socket is a line in the console, and no failure of the page.
            member.goto("about:blank")
            member.goto(link)
            wait(member, "someone signed in who comes too late is told, over their library",
                 """(t => !t.classList.contains('hidden') && t.textContent.includes('This room has ended'))(
                     document.getElementById('game-toast'))""")
            shot(member, "late-member.png")
            assert not any("call stack" in e for e in member.errors), member.errors
            assert not phone.errors and not late.errors, phone.errors + late.errors
            print("ok   nothing failed on either page")
            browser.close()
    finally:
        server.terminate()
        server.wait()
        data.cleanup()


if __name__ == "__main__":
    main()
