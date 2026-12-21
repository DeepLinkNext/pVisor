import json
import tempfile
import unittest
from pathlib import Path

import run
import status


class ReplayTests(unittest.TestCase):
    def test_task_inventory_and_entrypoints(self):
        inventory = run.inventory()
        numbers = set()
        for path in run.HERE.glob("*/task.json"):
            task = path.parent
            with self.subTest(task=task.name):
                config = json.loads(path.read_text())
                self.assertNotIn(config["number"], numbers)
                numbers.add(config["number"])
                self.assertIn(config.get("image_trial", config["trial"]), inventory)
                for mode in ("run", "prepare", *run.BACKENDS):
                    self.assertEqual((task / (mode + ".sh")).resolve(strict=True),
                                     run.HERE / "run.sh")
                if (task / "trajectory.json").exists() or "image_trial" in config:
                    run.inputs(task, fetch=False)
        self.assertEqual(len(numbers), 44)

    def test_local_input_is_never_silently_replaced(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp, "trajectory.json")
            path.write_text("changed")
            with self.assertRaises(ValueError):
                run.checked_input(path, "0" * 64, None, True)
            self.assertEqual(path.read_text(), "changed")

    def test_missing_files_are_not_successful_comparisons(self):
        outputs = ["/a", "/b"]
        ref = {"complete": True, "files": {"/a": "one", "/b": "two"}}
        partial = {"complete": True, "files": {"/a": "one"}}
        self.assertEqual(run.compare(ref, ref, outputs), "files match")
        self.assertEqual(run.compare(ref, partial, outputs), "files unverified (1/2 matched)")
        self.assertEqual(run.compare(partial, partial, outputs), "files unverified (1/2 matched)")
        partial["files"]["/a"] = "other"
        self.assertEqual(run.compare(ref, partial, outputs), "files differ")
        partial["complete"] = False
        self.assertEqual(run.compare(ref, partial, outputs), "incomplete")

    def test_single_backend_does_not_replace_comparison(self):
        with tempfile.TemporaryDirectory() as tmp:
            task = Path(tmp)
            for selection in ("all", "rngk"):
                folder = task / ".work" / selection
                folder.mkdir(parents=True)
                run.save(folder / "summary.json", {"selection": selection})
            self.assertEqual(status.latest(task)["selection"], "all")


if __name__ == "__main__":
    unittest.main()
