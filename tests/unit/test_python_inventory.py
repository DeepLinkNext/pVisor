"""Compare unittest's collected suites with the Python test files under tests/."""

import inspect
import os
import shlex
import shutil
import sys
import unittest
from pathlib import Path
from unittest import mock

import tomllib

from tests.fixtures import ROOT, workspace

TESTS = ROOT / "tests"


def cases(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from cases(item)
        else:
            yield item


def discover(root, group=None):
    with mock.patch.dict(os.environ):
        if group is None:
            os.environ.pop("PVISOR_PY_TEST_GROUP", None)
        else:
            os.environ["PVISOR_PY_TEST_GROUP"] = group
        loader = unittest.TestLoader()
        suite = loader.discover(root, top_level_dir=root.parent)
        if loader.errors:
            raise ValueError("\n".join(loader.errors))
        return suite


def inventory(root, suites):
    owners = {}
    ids = set()
    for task, suite in suites.items():
        for case in cases(suite):
            path = Path(inspect.getfile(type(case))).resolve().relative_to(root).as_posix()
            previous = owners.setdefault(path, task)
            if previous != task or case.id() in ids:
                raise ValueError(f"duplicate ownership: {path} ({previous}, {task}): {case.id()}")
            ids.add(case.id())

    candidates = {
        path.relative_to(root).as_posix()
        for path in root.rglob("test*.py")
        if path.is_file()
        and not path.is_relative_to(root / "hardware")
        and not path.is_relative_to(root / "podman/upstream")
    }
    if missing := candidates - owners.keys():
        raise ValueError(f"unowned Python tests: {sorted(missing)}")
    if extra := owners.keys() - candidates:
        raise ValueError(f"unexpected Python tests: {sorted(extra)}")
    return owners


class PythonInventoryTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(mock.patch.object(sys, "path", sys.path.copy()))
        self.enterContext(mock.patch.dict(sys.modules))

    def test_ci_partitions_cover_every_module_once(self):
        config = tomllib.loads((ROOT / "mise.toml").read_text())
        tasks = config["tasks"]
        for path in config["task_config"]["includes"]:
            included = tomllib.loads((ROOT / path).read_text())
            self.assertFalse(tasks.keys() & included.keys(), path)
            tasks.update(included)
        suites = {}
        for group in ("unit", "regression"):
            task = f"test-py-{group}"
            self.assertEqual(
                shlex.split(tasks[task]["run"]),
                f"PVISOR_PY_TEST_GROUP={group} mise run test-py -- discover -s tests -t . $@".split(),
            )
            suites[task] = discover(TESTS, group)
        self.assertCountEqual(
            [case.id() for case in cases(discover(TESTS))],
            [case.id() for suite in suites.values() for case in cases(suite)],
        )

        for task, directory, pattern in [
            ("test-spec-fixtures", "spec/fixtures/regression", "test_*.py"),
            ("test-feature-matrix", "tasks", "test_feature_matrix.py"),
        ]:
            command = shlex.split(tasks[task]["run"].strip().splitlines()[-1])
            self.assertEqual(
                command[:8],
                f"python3 -m unittest discover -s tests/{directory} -p {pattern}".split(),
            )
            loader = unittest.TestLoader()
            suites[task] = loader.discover(TESTS / directory, pattern)
            self.assertEqual(loader.errors, [])

        owners = inventory(TESTS, suites)
        self.assertEqual(
            owners["spec/lazy-image/regression/test_repository.py"], "test-py-regression"
        )
        self.assertEqual(
            owners["spec/docker-cli/regression/test_podman_contracts.py"], "test-py-unit"
        )
        self.assertEqual(owners["spec/fixtures/regression/test_fixture.py"], "test-spec-fixtures")
        self.assertEqual(owners["tasks/test_feature_matrix.py"], "test-feature-matrix")

    def sample(self, *paths):
        directory, _ = self.enterContext(workspace())
        root = directory / "sample"
        for group in ("unit", "regression"):
            (root / group).mkdir(parents=True)
            (root / group / "__init__.py").touch()
        shutil.copyfile(TESTS / "__init__.py", root / "__init__.py")
        for path in paths:
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            (root / path).write_text(
                "import unittest\n"
                "class Example(unittest.TestCase):\n"
                "    def test_case(self): pass\n"
            )
        return root

    def test_new_features_without_package_markers_or_unique_filenames(self):
        first = "spec/new-feature/regression/test_contract.py"
        second = "spec/another/regression/test_contract.py"
        root = self.sample(first, second, "hardware/test_vm.py", "podman/upstream/test_vendor.py")
        self.assertEqual(discover(root).countTestCases(), 2)
        suites = {group: discover(root, group) for group in ("unit", "regression")}
        self.assertEqual(inventory(root, suites), {first: "regression", second: "regression"})

    def test_unowned_files_fail_even_outside_discoverable_packages(self):
        root = self.sample("tasks/test_unclaimed.py")
        with self.assertRaisesRegex(ValueError, "unowned.*tasks/test_unclaimed"):
            inventory(root, {"local": discover(root)})

    def test_file_with_no_unittest_cases_is_not_coverage(self):
        root = self.sample("unit/test_empty.py")
        (root / "unit/test_empty.py").write_text("def test_not_a_case(): pass\n")
        with self.assertRaisesRegex(ValueError, "unowned.*unit/test_empty"):
            inventory(root, {"unit": discover(root, "unit")})

    def test_overlapping_partitions_fail(self):
        root = self.sample("unit/test_example.py")
        with self.assertRaisesRegex(ValueError, "duplicate ownership.*unit/test_example"):
            inventory(root, {"unit": discover(root, "unit"), "both": discover(root)})
