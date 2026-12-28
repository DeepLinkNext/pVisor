"""Offline evidence and admission tests. Never run private commands here."""

import io
import json
import subprocess
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from tests.hardware.agent_replay import dataset
from tests.hardware.agent_replay.late import audit, guest, prepare


class LateReplay(unittest.TestCase):
    def test_archived_comparison(self):
        result = audit.report(*audit.load())
        self.assertEqual(result["live"], {"r101": 56, "ae": 47})
        self.assertEqual(list(result["slots"]), [41, 43, 45, 47, 68, 85, 89, 92, 169])
        self.assertAlmostEqual(result["gap_gib"], 41.832256, places=5)
        self.assertAlmostEqual(result["extra_charge_gib"], 33.034908, places=5)
        self.assertEqual(result["planned"], 833)
        self.assertEqual(
            [
                i
                for i, slot in result["slots"].items()
                if slot["r101_guest_plus_planned_wait_s"] <= 1200
            ],
            [89],
        )
        self.assertEqual(result["late_r101_receipts"], [[85, 84], [89, 88]])
        self.assertEqual(result["cohort_prefix"]["steps"], 8426)
        for group, count, rngk, ae in [
            ("common", 765, 4631.836761, 2658.734594),
            ("matched", 699, 1974.024522, 1190.958355),
            ("prefix", 428, 498.711113, 389.606546),
        ]:
            self.assertEqual(result[group]["steps"], count)
            self.assertAlmostEqual(result[group]["r101"]["guest"], rngk, places=5)
            self.assertAlmostEqual(result[group]["ae"]["guest"], ae, places=5)
        self.assertEqual(result["common"]["r101"]["timeout"], 42)
        self.assertEqual(result["common"]["ae"]["timeout"], 15)

    def test_cutoff_and_divergence(self):
        rows = audit.load()[2][41][:4]
        rows[1]["ae_rc"] = "999"
        rows[3]["r101_end_s"] = "1200"
        items = list(audit.pairs(rows))
        self.assertEqual([r["matched"] for r in items], [True, False, True])
        self.assertEqual([r["prefix"] for r in items], [True, False, False])
        rows[1]["r101_begin_s"] = "0"
        with self.assertRaisesRegex(ValueError, "invalid r101 timing"):
            list(audit.pairs(rows))

    def test_changed_selection(self):
        run, cohort, traces = audit.load()
        cohort[40]["ae_exit_s"] = "1201"
        with self.assertRaisesRegex(ValueError, "VMM exit"):
            audit.report(run, cohort, traces)

    def test_private_admission(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "traces").mkdir()
            digest = dataset.sha(b"fixture")
            step = dict(
                step=1, wait_before_s=2, command="fixture", sha256=digest, rc=0, timeout=False
            )
            raw = dataset.encode(step)
            (root / "traces/T041.jsonl").write_bytes(raw)
            meta = dict(base="abcdef", candidate=1, terminal_wait_s=3, file_sha256=dataset.sha(raw))
            catalog = dict(
                group="Table1-48x4",
                manifest_sha256=dataset.LOCK["manifest_sha256"],
                traces={"41": meta},
            )
            (root / "nine.json").write_bytes(dataset.encode(catalog))
            lock = dict(**meta, steps=1, commands_sha256=dataset.sha(dataset.encode(["fixture"])))
            run = dict(traces={"41": lock})
            row = dict(step="1", wait_s="2", sha256=digest, ref_timeout="0", ref_rc="0")
            traces = {41: [row]}
            plans = prepare.validate(root, run, traces)
            self.assertEqual(plans[41]["steps"][0]["wait_s"], 2)
            self.assertEqual(plans[41]["terminal_wait_s"], 3)
            row["wait_s"] = "1"
            with self.assertRaisesRegex(ValueError, "wait mismatch"):
                prepare.validate(root, run, traces)
            row["wait_s"] = "2"
            row["sha256"] = "0" * 64
            with self.assertRaisesRegex(ValueError, "reference mismatch"):
                prepare.validate(root, run, traces)
            (root / "traces/T041.jsonl").write_bytes(raw + b" ")
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                prepare.validate(root, run, traces)
        with self.assertRaisesRegex(ValueError, "outside the checkout"):
            prepare.write_guests(dataset.HERE, plans)

    def test_deadline_and_no_retry(self):
        step = dict(command="fixture", wait_s=1, ref_rc=0, ref_timeout=False)
        plan = dict(slot=41, steps=[step, step], terminal_wait_s=2)
        out = io.StringIO()
        with (
            patch.object(guest.time, "monotonic", side_effect=[0, 0, 1, 1, 1201]),
            patch.object(guest.time, "sleep") as sleep,
            patch.object(
                guest, "run_step", return_value=dict(guest_s=59, timeout=False, rc=0)
            ) as run,
            redirect_stdout(out),
        ):
            self.assertFalse(guest.replay(plan, "rngk"))
        sleep.assert_called_once_with(1)
        run.assert_called_once_with("fixture", "/dev/shm")
        self.assertFalse(json.loads(out.getvalue())["within_window"])
        self.assertNotIn("fixture", out.getvalue())

    def test_timeout_is_distinct_from_exit_124(self):
        with (
            patch.object(guest.subprocess, "Popen") as popen,
            patch.object(guest, "stop_group") as stop,
        ):
            proc = popen.return_value
            proc.wait.side_effect = [124, subprocess.TimeoutExpired("fixture", 60)]
            self.assertFalse(guest.run_step("fixture", None)["timeout"])
            stop.assert_not_called()
            result = guest.run_step("fixture", None)
            proc.wait.assert_called_with(timeout=60)
            stop.assert_called_once_with(proc)
            self.assertEqual((result["rc"], result["timeout"]), (-1, True))
