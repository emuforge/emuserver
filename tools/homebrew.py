"""A server of its own with the games of emuforge/homebrew, their facts and their artwork, for the
pictures (`capture-showcase.py`) and the demo (`demo.py`). Nothing is looked up online."""
import json
import os
import pathlib
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent.parent
# What is shown to people: systems that play in a browser, and games that play well on them.
LEFT_OUT = ("n64", "battle-4tris", "bug-witch", "harpoon-moon", "super-apocalux", "ucity")
PICTURES = (("cover", "art_grid", "grid"), ("hero", "art_hero", "hero"), ("logo", "art_logo", "logo"))


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Server:
    """Runs until `close`."""

    def __init__(self, homebrew, binary, web, cores, port=None, tls=None, left_out=LEFT_OUT, **settings):
        self.tmp = tempfile.TemporaryDirectory(prefix="emuserver-homebrew-")
        root = pathlib.Path(self.tmp.name)
        self.data, self.roms = root / "data", root / "roms"
        self.data.mkdir()
        self.homebrew = pathlib.Path(homebrew).resolve()
        catalog = json.loads((self.homebrew / "catalog.json").read_text(encoding="utf-8"))
        self.games = [g for g in catalog["games"] if not {g["system"], g["slug"]} & set(left_out)]
        for game in self.games:
            to = self.roms / game["system"] / pathlib.Path(game["rom"]).name
            to.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(self.homebrew / game["rom"], to)
        self.port = port or free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.env = dict(
            os.environ,
            EMUSERVER_BIND=f"127.0.0.1:{self.port}",
            EMUSERVER_DATA_DIR=str(self.data),
            EMUSERVER_ROMS_DIR=str(self.roms),
            EMUSERVER_CORES_DIR=str(pathlib.Path(cores).resolve()),
            EMUSERVER_WEB_DIR=str(pathlib.Path(web).resolve()),
            EMUSERVER_CORE_DOWNLOADS="off",
        )
        self.env |= settings
        if tls:
            https, cert, key, public = tls
            self.env |= dict(EMUSERVER_HTTPS_BIND=f"127.0.0.1:{https}", EMUSERVER_CERT=str(cert),
                             EMUSERVER_KEY=str(key), EMUSERVER_PUBLIC_URL=public)
        self.binary = str(pathlib.Path(binary).resolve())
        self.process = None
        self.start()
        self.identified()
        # The library's file is written to while nobody has it open.
        self.stop()
        self.seed()
        self.start()
        self.identified()

    def start(self):
        self.process = subprocess.Popen([self.binary], env=self.env, cwd=self.tmp.name,
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for _ in range(200):
            try:
                urllib.request.urlopen(self.url + "/api/me").close()
                break
            except OSError:
                time.sleep(0.05)
        self.key = (self.data / "root_key").read_text().strip()

    def stop(self):
        self.process.terminate()
        self.process.wait()

    def close(self):
        self.stop()
        self.tmp.cleanup()

    def ask(self, path, body=None, method=None, raw=False):
        request = urllib.request.Request(
            self.url + path, method=method or ("GET" if body is None else "POST"),
            data=None if body is None else json.dumps(body).encode(),
            headers={"Authorization": f"Bearer {self.key}", "Content-Type": "application/json"})
        with urllib.request.urlopen(request) as answer:
            got = answer.read()
        return got if raw else json.loads(got or b"null")

    def bring(self, path, body):
        """Sends bytes, such as a save."""
        request = urllib.request.Request(self.url + path, method="POST", data=body, headers={
            "Authorization": f"Bearer {self.key}", "Content-Type": "application/octet-stream"})
        urllib.request.urlopen(request).close()

    def identified(self):
        end = time.time() + 60
        while time.time() < end:
            listed = self.ask("/api/games")
            if len(listed) == len(self.games) and all(g["game"] or g["failed"] for g in listed):
                return listed
            time.sleep(0.2)
        raise SystemExit("the games were not identified")

    def has_cores(self, ids):
        """Waits until these cores have said what they are."""
        end = time.time() + 120
        while time.time() < end:
            known = {core["id"] for core in self.ask("/api/cores") if core.get("hello")}
            if set(ids) <= known:
                return
            time.sleep(0.3)
        raise SystemExit(f"cores are missing: {set(ids) - known}")

    def seed(self):
        """Puts what the catalog says of each game where the frontend's library keeps it."""
        pictures = self.data / "pictures"
        pictures.mkdir(exist_ok=True)
        by_name = {pathlib.Path(g["rom"]).name: g for g in self.games}
        db = sqlite3.connect(self.data / "library.sqlite")
        day = int(time.time() // 86400)
        for path, system, game_id in db.execute("SELECT path, system, id FROM files").fetchall():
            game = by_name.get(pathlib.Path(path).name)
            if not game or not game_id:
                continue
            fields = {"title": game["title"], "description": game["description"],
                      "year": str(game["year"]), "developer": game["developer"],
                      "publisher": game["publisher"], "genre": ", ".join(game["genres"]),
                      "players": str(game["players"])}
            shown = []
            for name, field, kind in PICTURES:
                source = self.homebrew / game[name]
                if not source.is_file():
                    continue
                file = f"hb-{game['slug']}-{name}{source.suffix}"
                shutil.copy2(source, pictures / file)
                fields[field] = f"local:{file}"
                shown.append({"kind": kind, "url": fields[field]})
                db.execute("INSERT OR REPLACE INTO meta_pictures (url, file, failed, day) "
                           "VALUES (?, ?, NULL, ?)", (fields[field], file, day))
            record = {
                "provider": "hub", "key": game["slug"], "how": "hash", "confidence": 1.0,
                "credit": {"name": "emuforge/homebrew", "link": game["upstream"], "terms": game["license"]},
                "link": game["upstream"], "titles": {"en": game["title"]},
                "descriptions": {"en": game["description"]}, "year": game["year"],
                "publisher": game["publisher"], "developer": game["developer"],
                "genres": game["genres"], "players": game["players"], "region": "World",
                "group": None, "ids": {}, "pictures": shown, "stage": game["stage"],
                "measured": None, "docs": None, "pictures_allowed": True,
            }
            db.execute("INSERT OR REPLACE INTO meta_records (provider, key, record, day) "
                       "VALUES ('hub', ?, ?, ?)", (game["slug"], json.dumps(record), day))
            db.execute("INSERT OR REPLACE INTO meta_matches (system, game, provider, key, how, grp, day) "
                       "VALUES (?, ?, 'hub', ?, 'hash', NULL, ?)", (system, game_id, game["slug"], day))
            for field, value in fields.items():
                db.execute("INSERT OR REPLACE INTO meta_player (system, game, field, value) "
                           "VALUES (?, ?, ?, ?)", (system, game_id, field, value))
        db.commit()
        db.close()
