"""Read Cargo artifact messages and publish native executables and receipts."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Iterable
from pathlib import Path

import firmware

ROOT = Path(__file__).resolve().parents[2]
INVENTORY = Path(__file__).with_name("product-binaries.txt")
PRODUCT = [line.split() for line in INVENTORY.read_text().splitlines()]
CLI_BINARIES = tuple(name for component, name in PRODUCT if component == "cli")
if not CLI_BINARIES or len(set(CLI_BINARIES)) != len(PRODUCT):
    raise ValueError("expected unique CLI binaries")
RECEIPT = "libkrunfw.SOURCE"


def cargo_artifacts(
    lines: Iterable[str], expected: tuple[str, ...], *, init_sha256: str | None = None
) -> dict[str, Path]:
    """Use only executables reported by this invocation, never stale output files."""
    binaries = {}
    embedded_init = None
    for line in lines:
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            print(line, end="", file=sys.stderr)
            continue
        if message.get("reason") == "build-script-executed" and init_sha256 is not None:
            snapshot = dict(message["env"]).get("PVISOR_GUEST_BINARY")
            if snapshot:
                embedded_init = firmware.sha256(Path(snapshot))
        if message.get("reason") == "compiler-message":
            rendered = message.get("message", {}).get("rendered")
            if rendered:
                print(rendered, end="", file=sys.stderr)
        if message.get("reason") != "compiler-artifact":
            continue
        executable = message.get("executable")
        target = message.get("target", {})
        name = target.get("name")
        if executable and name in expected and "bin" in target.get("kind", []):
            binaries[name] = Path(executable)
    if embedded_init != init_sha256:
        raise RuntimeError("Cargo did not embed the selected guest init")
    return binaries


def require_binaries(binaries: dict[str, Path], expected: tuple[str, ...]) -> None:
    missing = sorted(set(expected) - binaries.keys())
    if missing:
        raise RuntimeError(f"Cargo did not report expected binaries: {', '.join(missing)}")


def copy_artifact(source: Path, destination: Path) -> None:
    """Replace a built artifact without truncating an executable still in use."""
    with tempfile.TemporaryDirectory(prefix=f".{destination.name}-", dir=destination.parent) as tmp:
        staged = Path(tmp) / destination.name
        shutil.copy2(source, staged)
        os.replace(staged, destination)


def sign_macos(path: Path) -> None:
    entitlements = ROOT / "crates/pvisor/macos-hypervisor.entitlements"
    subprocess.run(
        ["codesign", "--force", "--sign", "-", "--entitlements", str(entitlements), str(path)],
        check=True,
    )


def product_receipt(linux: str, native: Path) -> str:
    record = json.loads(linux)
    record["rust_native_kernel"] = firmware.native_source_record(native)
    return json.dumps(record, indent=2, sort_keys=True) + "\n"


def publish(
    root: Path,
    target: str,
    profile: str,
    component: str,
    inputs: Path | None,
    messages: Iterable[str],
) -> None:
    """Publish the product manifest last. Legacy profile paths remain executable."""
    expected = {
        "product": CLI_BINARIES,
        "shim": ("containerd-shim-pvisor-v2",),
        "shim-vm": ("containerd-shim-pvisor-v2",),
        "init": ("pvisor-init",),
    }[component]
    init = None
    if component in ("product", "shim-vm"):
        init = Path(os.environ["PVISOR_BUILD_GUEST_INIT"])
    init_sha256 = firmware.sha256(init) if init is not None else None
    binaries = cargo_artifacts(messages, expected, init_sha256=init_sha256)
    require_binaries(binaries, expected)
    for binary in binaries.values():
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise RuntimeError(f"Missing executable: {binary}")

    output = root / profile
    output.mkdir(parents=True, exist_ok=True)
    product = root / "product" / profile
    with tempfile.TemporaryDirectory(dir=root, prefix=".publish-") as directory:
        staged = Path(directory)
        for name, source in binaries.items():
            path = staged / name
            shutil.copy2(source, path)
            if target == "aarch64-apple-darwin":
                sign_macos(path)
                subprocess.run(["codesign", "--verify", "--strict", str(path)], check=True)

        if init is not None:
            if not inputs:
                raise RuntimeError("Missing guest inputs")
            linux = (inputs / "linux.path").read_text().rstrip("\n")
            native = Path((inputs / "rngk.path").read_text().rstrip("\n"))
            receipt = product_receipt((inputs / "linux.SOURCE").read_text(), native)
            (staged / RECEIPT).write_text(receipt)
            for parent in {binary.parent for binary in binaries.values()} - {output}:
                copy_artifact(staged / RECEIPT, parent / RECEIPT)

        if component == "product":
            product.mkdir(parents=True, exist_ok=True)
            manifest = {
                "schema_version": 1,
                "profile": profile,
                "target": target,
                "guest": {
                    "linux": linux,
                    "rngk": str(native),
                    "init": str(init),
                    "init_sha256": init_sha256,
                },
                "sha256": {name: firmware.sha256(staged / name) for name in (*expected, RECEIPT)},
            }
            for name in manifest["sha256"]:
                copy_artifact(staged / name, product / name)
            (staged / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
            os.replace(staged / "manifest.json", product / "manifest.json")

        for path in staged.iterdir():
            os.replace(path, output / path.name)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", choices=("debug", "release", "performance"))
    parser.add_argument("component", choices=("product", "shim", "shim-vm", "init"))
    parser.add_argument("inputs")
    args = parser.parse_args()
    publish(
        Path(os.environ["CARGO_TARGET_DIR"]),
        os.environ["PVISOR_TARGET"],
        args.profile,
        args.component,
        Path(args.inputs) if args.inputs else None,
        sys.stdin,
    )


if __name__ == "__main__":
    main()
