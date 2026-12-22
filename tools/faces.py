"""Webcams for pictures of a room: drawn people, moving a little, as files that Chromium's fake camera plays."""
import functools
import math

from PIL import Image, ImageChops, ImageDraw, ImageFilter

SIZE = (320, 240)
RATE, SECONDS, FINE = 15, 4, 4
# Who sits there: the wall, the light on it, the skin, the hair, what they wear, and what is theirs.
PEOPLE = [
    {"wall": "#22303f", "light": "#ff9d4d", "skin": "#e3ab86", "hair": "#4b3022", "wears": "#7d2f33",
     "headset": "#20242b", "beard": "full", "glasses": True, "cap": None},
    {"wall": "#30294a", "light": "#4fd0e0", "skin": "#eabb98", "hair": "#a9713d", "wears": "#3a424e",
     "headset": "#e9ebee", "beard": "stubble", "glasses": False, "cap": "#2f6fb5"},
    {"wall": "#1f3a38", "light": "#ffce5c", "skin": "#b97f58", "hair": "#1d1a1b", "wears": "#2d4f86",
     "headset": "#c63d3d", "beard": "goatee", "glasses": False, "cap": None},
]


def mixed(colour, other, part):
    """The colour with this part of the other one."""
    one, two = (tuple(int(c[n:n + 2], 16) for n in (1, 3, 5)) for c in (colour, other))
    return "#%02x%02x%02x" % tuple(round(a + (b - a) * part) for a, b in zip(one, two))


def points(*numbers, dx=0, dy=0):
    return [((x + dx) * FINE, (y + dy) * FINE) for x, y in zip(numbers[::2], numbers[1::2])]


def rounded(*numbers, dx=0, dy=0):
    """A closed curve through these points."""
    ps, out = points(*numbers, dx=dx, dy=dy), []
    for n in range(len(ps)):
        p0, p1, p2, p3 = (ps[(n + k) % len(ps)] for k in (-1, 0, 1, 2))
        for step in range(12):
            t = step / 12
            out.append(tuple(0.5 * (2 * b + (c - a) * t + (2 * a - 5 * b + 4 * c - d) * t * t
                                    + (3 * b - a - 3 * c + d) * t ** 3) for a, b, c, d in zip(p0, p1, p2, p3)))
    return out


def shaded(image, shape, colour, part, soft, inside=None):
    """Lays a soft patch of light or shadow over the picture, inside of a shape where one is given."""
    mask = Image.new("L", image.size, 0)
    ImageDraw.Draw(mask).polygon(shape, fill=round(255 * part))
    mask = mask.filter(ImageFilter.GaussianBlur(soft * FINE))
    if inside:
        within = Image.new("L", image.size, 0)
        ImageDraw.Draw(within).polygon(inside, fill=255)
        mask = ImageChops.multiply(mask, within)
    image.paste(colour, (0, 0), mask)


@functools.cache
def behind(number):
    """The room behind them: a shelf of games and a lamp, out of focus."""
    who = PEOPLE[number]
    image = Image.new("RGB", [n * FINE for n in SIZE], who["wall"])
    shaded(image, rounded(230, -20, 340, -10, 340, 130, 240, 110), who["light"], 0.5, 34)
    d = ImageDraw.Draw(image)
    wood = mixed(who["wall"], "#000000", 0.5)
    spines = [who["light"], "#b8bcc4", "#c4504a", "#4a7fc0", "#d9c9a0", "#5c9a6a", "#8a8f99"]
    for row, bottom in enumerate((62, 124)):
        x = 4
        for n in range(9):
            wide, high = 8 + (n * 5 + row * 3) % 4, 30 + (n * 7 + row * 5) % 13
            d.rectangle(points(x, bottom - high, x + wide, bottom),
                        fill=mixed(spines[(n * 3 + row * 2) % 7], who["wall"], 0.4))
            x += wide + 2
        d.rectangle(points(0, bottom, 104, bottom + 5), fill=wood)
    d.polygon(points(256, 40, 296, 40, 308, 76, 244, 76), fill=mixed(who["light"], "#ffffff", 0.35))
    d.rectangle(points(274, 76, 278, 240), fill=wood)
    return image.filter(ImageFilter.GaussianBlur(1.6 * FINE))


