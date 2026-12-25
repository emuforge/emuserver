#!/usr/bin/env python3
"""Plays a room through a server of its own, as its people would, without a browser: a host, a player
by the link to play, and a viewer by the link to watch; their seats, the chat, what each may drive, and
a change of game.

    tools/room-check.py --roms FOLDER --cores FOLDER

The folder of games needs two games of a system whose native core is in --cores. It needs the server and
the session built, as tools/stream-check.py does, and Python's websockets.
"""

import argparse
import asyncio
import http.cookiejar
import json
import pathlib
import sys
import time
import urllib.request

import websockets

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
stream_check = __import__("stream-check")


class Http:
    def __init__(self, url, key):
        self.url = url
        self.jar = http.cookiejar.CookieJar()
        self.open = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar)).open
        self.call("POST", "/api/auth/login", {"key": key})

    def call(self, method, path, body=None):
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(self.url + path, data=data, method=method,
                                     headers={"Content-Type": "application/json"})
        with self.open(req) as res:
            return json.loads(res.read() or b"null")

    def cookie(self):
        return "; ".join(f"{c.name}={c.value}" for c in self.jar)


class Person:
    def __init__(self, ws):
        self.ws = ws
        self.said = []
        self.room = None

    @classmethod
    async def come(cls, url, room, query="", cookie=None):
        headers = {"Cookie": cookie} if cookie else {}
        ws = await websockets.connect(f"{url}/api/rooms/{room}/ws?client=check{query}", additional_headers=headers)
        me = cls(ws)
        welcome = json.loads(await ws.recv())
        assert welcome["type"] == "welcome", welcome
        me.you, me.ticket, me.room, me.links = welcome["you"], welcome["ticket"], welcome["room"], welcome.get("links")
        asyncio.get_running_loop().create_task(me.listen())
        return me

    async def listen(self):
        try:
            async for text in self.ws:
                if isinstance(text, bytes):
                    continue  # Someone's webcam or voice.
                msg = json.loads(text)
                self.said.append(msg)
                if msg["type"] == "state":
                    self.room = msg["room"]
        except websockets.exceptions.ConnectionClosed:
            pass

    async def until(self, what, check, seconds=20):
        for _ in range(int(seconds * 20)):
            if check(self):
                print("ok  ", what)
                return
            await asyncio.sleep(0.05)
        raise AssertionError(f"it did not happen: {what}: {self.room}")

    def seats(self):
        return self.room["seats"]


async def game_hello(url, room, ticket):
    async with websockets.connect(f"{url}/api/rooms/{room}/game?ticket={ticket}") as ws:
        return json.loads(await ws.recv())


async def media_frames(url, room, ticket, seconds=1.0, codecs=None):
    frames = 0
    async with websockets.connect(f"{url}/api/rooms/{room}/media?ticket={ticket}", max_size=None) as ws:
        for text in ["_pad,1", "_frag,1", "START_VIDEO", "START_AUDIO"]:
            await ws.send(text)
        end = asyncio.get_running_loop().time() + seconds
        while asyncio.get_running_loop().time() < end:
            try:
                msg = await asyncio.wait_for(ws.recv(), 0.5)
            except asyncio.TimeoutError:
                continue
            if isinstance(msg, bytes) and msg[0] == 4:
                frames += 1
                if codecs is not None:
                    codecs.add(msg[1] >> 4)
                # As a player does: the newest frame is acked, which paces the stream.
                frame_id = int.from_bytes(msg[2:4], "big")
                await ws.send(f"CLIENT_FRAME_ACK {frame_id} 0 {time.time() * 1000:.1f}")
    return frames


