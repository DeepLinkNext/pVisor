#!/usr/bin/env python3
"""Validate the version contract for a pVisor release."""

from __future__ import annotations

import argparse
import ast
import re
import subprocess
import sys
from pathlib import Path

import tomllib

ROOT = Path(__file__).resolve().parents[2]
VERSION_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:(a|b|rc)([1-9][0-9]*))?$"
)
SEMVER_PRE_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-(alpha|beta|rc)\.([1-9][0-9]*)$"
)
PRE_RELEASE_NAMES = {"alpha": "a", "beta": "b", "rc": "rc"}


def canonical_version(value: str) -> str | None:
    """Map a canonical PEP 440 version or Cargo SemVer pre-release to PEP 440."""
    base, separator, local = value.partition("+")
    if separator and not local:
        return None
    if VERSION_RE.fullmatch(base):
        canonical = base
    else:
        match = SEMVER_PRE_RE.fullmatch(base)
        if match is None:
            return None
        major, minor, patch, pre, number = match.groups()
        canonical = f"{major}.{minor}.{patch}{PRE_RELEASE_NAMES[pre]}{number}"
    return f"{canonical}+{local}" if separator else canonical


class ReleaseValidationError(RuntimeError):
    """Raised when a checkout is not safe to publish."""


def _toml(path: Path) -> dict:
    with path.open("rb") as handle:
        return tomllib.load(handle)


def _python_version(path: Path) -> str:
    module = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    for statement in module.body:
        if not isinstance(statement, (ast.Assign, ast.AnnAssign)):
            continue
        targets = statement.targets if isinstance(statement, ast.Assign) else [statement.target]
        if not any(
            isinstance(target, ast.Name) and target.id == "__version__" for target in targets
        ):
            continue
        value = statement.value
        if isinstance(value, ast.Constant) and isinstance(value.value, str):
            return value.value
        raise ReleaseValidationError(f"{path}: __version__ must be a string literal")
    raise ReleaseValidationError(f"{path}: __version__ assignment not found")


def read_versions(root: Path = ROOT) -> dict[str, str]:
    pyproject = _toml(root / "pyproject.toml")
    cargo = _toml(root / "Cargo.toml")
    try:
        return {
            "pyproject.toml": str(pyproject["project"]["version"]),
            "Cargo.toml": str(cargo["workspace"]["package"]["version"]),
            "python/pvisor/__init__.py": _python_version(
                root / "python" / "pvisor" / "__init__.py"
            ),
        }
    except KeyError as error:
        raise ReleaseValidationError(f"missing version field: {error}") from error


def validate_versions(tag: str | None, root: Path = ROOT) -> str:
    raw_versions = read_versions(root)
    versions = {}
    for path, value in raw_versions.items():
        canonical = canonical_version(value)
        if canonical is None:
            raise ReleaseValidationError(
                f"{path}: version {value!r} is not a release or PEP 440 pre-release version"
            )
        if path != "Cargo.toml" and value != canonical:
            raise ReleaseValidationError(
                f"{path}: version {value!r} must use canonical form {canonical!r}"
            )
        versions[path] = canonical
    unique_versions = set(versions.values())
    if len(unique_versions) != 1:
        details = ", ".join(f"{path}={version}" for path, version in raw_versions.items())
        raise ReleaseValidationError(f"release versions do not match: {details}")

    version = next(iter(unique_versions))
    if tag is not None:
        if not tag.startswith("v") or VERSION_RE.fullmatch(tag[1:]) is None:
            raise ReleaseValidationError(
                f"release tag {tag!r} must use vX.Y.Z or canonical vX.Y.ZaN"
            )
        tag_version = tag[1:]
        if tag_version != version:
            raise ReleaseValidationError(
                f"release tag version {tag_version!r} does not match package version {version!r}"
            )
    return version


def _run(command: list[str], root: Path) -> None:
    result = subprocess.run(
        command,
        cwd=root,
        check=False,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )
    if result.returncode != 0:
        detail = result.stderr.strip() or f"exit status {result.returncode}"
        raise ReleaseValidationError(f"{' '.join(command)} failed: {detail}")


def validate_lockfile(root: Path = ROOT) -> None:
    _run(["cargo", "metadata", "--format-version", "1", "--locked"], root)


def validate_main_ancestry(main_ref: str, root: Path = ROOT) -> None:
    _run(["git", "rev-parse", "--verify", f"{main_ref}^{{commit}}"], root)
    _run(["git", "merge-base", "--is-ancestor", "HEAD", main_ref], root)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--tag", help="release tag (vX.Y.Z or vX.Y.ZaN); omit for a build-only check"
    )
    parser.add_argument("--main-ref", help="require HEAD to be reachable from this git ref")
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--skip-lockfile", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()

    try:
        version = validate_versions(args.tag, args.root)
        if not args.skip_lockfile:
            validate_lockfile(args.root)
        if args.main_ref:
            validate_main_ancestry(args.main_ref, args.root)
    except ReleaseValidationError as error:
        print(f"release validation failed: {error}", file=sys.stderr)
        raise SystemExit(1) from error

    print(version)


if __name__ == "__main__":
    main()
