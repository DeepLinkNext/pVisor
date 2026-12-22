#!/bin/bash
set -euo pipefail
cd /app

# The upstream verifier restores both originals before compiling its decoder.
echo '7f8d9ef66943f912a217aa48f4ef5efc967b44c2b21d0f56df029b5ab413f62a  decomp.c' | sha256sum -c -
echo '0fc483d0fb31128dfa41ed11adca56c88688888189826ef9daeafd7559b4fa4e  data.txt' | sha256sum -c -
mkdir /tmp/check
cp decomp.c /tmp/check/original-decomp.c
cp data.txt /tmp/check/original-data.txt
cp /inputs/test_outputs.py /tmp/check/

python3 -I - <<'PY'
from collections import defaultdict
from pathlib import Path


def tokenize(data):
    pos = 0
    while pos < len(data):
        length = 0
        # Copies may overlap: only the first source byte must precede pos.
        while pos + length < len(data):
            start = data.rfind(data[pos:pos + length + 1], 0, pos + length)
            if start < 0:
                break
            distance = pos - start
            length += 1
        if length >= 2:
            yield distance, length
            pos += length
        else:
            yield (data[pos],)
            pos += 1


def integer(value, width, context):
    encoded = value + (1 << width)
    bits = encoded.bit_length() - 1
    base = context * 99
    for i in range(width + 1, bits + 2):
        yield base + i, int(i > bits)
    for i in reversed(range(bits)):
        yield base, (encoded >> i) & 1


def stream(tokens):
    yield from integer(len(tokens), 9, 0)
    for token in tokens:
        if len(token) == 2:
            distance, length = token
            yield 1, 1
            yield from integer(distance - 1, 5, 2)
            yield from integer(length - 1, 2, 3)
        else:
            yield 1, 0
            yield 8, 0
            yield from integer(token[0], 4, 9)


def compress(data):
    if b"\0" in data or len(data) >= 10000:
        raise ValueError("input exceeds decoder string limits")
    counts = defaultdict(lambda: [1, 1])
    low, width, size = 0, 1, 0
    for context, bit in stream(list(tokenize(data + b"\0"))):
        if width < 255:
            low *= 255
            width *= 255
            size += 1
        pair = counts[context]
        split = width * pair[0] // sum(pair)
        if bit:
            low += split
            width -= split
        else:
            width = split
        if width == 0:
            raise ValueError("empty coding interval")
        pair[bit] += 1
    # The decoder reads base-255 digits stored as bytes 1..255.
    output = bytearray(size)
    for i in reversed(range(size)):
        low, digit = divmod(low, 255)
        output[i] = digit + 1
    return output


Path("data.comp").write_bytes(compress(Path("data.txt").read_bytes()))
PY
test "$(wc -c < data.comp)" -le 2500
./decomp < data.comp | cmp - data.txt
python3 -I -m pytest -v -p no:cacheprovider /tmp/check/test_outputs.py
