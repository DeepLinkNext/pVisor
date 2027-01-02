"""Derive the pVisor wordmark, icon and π field from the original artwork."""

import math
import random
from functools import lru_cache
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageFont

HERE = Path(__file__).resolve().parent
INK = "#061a39"
TAGLINE = "Beyond Containers. Built for Agents."
SCALE = 3
PITCH = 24
ANGLE = 0.41
COLS, ROWS = 22, 18


def marks():
    with Image.open(HERE / "logo.png") as original:
        source = original.convert("RGBA")
    if source.size != (2172, 724):
        raise ValueError("Source dimensions changed; review the artwork crop coordinates.")

    # Ignore nearly transparent pixels when locating the artwork, not when compositing it.
    bounds = source.getchannel("A").point(lambda value: 255 if value >= 128 else 0).getbbox()
    if bounds is None:
        raise ValueError("The source artwork is empty.")
    left, top, right, bottom = bounds
    wordmark = source.crop((left - 4, top - 4, right + 4, bottom + 4))
    panel = Image.new("RGB", (wordmark.width + 96, wordmark.height + 64), "white")
    panel.paste(wordmark, (48, 32), wordmark)

    mark = source.crop((340, 285, 737, 607))
    mark.thumbnail((432, 432), Image.Resampling.LANCZOS)
    icon = Image.new("RGBA", (512, 512))
    icon.alpha_composite(mark, ((512 - mark.width) // 2, (512 - mark.height) // 2))
    return panel, icon


def smooth(value):
    t = min(1, max(0, value))
    return t * t * (3 - 2 * t)


def mix(start, end, fraction):
    return tuple(round(a + (b - a) * fraction) for a, b in zip(start, end))


def project(x, y):
    u, v = math.cos(ANGLE), math.sin(ANGLE)
    return (x * u + y * v) * PITCH, (y * u - x * v) * PITCH * 0.8


@lru_cache(maxsize=2048)
def tile(lift, tone):
    """Cache the small set of elevations and lighting levels used across frames."""
    blue = mix((12, 134, 255), (5, 32, 199), tone / 15)
    white = mix((251, 253, 255), (224, 235, 252), tone / 15)
    paint = smooth((lift - 40) / 26)
    top = mix(white, blue, paint)
    side = mix((182, 201, 232), (5, 65, 185), paint)
    front = mix((146, 173, 216), (4, 36, 147), paint)
    edge = mix((255, 255, 255), (74, 167, 255), paint)

    scale = PITCH * SCALE
    sprite = Image.new("RGBA", (scale * 2, scale * 3))
    draw = ImageDraw.Draw(sprite)
    vertices = []
    for x, y in ((-1, -1), (1, -1), (1, 1), (-1, 1)):
        dx, dy = project(0.473 * x, 0.473 * y)
        vertices.append((round(scale + SCALE * dx), round(2 * scale + SCALE * dy - lift)))
    base = [(x, y + lift) for x, y in vertices]
    for i, color in ((3, side), (2, front)):
        j = (i + 1) % 4
        draw.polygon((vertices[i], vertices[j], base[j], base[i]), fill=color)
    draw.line([vertices[3], base[3]], fill=mix(side, top, 0.35), width=3)
    draw.polygon(vertices, fill=top, outline=edge, width=2)
    draw.line(vertices[:3], fill=mix(top, (255, 255, 255), 0.48), width=2)
    return sprite


class Field:
    """Project the icon's alpha mask onto an inclined field of independent cells."""

    def __init__(self, icon, height=630):
        alpha = icon.getchannel("A")
        mark = alpha.crop(alpha.point(lambda p: 255 if p >= 128 else 0).getbbox())
        mask = mark.resize((COLS, ROWS), Image.Resampling.LANCZOS)
        self.height = height
        self.cells = []
        self.left = 544
        shadow = Image.new("L", (1280 - self.left, height))
        draw = ImageDraw.Draw(shadow)
        rng = random.Random(149)
        for row in range(-16, ROWS + 18):
            for col in range(-3, COLS + 16):
                dx, dy = project(col - COLS / 2, row - ROWS / 2)
                x, y = 994 + dx, height / 2 + 29 + dy
                if not (570 < x < 1300 and -20 < y < height + 60):
                    continue
                if col == -3 and rng.random() < 0.75:
                    continue
                active = 0 <= col < COLS and 0 <= row < ROWS and mask.getpixel((col, row)) > 125
                noise = rng.random()
                base = 22 + round(noise * 4) + (14 if noise > 0.91 else 0)
                peak = 65 + round(noise * 10) + (21 if noise > 0.87 else 0)
                light = (x - 660) / 1250 + y / 2500 + noise / 3
                tone = min(15, max(0, round(15 * light)))
                self.cells.append((y, x, col, row, active, base, peak, tone))
                draw.ellipse((x - self.left - 14, y - 8, x - self.left + 16, y + 17), fill=65)
        self.cells.sort()  # Back to front, including cells outside the crop.
        shade = shadow.filter(ImageFilter.GaussianBlur(7))
        self.ground = Image.new("RGB", shade.size, "white")
        self.ground.paste("#6280b1", (0, 0, *shade.size), shade)
        self.ground = self.ground.resize((self.ground.width * SCALE, height * SCALE))
        ramp = Image.new("L", (1280 - self.left, 1))
        ramp.putdata([round(255 * smooth((x - 22) / 233)) for x in range(ramp.width)])
        self.fade = ramp.resize((ramp.width, height))

    def render(self, signal):
        plane = self.ground.copy()
        for y, x, col, row, active, base, peak, tone in self.cells:
            amount = signal(col, row, active)
            lift = round(base + (peak - base) * amount)
            block = tile(lift, tone)
            origin = round((x - self.left - PITCH) * SCALE), round((y - 2 * PITCH) * SCALE)
            plane.paste(block, origin, block)
        frame = Image.new("RGB", (1280, self.height), "white")
        plane = plane.resize(self.fade.size, Image.Resampling.LANCZOS)
        frame.paste(plane, (self.left, 0), self.fade)
        return frame


def text(image, x, y, value, size, weight, tracking=-0.035, color=INK):
    """Draw display type with optical spacing, positioned by its baseline."""
    if value.isascii():
        face = ImageFont.truetype("AdwaitaSans-Regular.ttf", size * SCALE)
        face.set_variation_by_axes([32, weight])
    else:
        face = ImageFont.truetype("NotoSansCJK-VF.ttc", size * SCALE, index=2)
        face.set_variation_by_axes([weight])
    draw = ImageDraw.Draw(image)
    cursor = x * SCALE
    for char in value:
        draw.text((round(cursor), y * SCALE), char, fill=color, font=face, anchor="ls")
        cursor += face.getlength(char) + tracking * size * SCALE


def lockup(panel, version=None, height=630):
    image = Image.new("RGBA", (1280 * SCALE, height * SCALE))
    # The panel includes its own white safety margin.
    size = (219 * SCALE, round(219 * SCALE * panel.height / panel.width))
    wordmark = panel.resize(size, Image.Resampling.LANCZOS)
    image.paste(wordmark, (50 * SCALE, 50 * SCALE))
    if version:
        text(image, 285, 101, version, 45, 460, -0.045)
    return image.resize((1280, height), Image.Resampling.LANCZOS)


def title(zh):
    return (
        ("面向 Agent 时代的", "容器运行时") if zh else ("A container runtime", "for the agent era.")
    )


def caption(lines, zh, footer=TAGLINE, height=630):
    image = Image.new("RGBA", (1280 * SCALE, height * SCALE))
    for n, line in enumerate(lines):
        text(image, 53, height // 2 - 7 + n * 83, line, 71 if zh else 67, 670, -0.042)
    text(image, 57, height - 72, footer, 29, 485, -0.012)
    return image.resize((1280, height), Image.Resampling.LANCZOS)


def poster(panel, field, zh, version=None):
    image = field.render(lambda x, y, active: active)
    for layer in (lockup(panel, version), caption(title(zh), zh)):
        image.paste(layer, mask=layer)
    return image


def reveal(seconds):
    """A wave raises the blue cells from the left stroke to the right edge of π."""
    return lambda x, y, active: active * smooth((seconds - x * 0.086 - y * 0.027) / 0.72)


def generate():
    panel, icon = marks()
    panel.save(HERE / "pvisor-logo.png", optimize=True)
    icon.save(HERE / "pvisor-icon.png", optimize=True)
    field = Field(icon)
    # Keep the first frame complete for clients that disable animation.
    plates = [field.render(reveal(i / 10)) for i in range(32)]
    artwork = plates[-1].crop((field.left, 0, plates[-1].width, field.height))
    artwork.save(HERE / "pvisor-field.webp", quality=94, method=6)
    for zh in (False, True):
        suffix = "-zh" if zh else ""
        copy = Image.alpha_composite(lockup(panel), caption(title(zh), zh))
        still = poster(panel, field, zh)
        still.save(HERE / f"pvisor-social{suffix}.png", optimize=True)
        palette = still.quantize(192, dither=Image.Dither.NONE)
        frames = []
        for plate in plates:
            frame = plate.copy()
            frame.paste(copy, mask=copy)
            frames.append(frame.quantize(palette=palette, dither=Image.Dither.NONE))
        frames[-1].save(
            HERE / f"pvisor-review{suffix}.gif",
            save_all=True,
            append_images=frames[-2::-1] + frames[1:-1],
            duration=[2500] + [120] * 30 + [1300] + [120] * 30,
            loop=0,
        )


if __name__ == "__main__":
    generate()
