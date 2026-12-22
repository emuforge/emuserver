#!/usr/bin/env python3
"""Measures what the webcams and microphones of a room cost: a room of people, each in a Chromium of their
own with its fake camera and microphone, first with nothing on, then with the microphones, the cameras, and
both, and the processor time of each browser, of the game's session and of the server, as percent of a core.

    tools/media-cpu.py --roms FOLDER --cores FOLDER [--build CHECKOUT] [--people 2,4] [--seconds 8] [--sound beep] [--threads]

CHECKOUT is an emuserver checkout with its server, session and page built (this one, or an older one to
compare with). The microphones hear people who take turns to talk, unless told to beep. Chromium's fake devices cost something by
themselves, as does its cancelling of echo and noise, which every microphone goes through: that is measured
first, on an empty page, in the same shapes, and is to be taken off. The percents follow what else the
computer does and how fast it is clocked; the millions of instructions a second, where perf may count them, do
not, and are what to compare builds by. A game that moves all the time makes the runs alike.
"""

import argparse
import math
import os
import pathlib
import shutil
import socket
import struct
import subprocess
import tempfile
import time
import urllib.request
import wave

from playwright.sync_api import sync_playwright

GPU = ["--ignore-gpu-blocklist", "--use-angle=vulkan", "--enable-features=Vulkan"]
FAKE = ["--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream=device-count=2,fps=30",
        "--autoplay-policy=no-user-gesture-required"]
TICKS = os.sysconf("SC_CLK_TCK")


def processes():
    """Every process: its parent and its command line."""
    found = {}
    for entry in pathlib.Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            parent = int((entry / "stat").read_text().rsplit(")", 1)[1].split()[1])
            found[int(entry.name)] = (parent, (entry / "cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace"))
        except OSError:
            continue
    return found


def family(mark):
    """The process whose command line has `mark`, and all that it started, each by what it is."""
    seen = processes()
    mine = {pid for pid, (_, cmd) in seen.items() if mark in cmd and "--type=" not in cmd}
    grown = True
    while grown:
        more = {pid for pid, (parent, _) in seen.items() if parent in mine} - mine
        grown = bool(more)
        mine |= more
    kinds = {}
    for pid in mine:
        cmd = seen[pid][1]
        kind = "browser"
        if "--type=" in cmd:
            kind = cmd.split("--type=")[1].split()[0]
        if "--utility-sub-type=" in cmd:
            kind = cmd.split("--utility-sub-type=")[1].split()[0].split(".")[0]
        kinds[pid] = kind
    return kinds


def tasks_of(groups):
    """Every thread of the groups (`name: {pid: kind}`): its group, its kind of process, and its name."""
    found = {}
    for group, kinds in groups.items():
        for pid, kind in kinds.items():
            try:
                for task in pathlib.Path(f"/proc/{pid}/task").iterdir():
                    found[int(task.name)] = (group, kind, (task / "comm").read_text().strip())
            except OSError:
                pass
    return found


def ticks(pid):
    try:
        fields = pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return int(fields[11]) + int(fields[12])
    except OSError:
        return 0


def instructions(tasks, pids, seconds):
    """Millions of instructions a second of each thread, where perf may count them."""
    if not shutil.which("perf"):
        time.sleep(seconds)
        return {}
    out = subprocess.run(["perf", "stat", "-x", ";", "--per-thread", "-e", "instructions", "-p", ",".join(map(str, pids)),
                          "--", "sleep", str(seconds)], capture_output=True, text=True).stderr
    counts = {}
    for line in out.splitlines():
        fields = line.split(";")
        if len(fields) > 3 and "instructions" in fields[3] and fields[1].isdigit():
            task = int(fields[0].rsplit("-", 1)[1])
            if task in tasks:
                counts[task] = int(fields[1]) / seconds / 1e6
    return counts


