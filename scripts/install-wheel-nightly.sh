#!/usr/bin/env bash
# Install the latest pVisor nightly wheel from GitHub Releases (tag: nightly).
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install-wheel-nightly.sh | bash
#
# Environment:
#   PYTHON                   Python interpreter (default: python3)
#   PVISOR_GITHUB_REPO   owner/repo (default: DeepLinkNext/pVisor)
#   PVISOR_NIGHTLY_TAG   release tag (default: nightly)

set -euo pipefail

REPO="${PVISOR_GITHUB_REPO:-DeepLinkNext/pVisor}"
TAG="${PVISOR_NIGHTLY_TAG:-nightly}"
PYTHON="${PYTHON:-python3}"

if ! command -v "$PYTHON" >/dev/null 2>&1; then
  echo "error: Python not found ($PYTHON)" >&2
  exit 1
fi

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) platform_re='manylinux[0-9_.a-zA-Z]+_x86_64' ;;

  Darwin-arm64) platform_re='macosx[0-9_.a-zA-Z]+_arm64' ;;
  *)
    echo "error: unsupported platform $(uname -s)-$(uname -m)" >&2
    exit 1
    ;;
esac

if ! "$PYTHON" -c 'import sys; sys.exit(sys.version_info < (3, 10))'; then
  echo "error: pVisor wheels require Python 3.10+; got $("$PYTHON" --version)" >&2
  exit 1
fi
api="https://api.github.com/repos/${REPO}/releases/tags/${TAG}"

echo "Fetching nightly release assets from ${REPO} (tag=${TAG})..." >&2

# A helper file avoids Bash 5.2 heredoc parsing failures inside command substitution.
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cat > "$work/download.py" <<'PY'
import hashlib
import json
import re
import sys
import urllib.error
import urllib.request
from pathlib import Path

api, platform_pattern, repo, tag, work = sys.argv[1:]
wheel_re = re.compile(r"pvisor_sandbox-[0-9][a-zA-Z0-9.+!_]*-py3-none-" + platform_pattern + r"\.whl")

req = urllib.request.Request(api, headers={"Accept": "application/vnd.github+json"})
try:
    with urllib.request.urlopen(req, timeout=60) as resp:
        data = json.load(resp)
except urllib.error.HTTPError as e:
    if e.code == 404:
        sys.exit(
            "nightly release not found — wait for the Nightly Build workflow on main, "
            f"or open https://github.com/{repo}/actions/workflows/nightly.yml"
        )
    raise

assets = data.get("assets", [])
wheels = [asset for asset in assets if wheel_re.fullmatch(asset["name"])]
if not wheels:
    sys.exit(
        f"no platform wheel for {platform_pattern} in nightly release — "
        f"check https://github.com/{repo}/releases/tag/{tag}"
    )
if len(wheels) != 1:
    sys.exit("ambiguous platform wheel in nightly release")
indexes = [asset for asset in assets if asset["name"] == "SHA256SUMS"]
if len(indexes) != 1:
    sys.exit("expected one SHA256SUMS asset")


def download(asset):
    url = asset["browser_download_url"]
    if not url.startswith("https://"):
        sys.exit("release asset requires HTTPS")
    return urllib.request.urlopen(url, timeout=180)


wheel = wheels[0]
name = wheel["name"]
with download(indexes[0]) as stream:
    manifest = stream.read(65537)
if len(manifest) > 65536:
    sys.exit("oversized SHA256SUMS")
checksums = {}
for line in manifest.decode("ascii").splitlines():
    match = re.fullmatch(r"([0-9a-fA-F]{64})  ([A-Za-z0-9_.+-]+)", line)
    if not match or match[2] in checksums:
        sys.exit("invalid or duplicate SHA256SUMS entry")
    checksums[match[2]] = match[1].lower()
if name not in checksums:
    sys.exit(f"missing SHA256SUMS entry for {name}")

path = Path(work) / name
digest = hashlib.sha256()
with download(wheel) as stream, path.open("xb") as output:
    while chunk := stream.read(1024 * 1024):
        digest.update(chunk)
        output.write(chunk)
if digest.hexdigest() != checksums[name]:
    sys.exit(f"checksum mismatch for {name}")
print(path)
PY

wheel="$("$PYTHON" - "$api" "$platform_re" "$REPO" "$TAG" "$work" < "$work/download.py")"

echo "Installing verified ${wheel##*/}" >&2
"$PYTHON" -m pip install --no-index --no-deps --force-reinstall "$wheel"
"$PYTHON" -c "import pvisor; print('pVisor', pvisor.__version__)"

scripts_dir="$("$PYTHON" -c 'import sysconfig; print(sysconfig.get_path("scripts"))')"
binaries=(pvisor pvisor-replay pvisor-daemon)
for binary in "${binaries[@]}"; do
  if [ ! -x "$scripts_dir/$binary" ]; then
    echo "error: wheel did not install executable $scripts_dir/$binary" >&2
    exit 1
  fi
  "$scripts_dir/$binary" --version
done
echo "CLI component set installed in $scripts_dir" >&2
case ":$PATH:" in
  *":$scripts_dir:"*) ;;
  *) echo "Add it to PATH: export PATH=\"$scripts_dir:\$PATH\"" >&2 ;;
esac
