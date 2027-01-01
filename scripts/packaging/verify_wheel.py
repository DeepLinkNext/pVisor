#!/usr/bin/env python3
"""Verify that a pVisor wheel installs its complete native CLI set."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import select
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import venv
import zipfile
from email.parser import BytesParser
from pathlib import Path

EXPECTED_BINARIES = (
    "pvisor",
    "pvisor-agent",
    "pvisor-replay",
)
COMPANION_BINARIES = EXPECTED_BINARIES[1:]
FIRMWARE_NAMES = ("libkrunfw.so.5", "libkrunfw.5.dylib")
# Exact public contracts emitted by the runtime being released. Keep the
# acceptance oracle strict when protocol migrations change these versions.
RUN_BUNDLE_SCHEMA_VERSION = 6
STATUS_SCHEMA_VERSION = 3
SEMVER_PRE_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-(alpha|beta|rc)\.([1-9][0-9]*)$"
)
PRE_RELEASE_NAMES = {"alpha": "a", "beta": "b", "rc": "rc"}


def canonical_version(value: str) -> str:
    base, separator, local = value.partition("+")
    match = SEMVER_PRE_RE.fullmatch(base)
    if match is None:
        return value
    major, minor, patch, pre, number = match.groups()
    canonical = f"{major}.{minor}.{patch}{PRE_RELEASE_NAMES[pre]}{number}"
    return f"{canonical}+{local}" if separator else canonical


def expected_binaries(wheel: Path) -> tuple[str, ...]:
    name = wheel.name.lower()
    if ("macosx" in name and "arm64" in name) or ("linux" in name and "x86_64" in name):
        return EXPECTED_BINARIES
    raise RuntimeError(f"unsupported wheel platform: {wheel.name}")


def _assert_static_linux(name: str, executable: Path) -> None:
    headers = _run(["readelf", "-W", "-l", str(executable)])
    dynamic = _run(["readelf", "-W", "-d", str(executable)])
    if "INTERP" in headers or "(NEEDED)" in dynamic:
        raise RuntimeError(
            f"{name} must be fully static: found an ELF interpreter or shared library"
        )


def _wheel_contents(
    wheel: Path,
) -> tuple[str, dict[str, zipfile.ZipInfo], zipfile.ZipInfo | None]:
    with zipfile.ZipFile(wheel) as archive:
        metadata_names = [
            name for name in archive.namelist() if name.endswith(".dist-info/METADATA")
        ]
        if len(metadata_names) != 1:
            raise RuntimeError(f"expected one METADATA file, found {metadata_names}")
        metadata = BytesParser().parsebytes(archive.read(metadata_names[0]))
        if metadata.get("Name", "").lower() != "pvisor-sandbox":
            raise RuntimeError(
                f"expected wheel Name 'pvisor-sandbox', got {metadata.get('Name')!r}"
            )
        version = metadata.get("Version")
        if not version:
            raise RuntimeError("wheel METADATA has no Version")

        scripts: dict[str, zipfile.ZipInfo] = {}
        expected = expected_binaries(wheel)
        if any(name.endswith("/scripts/pvisor-memory-pool") for name in archive.namelist()):
            raise RuntimeError("wheel contains retired executable pvisor-memory-pool")
        if any(name.endswith("/scripts/pvisor-cache") for name in archive.namelist()):
            raise RuntimeError("wheel contains retired executable pvisor-cache")
        if any(name.endswith("/scripts/pvisor-tui") for name in archive.namelist()):
            raise RuntimeError("wheel contains retired executable pvisor-tui")
        for name in expected:
            matches = [
                info
                for info in archive.infolist()
                if ".data/scripts/" in info.filename and info.filename.endswith(f"/scripts/{name}")
            ]
            if len(matches) != 1:
                raise RuntimeError(f"expected one wheel script {name!r}, found {len(matches)}")
            mode = matches[0].external_attr >> 16
            if mode & 0o111 == 0:
                raise RuntimeError(f"wheel script {name!r} is not executable (mode {mode:o})")
            scripts[name] = matches[0]
        firmware = [
            info
            for info in archive.infolist()
            if ".data/scripts/" in info.filename
            and info.filename.rsplit("/", 1)[-1] in FIRMWARE_NAMES
        ]
        expected_firmware = 0
        if len(firmware) != expected_firmware:
            raise RuntimeError(
                f"expected {expected_firmware} libkrunfw payloads, found {len(firmware)}"
            )
        return version, scripts, firmware[0] if firmware else None


def _run(command: list[str], *, env: dict[str, str] | None = None, cwd: Path | None = None) -> str:
    result = subprocess.run(
        command,
        check=True,
        env=env,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=60,
    )
    return result.stdout


def _installed_script_dir(environment: Path) -> Path:
    return environment / ("Scripts" if os.name == "nt" else "bin")


def verify_native_payloads(
    wheel: Path,
    scripts: dict[str, zipfile.ZipInfo],
    firmware: zipfile.ZipInfo | None,
) -> None:
    wheel_name = wheel.name.lower()
    expected_arches: tuple[str, ...]
    if "arm64" in wheel_name or "aarch64" in wheel_name:
        expected_arches = ("arm64", "aarch64")
    elif "x86_64" in wheel_name:
        expected_arches = ("x86_64", "x86-64")
    else:
        raise RuntimeError(f"cannot determine native architecture from wheel name: {wheel.name}")

    with tempfile.TemporaryDirectory(prefix="pvisor-wheel-native-") as temporary:
        root = Path(temporary)
        with zipfile.ZipFile(wheel) as archive:
            if firmware is not None:
                firmware_path = root / Path(firmware.filename).name
                firmware_path.write_bytes(archive.read(firmware))
                firmware_description = _run(["file", str(firmware_path)]).lower()
                if not any(arch in firmware_description for arch in expected_arches):
                    raise RuntimeError(
                        f"libkrunfw architecture does not match {wheel.name}: "
                        f"{firmware_description.strip()}"
                    )
            for name, info in scripts.items():
                executable = root / name
                executable.write_bytes(archive.read(info))
                executable.chmod(0o755)
                description = _run(["file", str(executable)]).lower()
                if not any(arch in description for arch in expected_arches):
                    raise RuntimeError(
                        f"{name} architecture does not match {wheel.name}: {description.strip()}"
                    )

                if sys.platform == "darwin" and "macosx" in wheel_name:
                    dependencies = _run(["otool", "-L", str(executable)])
                    for line in dependencies.splitlines()[1:]:
                        dependency = line.strip().split(" ", 1)[0]
                        if not dependency.startswith(("/usr/lib/", "/System/Library/")):
                            raise RuntimeError(f"{name} has non-system dependency {dependency!r}")
                    if name == "pvisor":
                        entitlements = _run(
                            ["codesign", "-d", "--entitlements", ":-", str(executable)]
                        )
                        if "com.apple.security.hypervisor" not in entitlements:
                            raise RuntimeError(
                                f"{name} is missing the Hypervisor.framework entitlement"
                            )
                elif sys.platform == "linux" and "linux" in wheel_name:
                    _assert_static_linux(name, executable)


def _check_additions(diff: str, expected: dict[str, str]) -> None:
    additions = [line for line in diff.splitlines() if line.startswith("+")]
    if sorted(additions) != sorted(
        line for name, text in expected.items() for line in (f"+++ b/{name}", f"+{text}")
    ):
        raise RuntimeError(f"expected only these staged additions: {expected}")


def _interactive_step(args, workspace: Path, env: dict[str, str], record, interact) -> None:
    """Exercise an installed terminal command with bounded waits and output."""
    master, slave = os.openpty()
    output = bytearray()
    deadline = time.monotonic() + 60
    try:
        with subprocess.Popen(
            args, cwd=workspace, env=env, stdin=slave, stdout=slave, stderr=slave
        ) as process:

            def expect(prompt: bytes) -> str:
                start = len(output)
                while prompt not in output[start:]:
                    if len(output) > 65536 or time.monotonic() >= deadline:
                        raise RuntimeError(f"picker exceeded limit waiting for {prompt!r}")
                    if select.select([master], [], [], 0.25)[0]:
                        output.extend(os.read(master, 4096))
                    elif process.poll() is not None:
                        raise RuntimeError(f"picker exited before {prompt!r}")
                return output[start:].decode().replace("\r\n", "\n")

            try:
                interact(master, expect)
                if process.wait(timeout=max(0, deadline - time.monotonic())) != 0:
                    raise RuntimeError(f"interactive {args[1]} failed")
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)
                record(
                    f"host-staging-{args[1]}", process.returncode, output.decode(errors="replace")
                )
    finally:
        os.close(master)
        os.close(slave)


def accept_host_staging(executable: Path, directory: Path, path: str, record) -> None:
    home = directory / "home"
    workspace = home / "pvisor-demo"
    runtime = home / "runtime"
    workspace.mkdir(parents=True)
    runtime.mkdir(mode=0o700)
    env = {
        "PATH": path,
        "HOME": str(home),
        "TMPDIR": str(directory),
        "XDG_RUNTIME_DIR": str(runtime),
    }

    def run(*args, expected=0):
        result = subprocess.run(
            [str(executable), *args],
            cwd=workspace,
            env=env,
            text=True,
            capture_output=True,
            timeout=60,
        )
        record(f"host-staging-{args[0]}", result.returncode, result.stdout + result.stderr)
        if result.returncode != expected:
            raise RuntimeError(
                f"{args[0]} exited {result.returncode}, expected {expected}: {result.stderr}"
            )
        return result.stdout

    hello = workspace / "hello.txt"
    if sys.platform == "darwin":
        result = subprocess.run(
            [str(executable), "run", "@host", "/usr/bin/touch", "hello.txt"],
            cwd=workspace,
            env=env,
            text=True,
            capture_output=True,
            timeout=60,
        )
        record("host-staging-unsupported", result.returncode, result.stdout + result.stderr)
        if (
            result.returncode != 125
            or "@host requires Linux" not in result.stderr
            or hello.exists()
        ):
            raise RuntimeError("macOS must reject Host staging without running the command")
        return
    doctor = json.loads(run("doctor", "--json"))
    if doctor.get("host_checks_passed") is not True:
        raise RuntimeError(f"Host prerequisites not confirmed: {doctor.get('checks')}")
    run(
        "run",
        "--name",
        "edit-demo",
        "--network",
        "none",
        "@host",
        "sh",
        "-c",
        'echo "Hello from pVisor" > hello.txt; echo "Temporary notes" > scratch.txt',
    )
    if any(workspace.iterdir()):
        raise RuntimeError("safe Host Session wrote directly into the original workspace")
    missing = json.loads(
        run(
            "apply",
            "edit-demo",
            "--path",
            "missing.txt",
            "--dry-run",
            "--require-changes",
            "--json",
            expected=3,
        )
    )
    if (
        missing.get("status") != "blocked"
        or missing.get("selected") != []
        or missing.get("approval_id") is not None
    ):
        raise RuntimeError("empty strict preview must block without approval")

    def review(expected):
        diff = run("review", "edit-demo", "--diff")
        _check_additions(diff, expected)
        if "0 environment; 0 unclassified" not in diff:
            raise RuntimeError("review did not explain the full discard scope")
        report = json.loads(run("review", "edit-demo", "--json"))
        prefix = Path(report["handoff"]["project_prefix"])
        changes = report["filesystem"]["changes"]
        if sorted((change["path"], change["kind"]) for change in changes) != sorted(
            (str(prefix / name), "added") for name in expected
        ):
            raise RuntimeError(f"expected only these staged additions: {expected}")
        reviewed = report["review_context"]["review_id"]
        stage = home / ".pvisor/runs" / report["review_context"]["session_id"]
        suggestions = [
            shlex.split(line)
            for line in diff.splitlines()
            if line.strip().startswith("pvisor drop ")
        ]
        if not reviewed or suggestions != [["pvisor", "drop", str(stage), "--reviewed", reviewed]]:
            raise RuntimeError("missing or stale reviewed drop suggestion")
        return suggestions[0][1:]

    def verify_workspace():
        if (
            list(workspace.iterdir()) != [hello]
            or hello.is_symlink()
            or hello.read_bytes() != b"Hello from pVisor\n"
        ):
            raise RuntimeError("expected only the accepted hello.txt in the workspace")

    def accept_greeting(master, expect):
        picker = expect(b'"scratch.txt"')
        if '[x] "hello.txt"' not in picker or '[ ] "scratch.txt"' not in picker:
            raise RuntimeError("picker did not preselect only hello.txt")
        os.write(master, b"d")
        preview = expect(b"[y] apply")
        _check_additions(preview, {"hello.txt": "Hello from pVisor"})
        if (
            f"project target: {workspace}" not in preview.splitlines()
            or "scratch.txt" in preview
            or "selection-v1:" in preview
            or any(workspace.iterdir())
        ):
            raise RuntimeError("unexpected greeting preview or premature write")
        os.write(master, b"y")
        expect(b"apply: applied")

    def discard_notes(master, expect):
        preview = expect(b"[y/N]")
        if (
            f"project root: {workspace}" not in preview
            or "1 project change; 0 environment; 0 unclassified" not in preview
            or "Added scratch.txt" not in preview
            or "hello.txt" in preview
        ):
            raise RuntimeError("unexpected discard preview")
        verify_workspace()
        os.write(master, b"y\n")
        expect(b"dropped remaining staged changes")

    original = review({"hello.txt": "Hello from pVisor", "scratch.txt": "Temporary notes"})
    _interactive_step(
        [executable, "apply", "edit-demo", "--interactive", "--path", "hello.txt"],
        workspace,
        env,
        record,
        accept_greeting,
    )
    verify_workspace()
    remaining = review({"scratch.txt": "Temporary notes"})
    if remaining[-1] == original[-1]:
        raise RuntimeError("review ID did not change after selective apply")
    _interactive_step(
        [executable, "drop", "-i", "edit-demo"], workspace, env, record, discard_notes
    )
    verify_workspace()
    filesystem = json.loads(run("review", "edit-demo", "--json"))["filesystem"]
    if filesystem["state"] != "discarded" or filesystem["changes"] != []:
        raise RuntimeError("safe Host drop left the unaccepted file staged")
    run("rm", "edit-demo")
    verify_workspace()
    record("host-staging-first-run", 0, "PASS; used default Session storage under HOME")


def acceptance(
    executable: Path, wheel: Path, directory: Path, env: dict[str, str], log: Path
) -> None:
    """Exercise the installed bytes, including real VM suspend/cold restore and apply."""
    directory.mkdir(parents=True, exist_ok=True)
    workspace = directory / "workspace"
    rootfs = directory / "rootfs"
    stage = directory / "stage"
    workspace.mkdir()
    for name in ("bin", "dev", "proc", "tmp"):
        (rootfs / name).mkdir(parents=True, exist_ok=True)
    guest = directory / "guest.rs"
    guest.write_text(
        r"""use std::{fs::OpenOptions, io::{Seek, SeekFrom, Write}, time::Duration};
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--once") {
        std::fs::write("applied", b"reviewed wheel bytes").unwrap();
        return;
    }
    OpenOptions::new().create_new(true).write(true).open("started-once").unwrap();
    let mut file = OpenOptions::new().create(true).truncate(true).write(true).open("counter").unwrap();
    let mut counter = 1000u64;
    loop {
        counter += 1;
        file.seek(SeekFrom::Start(0)).unwrap();
        let bytes = format!("{counter}\n");
        file.write_all(bytes.as_bytes()).unwrap();
        file.set_len(bytes.len() as u64).unwrap();
        file.sync_all().unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
}
""",
        encoding="utf-8",
    )
    machine = platform.machine().lower()
    architecture = {"arm64": "aarch64", "aarch64": "aarch64", "x86_64": "x86_64"}.get(machine)
    if architecture is None:
        raise RuntimeError(f"unsupported acceptance architecture: {machine}")
    log.parent.mkdir(parents=True, exist_ok=True)
    results = {
        "wheel": wheel.name,
        "wheel_sha256": hashlib.sha256(wheel.read_bytes()).hexdigest(),
        "binary_sha256": hashlib.sha256(executable.read_bytes()).hexdigest(),
        "steps": [],
    }

    def record(name, code, output):
        results["steps"].append({"step": name, "returncode": code, "output": output})
        log.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")

    accept_host_staging(executable, directory / "host-staging", env.get("PATH", os.defpath), record)

    def run(args, expected=0, *, busy_ok=False):
        result = subprocess.run(
            [str(executable), *map(str, args)],
            cwd=workspace,
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=180,
        )
        record(str(args[0]), result.returncode, result.stdout + result.stderr)
        if result.returncode != expected:
            if busy_ok and "Error: Session operation already in progress:" in result.stderr:
                return None
            if "--stage" in args:
                stage_path = Path(args[args.index("--stage") + 1])
                bundle = stage_path / "run-bundle.json"
                if bundle.is_file():
                    shutil.copy2(bundle, log.parent / f"{stage_path.name}-run-bundle.json")
            raise RuntimeError(
                f"acceptance {args[0]} returned {result.returncode}, expected {expected}; see {log}"
            )
        return result.stdout if expected == 0 else result.stdout + result.stderr

    compiled = subprocess.run(
        [
            "rustc",
            "--edition=2024",
            "--target",
            f"{architecture}-unknown-linux-musl",
            "-C",
            "linker=rust-lld",
            "-C",
            "panic=abort",
            str(guest),
            "-o",
            str(rootfs / "bin/probe"),
        ],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=180,
    )
    record("compile-guest-oracle", compiled.returncode, compiled.stdout)
    if compiled.returncode:
        raise RuntimeError(f"acceptance needs the pinned musl target; see {log}")
    host_config = directory / "host.toml"
    host_config.write_text('[run]\nexecutor = "host"\n')
    run(
        [
            "run",
            "--config",
            host_config,
            "--no-agent-defaults",
            "--filesystem",
            "host",
            "--overlaynet",
            "off",
            "--",
            "/bin/sh",
            "-c",
            "exit 7",
        ],
        expected=7,
    )
    rejected = subprocess.run(
        [
            str(executable),
            "run",
            "--config",
            str(host_config),
            "--strict",
            "--no-agent-defaults",
            "--",
            "/bin/sh",
            "-c",
            "touch forbidden",
        ],
        cwd=workspace,
        env=env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=60,
    )
    record("strict-refusal", rejected.returncode, rejected.stdout)
    if rejected.returncode == 0 or (workspace / "forbidden").exists():
        raise RuntimeError("strict admission failed to refuse before workload execution")
    vm_config = directory / "vm.toml"
    vm_config.write_text('[run]\nexecutor = "vm"\nstdio = "capture"\n[overlaynet]\nmode = "off"\n')
    vm = [
        "run",
        "--config",
        vm_config,
        "--memory",
        "256MiB",
        "--rootfs",
        rootfs,
    ]
    apply_stage = directory / "apply-stage"
    run([*vm, "--stage", apply_stage, "--", "/bin/probe", "--once"])
    review = json.loads(run(["review", apply_stage, "--json"]))
    if (
        review.get("schema_version") != RUN_BUNDLE_SCHEMA_VERSION
        or (workspace / "applied").exists()
    ):
        raise RuntimeError("fresh VM did not stage its writes with a valid review Bundle")
    run(["apply", apply_stage, "--path", "applied"])
    if (workspace / "applied").read_bytes() != b"reviewed wheel bytes":
        raise RuntimeError("apply did not publish the reviewed bytes")
    record("vm-stage-review-apply", 0, "PASS")
    processes = []
    with (log.parent / "vm-output.log").open("w") as output:
        try:
            source = subprocess.Popen(
                [str(executable), *map(str, vm), "--stage", str(stage), "--", "/bin/probe"],
                cwd=workspace,
                env=env,
                stdout=output,
                stderr=output,
            )
            processes.append(source)

            def progress(minimum):
                deadline = time.monotonic() + 120
                while time.monotonic() < deadline:
                    if processes[-1].poll() is not None:
                        raise RuntimeError("VM exited before progress; see vm-output.log")
                    if (stage / "run.json").exists():
                        observed = run(["status", stage, "--json"], busy_ok=True)
                        if observed is None:
                            time.sleep(0.1)
                            continue
                        status = json.loads(observed)
                        if status.get("schema_version") != STATUS_SCHEMA_VERSION:
                            raise RuntimeError(
                                f"status omitted summary schema {STATUS_SCHEMA_VERSION}"
                            )
                        upper = status.get("run", {}).get("overlay", {}).get("upper")
                        if upper:
                            try:
                                counter = int((Path(upper) / "counter").read_text())
                                if counter > minimum:
                                    return status["run"], Path(upper), counter
                            except (OSError, ValueError):
                                pass
                    time.sleep(0.1)
                raise RuntimeError("VM made no progress within acceptance deadline")

            first, _, _ = progress(1000)
            suspended = json.loads(
                run(
                    [
                        "suspend",
                        stage,
                        "--ram-storage",
                        "raw",
                        "--request-id",
                        "wheel-suspend",
                        "--json",
                    ]
                )
            )
            if not suspended.get("checkpoint_id"):
                raise RuntimeError("suspend omitted its durable checkpoint")
            source.wait(timeout=60)
            stopped_status = json.loads(run(["status", stage, "--json"]))
            if stopped_status.get("schema_version") != STATUS_SCHEMA_VERSION:
                raise RuntimeError(f"status omitted summary schema {STATUS_SCHEMA_VERSION}")
            stopped = stopped_status["run"]
            frozen_upper = Path(stopped["overlay"]["upper"])
            frozen = int((frozen_upper / "counter").read_text())
            resumed = subprocess.Popen(
                [str(executable), "resume", str(stage), "--request-id", "wheel-resume"],
                cwd=workspace,
                env=env,
                stdout=output,
                stderr=output,
            )
            processes.append(resumed)
            current, _, _ = progress(frozen)
            if (
                current["run_id"] != first["run_id"]
                or current["execution_id"] == first["execution_id"]
            ):
                raise RuntimeError(
                    "cold restore did not preserve Session and replace Execution identity"
                )
            run(["kill", stage, "--json"])
            resumed.wait(timeout=60)
            review = json.loads(run(["review", stage, "--json"]))
            if review.get("schema_version") != RUN_BUNDLE_SCHEMA_VERSION:
                raise RuntimeError("final review did not validate the protocol-aware Bundle")
            if (workspace / "counter").exists():
                raise RuntimeError("VM bypassed workspace staging")
            # Restores compose immutable checkpoint layers; apply is deliberately unsupported.
            refused = run(["apply", stage, "--path", "counter"], expected=3)
            if (
                "composed read-only layers cannot be applied" not in refused
                or (workspace / "counter").exists()
            ):
                raise RuntimeError("restored layered Session did not refuse unsupported apply")
            record("vm-restore-stage-review", 0, "PASS; layered apply refused")
        finally:
            if any(process.poll() is None for process in processes):
                try:
                    deadline = time.monotonic() + 15
                    while run(["kill", stage, "--json"], busy_ok=True) is None:
                        if time.monotonic() >= deadline:
                            raise RuntimeError("Session stayed busy during acceptance cleanup")
                        time.sleep(0.1)
                finally:
                    for process in processes:
                        if process.poll() is None:
                            process.terminate()
                            try:
                                process.wait(timeout=15)
                            except subprocess.TimeoutExpired:
                                process.kill()
                                process.wait(timeout=15)


def install_smoke(
    wheel: Path,
    version: str,
    acceptance_log: Path | None = None,
    install_log: Path | None = None,
) -> None:
    report = install_log or acceptance_log
    for previous in (acceptance_log, install_log):
        if previous is not None:
            previous.unlink(missing_ok=True)
    wheel_digest = hashlib.sha256(wheel.read_bytes()).hexdigest() if report else None
    with tempfile.TemporaryDirectory(prefix="pvisor-wheel-") as temporary:
        root = Path(temporary).resolve()
        environment = root / "venv"
        venv.EnvBuilder(with_pip=True, symlinks=True).create(environment)
        scripts = _installed_script_dir(environment)
        python = scripts / ("python.exe" if os.name == "nt" else "python")
        home = root / "home"
        home.mkdir()
        env = {
            "HOME": str(home),
            "PATH": os.pathsep.join((str(scripts), os.defpath)),
            "TMPDIR": str(root),
            "PIP_CONFIG_FILE": os.devnull,
        }
        _run(
            [
                str(python),
                "-I",
                "-m",
                "pip",
                "install",
                "--no-index",
                "--no-deps",
                str(wheel.resolve()),
            ],
            cwd=root,
            env=env,
        )
        _run(
            [
                str(python),
                "-I",
                "-c",
                "import pvisor; from importlib.metadata import version; "
                "import sys; assert pvisor.__version__ == version('pvisor-sandbox') == sys.argv[1]",
                version,
            ],
            cwd=root,
            env=env,
        )

        def cli(*args, name="pvisor"):
            return _run([str(scripts / name), *args], cwd=root, env=env)

        _, payloads, _ = _wheel_contents(wheel)
        with zipfile.ZipFile(wheel) as archive:
            for name, payload in payloads.items():
                executable = scripts / name
                if (
                    executable.is_symlink()
                    or not executable.is_file()
                    or not os.access(executable, os.X_OK)
                ):
                    raise RuntimeError(f"expected installed executable: {executable}")
                with executable.open("rb") as installed, archive.open(payload) as source:
                    if (
                        hashlib.file_digest(installed, "sha256").digest()
                        != hashlib.file_digest(source, "sha256").digest()
                    ):
                        raise RuntimeError(f"{executable} does not match the wheel")
                output = cli("--version", name=name).strip()
                printed_name, _, printed_version = output.partition(" ")
                if printed_name != name or canonical_version(printed_version) != canonical_version(
                    version
                ):
                    raise RuntimeError(f"{name}: expected version {version}, got {output!r}")
                cli("--help", name=name)

        cli("daemon", "start", "--help")
        for command in ("publish", "build", "pull", "inspect"):
            cli("image", command, "--help")
        cli("run", "--help")
        cli("agent", "codex", "--help")
        cli("agent", "delegate", "codex", "--help")
        cli("replay", "--help")
        for command, required in {
            "doctor": ("--json",),
            "run": ("--name", "--network", "--result-file", "@host"),
            "review": ("--diff", "--json", "--files"),
            "apply": ("--interactive", "--path", "--reviewed", "--approved", "--require-changes"),
            "drop": ("--reviewed", "--interactive"),
            "rm": ("--interactive",),
        }.items():
            help_text = cli(command, "--help")
            for option in required:
                if option not in help_text.split():
                    raise RuntimeError(f"installed pvisor {command} --help lacks {option}")

        if acceptance_log is not None:
            # Private runner state; do not consume the operator's Session defaults.
            env["PVISOR_RUN_HOME"] = str(root / "runs")
            acceptance(scripts / "pvisor", wheel, root / "acceptance", env, acceptance_log)

    if report is not None:
        if hashlib.sha256(wheel.read_bytes()).hexdigest() != wheel_digest:
            raise RuntimeError("wheel changed during installation or acceptance")
        evidence = json.loads(acceptance_log.read_text()) if acceptance_log else {}
        evidence.update(
            version=version,
            source_sha=os.environ.get("GITHUB_SHA"),
            wheel=wheel.name,
            wheel_sha256=wheel_digest,
            status="PASS",
            coverage="vm-recovery" if acceptance_log else "install-smoke",
        )
        report.parent.mkdir(parents=True, exist_ok=True)
        report.write_text(json.dumps(evidence, indent=2) + "\n", encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wheel", type=Path)
    parser.add_argument("--install-smoke", action="store_true")
    parser.add_argument(
        "--acceptance-log",
        type=Path,
        help="Require real VM cold restore, stage/apply and refusal acceptance",
    )
    parser.add_argument("--install-log", type=Path, help="Write a wheel-bound install receipt")
    args = parser.parse_args()
    wheel = args.wheel.resolve()
    if not wheel.is_file():
        raise SystemExit(f"wheel does not exist: {wheel}")

    version, scripts, firmware = _wheel_contents(wheel)
    verify_native_payloads(wheel, scripts, firmware)
    print(f"wheel={wheel.name} version={version} scripts={','.join(sorted(scripts))} native=PASS")
    if args.install_smoke or args.acceptance_log or args.install_log:
        install_smoke(
            wheel,
            version,
            args.acceptance_log.resolve() if args.acceptance_log else None,
            args.install_log.resolve() if args.install_log else None,
        )
        print("install=PASS versions=PASS dispatch=PASS")


if __name__ == "__main__":
    main()