def measure(groups, seconds, threads=()):
    """Of each group: percent of a core by kind of process, and millions of instructions a second by kind, and
    by thread for the groups in `threads`."""
    tasks = tasks_of(groups)
    pids = [pid for kinds in groups.values() for pid in kinds]
    start = {pid: ticks(pid) for pid in pids}
    began = time.monotonic()
    counts = instructions(tasks, pids, seconds)
    took = time.monotonic() - began
    percent, work, by_thread = {}, {}, {}
    for name, kinds in groups.items():
        for pid, kind in kinds.items():
            by = percent.setdefault(name, {})
            by[kind] = by.get(kind, 0) + 100 * (ticks(pid) - start[pid]) / TICKS / took
    for task, count in counts.items():
        group, kind, comm = tasks[task]
        by = work.setdefault(group, {})
        by[kind] = by.get(kind, 0) + count
        if group in threads:
            by = by_thread.setdefault(group, {})
            by[f"{kind}/{comm}"] = by.get(f"{kind}/{comm}", 0) + count
    return percent, work, by_thread


def say(what, percent, work):
    by = work or percent
    least = 0.01 * sum(by.values())
    parts = ", ".join(f"{k} {v:.0f}" if work else f"{k} {v:.1f}" for k, v in sorted(by.items(), key=lambda i: -i[1]) if v >= least)
    total = f"{sum(work.values()):6.0f} M/s" if work else " " * 10
    print(f"  {what:10s} {sum(percent.values()):6.1f}% {total}   {parts}", flush=True)


def speech(path, person, people):
    """A sound file for a fake microphone, as somebody talks who takes turns: words of a third of a second in
    phrases of about two, a pause, and a room's hush all the time. Each person's phrases begin at another time."""
    rate, long, noise = 48000, 12, 1
    phrases = [(0.0, 5), (3.4, 4), (6.6, 6)]  # when, and how many words
    words = [((at + n * 0.42), 0.34) for at, count in phrases for n in range(count)]
    shift, frames = long * person / people, bytearray()
    for i in range(rate * long):
        t = (i / rate + shift) % long
        noise = (noise * 1103515245 + 12345) & 0x7FFFFFFF
        value = (noise / 0x3FFFFFFF - 1) * 0.0004
        for at, lasts in words:
            if at <= t < at + lasts:
                into = (t - at) / lasts
                pitch = 120 + 40 * person + 25 * math.sin(math.pi * into)
                wave_ = sum(math.sin(2 * math.pi * pitch * n * t) / n for n in range(1, 12))
                value += 0.08 * math.sin(math.pi * into) ** 0.5 * wave_
        frames += struct.pack("<h", int(max(-1, min(1, value)) * 32767))
    with wave.open(str(path), "wb") as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(rate)
        out.writeframes(bytes(frames))


def bar_place(page, name):
    return next((h["rect"] for h in page.evaluate("window.__emuserver.bar()") if h["name"] == name), None)


def toggle(page, name):
    """Presses a button of one's own tile on the bar, which may show only while the pointer is on the tile."""
    mine = bar_place(page, f"Tile({page.evaluate('window.__emuserver.room().you ?? 1')})")
    if mine:
        page.mouse.move(mine[0] + mine[2] / 2, mine[1] + mine[3] / 2)
        page.wait_for_timeout(100)
    place = bar_place(page, name)
    assert place, f"the bar has no {name}: {[h['name'] for h in page.evaluate('window.__emuserver.bar()')]}"
    x, y, w, h = place
    page.mouse.click(x + w / 2, y + h / 2)
    page.mouse.move(400, 200)


class Server:
    def __init__(self, build, roms, cores):
        self.data = tempfile.TemporaryDirectory(prefix="emuserver-media-")
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        env = dict(os.environ, EMUSERVER_BIND=f"127.0.0.1:{port}", EMUSERVER_DATA_DIR=self.data.name,
                   EMUSERVER_ROMS_DIR=os.path.abspath(roms), EMUSERVER_WEB_DIR=str(build / "web"),
                   EMUSERVER_CORES_DIR=str(build / "cores"), EMUSERVER_CORE_DOWNLOADS="off",
                   EMUSERVER_NATIVE_CORES_DIR=os.path.abspath(cores),
                   EMUSERVER_SESSION_BIN=str(build / "session/target/release/emuserver-session"))
        log = open(pathlib.Path(self.data.name, "server.log"), "w")
        self.process = subprocess.Popen([build / "target/release/emuserver"], env=env, stdout=log, stderr=log)
        self.url = f"http://127.0.0.1:{port}"
        for _ in range(200):
            try:
                urllib.request.urlopen(self.url + "/api/me")
                break
            except OSError:
                time.sleep(0.05)
        self.key = pathlib.Path(self.data.name, "root_key").read_text().strip()

    def sessions(self):
        mine = [pid for pid, (parent, cmd) in processes().items() if parent == self.process.pid and "session" in cmd]
        return {pid: "session" for pid in mine}

    def stop(self):
        self.process.terminate()
        self.process.wait()
        self.data.cleanup()


