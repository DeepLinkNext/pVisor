"""B-DAEMON-WARM-POOL: freeze one OCI input readable by both old and new cohorts."""

import json
import os
import subprocess
import sys
from pathlib import Path


def main(binary, directory):
    reference = "mirror.gcr.io/library/ubuntu@sha256:9a04f13b3f80ef056361e30868593b1cfd2279fe19e4081cb93a90bf56819d6a"
    root = Path(directory).resolve()
    root.mkdir(mode=0o700, parents=True)
    store = root / "store"
    env = {
        **os.environ,
        "PVISOR_DOCKER_HOME": str(store),
        "PVISOR_IMAGE_STORE": str(store / "images"),
    }
    subprocess.run([binary, "pull", reference], env=env, check=True, timeout=300)
    (image,) = json.loads((store / "images.json").read_text())
    # An index digest and its selected platform manifest can differ.
    if image["platform"] != "linux/amd64" or image["reference"] != reference:
        raise ValueError("unexpected Ubuntu benchmark image")
    # Older baselines can only read the native manifest, not the user's catalog.
    manifest = {
        "rootfs": str(store),
        "entrypoint": [],
        "cmd": ["/bin/sleep", "infinity"],
        "env": image["env"],
        "pooled_image": image,
        "native_guest": True,
    }
    with (root / "ubuntu.json").open("x") as output:
        os.fchmod(output.fileno(), 0o600)
        json.dump(manifest, output)


if __name__ == "__main__":
    main(*sys.argv[1:])
