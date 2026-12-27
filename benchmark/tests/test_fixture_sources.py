"""Fixture source isolation and explicit provenance for independent CLI probes."""

import ast
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class FixtureSourceTests(unittest.TestCase):
    def test_frozen_image_helpers_import_with_only_their_retained_sources(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            harness = root / "frozen/harness"
            harness.mkdir(parents=True)
            for name in ("lazy_image_v2.py", "lazy_startup.py"):
                shutil.copy2(ROOT / "support" / name, harness / name)
            code = """
import json, sys
sys.path[:] = [sys.argv[1], *[p for p in sys.path if p]]
import lazy_image_v2, lazy_startup
assert not hasattr(lazy_image_v2, 'main')
assert not hasattr(lazy_startup, 'main')
assert lazy_image_v2.prepared_store_manifest(__import__('pathlib').Path(sys.argv[2])) == {}
print(json.dumps(lazy_startup.workload('ubuntu-shell')[1].decode()))
"""
            empty = root / "empty"
            empty.mkdir()
            result = subprocess.run(
                [sys.executable, "-I", "-c", code, str(harness), str(empty)],
                cwd=root,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(json.loads(result.stdout), "LAZY_READY ubuntu 26.04\n")

    def test_history_does_not_own_subjects_or_process_launchers(self):
        history = ROOT / "history"
        for source in history.rglob("*"):
            if not source.is_file() or source.name.startswith("test_"):
                continue
            with self.subTest(source=source):
                self.assertNotIn(source.suffix, {".rs", ".c", ".sh"})
                if source.suffix != ".py":
                    continue
                for node in ast.walk(ast.parse(source.read_text())):
                    if isinstance(node, ast.Import):
                        self.assertNotIn("subprocess", [alias.name for alias in node.names])
                    elif isinstance(node, ast.ImportFrom):
                        self.assertNotEqual(node.module, "subprocess")