class Person:
    """Someone in a Chromium of their own."""
    count = 0

    def __init__(self, play, chromium, args=(), size=(1280, 800), ratio=1):
        Person.count += 1
        self.mark = f"--emuserver-person={os.getpid()}-{Person.count}"
        self.browser = play.chromium.launch(executable_path=chromium, args=[*GPU, *FAKE, self.mark, *args],
                                            ignore_default_args=["--use-angle=swiftshader-webgl", "--mute-audio"])
        self.page = self.browser.new_context(viewport={"width": size[0], "height": size[1]}, device_scale_factor=ratio).new_page()
        self.page.add_init_script("navigator.getGamepads = () => []")
        self.errors = []
        self.log = []
        self.page.on("pageerror", lambda e: self.errors.append(str(e)))
        self.page.on("console", lambda m: self.log.append(m.text))

    def family(self):
        return family(self.mark)


def until(page, what, check, seconds=40):
    try:
        page.wait_for_function(check, timeout=seconds * 1000)
    except Exception as e:
        raise AssertionError(f"it did not happen: {what}") from e


def open_room(server, people):
    """The first person starts a co-op game, and the others come in by its link to play."""
    host = people[0].page
    host.goto(f"{server.url}/#key={server.key}")
    until(host, "signed in", "window.__emuserver?.connected()")
    until(host, "the games are identified", "fetch('/api/games').then(r => r.json()).then(g => g.length && g.every(x => x.game || x.failed))", 60)
    until(host, "Co-op is offered", "window.__emuserver.inspect().elements.some(e => e.label === 'Co-op')")
    seen = host.evaluate("window.__emuserver.inspect()")
    x, y, w, h = next(e for e in seen["elements"] if e.get("label") == "Co-op")["rect"]
    ratio = host.evaluate("devicePixelRatio")
    host.mouse.click((x + w / 2) / ratio, (y + h / 2) / ratio)
    until(host, "the host's game", "window.__emuserver.streamed()?.picture")
    until(host, "the bar", "window.__emuserver.bar().some(h => h.name === 'InviteFront')")


def invite(host):
    """The link to play, from the invite card."""
    host.context.grant_permissions(["clipboard-read", "clipboard-write", "camera", "microphone"])
    x, y, w, h = bar_place(host, "InviteFront")
    host.mouse.click(x + w / 2, y + h / 2)
    until(host, "the invite card's links", "window.__emuserver.bar().some(h => h.name === 'InviteLink(true)')")
    x, y, w, h = bar_place(host, "InviteLink(true)")
    host.wait_for_timeout(500)
    host.mouse.click(x + w / 2, y + h / 2)
    host.wait_for_timeout(500)
    link = host.evaluate("navigator.clipboard.readText()")
    assert "&invite=" in link, link
    return link


def join(person, link, name):
    page = person.page
    page.goto(link)
    until(page, "the guest's game", "window.__emuserver?.streamed()?.picture")
    until(page, "the guest is asked their name", "window.__emuserver.bar().some(h => h.name === 'NameJoin')")
    for _ in range(30):
        page.keyboard.press("Backspace")
    page.keyboard.type(name)
    page.keyboard.press("Enter")


