"""Webcams for pictures of a room: drawn people, moving a little, as files that Chromium's fake camera plays."""
import math

from PIL import Image, ImageDraw

SIZE = (320, 240)
RATE, SECONDS, FINE = 15, 4, 3
# Wall, light on it, skin, hair, how the hair is cut, shirt, headset.
PEOPLE = [
    ("#27445c", "#f2b35e", "#e8b48f", "#4a2d1f", "bun", "#d9573f", "#20242b"),
    ("#4b3a63", "#6fd0c5", "#8d5a3c", "#1c1716", "short", "#f0c04c", "#f4f4f4"),
    ("#2f5546", "#f58f7c", "#f3cfb3", "#c8642e", "long", "#3f74c9", "#20242b"),
    ("#5b3340", "#8fb7ff", "#c98d62", "#2a2523", "beard", "#5aa469", "#e14b5a"),
]


def frame(person, t):
    wall, light, skin, hair, cut, shirt, headset = person
    w, h = (n * FINE for n in SIZE)
    image = Image.new("RGB", (w, h), wall)
    d = ImageDraw.Draw(image)
    turn = 2 * math.pi * t / SECONDS
    sway, nod = math.sin(turn) * 4, math.sin(2 * turn) * 2

    def at(x0, y0, x1, y1, dx=0, dy=0):
        return [(x0 + dx) * FINE, (y0 + dy) * FINE, (x1 + dx) * FINE, (y1 + dy) * FINE]

    # A shelf and a lamp behind them.
    d.rectangle(at(0, 58, 92, 63), fill="#1b1f27")
    for n, colour in enumerate((light, shirt, "#d8d4c8", light, "#8a93a6")):
        d.rectangle(at(8 + n * 15, 26 + (n % 3) * 5, 19 + n * 15, 58), fill=colour)
    d.ellipse(at(252, 26, 300, 74), fill=light)
    d.rectangle(at(274, 74, 278, 240), fill="#1b1f27")
    if cut == "long":
        d.rounded_rectangle(at(106, 62, 214, 196, sway, nod), 40 * FINE, fill=hair)
    if cut == "bun":
        d.ellipse(at(140, 18, 180, 56, sway, nod), fill=hair)
    d.rounded_rectangle(at(74, 186, 246, 300, sway / 3), 46 * FINE, fill=shirt)
    d.rounded_rectangle(at(144, 160, 176, 202, sway / 2), 12 * FINE, fill=skin)
    d.ellipse(at(114, 56, 206, 178, sway, nod), fill=skin)
    if cut == "beard":
        d.chord(at(114, 72, 206, 182, sway, nod), 12, 168, fill=hair)
        d.ellipse(at(136, 118, 184, 152, sway, nod), fill=skin)
    d.chord(at(110, 44, 210, 148, sway, nod), 188, 352, fill=hair)
    shut = SECONDS / 2 < t < SECONDS / 2 + 0.16
    for x in (142, 178):
        if shut:
            d.line(at(x - 6, 116, x + 6, 116, sway, nod), fill="#241a17", width=2 * FINE)
        else:
            d.ellipse(at(x - 5, 109, x + 5, 122, sway, nod), fill="#241a17")
            d.ellipse(at(x - 1, 111, x + 3, 115, sway, nod), fill="#ffffff")
    d.chord(at(144, 126, 176, 154, sway, nod), 8, 172, fill="#7c2f2c")
    d.arc(at(104, 40, 216, 164, sway, nod), 180, 360, fill=headset, width=8 * FINE)
    for x in (100, 204):
        d.rounded_rectangle(at(x, 98, x + 18, 138, sway, nod), 7 * FINE, fill=headset)
    d.line(at(110, 136, 134, 158, sway, nod), fill=headset, width=3 * FINE)
    d.ellipse(at(130, 153, 140, 163, sway, nod), fill=headset)
    return image.resize(SIZE, Image.LANCZOS)


def camera(number, to):
    """Writes the webcam of a person as a Y4M film without an end."""
    person = PEOPLE[number % len(PEOPLE)]
    small = (SIZE[0] // 2, SIZE[1] // 2)
    with open(to, "wb") as out:
        out.write(f"YUV4MPEG2 W{SIZE[0]} H{SIZE[1]} F{RATE}:1 Ip A1:1 C420jpeg\n".encode())
        for n in range(RATE * SECONDS):
            y, cb, cr = frame(person, n / RATE).convert("YCbCr").split()
            out.write(b"FRAME\n" + y.tobytes() + cb.resize(small).tobytes() + cr.resize(small).tobytes())
    return to
