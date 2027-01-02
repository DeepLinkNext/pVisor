"""Stage verified mise products for setuptools, or build a standalone PEP 517 wheel."""

from __future__ import annotations

import json
import os
import platform
import shlex
import shutil
import stat
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping

import artifacts
import firmware as firmware_build
from artifacts import CLI_BINARIES, RECEIPT
from artifacts import sign_macos as _sign_macos_pvisor
from setuptools import build_meta as setuptools_backend

ROOT = Path(__file__).resolve().parents[2]
WHEEL_DATA = ROOT / "target" / "wheel-data"
EXPECTED_BINARIES = CLI_BINARIES


@dataclass(frozen=True)
class BuildOptions:
    target: str | None = None
    profile: str = "release"
    target_dir: str | None = None
    locked: bool = True
    frozen: bool = False
    offline: bool = False
    jobs: str | None = None
    bundle_firmware: bool = True
    use_product: bool = False


def _setting(config: Mapping[str, Any] | None, name: str) -> str | None:
    if not config:
        return None
    value = config.get(name)
    if value is None:
        value = config.get(f"--{name}")
    if isinstance(value, list):
        value = value[-1] if value else None
    return None if value is None else str(value)


def _bool_setting(config: Mapping[str, Any] | None, name: str, *, default: bool) -> bool:
    value = _setting(config, name)
    if value is None:
        return default
    normalized = value.strip().lower()
    if normalized in {"1", "true", "yes", "on"}:
        return True
    if normalized in {"0", "false", "no", "off"}:
        return False
    raise RuntimeError(f"{name} must be a boolean, got {value!r}")


def _normalize_target(target: str | None) -> str | None:
    if target is None:
        machine = platform.machine().lower()
        if sys.platform == "linux" and machine in {"x86_64", "amd64"}:
            return "x86_64-unknown-linux-musl"
        if sys.platform == "linux" and machine in {"arm64", "aarch64"}:
            return "aarch64-unknown-linux-musl"
        if sys.platform == "darwin" and machine in {"arm64", "aarch64"}:
            return None
        raise RuntimeError(f"wheel CLI staging is not supported on host {sys.platform}/{machine}")
    if target == "x86_64":
        return "x86_64-unknown-linux-musl"
    if target in ("arm64", "aarch64"):
        return "aarch64-apple-darwin" if sys.platform == "darwin" else "aarch64-unknown-linux-musl"
    if target not in firmware_build.PRODUCT_TARGETS:
        raise RuntimeError(f"unsupported wheel target {target!r}")
    return target


def options_from_build_backend(
    config_settings: Mapping[str, Any] | None,
    *,
    editable: bool,
) -> BuildOptions:
    """Resolve Cargo options for the setuptools-backed PEP 517 build."""
    default_profile = "dev" if editable else "release"
    target = _setting(config_settings, "cargo-target") or os.getenv("CARGO_BUILD_TARGET")
    target_dir = _setting(config_settings, "cargo-target-dir") or os.getenv("CARGO_TARGET_DIR")
    return BuildOptions(
        target=_normalize_target(target),
        profile=_setting(config_settings, "cargo-profile") or default_profile,
        target_dir=target_dir,
        locked=_bool_setting(config_settings, "cargo-locked", default=True),
        frozen=_bool_setting(config_settings, "cargo-frozen", default=False),
        offline=_bool_setting(config_settings, "cargo-offline", default=False),
        jobs=_setting(config_settings, "cargo-jobs"),
        bundle_firmware=_bool_setting(config_settings, "bundle-firmware", default=not editable),
        use_product=_bool_setting(config_settings, "pvisor-product", default=False),
    )


