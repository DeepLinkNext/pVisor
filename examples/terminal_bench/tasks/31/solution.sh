#!/bin/bash
set -euo pipefail
cd /app
export OMP_THREAD_LIMIT=1
python3 -I - <<'PY'
import csv
from decimal import Decimal
from io import BytesIO
from pathlib import Path
import re
import shutil
import subprocess

from PIL import Image


def read_text(path):
    if path.suffix.lower() == ".pdf":
        return subprocess.check_output(["pdftotext", "-layout", path, "-"], text=True)
    with Image.open(path) as image:
        image.thumbnail((1800, 4000))
        data = BytesIO()
        image.convert("L").save(data, "PNG")
    return subprocess.check_output(
        ["tesseract", "stdin", "stdout", "-l", "eng", "--psm", "6"],
        input=data.getvalue(),
    ).decode()


def amounts(line):
    for token in re.findall(r"\d+(?:[ ,.]\d{3})*(?:[.,]\d{1,2})?", line):
        token = re.sub(r"[ ,.](?=\d{3}\b)", "", token)
        yield Decimal(token.replace(",", "."))


def invoice(text):
    text = text.lower()
    if not re.search(r"(?m)^\s*invoice\b", text):
        return None

    # Summary tables give net, VAT and gross in adjacent columns.
    summary = text.rpartition("summary")[-1]
    table = re.search(r"\bnet\b.*\bvat\b.*\bgross\b", summary)
    if table:
        for line in reversed(summary[table.end():].splitlines()):
            if "total" not in line and not re.match(r"^\s*\d+\s*%", line):
                continue
            values = list(amounts(line))
            if len(values) >= 3:
                net, tax, gross = values[-3:]
                if net + tax == gross:
                    return gross, tax
        raise ValueError("Cannot reconcile invoice summary")

    tax = Decimal(0)
    vat = re.search(r"(?m)^\s*(?:vat|gst|tax)\b(?!\s+id)(.*)", text)
    if vat:
        tax, = amounts(re.sub(r"\d+(?:[.,]\d+)?\s*%", "", vat[1]))
    for label in (r"(?:grand\s*)?total(?:\s*(?:price|amount))?", r"amount\s+due"):
        match = re.search(rf"(?m)^\s*{label}\b\s*:?\s*(.+)", text)
        if match:
            total, = amounts(match[1])
            return total, tax
    raise ValueError("Missing invoice total")


def process(root):
    invoices, other = root / "invoices", root / "other"
    rows = []
    moves = []
    for path in sorted((root / "documents").iterdir()):
        try:
            result = invoice(read_text(path))
        except ValueError as error:
            raise ValueError(f"{path.name}: {error}") from error
        if result is not None:
            rows.append((path.name, *result))
        moves.append((path, invoices if result is not None else other))

    if not rows:
        raise ValueError("No invoices found")
    invoices.mkdir()
    other.mkdir()
    for path, directory in moves:
        shutil.move(path, directory)
    rows.append(("total", sum(row[1] for row in rows), sum(row[2] for row in rows)))
    with (invoices / "summary.csv").open("w", newline="") as stream:
        writer = csv.writer(stream, lineterminator="\n")
        writer.writerow(["filename", "total_amount", "vat_amount"])
        for name, total, tax in rows:
            writer.writerow([name, f"{total:.2f}", f"{tax:.2f}"])


process(Path.cwd())
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
