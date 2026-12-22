#!/usr/bin/env python3
"""Uses the webcams and microphones of a room as its people would, in Chromiums with a fake camera and a
microphone that plays a quiet voice: each sees the other's camera and who speaks, hears
each word whole, also when the room changes its game, turns someone's voice and
camera off for themselves, chooses another device, and lets go of it all; someone who comes later sees the
cameras at once; and one whose browser refuses is told so.

    tools/media-check.py --roms FOLDER --cores FOLDER [--shots FOLDER]

The folder of games needs two games of a system whose native core is in --cores; as tools/coop-check.py.
"""

import argparse
import io
import math
import pathlib
import shutil
import struct
import sys
import tempfile
import time
import wave

from playwright.sync_api import sync_playwright

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
media_cpu = __import__("media-cpu")
until = media_cpu.until


def voice(path, level, seconds=6):
    """A sound like a voice: 0.8 s of humming harmonics at `level` (RMS, of 1), then 1.2 s of a room's hush."""
    rate, frames, noise = 48000, bytearray(), 1
    for i in range(rate * seconds):
        t = i / rate
        noise = (noise * 1103515245 + 12345) & 0x7FFFFFFF
        value = (noise / 0x3FFFFFFF - 1) * 0.0004
        if t % 2 < 0.8:
            pitch = 130 + 20 * math.sin(2 * math.pi * 3 * t)
            value += level * sum(math.sin(2 * math.pi * pitch * n * t) / n for n in range(1, 12)) * (0.6 + 0.4 * math.sin(2 * math.pi * 5 * t))
        frames += struct.pack("<h", int(max(-1, min(1, value)) * 32767))
    with wave.open(str(path), "wb") as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(rate)
        out.writeframes(bytes(frames))


def media(page):
    return page.evaluate("window.__emuserver.media()")


def ask(page, what):
    page.evaluate("(does) => window.__emuserver.ask(does)", what)


# What a voice's player is given: the level of each phrase's first packet, and its loudest.
HEAR = """(id) => {
  self.heardStarts = [];
  const player = others.get(id).player, give = player.postMessage.bind(player);
  let next = false;
  player.postMessage = (msg, transfer) => {
    if (msg.quiet) next = true;
    if (msg.audioData) {
      const level = levelOf(new Float32Array(msg.audioData));
      if (next) heardStarts.push([level, level]);
      next = false;
      const last = heardStarts.at(-1);
      if (last) last[1] = Math.max(last[1], level);
    }
    give(msg, transfer);
  };
}"""


def worker(page):
    return next(w for w in page.workers if "room-media-worker" in w.url)


def ok(what, more=""):
    print("ok  ", what, more, flush=True)


def flips(page, member, seconds):
    """How often a member's speaking changed, as the page says it, in some seconds."""
    return page.evaluate("""async ([member, ms]) => {
      let was = null, changes = 0;
      for (const end = performance.now() + ms; performance.now() < end; await new Promise(requestAnimationFrame)) {
        const now = window.__emuserver.media().speaking.includes(member);
        if (was !== null && now !== was) changes++;
        was = now;
      }
      return changes;
    }""", [member, seconds * 1000])


