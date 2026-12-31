import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import run

import guest


class SystemBenchTests(unittest.TestCase):
    def test_inventory(self):
        self.assertEqual(set(run.SOURCES), set(guest.PATTERNS))
        self.assertEqual(set(run.SOURCES), {p.stem for p in (run.HERE / "tasks").glob("*.sh")})
        self.assertEqual(
            {s["language"] for s in run.SOURCES.values()},
            {"C", "C++", "Go", "Rust", "Java", "Node.js"},
        )
        for spec in run.SOURCES.values():
            self.assertRegex(spec["sha256"], "^[0-9a-f]{64}$")
            self.assertTrue(spec["url"].startswith("https://"))

    def test_separate_test_archive(self):
        self.assertEqual([name for name, _ in run.archives(["lua"])], ["lua", "lua-tests"])
        with tempfile.TemporaryDirectory() as tmp:
            record = Path(tmp)
            inputs = {"lua": run.SOURCES["lua"]["sha256"]}
            for missing in (True, False):
                if not missing:
                    inputs["lua-tests"] = "0" * 64
                run.save(record / "summary.json", dict(suites=["lua"], inputs=inputs))
                with self.assertRaisesRegex(ValueError, "source mismatch: lua-tests"):
                    run.verify(record)

    def test_writeback_profile(self):
        key = "PVISOR_VM_FS_WRITEBACK"
        with patch.dict("os.environ", {}, clear=True):
            self.assertNotIn(key, run.backend_env("linux-fw", ["git"]))
            self.assertNotIn(key, run.backend_env("rngk", ["redis"]))
            self.assertEqual(run.backend_env("linux-fw", ["git", "redis"])[key], "1")
        with patch.dict("os.environ", {key: "0"}):
            self.assertEqual(run.backend_env("linux-fw", ["redis"])[key], "0")

    def test_test_counts(self):
        for name, output, expected in [
            ("fmt", "1/3 Test #1: base-test ...... Passed 0.02 sec", 1),
            (
                "zlib",
                "*** zlib test OK ***\n*** zlib shared test OK ***\n*** zlib 64-bit test OK ***",
                3,
            ),
            ("xxhash", "--- PASS: TestReset (0.00s)", 1),
            ("itoa", "test test_u64_0 ... ok", 1),
            ("junit", "OK (14 tests)", 14),
            ("nanoid", "# pass 36", 36),
            ("sqlite", "0 errors out of 12 tests\n" * 3, 36),
            ("sqlite", "0 errors out of 12 tests\n" * 2, 0),
            ("git", "ok 1 - strvec::pop_empty_array\nok 2 - strvec::split", 2),
            ("libuv", "ok 1 - timer\n" * 11, 0),
            ("libuv", "".join(f"ok 1 - test_{i}\n" for i in range(11)), 11),
            ("lua", "final OK !!!", 1),
            ("redis", "15 tests, 15 passed, 0 failed", 15),
            ("redis", "15 tests, 14 passed, 1 failed", 0),
        ]:
            with self.subTest(name=name):
                self.assertEqual(guest.checks(name, output), expected)

    def test_fresh_and_resident(self):
        for args, groups in [([], [["fmt"], ["itoa"]]), (["--resident"], [["fmt", "itoa"]])]:
            with (
                patch("sys.argv", ["run.py", "all", *args, "fmt", "itoa"]),
                patch.dict("os.environ"),
                patch.object(run, "run") as execute,
            ):
                run.main()
                self.assertEqual([call.args[0] for call in execute.call_args_list], groups)

    def test_offline_verification(self):
        with tempfile.TemporaryDirectory() as tmp:
            record = Path(tmp)
            summary = dict(
                suites=["zlib"],
                inputs={"zlib": run.SOURCES["zlib"]["sha256"]},
                backends=list(run.BACKENDS),
                exit=dict.fromkeys(run.BACKENDS, 0),
            )
            run.save(record / "summary.json", summary)
            events = [
                dict(suite="zlib", phase=phase, exit=0, checks=2)
                for phase in ("extract", "build", "test")
            ]

            def write(backend, items):
                (record / f"{backend}.log").write_text(
                    "".join("SYSTEM:" + json.dumps(event) + "\n" for event in items)
                )

            for backend in run.BACKENDS:
                write(backend, events)
            run.verify(record)
            for bad in (events[:-1], events[::-1], [*events, events[0]]):
                write("rngk", bad)
                with self.assertRaises(ValueError):
                    run.verify(record)
            for change in (
                dict(checks=0),
                dict(checks=1),
                dict(exit=124),
                dict(signal_diagnostic="Segmentation fault"),
            ):
                write("linux-fw", events)
                write("rngk", [*events[:-1], events[-1] | change])
                with self.assertRaises(ValueError):
                    run.verify(record)
