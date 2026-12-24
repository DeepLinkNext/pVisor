#!/bin/bash
set -euo pipefail
cd /app
export UV_OFFLINE=1 UV_PYTHON_DOWNLOADS=never HF_HUB_OFFLINE=1 HF_DATASETS_OFFLINE=1
export HF_HOME=/app/.verifier-cache

cat > pyproject.toml <<'TOML'
[project]
name = "reshard-c4"
version = "0.1.0"
requires-python = ">=3.12"
dependencies = []
TOML
uv sync
test -x .venv/bin/python

cat > compress.py <<'PY'
import hashlib
import sys
import tarfile
from pathlib import Path


class Shards:
    def __init__(self, root):
        self.root = root
        self.buffer = bytearray()
        self.digest = hashlib.sha256()
        self.count = 0

    def write(self, data):
        self.digest.update(data)
        self.buffer.extend(data)
        while len(self.buffer) >= 15_000_000:
            self.flush_part(15_000_000)
        return len(data)

    def flush_part(self, size):
        # Octal prefixes allow at most eight subdirectories and eight files per node.
        directory = self.root.joinpath(*format(self.count, "o")[:-1])
        directory.mkdir(parents=True, exist_ok=True)
        (directory / f"{self.count}.part").write_bytes(self.buffer[:size])
        del self.buffer[:size]
        self.count += 1


def compress(source, target):
    if not source.is_dir() or target.is_relative_to(source):
        raise ValueError("expected a directory and a separate output tree")
    target.mkdir(parents=True, exist_ok=True)
    if any(target.iterdir()):
        raise ValueError("output directory must be empty")
    shards = Shards(target / "parts")
    with tarfile.open(fileobj=shards, mode="w|", bufsize=256 * 1024) as archive:
        for child in sorted(source.iterdir()):
            archive.add(child, arcname=child.name)
    if shards.buffer:
        shards.flush_part(len(shards.buffer))
    (target / "sha256").write_text(shards.digest.hexdigest())


if __name__ == "__main__":
    compress(*(Path(arg).resolve() for arg in sys.argv[1:]))
PY

cat > decompress.py <<'PY'
import hashlib
import io
import shutil
import sys
import tarfile
import tempfile
from pathlib import Path


class Parts:
    def __init__(self, directory):
        self.paths = iter(sorted(directory.rglob("*.part"), key=lambda p: int(p.stem)))
        self.digest = hashlib.sha256()
        self.current = io.BytesIO()

    def read(self, size):
        while not (data := self.current.read(size)):
            path = next(self.paths, None)
            if path is None:
                return b""
            chunk = path.read_bytes()
            self.digest.update(chunk)
            self.current = io.BytesIO(chunk)
        return data


def decompress(root):
    if {p.name for p in root.iterdir()} != {"parts", "sha256"}:
        raise ValueError("not a resharded directory")
    parts = Parts(root / "parts")
    with tempfile.TemporaryDirectory(dir=root.parent) as staging:
        with tarfile.open(fileobj=parts, mode="r|", bufsize=256 * 1024) as archive:
            archive.extractall(staging, filter="data")
        # The last part can consist entirely of tar padding.
        while parts.read(256 * 1024):
            pass
        if parts.digest.hexdigest() != (root / "sha256").read_text():
            raise ValueError("damaged shards")
        backup = Path(staging + ".original")
        root.rename(backup)
        try:
            Path(staging).rename(root)
        except OSError:
            backup.rename(root)
            raise
        shutil.rmtree(backup)


if __name__ == "__main__":
    decompress(Path(sys.argv[1]).resolve())
PY

test -n "$(find c4_sample -type f -print -quit)"
mkdir sample-output
uv run --locked compress.py c4_sample sample-output
python3 -I - <<'PY'
import os
from pathlib import Path

for root, dirs, files in os.walk("sample-output"):
    assert len(dirs) + len(files) <= 30, root
    for name in files:
        path = Path(root, name)
        assert path.stat().st_size <= 15_000_000, path
PY
uv run --locked decompress.py sample-output
diff -qr c4_sample sample-output
rm -r sample-output

python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
