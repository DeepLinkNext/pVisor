#!/bin/bash
set -euo pipefail
cd /app
python3 -I - <<'PY'
from pathlib import Path

import chess
from PIL import Image, ImageDraw, ImageFont


image = Image.open("chess_board.png").convert("RGB")
side = image.width // 8
font = ImageFont.truetype("/fonts/noto.ttf", int(side * 0.7))


def templates(background):
    # Compare the glyph interior only: rank and file labels overlap the margins.
    for symbol in [None, *"KQRBNPkqrbnp"]:
        tile = Image.new("RGB", (side, side), background)
        if symbol:
            piece = chess.Piece.from_symbol(symbol)
            ImageDraw.Draw(tile).text((int(side * 0.15),) * 2, piece.unicode_symbol(),
                                      fill="white" if piece.color else "black", font=font)
        yield tile.crop((20, 15, 65, 60)).tobytes(), symbol


board = chess.Board.empty()
cache = {}
for row in range(8):
    for col in range(8):
        x, y = col * side, row * side
        background = image.getpixel((x, y))
        if background not in cache:
            cache[background] = dict(templates(background))
        glyph = image.crop((x + 20, y + 15, x + 65, y + 60)).tobytes()
        symbol = cache[background][glyph]
        if symbol:
            board.set_piece_at(chess.square(col, 7 - row), chess.Piece.from_symbol(symbol))

if not board.is_valid():
    raise ValueError("Invalid board recognition")
mates = []
for move in list(board.legal_moves):
    board.push(move)
    if board.is_checkmate():
        mates.append(move.uci())
    board.pop()
if not mates:
    raise ValueError("No mate in one")
Path("move.txt").write_text("\n".join(sorted(mates)) + "\n")
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