def _cargo_command(options: BuildOptions) -> list[str]:
    """Source distributions can be built without mise."""
    target = (
        _normalize_target(options.target)
        if options.target is not None or sys.platform == "linux"
        else None
    )
    command = [
        "cargo",
        "zigbuild" if target == "x86_64-unknown-linux-musl" else "build",
        "--profile",
        options.profile,
        "--message-format=json-render-diagnostics",
    ]
    for package in ("pvisor-cli", "pvisor-agent", "pvisor-replay"):
        command.extend(("-p", package))
    for name in CLI_BINARIES:
        command.extend(("--bin", name))
    command.extend(("--features", "pvisor-cli/gateway"))
    if target is not None:
        command.extend(("--target", target))
    if options.target_dir is not None:
        command.extend(("--target-dir", options.target_dir))
    if options.frozen:
        command.append("--frozen")
    elif options.locked:
        command.append("--locked")
    if options.offline:
        command.append("--offline")
    if options.jobs is not None:
        command.extend(("--jobs", options.jobs))
    return command


def _prepare_zig_file_limit() -> None:
    import resource

    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    desired = 16_384
    if soft == resource.RLIM_INFINITY or soft >= desired:
        return
    available = desired if hard == resource.RLIM_INFINITY else min(desired, hard)
    if available <= soft:
        return
    try:
        resource.setrlimit(resource.RLIMIT_NOFILE, (available, hard))
    except (OSError, ValueError) as error:
        raise RuntimeError(
            f"Cannot raise the Zig build open-file limit from {soft} to {available} "
            f"(hard limit {hard}); increase the build process's open-file limit"
        ) from error
    print(f"Zig build open-file limit: {soft} -> {available}", file=sys.stderr)


def _is_macos(options: BuildOptions) -> bool:
    return options.target == "aarch64-apple-darwin" or (
        options.target is None and sys.platform == "darwin"
    )


def _resolve_firmware(options: BuildOptions) -> firmware_build.ResolvedFirmware:
    target = (
        _normalize_target(options.target)
        if options.target is not None
        else "aarch64-apple-darwin"
        if _is_macos(options)
        else firmware_build.host_target()
    )
    assert target is not None
    resolved = firmware_build.resolve_firmware(
        target,
        target_dir=options.target_dir,
        jobs=options.jobs,
        offline=options.offline or options.frozen,
    )
    native = firmware_build.prepare_native_kernel(
        target,
        target_dir=options.target_dir,
        jobs=options.jobs,
        offline=options.offline or options.frozen,
    )
    if native is None:
        return resolved
    return resolved._replace(
        native_bundle=native,
        source_record=artifacts.product_receipt(resolved.source_record, native),
    )


def _build(
    options: BuildOptions,
    *,
    firmware: firmware_build.ResolvedFirmware | None = None,
) -> dict[str, Path]:
    firmware = firmware if firmware is not None else _resolve_firmware(options)
    command = _cargo_command(options)
    print(f"Building pVisor CLI: {shlex.join(command)}", file=sys.stderr)
    build_env = os.environ.copy()
    for selector in (
        "PVISOR_LIBKRUNFW_PATH",
        "PVISOR_KRUNFW_PATH",
        "PVISOR_KRUNFW_KERNEL_BUNDLE",
        "PVISOR_BUILD_NATIVE_KERNEL_BUNDLE",
        "PVISOR_BUILD_GUEST_INIT",
    ):
        build_env.pop(selector, None)
    build_env.update(firmware.cargo_env)
    if command[1] == "zigbuild":
        _prepare_zig_file_limit()
    process = subprocess.Popen(command, cwd=ROOT, env=build_env, stdout=subprocess.PIPE, text=True)
    assert process.stdout is not None
    binaries = artifacts.cargo_artifacts(process.stdout, CLI_BINARIES)
    return_code = process.wait()
    if return_code != 0:
        raise subprocess.CalledProcessError(return_code, command)
    artifacts.require_binaries(binaries, CLI_BINARIES)
    for directory in {path.parent for path in binaries.values()}:
        (directory / RECEIPT).write_text(firmware.source_record)
    return binaries


def _product(options: BuildOptions) -> tuple[Path, dict[str, str]]:
    profile = "debug" if options.profile == "dev" else options.profile
    if profile not in ("debug", "release", "performance"):
        raise RuntimeError(f"Unsupported product profile: {profile}")
    directory = Path(options.target_dir or ROOT / "target") / "product" / profile
    manifest = json.loads((directory / "manifest.json").read_text())
    if (
        manifest.get("schema_version") != 1
        or manifest.get("target") != (options.target or firmware_build.host_target())
        or manifest.get("profile") != profile
        or set(manifest.get("sha256", {})) != {*CLI_BINARIES, RECEIPT}
    ):
        raise RuntimeError(f"Incompatible native product: {directory}")
    return directory, manifest["sha256"]


