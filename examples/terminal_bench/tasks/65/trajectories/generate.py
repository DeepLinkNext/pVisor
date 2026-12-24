"""Compile white chess moves into ordered Python regex substitutions."""

import json
from pathlib import Path

ORTHOGONAL = [(0, 1), (0, -1), (1, 0), (-1, 0)]
DIAGONAL = [(x, y) for x in (-1, 1) for y in (-1, 1)]
KNIGHT = [(x, y) for x in (-2, -1, 1, 2) for y in (-2, -1, 1, 2) if abs(x * y) == 2]
EMPTY = r"\."
TARGET = "[.prnbq]"
rules = []


def ray(square, delta):
    row, col = divmod(square, 8)
    dr, dc = delta
    while 0 <= row + dr < 8 and 0 <= col + dc < 8:
        row += dr
        col += dc
        yield row * 8 + col


def pattern(squares):
    """Compact zero-based square constraints; board starts at a8."""
    parts = []
    cursor = 0
    for pos, token in sorted(squares.items()):
        if pos > cursor:
            parts.append(f".{{{pos - cursor}}}")
        parts.append(token)
        cursor = pos + 1
    return "".join(parts)


def attacks(square):
    alternatives = []
    for direction in ORTHOGONAL + DIAGONAL + KNIGHT:
        path = {}
        for pos in ray(square, direction):
            if direction in KNIGHT:
                alternatives.append(pattern({pos: "n"}))
                break
            pieces = "rq" if direction in ORTHOGONAL else "bq"
            if not path:
                pieces += "k"
                if direction in DIAGONAL and direction[0] == -1:
                    pieces += "p"
            alternatives.append(pattern({**path, pos: f"[{pieces}]"}))
            path[pos] = EMPTY
    return "(?:" + "|".join(alternatives) + ")"


def move(
    src,
    dst,
    piece,
    target=TARGET,
    *,
    empty=(),
    extra=None,
    promotion=False,
    ep="-",
    require_ep=None,
    castle=None,
):
    required = {src: f"({piece})", dst: target, **dict.fromkeys(empty, EMPTY)}
    edits = {src: ".", dst: "Q" if promotion else r"\g<1>"}
    guard = ""
    if extra:
        for pos, (before, after) in extra.items():
            required[pos] = before
            edits[pos] = after
    if castle:
        # Test the starting and transit squares before moving both pieces.
        guard = f"(?=.{{65}}[KQkq]*{castle})"
        guard += f"(?!{attacks(src)})(?!{attacks((src + dst) // 2)})"
    regex = r"\A" + guard + "(?=" + pattern(required) + ")"
    fields = []
    cursor, group = 0, 2
    for pos, value in sorted(edits.items()):
        regex += f"(.{{{pos - cursor}}})."
        fields.extend([rf"\g<{group}>", value])
        cursor, group = pos + 1, group + 1
    regex += f"(.{{{64 - cursor}}}) "
    fields.append(rf"\g<{group}> b ")
    rights = {56: "Q", 63: "K", 60: "KQ", 0: "q", 7: "k"}
    lost = rights.get(src, "") + rights.get(dst, "")
    for right in "KQkq":
        group += 1
        regex += f"({right}?)"
        if right not in lost:
            fields.append(rf"\g<{group}>")
    regex += "-? " + (require_ep or r"\S+") + r"(?=\n|$)"
    rules.append((regex, r"\g<0>\n" + "".join(fields) + f" {ep} 0 0"))


def generate():
    rules.clear()
    # Only the original line is eligible for move generation.
    rules.append((r" w ([^ ]+) ([^ ]+) \d+ \d+$", r" \1 \2"))
    rules.append(("/", ""))
    for n in range(1, 9):
        rules.append((str(n) + "(?=[^ ]* )", "." * n))
    for src in range(64):
        for direction in KNIGHT + ORTHOGONAL + DIAGONAL:
            path = []
            for dst in ray(src, direction):
                if direction in KNIGHT:
                    move(src, dst, "N")
                    break
                pieces = "RQ" if direction in ORTHOGONAL else "BQ"
                move(src, dst, "[" + pieces + ("K" if not path else "") + "]", empty=path)
                path.append(dst)
        row, col = divmod(src, 8)
        if not 1 <= row <= 6:
            continue
        move(src, src - 8, "P", EMPTY, promotion=row == 1)
        if row == 6:
            move(src, src - 16, "P", EMPTY, empty=[src - 8], ep=chr(97 + col) + "3")
        for dc in (-1, 1):
            if 0 <= col + dc < 8:
                dst = src - 8 + dc
                move(src, dst, "P", "[prnbq]", promotion=row == 1)
                if row == 3:
                    move(
                        src,
                        dst,
                        "P",
                        EMPTY,
                        extra={src + dc: ("p", ".")},
                        require_ep=chr(97 + col + dc) + "6",
                    )
    move(60, 62, "K", EMPTY, extra={61: (EMPTY, "R"), 63: ("R", ".")}, castle="K")
    move(60, 58, "K", EMPTY, empty=[57], extra={59: (EMPTY, "R"), 56: ("R", ".")}, castle="Q")

    # Filter candidates where the white king would be attacked, including pins.
    for pos in range(64):
        rules.append((rf"\n(?=.{{{pos}}}K)(?={attacks(pos)})[^\n]*", ""))
    rules.append((r"\A[^\n]*\n?", ""))
    rules.append((" b  ", " b - "))
    rules.append((r"(?m)^" + "(.{8})" * 8, "/".join(rf"\g<{i}>" for i in range(1, 9))))
    for n in range(8, 0, -1):
        rules.append((rf"\.{{{n}}}", str(n)))
    return rules


if __name__ == "__main__":
    Path("re.json").write_text(json.dumps(generate(), separators=(",", ":")))
