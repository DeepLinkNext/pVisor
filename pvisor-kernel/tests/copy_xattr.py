"""Exercise OverlayFS listxattr under fragmented guest memory (run inside the guest)."""

import shutil
import tempfile
from pathlib import Path


def main():
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        source = Path(tmp) / "source"
        source.mkdir()
        for index in range(10_000):
            (source / f"sample-{index:05}.jsonl").write_bytes(b"x" * (94_000 + index))
        for batch in range(2):
            target = Path(tmp) / str(batch)
            target.mkdir()
            for index in range(10_000):
                name = f"sample-{index:05}.jsonl"
                shutil.copy2(source / name, target / name)
                if (target / name).stat().st_size != 94_000 + index:
                    raise RuntimeError(f"short copy: {name}")
    print("COPY_XATTR_OK")


if __name__ == "__main__":
    main()