async def check(http_url, root):
    host_http = Http(http_url, root)
    url = http_url.replace("http://", "ws://")
    # The server is still identifying them when it starts to answer.
    for _ in range(100):
        games = [g for g in host_http.call("GET", "/api/games") if g.get("game")]
        if len(games) >= 2:
            break
        await asyncio.sleep(0.1)
    assert len(games) >= 2, "two games are needed"
    opened = host_http.call("POST", "/api/rooms", {"game_id": games[0]["id"]})
    room = opened["room"]
    print("ok   a room is open with", opened["stream"]["title"])
    host = await Person.come(url, room, cookie=host_http.cookie())
    assert host.links and host.links["play"] != host.links["watch"], "the host has two links"
    assert host.room["seats"][0] == host.you, "the host sits in the first seat"
    player = await Person.come(url, room, f"&invite={host.links['play']}&name=Pat")
    viewer = await Person.come(url, room, f"&invite={host.links['watch']}&name=Vic")
    assert player.links is None and viewer.links is None, "only the host has the links"
    # The host's own profile on the link to watch watches: the link says what one is in the room.
    twin = await Person.come(url, room, f"&invite={host.links['watch']}", cookie=host_http.cookie())
    mine = next(m for m in twin.room["members"] if m["id"] == twin.you)
    assert twin.links is None and mine["role"] == "viewer", f"the link to watch makes a viewer of the host's profile: {mine}"
    assert mine["name"] == next(m for m in host.room["members"] if m["id"] == host.you)["name"], "a profile goes by its name"
    await twin.ws.close()
    print("ok   the link to watch makes a viewer of anyone, the host's own profile too, by its name")
    await host.until("the player sits in the second seat and the viewer in none",
                     lambda p: p.room["seats"][:2] == [host.you, player.you] and viewer.you not in p.room["seats"])
    try:
        await Person.come(url, room, "&invite=wrong")
        raise AssertionError("a wrong link let someone in")
    except websockets.exceptions.InvalidStatus:
        print("ok   a wrong link lets nobody in")
    await viewer.ws.send(json.dumps({"type": "chat", "text": "hello from the stands"}))
    await player.until("the viewer's chat reaches the player",
                       lambda p: any(m["type"] == "chat" and m["text"] == "hello from the stands" for m in p.said))
    await viewer.ws.send(json.dumps({"type": "sit", "seat": 3}))
    await viewer.ws.send(json.dumps({"type": "change_game", "game_id": games[1]["id"]}))
    await asyncio.sleep(0.5)
    assert viewer.you not in host.seats() and host.room["game"]["generation"] == 1, "a viewer neither sits nor changes the game"
    print("ok   a viewer can neither sit nor change the game")
    hello = await game_hello(url, room, player.ticket)
    assert hello["type"] == "hello", hello
    frames = await media_frames(url, room, viewer.ticket)
    assert frames > 30, f"the viewer sees the game ({frames} frames)"
    print(f"ok   the viewer sees the game ({frames} frames in a second) and the player's game socket says hello")
    assert host.room.get("encoder") == "H.264", f"the room says its stream's encoder: {host.room.get('encoder')}"
    await viewer.ws.send(json.dumps({"type": "decodes", "plays": ["H.264", "VP9"]}))
    await host.until("the viewer says what their decoder takes",
                     lambda p: next(m for m in p.room["members"] if m["id"] == viewer.you).get("plays") == ["H.264", "VP9"])
    async with websockets.connect(f"{url}/api/rooms/{room}/game?ticket={host.ticket}") as game:
        await game.recv()
        await game.send(json.dumps({"type": "stream", "id": "stream_encoder", "value": "H.265"}))
        await host.until("the room shows the host's new encoder, which the viewer cannot decode",
                         lambda p: p.room.get("encoder") == "H.265")
        await asyncio.sleep(1.5)
        codecs = set()
        frames = await media_frames(url, room, viewer.ticket, 1.5, codecs)
        assert frames > 10 and codecs == {5}, f"the stream is H.265 after the host chose it ({frames} frames, codecs {codecs})"
        print(f"ok   the host's encoder change restarts the stream in H.265 ({frames} frames)")
        await game.send(json.dumps({"type": "stream", "id": "stream_encoder", "value": "H.264"}))
    await host.ws.send(json.dumps({"type": "seat", "member": player.you, "seat": 2}))
    await player.until("the host moves the player to the third seat", lambda p: p.seats()[2] == player.you)
    await host.ws.send(json.dumps({"type": "change_game", "game_id": games[1]["id"]}))
    await viewer.until("the game changes in the room", lambda p: p.room["game"]["generation"] == 2, 40)
    assert viewer.room["game"]["title"] == games[1].get("name") or viewer.room["game"]["id"] == games[1]["id"]
    assert player.seats()[2] == player.you, "the seats stay through the change"
    hello = await game_hello(url, room, player.ticket)
    print("ok   the new game says hello:", hello["hello"]["emulator"]["name"], "-", viewer.room["game"]["title"])
    # The new game's encoder starts in its first second: the better of the first two counts.
    frames = max([await media_frames(url, room, player.ticket) for _ in range(2)])
    assert frames > 30, f"the player sees the new game ({frames} frames)"
    print(f"ok   the player sees the new game ({frames} frames in a second)")
    await host.ws.send(json.dumps({"type": "end"}))
    await viewer.until("the room ends for everyone", lambda p: any(m["type"] == "ended" for m in p.said))


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--roms")
    args.add_argument("--cores")
    args.add_argument("--url", help="a server that runs already, such as an image's, in place of one of its own")
    args.add_argument("--key", help="that server's root key")
    args = args.parse_args()
    if args.url:
        asyncio.run(check(args.url.rstrip("/"), args.key))
        print("ok   nothing failed")
        return
    if not (args.roms and args.cores):
        sys.exit("room-check: --roms and --cores, or --url and --key")
    server, data, url = stream_check.start_server(args.roms, args.cores)
    try:
        asyncio.run(check(url, pathlib.Path(data.name, "root_key").read_text().strip()))
        print("ok   nothing failed")
    finally:
        server.terminate()
        server.wait()
        data.cleanup()


if __name__ == "__main__":
    main()
