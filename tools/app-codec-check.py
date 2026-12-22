#!/usr/bin/env python3
"""A room whose host changes the stream's encoder and turns full color on, with the native app and a browser
in it: the app shows the picture of each encoder that it says it decodes, everyone in the room sees who has
no picture and why, and the picture is back once the host chooses a format that all of them decode.

    tools/app-codec-check.py --app PATH/emuforge --roms FOLDER --cores FOLDER [--shots FOLDER]

EMUFORGE_HWDEC chooses the app's decoder, as in the app. As tools/app-coop-check.py otherwise.
"""

import argparse
import asyncio
import json
import pathlib
import shutil
import sys
import threading
import time

import websockets
from playwright.sync_api import sync_playwright

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
stream_check = __import__("stream-check")
room_check = __import__("room-check")
rooms_check = __import__("rooms-check")

# In the order of forge-stream's caps::LADDER; H.264 comes last here, as every player's way back.
ENCODERS = ["H.265", "AV1", "VP9", "H.264"]


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--app", required=True)
    args.add_argument("--roms", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--shots", help="a folder for screenshots")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    if args.shots:
        pathlib.Path(args.shots).mkdir(parents=True, exist_ok=True)
    server, data, url = stream_check.start_server(args.roms, args.cores)
    root = pathlib.Path(data.name, "root_key").read_text().strip()
    app = None
    failed = []

    def said(what, good, more=""):
        print("ok  " if good else "FAIL", what, "" if good else more)
        if not good:
            failed.append(what)

    try:
        http = room_check.Http(url, root)
        ws_url = url.replace("http://", "ws://")
        games = [g for g in http.call("GET", "/api/games") if g.get("game")]
        room = http.call("POST", "/api/rooms", {"game_id": games[0]["id"], "listed": True})["room"]
        loop = asyncio.new_event_loop()
        threading.Thread(target=loop.run_forever, daemon=True).start()
        run = lambda coro: asyncio.run_coroutine_threadsafe(coro, loop).result(60)
        host = run(room_check.Person.come(ws_url, room, cookie=http.cookie()))

        async def connect(where):
            return await websockets.connect(where)

        game = run(connect(f"{ws_url}/api/rooms/{room}/game?ticket={host.ticket}"))
        run(game.recv())
        app = rooms_check.App(args.app, rooms_check.paired(url, rooms_check.person(url, root, "Bob")))
        log = pathlib.Path(app.folder.name, "stderr.log")
        app.clipboard.write_text(f"{url}/#room={room}&invite={host.links['play']}")
        light = app.until("the light is on", lambda: next((l for l in app.labels() if (l or "").startswith("LIVE")), None))
        app.press(light)
        app.until("the rooms' screen shows", lambda: "Join by link" in app.labels())
        app.press("Join by link")
        app.until("the app comes in by the link", app.plays)
        member = lambda name: next(m for m in host.room["members"] if m["name"].startswith(name))
        run(host.until("and tells the room what it decodes", lambda p: any(m.get("plays") and m["name"] == "Bob" for m in p.room["members"])))
        plays = member("Bob")["plays"]
        print("     the app decodes", ", ".join(plays))
        with sync_playwright() as play:
            browser = play.chromium.launch(executable_path=args.chromium, args=stream_check.GPU,
                                           ignore_default_args=["--use-angle=swiftshader-webgl"])
            page = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            page.add_init_script("navigator.getGamepads = () => []")
            page.goto(f"{url}/#room={room}&invite={host.links['watch']}&name=Vic")
            stream_check.wait(page, "a browser watches", "window.__emuserver.streamed()?.picture", 30)
            run(host.until("and says what it decodes", lambda p: any(m.get("plays") for m in p.room["members"] if m["role"] == "viewer")))
            watches = next(m for m in host.room["members"] if m["role"] == "viewer")["plays"]
            print("     the browser decodes", ", ".join(watches))

            def pictures(seconds=3):
                """The pictures that the app and the browser decoded in this time, and the frames that the app got."""
                seen = page.evaluate("window.__emuserver.streamed()?.counts?.decoded || 0")
                first = app.bar().get("stream") or {}
                end = time.time() + seconds
                while time.time() < end:
                    app.cmd(cmd="step_frames", frames=2)
                    time.sleep(0.03)
                stream = app.bar().get("stream") or {}
                seen = page.evaluate("window.__emuserver.streamed()?.counts?.decoded || 0") - seen
                since = lambda what: stream.get(what, 0) - first.get(what, 0)
                return since("pictures"), since("came"), seen, stream

            for encoder in ENCODERS:
                run(game.send(json.dumps({"type": "stream", "id": "stream_encoder", "value": encoder})))
                run(host.until(f"the room's stream is {encoder}", lambda p: p.room.get("encoder") == encoder))
                time.sleep(1.5)
                got, came, seen, stream = pictures()
                name = encoder.replace(".", "")
                if args.shots:
                    app.shot(args.shots, f"app-{name}.png")
                    page.screenshot(path=str(pathlib.Path(args.shots, f"browser-{name}.png")))
                if encoder in plays:
                    # The server sends few frames while the game's picture stands still.
                    theirs = f"{seen} in the browser" if encoder in watches else "the browser has none"
                    said(f"{encoder}: the app shows it ({got} pictures of {came} frames in 3 seconds, {theirs}; {stream.get('decoder')}, "
                         f"{stream.get('decode_ms', 0):.2f} ms)", got > 0 and got >= came - 2, stream)
                else:
                    said(f"{encoder}: the app shows no picture of it", got == 0, stream)
                if encoder in watches:
                    named = page.evaluate("window.__emuserver.streamed()?.counts?.codec")
                    said("and the browser's figures name it", named == encoder, named)
                flagged = [m["name"] for m in host.room["members"] if m.get("plays") and encoder not in m["plays"]]
                print("     flagged:", ", ".join(flagged) or "nobody")
            # The app has no decoder for full color (4:4:4): it says so, whatever it said of the encoder.
            full = "H.265" if "H.265" in plays else "H.264"
            stuck = lambda p: next(m.get("stuck") for m in p.room["members"] if m["name"] == "Bob")
            run(game.send(json.dumps({"type": "stream", "id": "stream_encoder", "value": full})))
            run(host.until(f"the room's stream is {full} again", lambda p: p.room.get("encoder") == full))
            run(game.send(json.dumps({"type": "stream", "id": "stream_fullcolor", "value": "1"})))
            pictures(2)
            run(host.until("the app says that it has no picture of full color",
                           lambda p: stuck(p) == f"{full} full color", 10))
            print("     without a picture:", {m["name"]: m["stuck"] for m in host.room["members"] if m.get("stuck")})
            if args.shots:
                app.shot(args.shots, "app-full.png")
                page.screenshot(path=str(pathlib.Path(args.shots, "browser-full.png")))
            run(game.send(json.dumps({"type": "stream", "id": "stream_fullcolor", "value": "0"})))
            got = pictures(4)[0]
            said("full color off again: the app shows the picture", got > 5, got)
            run(host.until("and says so", lambda p: not stuck(p), 10))
            browser.close()
        for line in [l for l in log.read_text().splitlines() if "[stream]" in l or "decod" in l.lower()][:12]:
            print("     app:", line[:170])
        run(host.ws.send(json.dumps({"type": "end"})))
    finally:
        if app:
            app.quit()
        server.terminate()
        server.wait()
        data.cleanup()
    if failed:
        sys.exit("app-codec-check: " + "; ".join(failed))
    print("ok   nothing failed")


if __name__ == "__main__":
    main()
