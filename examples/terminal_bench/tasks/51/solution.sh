#!/bin/bash
set -euo pipefail
cd /app

# Pin the verifier's three reference files before making any substitutions.
sha256sum -c - <<'SHA'
7bf7dbe58dbbfb08b6a652c547daa09a57cdbccc0fd18141b4968756061326a3  input.tex
6c07d3203fdc3fc54317fafeee9d19b576418c9de2e142a599814b2f6cb32b2f  main.tex
bc8f7cf4b41914be036e6d4666e1550971d39b2f23b7e69e3e975f4bdb387be6  synonyms.txt
SHA
mkdir -p /tests
cp main.tex input.tex synonyms.txt /tests/

python3 -I - <<'PY'
import random
import re
import subprocess
from pathlib import Path

families = {}
for line in Path("synonyms.txt").read_text().splitlines():
    words = line.split(", ")
    for word in words:
        families[word] = words

# Each paragraph occupies one line. Keep punctuation, whitespace and TeX dashes.
source = Path("input.tex")
lines = source.read_text().splitlines(keepends=True)
rows = [re.split(r"(\w+(?:['-]\w+)*)", line) for line in lines]
positions = [[i for i, word in enumerate(row) if word in families] for row in rows]
rng = random.Random(0)
best = {}
for attempt in range(500):
    if attempt:
        source.write_text("".join("".join(row) for row in rows))
    subprocess.run(["/usr/bin/pdflatex", "-interaction=nonstopmode", "-halt-on-error",
                    "main.tex"], check=True, stdout=subprocess.DEVNULL, timeout=30)
    log = Path("main.log").read_text()
    if r"Overfull \hbox" not in log:
        print(f"pdflatex: no overfull hboxes after {attempt} revisions")
        break

    widths = {}
    for warning in log.split(r"Overfull \hbox")[1:]:
        match = re.match(r" \(([\d.]+)pt too wide\) in paragraph at lines (\d+)", warning)
        if not match:
            raise ValueError(warning[:120])
        widths.setdefault(int(match[2]) - 1, []).append(float(match[1]))

    # Retain improvements independently so fixed paragraphs stay fixed.
    for index, sizes in widths.items():
        score = len(sizes), sum(sizes)
        if index not in best or score < best[index][0]:
            best[index] = score, rows[index]
        row = best[index][1].copy()
        eligible = positions[index]
        for i in rng.sample(eligible, rng.randint(1, min(4, len(eligible)))):
            row[i] = rng.choice([w for w in families[row[i]] if w != row[i]])
        rows[index] = row
else:
    raise RuntimeError(f"unresolved overfull hboxes: {widths}")
PY

# Require fresh evidence from the official recompilation.
rm main.log main.pdf
DEBIAN_FRONTEND=noninteractive python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
test -s main.pdf
