#!/usr/bin/env python3
"""Check declared workspace dependencies and default application closures.

Every member must declare its allowed direct providers here. Build scripts
obey the same boundaries as production code. Source lines, dependency counts,
public declarations and binary bytes are informational; growth does not fail CI.
"""

import argparse
import json
import re
import subprocess
from pathlib import Path

EXECUTION_COMPONENTS = {
    "pvisor-core",
    "pvisor-init",
    "pvisor-overlay-core",
    "pvisor-overlaynet",
    "pvisor-vm",
}
WORKSPACE_DEPENDENCIES = {
    # Shared records, guest bootstrap and the standalone compatibility probe.
    "pvisor-core": set(),
    "pvisor-init": set(),
    "pvisor-linux-compat": set(),
    # Drivers and adapters depend on contracts, never on their runtime callers.
    "pvisor-overlay-core": {"pvisor-core"},
    "pvisor-overlaynet": {"pvisor-core"},
    "pvisor-overlayfs": {"pvisor-core", "pvisor-overlay-core"},
    "pvisor-gateway": {"pvisor-core", "pvisor-overlaynet"},
    "pvisor-vm": {"pvisor-core", "pvisor-init", "pvisor-overlay-core"},
    # Native Windows containers and the Unix runtime compose their own drivers.
    "pvisor-containers": {"pvisor-core", "pvisor-init", "pvisor-overlaynet", "pvisor-vm"},
    "pvisor": EXECUTION_COMPONENTS | {"pvisor-overlayfs", "pvisor-gateway"},
    # Applications consume libraries, not one another.
    "pvisor-agent": set(),
    "pvisor-cli": EXECUTION_COMPONENTS | {"pvisor", "pvisor-containers", "pvisor-gateway"},
    "pvisor-replay": {"pvisor-core", "pvisor"},
    "pvisor-shim": EXECUTION_COMPONENTS,
}
OPTIONAL_ONLY = {
    ("pvisor", "pvisor-gateway"),
    ("pvisor-cli", "pvisor-gateway"),
    ("pvisor-replay", "pvisor"),
    ("pvisor-shim", "pvisor-vm"),
    ("pvisor-shim", "pvisor-overlaynet"),
}
# VM filesystem tests use the runtime's environment snapshot helpers.
DEV_ONLY = {("pvisor-vm", "pvisor")}

RUNTIME_FORBIDDEN = {
    "pvisor-agent",
    "pvisor-cli",
    "pvisor-gateway",
    "pvisor-replay",
    "pvisor-tui",
    "clap",
    "ratatui",
    "crossterm",
    "vt100",
    "unicode-width",
}
# Agent and replay are adjacent executables. Gateway remains opt-in.
APP_FORBIDDEN = {
    "pvisor-agent",
    "pvisor-gateway",
    "pvisor-replay",
    "pvisor-tui",
    "ratatui",
    "crossterm",
    "vt100",
}


def workspace_packages():
    # --no-deps lists only members, with declarations for every target and feature.
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], text=True
    )
    return json.loads(metadata)["packages"]


def dependency_violation(owner, provider, kind, optional):
    edge = (owner, provider)
    if edge in DEV_ONLY:
        return None if kind == "dev" else "allowed only in dev-dependencies"
    allowed = WORKSPACE_DEPENDENCIES[owner]
    if provider not in allowed:
        return f"allowed workspace dependencies: {', '.join(sorted(allowed)) or 'none'}"
    if edge in OPTIONAL_ONLY and kind != "dev" and not optional:
        return "must be optional"
    return None


def check_workspace_boundaries(packages):
    members = {package["name"] for package in packages}
    errors = []
    for package in packages:
        owner = package["name"]
        manifest = package["manifest_path"]
        if owner not in WORKSPACE_DEPENDENCIES:
            errors.append(
                f"{manifest}: unclassified workspace member {owner}; "
                "define its allowed providers in WORKSPACE_DEPENDENCIES"
            )
            continue
        for dep in package["dependencies"]:
            # Cargo's name is the package, not the local alias in rename.
            provider = dep["name"]
            if provider not in members:
                continue
            kind = dep["kind"] or "normal"
            reason = dependency_violation(owner, provider, kind, dep["optional"])
            if not reason:
                continue

            details = [kind]
            if dep["optional"]:
                details.append("optional")
            if dep["target"]:
                details.append(dep["target"])
            if dep["rename"]:
                details.append(f"as {dep['rename']}")
            errors.append(f"{manifest}: {owner} -> {provider} ({', '.join(details)}): {reason}")
    if errors:
        raise AssertionError("workspace dependency violations:\n" + "\n".join(sorted(errors)))


def dependency_closure(package):
    tree = subprocess.check_output(
        [
            "cargo",
            "tree",
            "--locked",
            "-p",
            package,
            "--edges",
            "normal",
            "--prefix",
            "none",
            "--format",
            "{p}",
        ],
        text=True,
    )
    return {" ".join(line.split()[:2]) for line in tree.splitlines() if line.strip()}


def check_boundaries(runtime_packages, app_packages):
    runtime_names = {package.split()[0] for package in runtime_packages}
    app_names = {package.split()[0] for package in app_packages}
    if forbidden := RUNTIME_FORBIDDEN & runtime_names:
        raise AssertionError(f"application tools entered the runtime closure: {sorted(forbidden)}")
    if forbidden := APP_FORBIDDEN & app_names:
        raise AssertionError(
            f"optional dependency entered the default app closure: {sorted(forbidden)}"
        )


def source_lines(path):
    # Tolerate non-UTF-8 metadata such as AppleDouble files.
    return len(path.read_text(errors="replace").splitlines())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--workspace-only",
        action="store_true",
        help="check Cargo manifests only, without resolving closures or reporting metrics",
    )
    mode.add_argument(
        "binary",
        nargs="?",
        type=Path,
        help="default pvisor-cli application binary (informational byte size only)",
    )
    args = parser.parse_args()
    members = workspace_packages()
    check_workspace_boundaries(members)
    if args.workspace_only:
        print(f"Checked dependency directions for {len(members)} workspace members.")
        return

    packages = dependency_closure("pvisor")
    app_packages = dependency_closure("pvisor-cli")
    check_boundaries(packages, app_packages)
    names = {package.split()[0] for package in packages}
    workspace_lines = sum(
        source_lines(source)
        for directory in (Path("crates"), Path("guest"))
        for crate in directory.iterdir()
        if crate.name in names
        for source in (crate / "src").rglob("*.rs")
    )
    public_item = re.compile(
        r"^\s*pub\s+(?:async\s+)?(?:struct|enum|trait|type|const|fn)\b", re.MULTILINE
    )
    core_sources = list(Path("crates/pvisor-core/src").rglob("*.rs"))
    core_items = sum(
        len(public_item.findall(source.read_text(errors="replace"))) for source in core_sources
    )
    metrics = {
        "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
        "runtime_package": "pvisor",
        "application_package": "pvisor-cli",
        "dependencies": len(packages) - 1,
        "application_dependencies": len(app_packages) - 1,
        "binary_bytes": args.binary.stat().st_size if args.binary else None,
        "workspace_source_lines": workspace_lines,
        "core_public_declarations": core_items,
    }
    print(json.dumps(metrics, indent=2))


if __name__ == "__main__":
    try:
        main()
    except AssertionError as error:
        raise SystemExit(str(error)) from None
