#!/usr/bin/env python3
"""Export a trusted host-loadable library as a PVISOR_KRUNFW_KERNEL_BUNDLE directory."""

from __future__ import annotations

import argparse
import ctypes
import json
from pathlib import Path


def extract(source: Path, destination: Path) -> None:
    library = ctypes.CDLL(str(source))
    get_kernel = library.krunfw_get_kernel
    get_kernel.argtypes = [ctypes.POINTER(ctypes.c_size_t)] * 3
    get_kernel.restype = ctypes.c_void_p

    guest_addr = ctypes.c_size_t()
    entry_addr = ctypes.c_size_t()
    size = ctypes.c_size_t()
    pointer = get_kernel(
        ctypes.byref(guest_addr),
        ctypes.byref(entry_addr),
        ctypes.byref(size),
    )
    if not pointer or not size.value:
        raise RuntimeError("krunfw_get_kernel returned an empty kernel bundle")

    destination.mkdir(parents=True, exist_ok=True)
    if any(destination.iterdir()):
        raise FileExistsError(f"expected an empty bundle directory: {destination}")
    with (destination / "kernel.bin").open("xb") as payload:
        payload.write(ctypes.string_at(pointer, size.value))
    metadata = {"guest_addr": guest_addr.value, "entry_addr": entry_addr.value, "size": size.value}
    with (destination / "kernel.json").open("x", encoding="utf-8") as output:
        json.dump(metadata, output, indent=2)
        output.write("\n")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("libkrunfw", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    destination = args.destination.resolve()
    extract(args.libkrunfw.resolve(strict=True), destination)
    print(destination)


if __name__ == "__main__":
    main()
