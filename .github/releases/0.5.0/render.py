"""Render both 0.5.0 posters and a silent bilingual campaign film."""

import math
import runpy
import subprocess
from contextlib import ExitStack, contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory

from PIL import Image

OUT = Path(__file__).resolve().parent
LOGOS = OUT.parents[2] / "docs/overrides/assets/logos"
ART = runpy.run_path(str(LOGOS / "generate.py"))
VERSION = OUT.name
FPS = 24
HEIGHT = 720
smooth = ART["smooth"]

# Each five-second shot changes both the typography and the same continuous field.
SHOTS = [
    (("Containers changed", "how we ship code."), ("容器改变了", "软件的交付方式。")),
    (("Agents are changing", "how we build it."), ("Agent 正在改变", "软件的开发方式。")),
    (("Keep your", "OCI images."), ("沿用已有的", "OCI 镜像。")),
    (("One VM per", "image container."), ("每个镜像容器", "独享一台虚拟机。")),
    (("Review staged edits", "before you apply."), ("审阅暂存改动，", "再写回项目。")),
    (("Read Image Packs", "on demand."), ("按需读取", "Image Pack。")),
]
FOOTERS = [
    ("Beyond Containers.", "Beyond Containers."),
    ("Built for Agents.", "Built for Agents."),
    ("Compatibility", "兼容"),
    ("Isolation", "隔离"),
    ("Control", "可控"),
    ("Efficiency", "高效"),
]


def pattern(shot, seconds):
    """Move from a single container through independent paths to the π silhouette."""
    if shot == 0:
        radius = 2.5 + 4 * smooth(seconds / 3.6)
        return lambda x, y, _: smooth(radius - max(abs(x - 10), abs(y - 9)))
    if shot == 1:
        # Three paths fan out from a common origin.
        def paths(x, y, _):
            branch = 6 * smooth((x - 4) / 11)
            distance = min(abs(y - 9 + n * branch) for n in (-1, 0, 1))
            return smooth(1.8 - distance) * smooth(seconds * 6 - x + 1) * smooth(x)

        return paths
    if shot == 2:
        return lambda x, y, _: smooth(4 - abs(y - 9)) * smooth(4 - abs((x - seconds * 2) % 9 - 4))
    if shot == 3:
        spacing = 3 + 3 * smooth(seconds / 3.5)
        return lambda x, y, _: smooth(
            3.9 - max(abs(abs(x - 10) - spacing), abs(abs(y - 9) - spacing))
        )
    if shot == 4:

        def review(x, y, _):
            if not (1 <= x <= 19 and 2 <= y <= 16 and y % 4 in (0, 1)):
                return 0
            return 1 - smooth(seconds * 5 - x) if y in (8, 9, 16) else 1

        return review
    if shot == 5:
        return lambda x, y, _: (
            smooth(2.5 - abs(math.hypot(x - 10, y - 9) - seconds * 2.8))
            if (x + 2 * y) % 4 == 0
            else 0
        )
    return ART["reveal"]((seconds - 0.4) * 0.65)


def signal(shot, seconds):
    current = pattern(shot, seconds)
    if shot == 0 or seconds >= 0.85:
        return current
    previous = pattern(shot - 1, 5)
    blend = smooth(seconds / 0.85)
    return lambda x, y, active: (1 - blend) * previous(x, y, active) + blend * current(x, y, active)


def captions(zh):
    layers = []
    for lines, footer in zip(SHOTS, FOOTERS, strict=True):
        layers.append(ART["caption"](lines[zh], zh, footer[zh], HEIGHT))
    layers.append(ART["caption"](ART["title"](zh), zh, height=HEIGHT))
    return layers


@contextmanager
def encoder(path):
    command = [
        "ffmpeg",
        "-v",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"1280x{HEIGHT}",
        "-r",
        str(FPS),
        "-i",
        "-",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-crf",
        "16",
        "-threads",
        "4",
        "-movflags",
        "+faststart",
        "-an",
        str(path),
    ]
    with subprocess.Popen(command, stdin=subprocess.PIPE) as process:
        yield process.stdin
    if process.returncode:
        raise subprocess.CalledProcessError(process.returncode, command)


def video(panel, icon, directory):
    field = ART["Field"](icon, HEIGHT)
    logo = ART["lockup"](panel, VERSION, HEIGHT)
    with ExitStack() as stack:
        tracks = []
        for lang in ("en", "zh"):
            path = directory / f"pvisor-{VERSION}-{lang}.mp4"
            tracks.append((stack.enter_context(encoder(path)), captions(lang == "zh")))
        for number in range(40 * FPS):
            time = number / FPS
            shot = min(int(time // 5), len(SHOTS))
            seconds = time - shot * 5
            frame = field.render(signal(shot, seconds))
            frame.paste(logo, mask=logo)
            fade_in = smooth(seconds / 0.65) if shot else 1
            fade_out = smooth((5 - seconds) / 0.45) if shot < len(SHOTS) else 1
            for stream, layers in tracks:
                image = frame.copy()
                layer = layers[shot]
                mask = layer.getchannel("A").point(lambda a: a * fade_in * fade_out)
                image.paste(layer, (0, round(18 * (fade_out - fade_in))), mask)
                stream.write(image.tobytes())


def web_assets(lang):
    """Keep a smaller, localized stream and poster alongside each media kit."""
    assets = OUT.parents[2] / "docs/src" / lang / "community/assets"
    assets.mkdir(exist_ok=True)
    name = f"pvisor-{VERSION}"
    with Image.open(OUT / f"{name}-{lang}.png") as poster:
        cover = Image.new("RGB", (1280, HEIGHT), "white")
        cover.paste(poster, (0, (HEIGHT - poster.height) // 2))
        cover.save(assets / f"{name}.webp", quality=90)
    subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-y",
            "-i",
            str(OUT / f"{name}-{lang}.mp4"),
            "-vf",
            "scale=960:540",
            "-c:v",
            "libx264",
            "-crf",
            "24",
            "-movflags",
            "+faststart",
            "-an",
            str(assets / f"{name}.mp4"),
        ],
        check=True,
    )


if __name__ == "__main__":
    panel, icon = ART["marks"]()
    field = ART["Field"](icon)
    with TemporaryDirectory(dir=OUT) as temp:
        directory = Path(temp)
        for lang in ("en", "zh"):
            poster = ART["poster"](panel, field, lang == "zh", VERSION)
            poster.save(directory / f"pvisor-{VERSION}-{lang}.png", optimize=True)
        video(panel, icon, directory)
        for media in directory.iterdir():
            media.replace(OUT / media.name)
    for lang in ("en", "zh"):
        web_assets(lang)
