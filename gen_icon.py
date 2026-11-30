#!/usr/bin/env python3
"""Render AgentMail's 1024 px master icon and its shared web asset."""

from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter

SIZE = 1024
SCALE = 2
CANVAS = SIZE * SCALE
ROOT = Path(__file__).resolve().parent


def box(bounds):
    return tuple(round(value * SCALE) for value in bounds)


def rounded(bounds, radius):
    mask = Image.new("L", (CANVAS, CANVAS))
    ImageDraw.Draw(mask).rounded_rectangle(box(bounds), radius=round(radius * SCALE), fill=255)
    return mask


def polygon(points):
    mask = Image.new("L", (CANVAS, CANVAS))
    ImageDraw.Draw(mask).polygon([box(point) for point in points], fill=255)
    return mask


def gradient(top, bottom, start, end):
    strip = Image.new("RGB", (1, CANVAS))
    pixels = []
    for y in range(CANVAS):
        amount = max(0, min(1, (y / SCALE - start) / (end - start)))
        pixels.append(tuple(round(a + (b - a) * amount) for a, b in zip(top, bottom)))
    strip.putdata(pixels)
    return strip.resize((CANVAS, CANVAS)).convert("RGBA")


def fill(image, color, mask):
    image.paste(color, (0, 0, CANVAS, CANVAS), mask)


def shadow(image, mask, color, blur, opacity):
    layer = Image.new("RGBA", image.size, color)
    layer.putalpha(mask.filter(ImageFilter.GaussianBlur(blur * SCALE)).point(lambda alpha: round(alpha * opacity)))
    image.alpha_composite(layer)


def draw_icon():
    image = Image.new("RGBA", (CANVAS, CANVAS))
    shadow(image, rounded((104, 118, 920, 941), 191), (13, 13, 46), 24, 0.40)

    tile = rounded((97, 92, 927, 922), 200)
    fill(image, gradient((119, 107, 230), (34, 28, 101), 92, 922), tile)
    inner = rounded((101, 97, 923, 917), 196)
    fill(image, gradient((90, 82, 203), (39, 31, 114), 97, 917), inner)

    # Keep the envelope recognizable in Finder and taskbar sizes.
    paper = rounded((249, 329, 775, 685), 64)
    shadow(image, rounded((249, 350, 775, 710), 64), (16, 10, 65), 29, 0.47)
    fill(image, gradient((240, 237, 255), (185, 181, 236), 329, 685), paper)

    lid = paper.copy()
    ImageDraw.Draw(lid).polygon(
        [box(point) for point in ((248, 392), (495, 567), (512, 572), (529, 567), (776, 392), (776, 686), (248, 686))],
        fill=0,
    )

    front = polygon(((249, 622), (411, 510), (492, 569), (512, 576), (532, 569),
                     (613, 510), (775, 622), (775, 686), (249, 686)))
    fill(image, gradient((241, 239, 255), (218, 214, 251), 510, 685), ImageChops.multiply(front, paper))
    fill(image, gradient((255, 255, 255), (235, 233, 255), 329, 573), lid)

    return image.resize((SIZE, SIZE), Image.Resampling.LANCZOS)


if __name__ == "__main__":
    icon = draw_icon()
    icon.save(ROOT / "src-tauri/icons/source.png", optimize=True)
    web_icon = icon.resize((128, 128), Image.Resampling.LANCZOS)
    for path in ("docs/icon.png", "frontend/icon.png"):
        web_icon.save(ROOT / path, optimize=True)