def colour(page, member):
    """The colour in the upper half of a member's tile, as it is on the screen."""
    from PIL import Image

    x, y, w, h = media(page)["places"][str(member)]
    shot = page.screenshot(clip={"x": x + w / 2, "y": y + h / 4, "width": 2, "height": 2})
    return Image.open(io.BytesIO(shot)).convert("RGB").getpixel((0, 0))


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--build", default=pathlib.Path(__file__).resolve().parent.parent)
    args.add_argument("--roms", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--level", type=float, default=0.012, help="how loud the voice is")
    args.add_argument("--size", default="1280x800", help="the windows', in the page's pixels")
    args.add_argument("--ratio", type=float, default=1, help="the screens' pixels to one of the page's")
    args.add_argument("--shots", help="a folder for screenshots")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    args = args.parse_args()
    shot = lambda page, name: args.shots and page.screenshot(path=str(pathlib.Path(args.shots, name)))
    size = [int(n) for n in args.size.split("x")]
    scratch = tempfile.TemporaryDirectory(prefix="emuserver-voice-")
    said = pathlib.Path(scratch.name, "voice.wav")
    voice(said, args.level)
    server = media_cpu.Server(pathlib.Path(args.build).resolve(), args.roms, args.cores)
    try:
        with sync_playwright() as play:
            speaks = [f"--use-file-for-fake-audio-capture={said}"]
            host, guest, late = [media_cpu.Person(play, args.chromium, speaks, size, args.ratio) for _ in range(3)]
            media_cpu.open_room(server, [host])
            link = media_cpu.invite(host.page)
            media_cpu.join(guest, link, "Sam")
            until(host.page, "Sam is in", "window.__emuserver.room().members.some(m => m.name === 'Sam')")
            me, sam = (p.page.evaluate("window.__emuserver.room().you") for p in (host, guest))

            media_cpu.toggle(guest.page, "MicToggle")
            until(host.page, "the host hears of Sam's microphone", f"window.__emuserver.media().voices.includes({sam})", 10)
            for who, page in (("the host sees", host.page), ("Sam sees", guest.page)):
                until(page, f"{who} Sam speak", f"window.__emuserver.media().speaking.includes({sam})", 6)
                count = flips(page, sam, 6)
                assert 4 <= count <= 8, f"a voice of 0.8 s in each 2 s starts and stops 3 times in 6 s, not {count} changes"
                ok(f"{who} when Sam speaks and when not", f"({count} changes in 6 s)")
            assert me not in media(guest.page)["speaking"], "the host, who is silent, does not speak"
            until(host.page, "the host sees Sam speak", f"window.__emuserver.media().speaking.includes({sam})", 6)
            shot(host.page, "speaking.png")

            said_in = worker(guest.page).evaluate("mic.sent")
            worker(host.page).evaluate(HEAR, sam)
            guest.page.wait_for_timeout(6000)
            sent = worker(guest.page).evaluate("mic.sent") - said_in
            assert 130 <= sent <= 220, f"3.6 s of 6 are spoken, or a moment after it, and {sent / 50:.1f} s were sent"
            starts = worker(host.page).evaluate("heardStarts")
            assert len(starts) >= 2, f"a pause begins a new phrase: {starts}"
            assert all(first < most / 4 for first, most in starts), f"a word comes with its beginning: {starts}"
            ok("nothing is sent while Sam is silent, and each word comes whole", f"({sent / 50:.1f} s of 6 s)")

            ask(host.page, {"mute_member": sam, "off": True})
            assert flips(host.page, sam, 3) <= 1 and sam not in media(host.page)["speaking"], "someone muted does not glow"
            until(guest.page, "Sam sees themself speak", f"window.__emuserver.media().speaking.includes({sam})", 6)
            ask(host.page, {"mute_member": sam, "off": False})
            until(host.page, "Sam is heard again", f"window.__emuserver.media().speaking.includes({sam})", 6)
            ok("the host turns Sam's voice off and on for themself alone")

            assert media(host.page)["shared"], "a voice is played in the context of the game's sound"
            x, y, w, h = media_cpu.bar_place(host.page, "Games")
            host.page.mouse.click(x + w / 2, y + h / 2)
            host.page.wait_for_timeout(1500)
            host.page.keyboard.press("ArrowRight")
            host.page.wait_for_timeout(500)
            host.page.keyboard.press("Enter")
            until(host.page, "the room's next game", "window.__emuserver.room()?.generation === 2 && window.__emuserver.streamed()?.picture", 40)
            host.page.wait_for_timeout(2000)
            now = media(host.page)
            assert now["voices"] == [sam] and now["shared"], f"Sam's voice goes on in the next game's sound: {now}"
            until(host.page, "Sam is heard in the next game", f"window.__emuserver.media().speaking.includes({sam})", 6)
            ok("Sam is still heard when the room changes its game")

            media_cpu.toggle(guest.page, "CamToggle")
            began = time.monotonic()
            until(host.page, "the host sees Sam's camera", f"window.__emuserver.media().seen.includes({sam})", 10)
            ok("the host sees Sam's camera", f"({time.monotonic() - began:.1f} s)")
            until(guest.page, "Sam sees their own", f"window.__emuserver.media().seen.includes({sam})", 10)
            host.page.wait_for_timeout(500)
            for page in (host.page, guest.page):
                red, green, blue = colour(page, sam)
                assert green > 100 > max(red, blue), f"the fake camera is green, the tile is {red, green, blue}"
            ok("the camera's picture is in the tile for both")
            shot(host.page, "camera.png")
            ask(host.page, {"hide_member": sam, "off": True})
            assert sam not in media(host.page)["seen"], "the hidden camera is not shown"
            ask(host.page, {"hide_member": sam, "off": False})
            until(host.page, "Sam's camera shows again", f"window.__emuserver.media().seen.includes({sam})", 5)
            ok("the host hides Sam's camera and shows it again")

            media_cpu.toggle(host.page, "CamToggle")
            media_cpu.join(late, link, "Lou")
            until(late.page, "Lou is in", "window.__emuserver.room()?.members.length === 3")
            began = time.monotonic()
            until(late.page, "Lou sees both cameras", f"[{me}, {sam}].every(id => window.__emuserver.media().seen.includes(id))", 5)
            ok("who comes later sees both cameras", f"({time.monotonic() - began:.1f} s after they are in)")

            devices = guest.page.evaluate("""async () => {
              const all = (await navigator.mediaDevices.enumerateDevices()).filter((d) => d.kind === "videoinput");
              return all.map((d) => d.deviceId);
            }""")
            using = dict(media(guest.page)["tracks"])["video"]
            other = next(d for d in devices if d != using)
            media_cpu.toggle(guest.page, "MediaSettings")
            until(guest.page, "the settings list the devices", "window.__emuserver.bar().some(h => h.name === 'CamPick(2)')", 5)
            guest.page.wait_for_timeout(300)
            shot(guest.page, "devices.png")
            # The first is the system's choice, then the browser's devices in its order.
            x, y, w, h = media_cpu.bar_place(guest.page, f"CamPick({devices.index(other) + 1})")
            guest.page.mouse.click(x + w / 2, y + h / 2)
            until(guest.page, "Sam's other camera", f"window.__emuserver.media().tracks.some(t => t[1] === '{other}')", 5)
            guest.page.wait_for_timeout(1000)
            before = media(host.page)["pictures"][str(sam)]
            host.page.wait_for_timeout(1000)
            more = media(host.page)["pictures"][str(sam)] - before
            assert more > 15 and media(guest.page)["camera"], f"the host sees {more} pictures of it in a second"
            assert guest.page.evaluate("localStorage.getItem('collab_preferredCamId')") == other
            guest.page.keyboard.press("Escape")
            ok("Sam changes to another camera in the bar's settings while it is on, and it is kept")

            guest.page.evaluate("() => { navigator.mediaDevices.getUserMedia = async () => { throw new DOMException('no', 'NotAllowedError'); }; }")
            media_cpu.toggle(guest.page, "MicToggle")
            until(host.page, "the microphone is off", f"!window.__emuserver.room().members.find(m => m.id === {sam}).mic", 5)
            media_cpu.toggle(guest.page, "MicToggle")
            guest.page.wait_for_timeout(500)
            assert not media(guest.page)["mic"] and not host.page.evaluate(f"window.__emuserver.room().members.find(m => m.id === {sam}).mic")
            shot(guest.page, "refused.png")
            ok("a refused microphone stays off")

            media_cpu.toggle(host.page, "CamToggle")
            until(guest.page, "the host's camera goes", f"!window.__emuserver.media().seen.includes({me})", 5)
            guest.page.close()
            until(host.page, "Sam is gone", f"!window.__emuserver.media().seen.includes({sam}) && !window.__emuserver.media().speaking.includes({sam})", 10)
            until(host.page, "nothing is left of the cameras", "document.getElementById('bar-cameras').children.length === 0", 5)
            ok("nothing is left of a camera that is off, or of someone who left")
            for person in (host, guest, late):
                assert not person.errors, person.errors
            for person in (host, guest, late):
                person.browser.close()
        print("ok   nothing failed")
    finally:
        server.stop()
        scratch.cleanup()


if __name__ == "__main__":
    main()
