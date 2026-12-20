#!/usr/bin/env python3
"""Makes the demo: the real page as files, which needs no server, with small games of emuforge/homebrew.

    tools/demo.py --homebrew ../homebrew --cores FOLDER --out FOLDER [--tarball FILE]

The real server answers once, as it does for a person who is no admin, and its answers are files.
`tools/demo/demo.js` gives them to the page, and keeps what a person saves in their browser. Any web
server can have the folder, at any address.
"""
import argparse
import gzip
import json
import pathlib
import shutil
import sys
import tarfile
import threading
import urllib.parse
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(HERE / "tools"))
from homebrew import Server  # noqa: E402

# Their games are large, or no browser plays them yet.
LEFT_OUT = ("n64",)
SYSTEMS = {"nes": "nesemu", "snes": "snesemu", "md": "mdemu", "gb": "gbemu", "gba": "gbaemu", "sms": "msemu",
           "wonderswan": "wsemu"}


class Events:
    """What the server tells a page, as it does."""

    def __init__(self, server):
        request = urllib.request.Request(server.url + "/api/events", headers={"Authorization": f"Bearer {server.key}"})
        self.stream = urllib.request.urlopen(request)
        self.came, self.changed = [], threading.Condition()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        name = ""
        try:
            for line in self.stream:
                line = line.decode().rstrip("\n")
                if line.startswith("event:"):
                    name = line[6:].strip()
                elif line.startswith("data:"):
                    with self.changed:
                        self.came.append((name, line[5:].strip()))
                        self.changed.notify_all()
        except (OSError, ValueError, AttributeError):
            pass

    def first(self, fits, what):
        """The first event that fits."""
        with self.changed:
            if not self.changed.wait_for(lambda: any(fits(*one) for one in self.came), 30):
                raise SystemExit(f"the server did not say {what}")
            return next(data for name, data in self.came if fits(name, data))


def main():
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("--homebrew", default=str(HERE.parent / "homebrew"))
    args.add_argument("--server", default=str(HERE / "target/release/emuserver"))
    args.add_argument("--web", default=str(HERE / "web"))
    args.add_argument("--cores", default=str(HERE / "cores"))
    args.add_argument("--out", default=str(HERE / "demo"))
    args.add_argument("--tarball")
    args = args.parse_args()
    out = pathlib.Path(args.out)
    if out.exists():
        if not (out / "data/me.json").is_file() and any(out.iterdir()):
            raise SystemExit(f"{out} has something else in it")
        shutil.rmtree(out)
    server = Server(args.homebrew, args.server, args.web, args.cores, leave_out=LEFT_OUT)
    try:
        server.has_cores(SYSTEMS.values())
        make(server, pathlib.Path(args.web), out)
    finally:
        server.close()
    size = sum(f.stat().st_size for f in out.rglob("*") if f.is_file())
    print(f"{out}: {size / 1e6:.1f} MB")
    if args.tarball:
        with tarfile.open(args.tarball, "w:gz") as tar:
            for file in sorted(out.iterdir()):
                tar.add(file, arcname=file.name)


def make(server, web, out):
    write = lambda path, data: ((out / path).parent.mkdir(parents=True, exist_ok=True), (out / path).write_bytes(data))
    say = lambda name, value: write(f"data/{name}.json", json.dumps(value, separators=(",", ":")).encode())

    for file in web.iterdir():
        if file.suffix in (".js", ".mjs", ".webmanifest"):
            write(file.name, file.read_bytes())
    for file in (web / "icons").iterdir():
        write(f"icons/{file.name}", file.read_bytes())
    write("emuserver_web.wasm.gz", gzip.compress((web / "emuserver_web.wasm").read_bytes(), 9, mtime=0))
    write("demo.js", (HERE / "tools/demo/demo.js").read_bytes())
    page = (web / "index.html").read_text(encoding="utf-8")
    script = '<script type="module" src="app.js">'
    assert page.count(script) == 1
    write("index.html", page.replace(script, f'<script src="demo.js"></script>\n  {script}').encode())

    guest = server.ask("/api/server/profiles", {"name": "Demo"})
    key = server.ask("/api/server/keys", {"name": "Demo", "profile_id": guest["id"]})["key"]
    server.key = key
    say("me", server.ask("/api/me"))
    say("info", server.ask("/api/server/info") | {"public_url": "", "folders": []})
    cores = [core for core in server.ask("/api/cores") if core["id"] in SYSTEMS.values()]
    say("cores", [core | {"own": False, "channel": "stable", "wanted": "stable"} for core in cores])
    for core in cores:
        # It comes packed, if it is asked for so.
        plain = server.ask(f"/api/cores/{core['id']}?v={core['version']}", raw=True)
        plain = gzip.decompress(plain) if plain[:2] == b"\x1f\x8b" else plain
        write(f"cores/{core['id']}.wasm.gz", gzip.compress(plain, 9, mtime=0))
    games = server.ask("/api/games")
    say("games", games)
    for game in games:
        write(f"games/{game['id']}", server.ask(f"/api/games/{game['id']}/rom", raw=True))

    events = Events(server)
    client = events.first(lambda name, _: name == "hello", "hello")
    facts = {}
    for game in games:
        ref = {"system": game["system"], "ids": [game["game"]["id"]]}
        server.ask(f"/api/meta/ask?client={client}", [{"ask": "cached", "games": [ref]}], raw=True)
        told = events.first(lambda name, data: name == "meta" and ref["ids"][0] in data, f"what {game['file']} is")
        facts[ref["ids"][0]] = told
        for picture in pictures(json.loads(told)):
            write(f"api/art/{picture}", server.ask(f"/api/art/{urllib.parse.quote(picture)}", raw=True))
    # What somebody who is no admin hears of everything else, with other words.
    some = {"system": games[0]["system"], "ids": [games[0]["game"]["id"]]}
    why = "The demo looks nothing up: run emuserver for this"
    no = {}
    for ask in ({"ask": "search", "game": some, "query": "q", "provider": "regvault"}, {"ask": "reset_edit", "game": some}):
        before = len(events.came)
        server.ask(f"/api/meta/ask?client={client}", [ask], raw=True)
        with events.changed:
            events.changed.wait_for(lambda: len(events.came) > before, 10)
            refused = "Only an admin of this server can change what is known of its games"
            no[ask["ask"]] = events.came[before][1].replace(refused, why)
    for ask in ("scrape", "apply", "edit", "set_art"):
        no[ask] = no["reset_edit"]
    notice = no["reset_edit"].replace(why, "This is a demo: your saves and settings stay in this browser")
    say("meta", {"facts": facts, "no": no, "notice": notice})


def pictures(told):
    """The files of a game's pictures, wherever they are in what was told."""
    found = []
    walk = [told.get("files")]
    while walk:
        at = walk.pop()
        if isinstance(at, str):
            found.append(at)
        elif isinstance(at, dict):
            walk.extend(at.values())
        elif isinstance(at, list):
            walk.extend(at)
    return found


if __name__ == "__main__":
    main()