ALONE = """async ([camera, mic, plain]) => {
  for (const s of window.held || []) s.getTracks().forEach((t) => t.stop());
  document.body.replaceChildren();
  window.held = [];
  if (camera) {
    const s = await navigator.mediaDevices.getUserMedia({ video: { width: 240, height: 180, frameRate: 30 } });
    const v = Object.assign(document.createElement("video"), { muted: true, srcObject: s });
    document.body.append(v);
    await v.play();
    window.held.push(s);
  }
  if (mic) {
    const on = !plain;
    const s = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: on, noiseSuppression: on, autoGainControl: on, channelCount: 1, sampleRate: 48000 } });
    // Something has to listen, or nothing is captured.
    const reader = new MediaStreamTrackProcessor({ track: s.getAudioTracks()[0] }).readable.getReader();
    (async () => { for (;;) { const { value, done } = await reader.read(); if (done) return; value.close(); } })();
    window.held.push(s);
  }
}"""


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--build", default=pathlib.Path(__file__).resolve().parent.parent)
    args.add_argument("--roms", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--people", default="2,4", help="the sizes of the rooms, with commas")
    args.add_argument("--media", default="none,mic,camera,both")
    args.add_argument("--seconds", type=float, default=8)
    args.add_argument("--sound", choices=["speech", "beep"], default="speech", help="what the microphones hear: people who take turns, or Chromium's beep each second")
    args.add_argument("--threads", action="store_true", help="by thread too, for the first person")
    args.add_argument("--no-alone", action="store_true", help="leaves the fake devices by themselves out")
    args.add_argument("--shots", help="a folder for screenshots of the first two people")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    scratch = tempfile.TemporaryDirectory(prefix="emuserver-speech-")

    def hears(n, of):
        """What makes a person's fake microphone hear them speak."""
        if args.sound == "beep":
            return []
        said = pathlib.Path(scratch.name, f"{n}-{of}.wav")
        speech(said, n, of)
        return [f"--use-file-for-fake-audio-capture={said}"]

    server = Server(pathlib.Path(args.build).resolve(), args.roms, args.cores)
    try:
        with sync_playwright() as play:
            if not args.no_alone:
                print("The fake devices on an empty page:")
                one = Person(play, args.chromium, hears(0, 1))
                one.page.goto(server.url + "/manifest.webmanifest")
                for what, on in [("nothing", [0, 0, 0]), ("camera", [1, 0, 0]), ("mic", [0, 1, 0]), ("mic, plain", [0, 1, 1]), ("both", [1, 1, 0])]:
                    one.page.evaluate(ALONE, on)
                    one.page.wait_for_timeout(2000)
                    percent, work, _ = measure({"page": one.family()}, args.seconds / 2)
                    say(what, percent["page"], work.get("page"))
                one.browser.close()
            for size in [int(n) for n in args.people.split(",")]:
                people = [Person(play, args.chromium, hears(n, size)) for n in range(size)]
                open_room(server, people)
                link = invite(people[0].page)
                for n, person in enumerate(people[1:]):
                    join(person, link, f"Guest {n + 1}")
                host = people[0].page
                until(host, "everyone is in", f"window.__emuserver.room().members.length === {size}")
                host.wait_for_timeout(4000)
                on = {"MicToggle": False, "CamToggle": False}
                for media in args.media.split(","):
                    want = {"MicToggle": media in ("mic", "both"), "CamToggle": media in ("camera", "both")}
                    for button, wanted in want.items():
                        if on[button] != wanted:
                            for person in people:
                                toggle(person.page, button)
                    on = want
                    members = "window.__emuserver.room().members"
                    until(host, f"the room has {media}", f"{members}.every(m => m.mic === {str(want['MicToggle']).lower()} && m.camera === {str(want['CamToggle']).lower()})", 10)
                    host.wait_for_timeout(3000)
                    groups = {f"person {n + 1}": p.family() for n, p in enumerate(people)}
                    groups |= {"session": server.sessions(), "server": {server.process.pid: "server"}}
                    print(f"{size} people, {media}:")
                    first = [p.page.evaluate("window.__emuserver.streamed().frames") for p in people]
                    percent, work, by_thread = measure(groups, args.seconds, ["person 1"] if args.threads else [])
                    shown = [p.page.evaluate("window.__emuserver.streamed().frames") - f for p, f in zip(people, first)]
                    for name in groups:
                        say(name, percent[name], work.get(name))
                    print(f"  the game's pictures a second: {', '.join(f'{n / args.seconds:.0f}' for n in shown)}")
                    for by in by_thread.values():
                        for thread, count in sorted(by.items(), key=lambda i: -i[1])[:14]:
                            print(f"    {count:6.0f} M/s  {thread}")
                    if args.shots:
                        for n, person in enumerate(people[:2]):
                            person.page.screenshot(path=str(pathlib.Path(args.shots, f"{size}-{media}-{n + 1}.png")))
                for person in people:
                    assert not person.errors, person.errors
                    person.browser.close()
    finally:
        server.stop()
        scratch.cleanup()


if __name__ == "__main__":
    main()
