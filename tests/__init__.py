"""Native unittest packages and explicit acceptance drivers."""

import os
from pathlib import Path

GROUPS = ("unit", "regression")
FEATURE_UNITS = {"spec/docker-cli/regression/test_podman_contracts.py"}


def load_tests(loader, tests, pattern):
    """Share unittest discovery between the local suite and its two CI partitions."""
    root = Path(__file__).resolve().parent
    group = os.environ.get("PVISOR_PY_TEST_GROUP")
    if group is not None and group not in GROUPS:
        raise ValueError(f"unknown Python test group: {group}")
    pattern = pattern or "test*.py"
    for directory in GROUPS:
        if group is None or group == directory:
            tests.addTests(loader.discover(root / directory, pattern, top_level_dir=root.parent))

    # Feature directories need not be packages. Qualified names keep equal filenames distinct.
    for path in sorted(root.glob("spec/*/regression/**/test*.py")):
        relative = path.relative_to(root)
        if relative.parts[1] == "fixtures" or not path.is_file() or not path.match(pattern):
            continue
        owner = "unit" if relative.as_posix() in FEATURE_UNITS else "regression"
        if group is None or group == owner:
            name = ".".join(path.relative_to(root.parent).with_suffix("").parts)
            tests.addTests(loader.loadTestsFromName(name))
    return tests
