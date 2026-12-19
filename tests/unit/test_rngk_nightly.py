"""Contracts for the nightly hardware runner; no VM or external image needed."""

import json
import random
import subprocess
import sys
import unittest
from unittest.mock import patch

from tests.fixtures import workspace
from tests.hardware import rngk_nightly as nightly


class NightlyTests(unittest.TestCase):
    def test_seed_replays_all_suites_and_eligible_cpu_counts(self):
        cases = list(nightly.cycle(random.Random(275)))
        self.assertEqual(cases, list(nightly.cycle(random.Random(275))))
        self.assertCountEqual(
            (name for name, _, _ in cases if name not in nightly.PROBES),
            ["chaos", "pipeline", "docker", "executor", "pressure"],
        )
        for name, (minimum, _) in nightly.PROBES.items():
            self.assertCountEqual(
                [n for key, n, _ in cases if key == name],
                [n for n in (1, 2, 4, 8) if n >= minimum],
            )

    def test_missing_success_marker_is_a_failure_even_on_exit_zero(self):
        with workspace() as (root, _), patch.object(nightly, "ROOT_STAGE", root / "stage.py"):
            nightly.ROOT_STAGE.write_text("print('incomplete')\n")
            with self.assertRaisesRegex(RuntimeError, "missing"):
                nightly.run_case(root, ("chaos", 42, 8), root / "log")

    def test_stop_on_first_failure_retains_seed_and_case(self):
        with workspace() as (root, _):
            out = root / "out"
            args = [
                "nightly",
                "--bin",
                str(root),
                "--output",
                str(out),
                "--minutes",
                "1",
                "--seed",
                "12",
            ]
            with (
                patch.object(sys, "argv", args),
                patch.object(nightly.shutil, "disk_usage") as usage,
                patch.object(
                    nightly, "run_case", side_effect=subprocess.CalledProcessError(1, "probe")
                ) as run,
            ):
                usage.return_value.free = 8 * 2**30
                with self.assertRaises(subprocess.CalledProcessError):
                    nightly.main()
            run.assert_called_once()
            events = [json.loads(line) for line in (out / "events.jsonl").read_text().splitlines()]
            self.assertEqual([e["event"] for e in events], ["start", "launch", "failure"])
            self.assertEqual(events[0]["seed"], 12)
            self.assertEqual(events[1]["case"], list(next(nightly.cycle(random.Random(12)))))
