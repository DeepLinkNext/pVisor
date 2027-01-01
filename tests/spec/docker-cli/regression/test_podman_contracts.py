"""Verify the Podman snapshot and the exact native Bats selection."""

import hashlib
import json
import unittest

from tests.fixtures import ROOT as PROJECT_ROOT

ROOT = PROJECT_ROOT / "tests/podman"


class PodmanContractsTests(unittest.TestCase):
    def test_upstream_inventory_and_contents(self):
        expected = json.loads((ROOT / "upstream-sha256.json").read_text())
        actual = {
            path.relative_to(ROOT / "upstream").as_posix(): hashlib.sha256(
                path.read_bytes()
            ).hexdigest()
            for path in (ROOT / "upstream").rglob("*")
            if path.is_file()
        }
        self.assertEqual(actual, expected)
        for suite in ("system", "e2e"):
            self.assertTrue(any(name.startswith(f"test/{suite}/") for name in expected))

    def test_profile_names_unique_upstream_cases(self):
        selected = (ROOT / "system.list").read_text().splitlines()
        self.assertTrue(selected)
        titles = set()
        for entry in selected:
            self.assertRegex(entry, r'^\d{3}-[\w-]+\.bats "[^"]+"$')
            file, title = entry.split(" ", 1)
            self.assertNotIn(title, titles)
            titles.add(title)
            source = ROOT / "upstream/test/system" / file
            self.assertEqual(source.read_text().splitlines().count(f"@test {title} {{"), 1, entry)