def frame(number, t):
    who = PEOPLE[number]
    skin, hair, wears = who["skin"], who["hair"], who["wears"]
    dark, lit = mixed(skin, "#5a2418", 0.38), mixed(skin, "#ffffff", 0.35)
    image = behind(number).copy()
    d = ImageDraw.Draw(image)
    turn = 2 * math.pi * (t / SECONDS + number / 3)
    dx, dy = math.sin(turn) * 3, math.sin(2 * turn) * 1.5
    move, slow = {"dx": dx, "dy": dy}, {"dx": dx / 3}

    # The shoulders, in a hooded sweater.
    body = rounded(52, 262, 60, 212, 98, 190, 134, 180, 186, 180, 222, 190, 260, 212, 268, 262, **slow)
    d.polygon(body, fill=wears)
    shaded(image, rounded(200, 180, 280, 205, 280, 270, 215, 270, **slow), "#000000", 0.35, 14, body)
    d.polygon(rounded(112, 192, 134, 172, 186, 172, 208, 192, 184, 212, 160, 218, 136, 212, **slow),
              fill=mixed(wears, "#000000", 0.3))
    neck = rounded(138, 150, 182, 150, 184, 190, 160, 204, 136, 190, dx=dx / 2)
    d.polygon(neck, fill=skin)
    shaded(image, rounded(130, 146, 190, 146, 188, 176, 160, 186, 132, 176, **move), dark, 0.9, 5, neck)
    for x in (143, 177):
        d.line(points(x, 198, x + (x - 160) / 8, 226, **slow), fill="#e8e4da", width=2 * FINE)

    # The head, with the light of the screen on it from the front and the lamp's from the right.
    for x in (113, 207):
        d.ellipse(points(x - 8, 96, x + 8, 126, **move), fill=mixed(skin, dark, 0.5))
    face = rounded(116, 84, 124, 58, 160, 46, 196, 58, 204, 84, 203, 118, 194, 148, 176, 168, 160, 173, 144, 168,
                   126, 148, 117, 118, **move)
    d.polygon(face, fill=skin)
    shaded(image, rounded(108, 60, 126, 70, 128, 120, 146, 170, 108, 172, **move), dark, 0.75, 9, face)
    shaded(image, rounded(150, 66, 190, 70, 190, 118, 160, 122, **move), lit, 0.6, 12, face)
    shaded(image, rounded(198, 70, 216, 70, 216, 150, 194, 156, **move), who["light"], 0.6, 7, face)

    if who["beard"] == "stubble":
        shaded(image, rounded(114, 122, 136, 130, 160, 126, 184, 130, 206, 122, 200, 176, 120, 176, **move),
               hair, 0.42, 6, face)
    if who["beard"] == "goatee":
        d.polygon(rounded(141, 134, 160, 129, 179, 134, 181, 156, 172, 172, 160, 176, 148, 172, 139, 156, **move),
                  fill=hair)
    if who["beard"] == "full":
        beard = rounded(115, 104, 122, 124, 140, 133, 160, 129, 180, 133, 198, 124, 205, 104, 204, 140, 192, 170,
                        160, 188, 128, 170, 116, 140, **move)
        d.polygon(beard, fill=hair)
        shaded(image, rounded(176, 140, 206, 120, 206, 170, 172, 184, **move), who["light"], 0.28, 7, beard)

    # A smile, which opens and closes a little as they talk.
    talk = 2 + 3 * max(0, math.sin(3 * turn)) ** 2
    mouth = rounded(145, 144, 160, 146, 175, 144, 170, 151 + talk, 160, 154 + talk, 150, 151 + talk, **move)
    if who["beard"] == "goatee":
        d.polygon(rounded(142, 141, 160, 138, 178, 141, 173, 158, 160, 162, 147, 158, **move), fill=skin)
    d.polygon(mouth, fill="#5b2323")
    d.polygon(rounded(148, 145, 160, 147, 172, 145, 169, 149, 160, 151, 151, 149, **move), fill="#f1ece4")

    d.polygon(rounded(154, 118, 160, 98, 166, 118, 171, 126, 160, 131, 149, 126, **move), fill=mixed(skin, dark, 0.45))
    shaded(image, rounded(158, 98, 164, 98, 167, 122, 158, 124, **move), lit, 0.8, 1.5, face)
    shut = SECONDS / 2 < (t + number) % SECONDS < SECONDS / 2 + 0.16
    look = math.sin(turn) * 1.2
    for x in (140, 180):
        out = 1 if x > 160 else -1
        if shut:
            d.line(points(x - 8, 105, x + 8, 105, **move), fill=dark, width=2 * FINE)
        else:
            d.polygon(rounded(x - 9, 105, x, 99, x + 9, 105, x, 110, **move), fill="#f4f1ec")
            d.ellipse(points(x - 4.5 + look, 100, x + 4.5 + look, 109, **move), fill="#33241c")
            d.ellipse(points(x + look, 101, x + 3 + look, 104, **move), fill="#ffffff")
            d.line(points(x - 9, 104, x - 4, 100, x + 4, 100, x + 9, 104, **move), fill=dark, width=2 * FINE)
        d.polygon(rounded(x - 11 * out, 93, x, 88, x + 12 * out, 92, x, 92.5, **move), fill=mixed(hair, "#000000", 0.2))
    if who["glasses"]:
        for x in (140, 180):
            d.rounded_rectangle(points(x - 15, 94, x + 15, 116, **move), 7 * FINE, outline="#17191d", width=3 * FINE)
            shaded(image, rounded(x - 10, 98, x - 2, 97, x - 8, 111, x - 12, 110, **move), "#bfe4ff", 0.45, 1)
        d.line(points(155, 102, 165, 102, **move), fill="#17191d", width=3 * FINE)

    if who["cap"]:
        cap = rounded(113, 82, 117, 50, 140, 30, 180, 30, 203, 50, 207, 82, 184, 73, 160, 71, 136, 73, **move)
        d.polygon(cap, fill=who["cap"])
        shaded(image, rounded(108, 30, 136, 28, 130, 84, 108, 84, **move), "#000000", 0.4, 8, cap)
        # Worn backwards: the strap over the forehead.
        d.polygon(rounded(134, 74, 142, 60, 160, 55, 178, 60, 186, 74, 160, 71, **move), fill=hair)
        d.line(points(116, 80, 136, 73, 160, 71, 184, 73, 204, 80, **move), fill=mixed(who["cap"], "#000000", 0.35),
               width=5 * FINE, joint="curve")
    else:
        top = (rounded(113, 100, 108, 70, 120, 40, 150, 26, 186, 30, 208, 50, 211, 74, 206, 100, 200, 76, 182, 64,
                       150, 70, 128, 66, 119, 78, **move) if who["beard"] == "full" else
               rounded(114, 98, 111, 66, 122, 42, 160, 31, 198, 42, 209, 66, 206, 98, 201, 72, 188, 62, 160, 59,
                       132, 62, 119, 72, **move))
        d.polygon(top, fill=hair)
        shaded(image, rounded(166, 34, 204, 46, 206, 70, 176, 56, **move), mixed(hair, who["light"], 0.6), 0.7, 5, top)

    # The headset, with its microphone.
    band, shine = who["headset"], mixed(who["headset"], "#ffffff", 0.3)
    d.arc(points(102, 22, 218, 152, **move), 186, 354, fill=band, width=9 * FINE)
    d.arc(points(104, 24, 216, 150, **move), 230, 310, fill=shine, width=2 * FINE)
    for x in (98, 204):
        d.rounded_rectangle(points(x, 84, x + 18, 130, **move), 8 * FINE, fill=band)
        d.rounded_rectangle(points(x + 4, 91, x + 8, 123, **move), 2 * FINE, fill=shine)
    d.line(points(107, 128, 113, 148, 134, 159, **move), fill=band, width=3 * FINE, joint="curve")
    d.rounded_rectangle(points(129, 154, 144, 163, **move), 4 * FINE, fill=band)
    return image.resize(SIZE, Image.LANCZOS)


def camera(number, to):
    """Writes the webcam of a person as a Y4M film without an end."""
    small = (SIZE[0] // 2, SIZE[1] // 2)
    with open(to, "wb") as out:
        out.write(f"YUV4MPEG2 W{SIZE[0]} H{SIZE[1]} F{RATE}:1 Ip A1:1 C420jpeg\n".encode())
        for n in range(RATE * SECONDS):
            y, cb, cr = frame(number, n / RATE).convert("YCbCr").split()
            out.write(b"FRAME\n" + y.tobytes() + cb.resize(small).tobytes() + cr.resize(small).tobytes())
    return to
