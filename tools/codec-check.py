#!/usr/bin/env python3
"""Every encoder a page offers plays in it: Chromium watches a room while its host changes the
encoder to each that the browser's decoder takes, and the decoder has to give pictures and no errors.

    tools/codec-check.py --roms FOLDER --cores FOLDER      # a server of its own
    tools/codec-check.py --url http://HOST:8000 --key KEY  # one that runs, such as an image's

Needs Playwright for Python and a Chromium with a GPU for the codecs it decodes in hardware only.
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

sys.path.insert(0, str(pathlib.Path(__file__).parent))
stream_check = __import__("stream-check")
room_check = __import__("room-check")

# In the order of forge-stream's caps::PROBES, which the page's answers follow.
ENCODERS = ["H.264", "AV1", "H.265", "VP9"]


def counts(page):
    return page.evaluate("window.__emuserver.streamed()?.counts || {}")


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--roms")
    args.add_argument("--cores")
    args.add_argument("--url")
    args.add_argument("--key")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    server = data = None
    if args.url:
        url, key = args.url.rstrip("/"), args.key
    elif args.roms and args.cores:
        server, data, url = stream_check.start_server(args.roms, args.cores)
        key = pathlib.Path(data.name, "root_key").read_text().strip()
    else:
        sys.exit("codec-check: --roms and --cores, or --url and --key")
    failed = []
    try:
        http = room_check.Http(url, key)
        ws_url = url.replace("http://", "ws://")
        games = [g for g in http.call("GET", "/api/games") if g.get("game")]
        room = http.call("POST", "/api/rooms", {"game_id": games[0]["id"]})["room"]
        # The host's sockets live on a loop of their own, which answers their pings meanwhile.
        loop = asyncio.new_event_loop()
        threading.Thread(target=loop.run_forever, daemon=True).start()
        run = lambda coro: asyncio.run_coroutine_threadsafe(coro, loop).result(60)
        host = run(room_check.Person.come(ws_url, room, cookie=http.cookie()))
        async def connect(where):
            return await websockets.connect(where)

        game = run(connect(f"{ws_url}/api/rooms/{room}/game?ticket={host.ticket}"))
        run(game.recv())
        with sync_playwright() as play:
            browser = play.chromium.launch(executable_path=args.chromium, args=stream_check.GPU,
                                           ignore_default_args=["--use-angle=swiftshader-webgl"])
            page = browser.new_context(viewport={"width": 1280, "height": 800}).new_page()
            page.add_init_script("navigator.getGamepads = () => []")
            page.goto(f"{url}/#room={room}&invite={host.links['watch']}&name=Vic")
            stream_check.wait(page, "the page watches the game", "window.__emuserver.streamed()?.picture", 30)
            stream_check.wait(page, "the page has asked its decoder", "window.__emuserver.decodes?.()", 10)
            offered = page.evaluate("window.__emuserver.decodes()")
            said = [n for n, ok in zip(["H.264", "AV1", "H.265", "VP9"], offered["codecs"]) if ok is not False]
            run(host.until("and tells the room",
                           lambda p: any(m.get("plays") == said for m in p.room["members"] if m["role"] == "viewer")))
            for n, encoder in enumerate(ENCODERS):
                if offered and offered["codecs"][n] is False:
                    print(f"--   {encoder}: this browser does not decode it, and the page does not offer it")
                    continue
                run(game.send(json.dumps({"type": "stream", "id": "stream_encoder", "value": encoder})))
                time.sleep(2)
                before = counts(page)
                time.sleep(3)
                after = counts(page)
                decoded = after.get("decoded", 0) - before.get("decoded", 0)
                errors = after.get("errors", 0) - before.get("errors", 0)
                if decoded > 10 and errors == 0:
                    print(f"ok   {encoder}: {decoded} pictures in 3 seconds")
                else:
                    failed.append(encoder)
                    print(f"FAIL {encoder}: {decoded} pictures, {errors} errors ({after.get('lastError')})")
            browser.close()
        run(host.ws.send(json.dumps({"type": "end"})))
    finally:
        if server:
            server.terminate()
            server.wait()
            data.cleanup()
    if failed:
        sys.exit(f"codec-check: {', '.join(failed)} gave no pictures")
    print("ok   nothing failed")


if __name__ == "__main__":
    main()