def stage_wheel_binaries(options: BuildOptions) -> Path:
    """Only an explicit opt-in may consume a prebuilt product. Never fall back on mismatch."""
    if options.use_product:
        directory, hashes = _product(options)
        binaries = {name: directory / name for name in CLI_BINARIES}
        receipt = (directory / RECEIPT).read_text()
    else:
        firmware = _resolve_firmware(options)
        binaries = _build(options, firmware=firmware)
        receipt = firmware.source_record
    scripts = WHEEL_DATA / "scripts"
    scripts.mkdir(parents=True, exist_ok=True)
    staged = WHEEL_DATA / f".scripts-{os.getpid()}"
    backup = WHEEL_DATA / f".scripts-old-{os.getpid()}"
    shutil.rmtree(staged, ignore_errors=True)
    shutil.rmtree(backup, ignore_errors=True)
    staged.mkdir()
    try:
        for name in CLI_BINARIES:
            destination = staged / name
            shutil.copy2(binaries[name], destination)
            destination.chmod(
                destination.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH
            )
        if options.bundle_firmware:
            (staged / RECEIPT).write_text(receipt, encoding="utf-8")
        if options.use_product:
            for path in staged.iterdir():
                if firmware_build.sha256(path) != hashes[path.name]:
                    raise RuntimeError(f"Native product checksum mismatch: {path.name}")
        elif _is_macos(options):
            for name in CLI_BINARIES:
                _sign_macos_pvisor(staged / name)
        os.replace(scripts, backup)
        try:
            os.replace(staged, scripts)
        except BaseException:
            os.replace(backup, scripts)
            raise
        shutil.rmtree(backup, ignore_errors=True)
        return scripts
    finally:
        shutil.rmtree(staged, ignore_errors=True)


def _without_native_scripts(hook, *args):
    previous = os.environ.get("PVISOR_SETUP_SKIP_NATIVE_SCRIPTS")
    os.environ["PVISOR_SETUP_SKIP_NATIVE_SCRIPTS"] = "1"
    try:
        return hook(*args)
    finally:
        if previous is None:
            os.environ.pop("PVISOR_SETUP_SKIP_NATIVE_SCRIPTS", None)
        else:
            os.environ["PVISOR_SETUP_SKIP_NATIVE_SCRIPTS"] = previous


def build_wheel(
    wheel_directory: str,
    config_settings: Mapping[str, Any] | None = None,
    metadata_directory: str | None = None,
) -> str:
    stage_wheel_binaries(options_from_build_backend(config_settings, editable=False))
    return setuptools_backend.build_wheel(wheel_directory, config_settings, metadata_directory)


def build_editable(
    wheel_directory: str,
    config_settings: Mapping[str, Any] | None = None,
    metadata_directory: str | None = None,
) -> str:
    return _without_native_scripts(
        setuptools_backend.build_editable,
        wheel_directory,
        config_settings,
        metadata_directory,
    )


def build_sdist(
    sdist_directory: str,
    config_settings: Mapping[str, Any] | None = None,
) -> str:
    return _without_native_scripts(setuptools_backend.build_sdist, sdist_directory, config_settings)


def prepare_metadata_for_build_wheel(
    metadata_directory: str,
    config_settings: Mapping[str, Any] | None = None,
) -> str:
    return _without_native_scripts(
        setuptools_backend.prepare_metadata_for_build_wheel,
        metadata_directory,
        config_settings,
    )


prepare_metadata_for_build_editable = prepare_metadata_for_build_wheel
get_requires_for_build_wheel = setuptools_backend.get_requires_for_build_wheel
get_requires_for_build_editable = setuptools_backend.get_requires_for_build_editable
get_requires_for_build_sdist = setuptools_backend.get_requires_for_build_sdist
