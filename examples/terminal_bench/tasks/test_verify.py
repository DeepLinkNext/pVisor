"""Offline regression cases for comparisons of saved Terminal-Bench records."""

import hashlib
import json
import tempfile
import unittest
from pathlib import Path

import verify


class SemanticTests(unittest.TestCase):
    def test_caffe_timing_preserves_training_metrics(self):
        path = "/app/caffe/training_output.txt"
        log = b"Iteration 25 (3.21 iter/s, 7.79s/25 iters), loss = 1.02\nTest net output #0: accuracy = 0.53\n"
        expected = verify.content(path, log)
        self.assertEqual(
            expected, verify.content(path, log.replace(b"3.21", b"5").replace(b"7.79", b"5"))
        )
        self.assertEqual(expected, verify.content(path, b"Waiting for data\n" + log))
        self.assertNotEqual(expected, verify.content(path, b"Waiting for data: timeout\n" + log))
        self.assertNotEqual(
            verify.content("other.txt", log),
            verify.content("other.txt", b"Waiting for data\n" + log),
        )
        for field in (b"Iteration 25", b"25 iters", b"1.02", b"0.53"):
            self.assertNotEqual(expected, verify.content(path, log.replace(field, b"0")))

    def test_stan_diagnostic_only_ignores_temporary_directory(self):
        line = "Exception: -nan (in '/tmp/httpstan_68g_hhu7/model_75im7hrz.stan', line 67)"
        normalize = verify.normalize_diagnostic
        self.assertEqual(normalize(line), normalize(line.replace("68g_hhu7", "amf5l72_")))
        for token in ("-nan", "75im7hrz", "line 67"):
            self.assertNotEqual(normalize(line), normalize(line.replace(token, "different")))

    def test_posterior_estimates_are_headerless_and_finite(self):
        for name, size in (("alpha", 1), ("sigma", 1), ("rho", 3), ("beta", 3)):
            path = f"/app/{name}_est.csv"
            raw = b"1.25e-2\n" * size
            self.assertEqual(verify.content(path, raw), [["1.25e-2"]] * size)
            for bad in (raw + b"0\n", b"nan\n" * size, b"1,2\n" * size, b"header\n" * size):
                with self.assertRaises(ValueError):
                    verify.content(path, bad)
        with self.assertRaises(ValueError):
            verify.content("/app/summary.csv", b"1.25\n")

    def test_stacked_parameters_are_local_to_each_test(self):
        source = """def test_exists(): pass
@pytest.mark.parametrize("bias", [True, False])
@pytest.mark.parametrize("world_size", [1, 2, 4])
def test_linear(bias, world_size): pass
"""
        self.assertEqual(
            verify.expected_cases(source, {}),
            [
                "test_exists",
                "test_linear[1-False]",
                "test_linear[1-True]",
                "test_linear[2-False]",
                "test_linear[2-True]",
                "test_linear[4-False]",
                "test_linear[4-True]",
            ],
        )
        for invalid in ("[]", "load_cases()", "[1, 2], ids=['x', 'y']"):
            with self.assertRaises(ValueError):
                verify.expected_cases(source.replace("[1, 2, 4]", invalid), {})

    def test_latest_round_ignores_single_backend_and_keeps_pending_attempt(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name, tag, arms in (
                ("a", "current", verify.ARMS),
                ("b", "current", verify.ARMS),
                ("c", "current", ["docker"]),
                ("d", "other", verify.ARMS),
                ("e", "current", verify.ARMS),
                ("f", "current", verify.ARMS),
            ):
                folder = root / name
                folder.mkdir()
                (folder / "summary.json").write_text(
                    json.dumps(
                        {
                            "round": tag,
                            "selection": {"e": "solution", "f": "sync-commands"}.get(name, "all"),
                            "backends": arms,
                            "runs": [],
                        }
                    )
                )
            records = verify.attempts(root.glob("*/summary.json"), "current")
            self.assertEqual([folder.name for folder, _ in records], ["b", "a"])

    def test_parameterized_verifier_requires_every_case(self):
        source = "def test_pair(): pass\ndef test_speed(): pass"
        self.assertEqual(
            verify.expected_cases(source, {"solution_parameters": [2, 3]}),
            ["test_pair[2]", "test_pair[3]", "test_speed[2]", "test_speed[3]"],
        )

    def test_eigenvalue_residual_is_not_timing_noise(self):
        failure = "AssertionError: Ax = λx for (2, 2), absolute residual 1.835579e+00"
        self.assertEqual(
            verify.terminal(failure + "\nelapsed: 0.01s"),
            verify.terminal(failure + "\nelapsed: 0.02s"),
        )
        for changed in (
            failure.replace("1.835579", "2.919860"),
            failure.replace("(2, 2)", "(4, 4)"),
            "PASSED",
        ):
            self.assertNotEqual(verify.terminal(failure), verify.terminal(changed))

    def test_terminal_preserves_answers_failures_and_file_sizes(self):
        left = "\033[32m2026-01-01 12:01:01 INFO elapsed: 2s\033[0m\r\n-rw-r--r-- 1 root root 12 Jan  1 12:00 out"
        right = (
            "2026-02-01 19:02:00 INFO elapsed: 3.25s\n-rw-r--r-- 1 root root 12 Feb  1 19:01 out"
        )
        self.assertEqual(verify.terminal(left), verify.terminal(right))
        for change in ("12 Feb", "INFO", "out"):
            self.assertNotEqual(
                verify.terminal(left), verify.terminal(right.replace(change, "changed"))
            )
        self.assertNotEqual(
            verify.terminal("answer: 2025-08-12"), verify.terminal("answer: 2025-08-13")
        )
        self.assertNotEqual(verify.terminal("1 passed in 1s"), verify.terminal("1 failed in 1s"))

    def test_unittest_summary_ignores_only_duration(self):
        text = "-" * 70 + "\nRan 1 test in 0.022s\n\nOK"
        normal = verify.terminal(text)
        self.assertEqual(normal, verify.terminal(text.replace("0.022", "0.033")))
        for change in ("2 tests", "1 failure"):
            self.assertNotEqual(normal, verify.terminal(text.replace("1 test", change)))
        self.assertNotEqual(normal, verify.terminal(text.replace("OK", "FAILED (failures=1)")))
        self.assertEqual(verify.terminal("Ran 1 test in 0.022s"), "Ran 1 test in 0.022s")

    def test_structured_files(self):
        parse = verify.content
        self.assertEqual(parse("x.json", b'{"a":1,"b":2}'), parse("x.json", b'{ "b":2, "a":1 }'))
        self.assertNotEqual(parse("x.json", b"[1,2]"), parse("x.json", b"[2,1]"))
        self.assertNotEqual(parse("x.json", b"true"), parse("x.json", b"1"))
        self.assertEqual(parse("x.csv", b'a,b\r\n"1",2\r\n'), parse("x.csv", b"a,b\n1,2\n"))
        self.assertEqual(parse("x.toml", b"a=1\nb=2"), parse("x.toml", b"b = 2\na = 1"))
        self.assertEqual(
            parse("x.xml", b'<a b="2" c="1"/>'), parse("x.xml", b'<a c="1" b="2"></a>')
        )
        self.assertNotEqual(parse("x.bin", b"\x00\r\n"), parse("x.bin", b"\x00\n"))
        for path, payload in (
            ("x.json", b'{"a":1,"a":2}'),
            ("/app/recover.json", b"[]"),
            ("torus.py", b"__EOF>\ncd /app"),
            ("/app/answer.txt", b"12,000"),
        ):
            with self.subTest(path=path), self.assertRaises((ValueError, SyntaxError)):
                parse(path, payload)

    def test_calendar_metadata_is_not_the_meeting_time(self):
        event = b"DTSTAMP:20250101T000000Z\nDTSTART:20240117T110000Z"
        actual = verify.content("event.ics", event)
        self.assertEqual(actual, verify.content("event.ics", event.replace(b"2025", b"2026")))
        self.assertNotEqual(
            actual, verify.content("event.ics", event.replace(b"110000", b"120000"))
        )

    def test_sqlite_distinct_aggregate_is_not_a_distinct_window(self):
        with self.assertRaisesRegex(ValueError, "DISTINCT"):
            verify.content(
                "/app/sol.sql", b"SELECT COUNT(DISTINCT s.id) OVER (PARTITION BY a) FROM s;"
            )
        valid = b"SELECT COUNT(DISTINCT s.id), ROW_NUMBER() OVER (ORDER BY a) FROM s GROUP BY a;"
        self.assertEqual(verify.content("/app/sol.sql", valid), valid.decode())

    def test_dag_edges_are_unordered_but_directions_matter(self):
        path = "/app/intervened_dag.csv"
        edges = b"to,from\nD,U\nM,U\nM,R\nD,Y\nR,U\n"
        self.assertEqual(
            verify.content(path, edges),
            verify.content(path, edges.replace(b"D,U\nM,U", b"M,U\nD,U")),
        )
        self.assertNotEqual(
            verify.content(path, edges), verify.content(path, edges.replace(b"D,U", b"U,D"))
        )


class RecordTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        self.config = dict(number=8, outputs=["/app/summary.csv"])
        self.summary = dict(self.config, trial="example", expected=1, inputs={}, runs=[])
        for i, arm in enumerate(verify.ARMS):
            dest = self.folder / arm
            dest.mkdir()
            raw = b"a,b\n1,2\n" if i == 0 else b'a,b\r\n1,"2"\r\n'
            (dest / "artifact-0").write_bytes(raw)
            frame = f"done, elapsed: {i}s"
            call = dict(
                tool_call_id="1", function_name="bash_command", shell_status=0, terminal=frame
            )
            (dest / "replay.json").write_text(json.dumps({"calls": [call]}))
            self.summary["runs"].append(
                dict(
                    backend=arm,
                    complete=True,
                    exit=0,
                    calls=1,
                    files={"/app/summary.csv": hashlib.sha256(raw).hexdigest()},
                    frame=hashlib.sha256(frame.encode()).hexdigest(),
                    copy_errors={},
                )
            )
        (self.folder / "summary.json").write_text(json.dumps(self.summary))

    def test_equivalence_is_not_official_success(self):
        result = verify.verify(self.folder, self.config)
        self.assertTrue(result["consistent"])
        self.assertNotIn("official", result)
        self.assertEqual(result["vs_docker"], {"linux-fw": "equivalent", "rngk": "equivalent"})
        self.assertFalse(verify.verify(self.folder, self.config, strict=True)["consistent"])

    def test_sqlite_replay_needs_no_reference_data(self):
        task = Path(__file__).resolve().parent / "5"
        config = json.loads((task / "task.json").read_text())
        del config["solution_verifier_sha256"]
        self.summary.update(number=5, outputs=config["outputs"])
        row = {"word": "testword02", "value": 10}

        def record(rows):
            raw = json.dumps(rows).encode()
            for r in self.summary["runs"]:
                (self.folder / r["backend"] / "artifact-0").write_bytes(raw)
                r["files"] = {"/app/recover.json": hashlib.sha256(raw).hexdigest()}
            (self.folder / "summary.json").write_text(json.dumps(self.summary))
            return verify.verify(self.folder, config)

        result = record([row, row, dict(row, value=11)])
        self.assertTrue(result["consistent"])
        self.assertNotIn("official", result)
        self.assertNotIn("recovery", result)
        self.assertEqual(
            result["checks"]["/app/recover.json"], dict.fromkeys(verify.ARMS[1:], "exact")
        )
        self.assertEqual(result["vs_docker"], dict.fromkeys(verify.ARMS[1:], "equivalent"))
        result = record([])
        self.assertFalse(result["consistent"])
        self.assertEqual(result["vs_docker"], dict.fromkeys(verify.ARMS[1:], "unverified"))
        record([row])
        (self.folder / "rngk/artifact-0").write_bytes(b"changed")
        result = verify.verify(self.folder, config)
        self.assertEqual(result["vs_docker"], {"linux-fw": "equivalent", "rngk": "unverified"})

    def test_pytest_warnings_do_not_hide_missing_or_failed_cases(self):
        log = self.folder / "run.log"
        prefix = "=== test session starts ===\ntest_outputs.py::test_query PASSED\n"
        log.write_text(prefix + "=== 1 passed, 581 warnings in 0.19s ===\n")
        _, text, _, warnings = verify.evidence(self.folder, {}, True)
        self.assertEqual(warnings, ["pytest warnings: 581"])
        self.assertIn("581 warnings in <time>", text)
        for summary in ("2 passed, 1 warning", "1 failed, 1 passed", "1 passed, 1 skipped"):
            log.write_text(prefix + f"=== {summary} in 0.20s ===\n")
            with self.assertRaises(ValueError):
                verify.evidence(self.folder, {}, True)

    def test_pytest_long_duration_and_padding_are_presentation_only(self):
        log = self.folder / "run.log"
        prefix = "=== test session starts ===\ntest_outputs.py::test_query PASSED\n"
        normalized = []
        for summary in (
            "====== 1 passed in 2.89s ======",
            "===== 1 passed in 20.38s ======",
            "== 1 passed in 120.82s (0:02:00) ==",
        ):
            log.write_text(prefix + summary + "\n")
            normalized.append(verify.evidence(self.folder, {}, True)[1])
        self.assertEqual(len(set(normalized)), 1)
        log.write_text(prefix + "== 1 passed in 120.82s (0:02:99) ==\n")
        with self.assertRaises(ValueError):
            verify.evidence(self.folder, {}, True)

    def test_checked_replay_preserves_git_objects_and_legacy_output_list(self):
        path = "/tmp/merge.txt"
        self.config["checked_replay"] = {"example": [path]}
        self.assertTrue(verify.verify(self.folder, self.config)["consistent"])
        self.summary.update(
            outputs=[*self.config["outputs"], path], inputs={"checked-replay.sh": "sha"}
        )
        for run in self.summary["runs"]:
            arm = run["backend"]
            raw = {
                "docker": b"commit tree master recover\n",
                "linux-fw": b"commit other master recover\n",
                "rngk": b"commit tree recover master\n",
            }[arm]
            (self.folder / arm / "artifact-1").write_bytes(raw)
            run["files"][path] = hashlib.sha256(raw).hexdigest()
        (self.folder / "summary.json").write_text(json.dumps(self.summary))
        result = verify.verify(self.folder, self.config)
        self.assertFalse(result["consistent"])
        self.assertEqual(result["checks"][path], {"linux-fw": "different", "rngk": "different"})

    def test_nonzero_status_is_not_normalized(self):
        path = self.folder / "rngk/replay.json"
        data = json.loads(path.read_text())
        data["calls"][0]["shell_status"] = 1
        path.write_text(json.dumps(data))
        result = verify.verify(self.folder, self.config)
        self.assertEqual(result["checks"]["checkpoints"]["rngk"], "different")
        self.assertFalse(result["consistent"])

    def test_echo_without_result_or_prompt_is_not_equivalent(self):
        command = "pvisor-replay> python3 check.py"
        completed = command + "\nConflict count matches.\npvisor-replay>"
        self.assertNotEqual(verify.terminal(command), verify.terminal(completed))
        self.assertNotEqual(
            verify.terminal(completed), verify.terminal(completed.rsplit("\n", 1)[0])
        )
        self.assertNotEqual(
            verify.terminal("[master ddec103] Merge"), verify.terminal("[master f35af6e] Merge")
        )

    def test_scrolled_crash_is_reported_once_but_echo_is_not(self):
        path = self.folder / "rngk/replay.json"
        data = json.loads(path.read_text())
        message = "> Aborted (core dumped)\nSegmentation fault (core dumped)"
        data["calls"][:0] = [dict(data["calls"][0], terminal=message)] * 2
        path.write_text(json.dumps(data))
        result = dict(self.summary["runs"][-1], calls=3)
        self.assertEqual(
            verify.evidence(path.parent, result, False)[-1],
            ["call 1: crash diagnostic: Segmentation fault (core dumped)"],
        )

    def test_compiler_failures_survive_successful_pipeline_status(self):
        path = self.folder / "rngk/replay.json"
        frame = (
            "> main.rs:1:2: error: quoted\nerror: aborting due to previous error\n"
            "main.rs:4:1: error: unknown type\nG++ exit: 0\npvisor-replay>"
        )
        call = dict(tool_call_id="1", function_name="bash_command", terminal=frame, shell_status=0)
        path.write_text(json.dumps({"calls": [call]}))
        result = dict(calls=1, frame=hashlib.sha256(frame.encode()).hexdigest())
        self.assertEqual(
            verify.evidence(path.parent, result, False)[-1],
            [
                "call 1: compiler diagnostic: error: aborting due to previous error",
                "call 1: compiler diagnostic: main.rs:4:1: error: unknown type",
            ],
        )

    def test_completion_handshake_does_not_clear_syntax_error_or_confirm_echo(self):
        path = self.folder / "rngk/replay.json"
        frame = "python3 benchmark.py"
        calls = [
            dict(
                tool_call_id="1",
                function_name="bash_command",
                terminal="SyntaxError: invalid syntax",
            ),
            dict(tool_call_id="2", function_name="bash_command", terminal=frame),
            dict(tool_call_id="3", function_name="mark_task_complete", terminal=frame),
        ]
        for ending, warning_count in (
            ("", 2),
            ("\npvisor-replay>", 1),
            ("\npvisor-replay[3:0:4]>", 1),
        ):
            calls[-1]["terminal"] = frame + ending
            path.write_text(json.dumps({"calls": calls}))
            result = dict(calls=3, frame=hashlib.sha256((frame + ending).encode()).hexdigest())
            warnings = verify.evidence(path.parent, result, False)[-1]
            self.assertEqual(len(warnings), warning_count)
            self.assertIn("call 1: syntax diagnostic", warnings[0])

    def test_corrupt_and_missing_artifacts_cannot_pass(self):
        (self.folder / "rngk/artifact-0").write_bytes(b"wrong")
        (self.folder / "linux-fw/artifact-0").unlink()
        result = verify.verify(self.folder, self.config)
        self.assertEqual(list(result["checks"]["/app/summary.csv"].values()), ["unverified"] * 2)
        self.assertFalse(result["consistent"])

    def test_incomplete_speedup_matrix_cannot_pass(self):
        task = Path(__file__).resolve().parent / "6"
        config = json.loads((task / "task.json").read_text())
        source = (task / "trajectories/verifier.py.txt").read_bytes()
        names = verify.expected_cases(source, config)
        self.assertEqual(len(names), 27)
        self.summary.update(
            number=6,
            mode="solution",
            outputs=config["outputs"],
            inputs={"test_outputs.py": config["solution_verifier_sha256"]},
        )
        for r in self.summary["runs"]:
            raw = b"import numpy\n"
            (self.folder / r["backend"] / "artifact-0").write_bytes(raw)
            r.update(calls=0, files={"/app/eigen.py": hashlib.sha256(raw).hexdigest()})
        (self.folder / "summary.json").write_text(json.dumps(self.summary))

        def write_log(arm, cases):
            text = "=== test session starts ===\n"
            text += "".join(f"test_outputs.py::{name} PASSED\n" for name in cases)
            text += f"=== {len(cases)} passed in 0.1s ===\n"
            (self.folder / arm / "run.log").write_text(text)

        for arm in verify.ARMS:
            write_log(arm, names)
        self.assertTrue(verify.verify(self.folder, config)["consistent"])
        names.remove("test_speedup[10]")
        write_log("rngk", names)
        result = verify.verify(self.folder, config)
        self.assertFalse(result["consistent"])
        self.assertIn(
            "rngk: terminal: pytest cases do not match the task verifier", result["errors"]
        )


if __name__ == "__main__":
    unittest.main()
