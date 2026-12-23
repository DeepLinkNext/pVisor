import ast
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import run
import status


class ReplayTests(unittest.TestCase):
    def test_task_inventory_and_entrypoints(self):
        inventory = run.inventory()
        numbers = set()
        for path in run.TASKS.glob("*/task.json"):
            task = path.parent
            with self.subTest(task=task.name):
                config = json.loads(path.read_text())
                self.assertFalse(path.is_symlink())
                self.assertEqual(task.name, str(config["number"]))
                self.assertNotIn(config["number"], numbers)
                numbers.add(config["number"])
                self.assertIn(config.get("image_trial", config["trial"]), inventory)
                for mode in ("run", "prepare", *run.BACKENDS):
                    self.assertEqual(
                        (task / (mode + ".sh")).resolve(strict=True), run.TASKS / "run.sh"
                    )
                with patch.object(
                    run.subprocess, "run", side_effect=AssertionError("unexpected download")
                ):
                    for trial in run.trials(task):
                        run.inputs(task, trial=trial)
        self.assertTrue({1, 13, 79}.issubset(numbers))
        self.assertGreaterEqual(len(numbers), 44)

    def test_preparation_failure_preserves_stage_and_timeout(self):
        for exit_code, reason in ((124, "timeout"), (137, "signal"), (1, "failed")):
            with (
                self.subTest(code=exit_code),
                tempfile.TemporaryDirectory() as tmp,
                patch.object(run, "command", return_value=exit_code) as command,
            ):
                path = Path(tmp)
                with self.assertRaisesRegex(RuntimeError, f"pull {reason}"):
                    run.prepare(
                        path,
                        dict(image="example", memory="2GiB"),
                        path,
                        path,
                        "tag",
                        "cli",
                        False,
                        pull_timeout=1800,
                    )
                self.assertEqual(command.call_args.args[-1], 1800)
                stage = json.loads((path / "stages.json").read_text())["pull"]
                self.assertEqual(stage["exit"], exit_code)
                self.assertEqual(stage["outcome"], reason)
                self.assertGreaterEqual(stage["seconds"], 0)

    def test_large_image_build_budget_does_not_extend_guest_run(self):
        cfg, spec, _ = run.inputs(run.TASKS / "60")
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.object(run, "command", side_effect=[0, 124]) as command,
        ):
            path = Path(tmp)
            with self.assertRaisesRegex(RuntimeError, "build timeout"):
                run.prepare(
                    path,
                    spec,
                    path,
                    path,
                    "tag",
                    "cli",
                    True,
                    pull_timeout=cfg["pull_timeout"],
                    build_timeout=cfg["build_timeout"],
                )
            pull, build = command.call_args_list
            self.assertEqual(pull.args[-1], 3600)
            self.assertEqual(build.args[-1], 2400)
            argv = build.args[0]
            self.assertEqual(argv[argv.index("--timeout") + 1], "600")
            stages = json.loads((path / "stages.json").read_text())
            self.assertEqual(stages["build"]["limit"], 2400)
            self.assertNotIn("load", stages)

    def test_excluded_task_cannot_launch(self):
        task = run.TASKS / "26"
        self.assertEqual(run.trials(task), [])
        with self.assertRaisesRegex(ValueError, "outside this replay suite"):
            run.inputs(task)

    def test_numbered_task_rejects_another_tasks_trial(self):
        with self.assertRaisesRegex(ValueError, "trial does not belong"):
            run.inputs(run.TASKS / "7", trial=run.trials(run.TASKS / "1")[0])

    def test_local_input_is_never_silently_replaced(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp, "trajectory.json")
            path.write_text("changed")
            with self.assertRaises(ValueError):
                run.checked_input(path, "0" * 64)
            self.assertEqual(path.read_text(), "changed")

    def test_scheduling_paces_only_the_reviewed_trial_and_preserves_input(self):
        import replay

        task = run.TASKS / "23"
        config, _, calls = run.inputs(task)
        for trial in run.trials(task):
            if trial != config["trial"]:
                self.assertNotIn("pace_heredoc", run.inputs(task, trial=trial)[0])
        (call,) = (c for c in calls if c["tool_call_id"] == config["pace_heredoc"])
        keys = call["arguments"]["keystrokes"]
        self.assertGreater(len(keys), 4096)
        frames = (f"pvisor-replay-more[{i}]>" for i in range(1, keys.count("\n")))
        with (
            patch.object(replay, "capture", side_effect=frames),
            patch.object(replay, "pane_dead", return_value=False),
            patch.object(replay, "send_keys") as send,
        ):
            replay.send_heredoc(keys, "pvisor-replay>")
        self.assertEqual([c.args[0] for c in send.call_args_list], keys.splitlines(keepends=True))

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

    def test_solution_outputs_are_not_required_from_the_original_trace(self):
        task = run.TASKS / "7"
        original, _, _ = run.inputs(task)
        self.assertEqual(original["outputs"], ["/app/pyknotid/pyknotid/make/torus.py"])
        self.assertFalse(any(k.startswith("solution_") for k in original))

    def test_cython_replays_stage_the_checked_build_script(self):
        task = run.TASKS / "7"
        script = "build-pyknotid.sh"
        for trial in run.trials(task):
            with self.subTest(trial=trial), tempfile.TemporaryDirectory() as tmp:
                config, spec, calls = run.inputs(task, trial=trial)
                keys = [call["arguments"].get("keystrokes", "") for call in calls]
                self.assertEqual(sum(f"bash /inputs/{script}" in k for k in keys), 1)
                self.assertNotIn("__EOF>", "".join(keys))
                staged = run.stage(task, config, spec, Path(tmp) / "inputs")
                self.assertEqual(staged[script], config["shared_inputs"][script])
                self.assertNotIn("solution.sh", staged)
                config["shared_inputs"][script] = "0" * 64
                with self.assertRaisesRegex(ValueError, "changed input"):
                    run.stage(task, config, spec, Path(tmp) / "bad")

    def test_bn_verification_dependencies_do_not_change_replay(self):
        task = run.TASKS / "12"
        original, spec, calls = run.inputs(task)
        self.assertEqual(len(calls), 323)
        baseline = run.image_recipe(task, spec)
        self.assertIn("python3-pandas", baseline)
        self.assertNotIn("python3-pytest", baseline)
        with tempfile.TemporaryDirectory() as tmp:
            staged = run.stage(task, original, spec, Path(tmp) / "inputs")
            self.assertEqual(set(staged), {"guest-replay.sh", "replay.py", "trajectory.json"})

    def test_cancellation_verifier_uses_the_recorded_candidate(self):
        task = run.TASKS / "2"
        config, _, calls = run.inputs(task)
        source = (run.fixtures(task, config) / "candidate.py.txt").read_text()
        self.assertEqual(
            calls[2]["arguments"]["keystrokes"], f"cat > run.py << 'EOF'\n{source}EOF\n"
        )

    def test_all_former_solutions_stage_only_replay_inputs(self):
        for script in run.TASKS.glob("*/solution.sh"):
            with self.subTest(task=script.parent.name), tempfile.TemporaryDirectory() as tmp:
                config, spec, calls = run.inputs(script.parent)
                self.assertTrue(calls)
                staged = run.stage(script.parent, config, spec, Path(tmp) / "inputs")
                self.assertEqual(staged["trajectory.json"], spec["sha256"])
                self.assertNotIn("solution.sh", staged)
                self.assertNotIn("test_outputs.py", staged)
                self.assertNotIn("verifier.py.txt", staged)

    def test_repaired_command_boundaries(self):
        def keys(number, trial):
            _, _, calls = run.inputs(run.TASKS / str(number), trial=trial)
            return {c["tool_call_id"]: c["arguments"].get("keystrokes") for c in calls}

        merge = keys(3, "multi-source-data-merger__WF9KSVw")
        for call in ("call_4_4", "call_5_6"):
            self.assertTrue(merge[call].startswith("od -An -tx1"))
        self.assertTrue(merge["call_5_16"].endswith("\nPY\n"))
        eigen = keys(6, "largest-eigenval__xdGdW5W")
        for call in ("call_3_2", "call_6_2", "call_7_1"):
            self.assertTrue(eigen[call].endswith('\n"\n'))
        polyglot = keys(55, "polyglot-rust-c__jEEKPvr")
        self.assertEqual(polyglot["call_16_1"], "od -An -tx1 -N64 main_cpp\n")
        self.assertTrue(keys(55, "polyglot-rust-c__fSyavwK")["call_4_5"].endswith("\n"))
        for trial, call, term in (
            ("RgSkj2T", "call_12_9", "download"),
            ("Fhdup8t", "call_113_2", "sam_model_registry"),
            ("Pn43XLb", "call_17_9", "MobileSAM"),
        ):
            self.assertEqual(
                keys(68, f"sam-cell-seg__{trial}")[call], f'grep -r "{term}" -n /app | head -20\n'
            )
        cobol = keys(19, "cobol-modernization__EKj8wrJ")
        self.assertTrue(cobol["call_20_2"].endswith("\nEOF\n"))
        edit = keys(4, "large-scale-text-editing__5Zcr5GZ")
        self.assertTrue(edit["call_6_7"].startswith('echo "'))
        bn = keys(12, "bn-fit-modify__VidtAsZ")
        for call, delimiter in (("call_48_2", "EOF"), ("call_50_2", "PY")):
            body = bn[call].splitlines()
            self.assertEqual(body[-1], delimiter)
            ast.parse("\n".join(body[1:-1]))

    def test_final_shell_requires_evidence_before_accepting_a_full_replay(self):
        task = run.TASKS / "76"
        cfg, spec, calls = run.inputs(task)
        self.assertEqual(cfg["final_shell_trials"], [cfg["trial"]])
        cfg.update(spec, wait=0, mode="--sync-final-shell")
        state = json.dumps([{"State": {"Status": "exited", "ExitCode": 0}}])
        for confirmed in (False, True):
            actual = [dict(c, terminal="") for c in calls]
            if confirmed:
                actual[-3].update(
                    final_shell_check="command_echo", shell_status=1, sync_seconds=0.4
                )

            def copy_file(exe, name, remote, local):
                if remote == "/tmp/replay.json":
                    run.save(local, {"calls": actual})
                else:
                    local.write_bytes(b"file")

            with (
                tempfile.TemporaryDirectory() as tmp,
                patch.dict(os.environ),
                patch.object(run, "command", return_value=0) as command,
                patch.object(run, "copy_file", copy_file),
                patch.object(run.subprocess, "check_output", return_value=state),
            ):
                result = run.replay("rngk", "cli", "image", tmp, Path(tmp), cfg, calls)
                args = command.call_args_list[0].args[0]
                self.assertIn("--sync-final-shell", args)
                self.assertNotIn("--sync-commands", args)
                self.assertEqual(result["complete"], confirmed)
                if confirmed:
                    self.assertEqual(result["shell_status"], 1)

    def test_trial_selection_is_scoped_and_safety_skips_apply_to_run_sh(self):
        for number, args in (
            (3, ["--trial", "regex-log__YjNkvGj"]),
            (3, ["--trial", "multi-source-data-merger__WF9KSVw", "--all-trajectories"]),
            (7, ["--solution"]),
            (10, []),
            (75, ["--all-trajectories"]),
        ):
            with (
                self.subTest(number=number, args=args),
                patch.object(sys, "argv", ["run.py", str(run.TASKS / str(number)), "all", *args]),
                patch.object(sys, "stderr"),
                self.assertRaises(SystemExit) as exc,
            ):
                run.main()
            self.assertEqual(exc.exception.code, 2)

    def test_regex_replays_offline_without_grading_or_solution(self):
        with tempfile.TemporaryDirectory() as tmp:
            import shutil

            task = Path(tmp).resolve() / "tasks" / "1"
            shutil.copytree(run.TASKS / "1", task, ignore=shutil.ignore_patterns(".work"))
            (task / "solution.sh").write_text("exit 0\n")
            (task / "trajectories/verifier.py.txt").unlink()
            _, _, calls = run.inputs(task)

            def command(argv, log, timeout):
                if argv[1] != "run":
                    return 0
                self.assertIn("/inputs/guest-replay.sh", argv)
                self.assertIn("--calls-only", argv)
                self.assertNotIn("/inputs/solution.sh", argv)
                self.assertEqual(argv[argv.index("--network") + 1], "none")
                return int(log.parent.name == "linux-fw")

            def copy_file(exe, name, remote, local):
                if remote == "/tmp/replay.json":
                    run.save(local, {"calls": [dict(c, terminal="done") for c in calls]})
                    return
                self.assertEqual(remote, "/app/regex.txt")
                if local.parent.name == "rngk":
                    raise FileNotFoundError(remote)
                local.write_text("output")

            state = json.dumps([{"State": {"Status": "exited", "ExitCode": 0}}])
            with (
                patch.dict(os.environ, PVISOR_BIN=sys.executable),
                patch.object(sys, "argv", ["run.py", str(task), "all"]),
                patch.object(run.shutil, "disk_usage", return_value=SimpleNamespace(free=2**35)),
                patch.object(run, "prepare", return_value="manifest"),
                patch.object(run, "command", command),
                patch.object(run, "copy_file", copy_file),
                patch.object(run.subprocess, "check_output", return_value=state),
            ):
                with self.assertRaises(SystemExit) as exc:
                    run.main()
            self.assertEqual(exc.exception.code, 1)
            (path,) = task.glob(".work/run-*/summary.json")
            summary = json.loads(path.read_text())
            self.assertEqual(
                set(summary["inputs"]),
                {"guest-replay.sh", "replay.py", "trajectory.json"},
            )
            self.assertEqual([r["complete"] for r in summary["runs"]], [True, False, True])
            self.assertIn("/app/regex.txt", summary["runs"][2]["copy_errors"])
            self.assertIn("unverified", summary["runs"][2]["comparison"])

    def test_all_trajectories_default_first_isolated_and_not_in_single_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            task = Path(tmp).resolve() / "tasks" / "7"
            task.mkdir(parents=True)
            names = ["fixture__b", "fixture__a", "fixture__c"]
            config = dict(number=7, trial=names[0], outputs=[])
            run.save(task / "task.json", config)
            inventory = {}
            manifest = {}
            directory = run.fixtures(task, config)
            for name in sorted(names):
                trace = directory / name / "replay.json"
                trace.parent.mkdir(parents=True)
                run.save(trace, {"steps": [{"message": name}]})
                inventory[name] = dict(cpus="1", memory="2GiB", sha256=run.sha(trace))
                manifest[name] = dict(source_sha256=run.sha(trace), sha256=run.sha(trace), calls=1)
            run.save(directory / "manifest.json", manifest)
            launches = []

            def replay(backend, cli, tag, workspace, folder, data, calls, **kwargs):
                name = data["trial"]
                self.assertEqual(folder.name, name)
                self.assertEqual(run.sha(workspace / "trajectory.json"), inventory[name]["sha256"])
                launches.append((name, backend))
                return dict(backend=backend, complete=True, files={}, frame="same")

            with (
                patch.dict(os.environ, PVISOR_BIN=sys.executable),
                patch.object(sys, "argv", ["run.py", str(task), "all", "--all-trajectories"]),
                patch.object(run, "inventory", return_value=inventory),
                patch.object(run, "load_calls", return_value=[dict(arguments={})]),
                patch.object(run.shutil, "disk_usage", return_value=SimpleNamespace(free=2**35)),
                patch.object(run, "prepare", return_value="manifest") as prepare,
                patch.object(run, "command", return_value=0),
                patch.object(run, "replay", replay),
            ):
                self.assertEqual(run.inputs(task)[0]["trial"], names[0])
                run.main()
            prepare.assert_called_once()
            self.assertEqual(launches, [(n, b) for n in names for b in run.BACKENDS])
            self.assertIsNone(status.latest(task))
            self.assertEqual(len(list(task.glob(".work/batch-*/*/summary.json"))), 3)

    def test_fix_git_only_checks_the_pinned_merge_trial(self):
        task = run.TASKS / "9"
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ):
            for trial in run.trials(task):
                config, spec, calls = run.inputs(task, trial=trial)
                workspace = Path(tmp) / trial
                files = run.stage(task, config, spec, workspace)
                checked = trial == "fix-git__Cfsbvzb"
                self.assertEqual("checked-replay.sh" in files, checked)
                self.assertEqual("/tmp/merge.txt" in config["outputs"], checked)
                if not checked:
                    continue
                self.assertEqual(len(calls), 58)
                self.assertEqual(calls[52]["tool_call_id"], "call_14_2")
                self.assertTrue(calls[52]["arguments"]["keystrokes"].startswith("git commit "))
                config.update(spec, wait=14)
                state = json.dumps([{"State": {"Status": "exited", "ExitCode": 0}}])

                def copy_file(exe, name, remote, local):
                    if remote == "/tmp/replay.json":
                        actual = [dict(c, terminal="", shell_status=0) for c in calls[:56]]
                        actual[17]["shell_status"] = 1
                        actual.extend(dict(c, terminal="") for c in calls[56:])
                        run.save(local, dict(calls=actual, command_sync_through=56))
                    elif remote == "/tmp/merge.txt":
                        raise FileNotFoundError(remote)
                    else:
                        local.write_bytes(b"resolved")

                with (
                    patch.object(run, "command", return_value=0) as command,
                    patch.object(run, "copy_file", copy_file),
                    patch.object(run.subprocess, "check_output", return_value=state),
                ):
                    result = run.replay(
                        "docker", "cli", "image", workspace, Path(tmp), config, calls
                    )
                argv = command.call_args_list[0].args[0]
                self.assertIn("/inputs/checked-replay.sh", argv)
                self.assertIn("--sync-commands", argv)
                self.assertEqual(result["last_shell_call"], 56)
                self.assertEqual(result["shell_nonzero"], 1)
                self.assertIn("/tmp/merge.txt", result["copy_errors"])
                self.assertFalse(result["complete"])

    def test_command_comparison_reuses_image_but_not_default_results(self):
        with tempfile.TemporaryDirectory() as tmp:
            task = Path(tmp).resolve() / "tasks" / "1"
            task.mkdir(parents=True)
            config = dict(number=1, trial="fixture", outputs=["/target"])
            run.save(task / "task.json", config)
            trace = run.fixtures(task, config) / "fixture" / "replay.json"
            trace.parent.mkdir(parents=True)
            trace.write_text("{}")
            spec = dict(sha256=run.sha(trace), cpus="1", memory="2GiB")
            calls = [
                dict(
                    step_id=i,
                    tool_call_id=str(i),
                    function_name="bash_command",
                    arguments={"duration": 0},
                )
                for i in range(4)
            ]
            calls.extend(
                dict(
                    step_id=i, tool_call_id=str(i), function_name="mark_task_complete", arguments={}
                )
                for i in (4, 5)
            )
            launches = []

            def command(argv, log, timeout):
                if argv[1] == "run":
                    sync = "--sync-commands" in argv
                    summary = json.loads((log.parents[1] / "summary.json").read_text())
                    self.assertEqual(summary["selection"], "sync-commands" if sync else "all")
                    self.assertEqual(summary["mode"], "--sync-commands" if sync else "default")
                    self.assertEqual(status.latest(task)["mode"], "default")
                    self.assertEqual(argv[argv.index("--network") + 1], "none")
                    launches.append((sync, argv[argv.index("--entrypoint") + 2]))
                return 0

            def copy_file(exe, name, remote, local):
                if remote == "/target":
                    local.write_bytes(b"new" if launches[-1][0] else b"old")
                    return
                actual = [dict(c, terminal="") for c in calls]
                data = {"calls": actual}
                if launches[-1][0]:
                    data["command_sync_through"] = 3
                    actual[0]["prompt"] = "continuation"
                    actual[1]["shell_status"] = 1
                    actual[2]["shell_status"] = 0
                    actual[3]["dispatch_only"] = True
                    actual[4]["outcome"] = "confirmation_requested"
                    actual[5]["outcome"] = "completed"
                run.save(local, data)

            state = json.dumps([{"State": {"Status": "exited", "ExitCode": 0}}])
            with (
                patch.dict(os.environ, PVISOR_BIN=sys.executable, TB_ROUND=""),
                patch.object(sys, "argv", ["run.py", str(task), "all", "--compare-sync-commands"]),
                patch.object(run, "inputs", return_value=(config, spec, calls)),
                patch.object(run.shutil, "disk_usage", return_value=SimpleNamespace(free=2**35)),
                patch.object(run, "prepare", return_value="manifest") as prepare,
                patch.object(run, "command", command),
                patch.object(run, "copy_file", copy_file),
                patch.object(run.subprocess, "check_output", return_value=state),
            ):
                run.main()
            prepare.assert_called_once()
            self.assertEqual([sync for sync, tag in launches], [False] * 3 + [True] * 3)
            self.assertEqual(len({tag for sync, tag in launches}), 1)
            (path,) = task.glob(".work/sync-*/summary.json")
            diagnostic = json.loads(path.read_text())
            baseline = status.latest(task)
            self.assertEqual(baseline["manifest"], diagnostic["manifest"])
            self.assertEqual(len(baseline["runs"]), 3)
            self.assertNotEqual(baseline["runs"][0]["files"], diagnostic["runs"][0]["files"])
            for result in baseline["runs"]:
                self.assertNotIn("shell_nonzero", result)
                self.assertNotIn("dispatch_only", result)
            for result in diagnostic["runs"]:
                self.assertTrue(result["complete"])
                self.assertNotIn("reward", result)
                if result["backend"] != "docker":
                    self.assertEqual(result["comparison"], "files match")
                self.assertEqual(result["shell_checkpoints"], 2)
                self.assertEqual(result["shell_nonzero"], 1)
                self.assertEqual(result["last_shell_call"], 3)
                self.assertEqual(result["dispatch_only"], 1)

    def test_update_preserves_snapshot_and_excludes_partial_timings(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            report = root / "report.md"
            report.write_text(f"title\n{status.START}\n{status.END}\nhistory\n")
            for n in (1, 2):
                folder = root / str(n) / ".work/run-test"
                folder.mkdir(parents=True)
                run.save(root / str(n) / "task.json", {"number": n, "trial": "example__abc"})
                runs = [
                    dict(backend=a, calls=1, complete=True, seconds=n, files={})
                    for a in run.BACKENDS[: 3 if n == 1 else 1]
                ]
                run.save(
                    folder / "summary.json",
                    dict(
                        number=n,
                        trial="example__abc",
                        outputs=["/x"],
                        binary_sha256="abc",
                        runs=runs,
                        expected=1,
                        wait=0.5,
                    ),
                )
            status.update(report, root)
            text = report.read_text()
            self.assertTrue(text.startswith("title\n") and text.endswith("\nhistory\n"))
            self.assertIn("| Docker | 1.000 | 基线 | 0.500 |", text)
            self.assertIn("均未取得 / 均未取得", text)
            self.assertIn("| 2 | `example` | 待完成 | 2.000 (1/1)", text)
            status.update(report, root)
            self.assertEqual(text, report.read_text())

    def test_round_keeps_pairwise_file_and_terminal_results_separate(self):
        import round_report

        runs = {arm: {"files": {"/out": "hash"}} for arm in run.BACKENDS}
        checks = {
            "/out": {"linux-fw": "different", "rngk": "exact"},
            "terminal": {"linux-fw": "equivalent", "rngk": "different"},
            "checkpoints": {"linux-fw": "exact", "rngk": "exact"},
        }
        result = dict(
            consistent=False,
            warnings=[],
            vs_docker=dict.fromkeys(run.BACKENDS[1:], "different"),
            checks=checks,
        )
        with patch.object(round_report, "verify", return_value=result):
            self.assertEqual(
                round_report.verdict(None, {}, runs),
                ("需排查", ("不同", "一致"), ("等价", "不同"), "一致 / 一致", "不同 / 不同"),
            )
            checks["/tmp/merge.txt"] = {"linux-fw": "exact", "rngk": "different"}
            for record in runs.values():
                record["files"]["/tmp/merge.txt"] = "hash"
            self.assertEqual(round_report.verdict(None, {}, runs)[1], ("不同", "不同"))
            runs["linux-fw"]["files"].clear()
            checks["/out"]["linux-fw"] = "unverified"
            self.assertEqual(round_report.verdict(None, {}, runs)[1], ("缺项", "不同"))

    def test_round_summary_pairs_complete_tasks_only(self):
        import round_report

        runs = {a: dict(complete=True, seconds=t) for a, t in zip(run.BACKENDS, (10, 12, 9))}
        paired = (runs, 8, ("缺项", "一致"), ("等价", "不同"))
        partial = ({"docker": runs["docker"]}, None, ("—", "—"), ("—", "—"))
        lines = round_report.summary_table({"回放": [paired, partial], "独立验收": [partial]})
        self.assertIn("| 回放 | Docker | 2/2 | 1 | 10.000 | — | 2.000 | — | — |", lines)
        self.assertIn("| 回放 | Linux FW | 1/1 | 1 | 12.000 | +20.0% | 4.000 | — | 1/1 |", lines)
        self.assertIn("| 回放 | RNGK | 1/1 | 1 | 9.000 | -10.0% | 1.000 | 1/1 | 0/1 |", lines)
        self.assertIn("| 独立验收 | Docker | 1/1 | 0 | — | — | — | — | — |", lines)

    def test_report_rejects_mixed_binaries(self):
        with self.assertRaises(ValueError):
            status.render([(i, str(i), {"binary_sha256": str(i), "runs": []}) for i in (1, 2)])

    def test_tagged_round_excludes_baseline_and_single_runs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            task = root / "2"
            task.mkdir()
            run.save(
                task / "task.json", {"number": 2, "trial": "example__abc", "outputs": ["/out"]}
            )
            report = root / "report.md"
            report.write_text("<!-- tb-round:start -->\n<!-- tb-round:end -->\noriginal\n")
            for name, tag, selection in (
                ("old", None, "all"),
                ("other", "other", "all"),
                ("single", "new", "docker"),
                ("current", "new", "all"),
            ):
                folder = task / ".work" / name
                folder.mkdir(parents=True)
                run.save(
                    folder / "summary.json",
                    dict(
                        number=2,
                        mode="default",
                        selection=selection,
                        round=tag,
                        binary_sha256=name,
                        runs=[],
                    ),
                )
            self.assertEqual(status.latest(task)["binary_sha256"], "old")
            status.update(report, root, round_id="new")
            text = report.read_text()
            self.assertIn("`current`", text)
            self.assertIn("待完成 0/3", text)
            self.assertTrue(text.endswith("original\n"))

    def test_multi_report_keeps_batches_and_probe_separate(self):
        import round_report

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "tasks"
            for n, trials in [(1, ["a", "b"]), (13, ["probe"]), (10, ["excluded"])]:
                task = root / str(n)
                (task / "trajectories").mkdir(parents=True)
                config = dict(number=n, trial=trials[0], outputs=["/out"])
                if n == 13:
                    config["image_trial"] = "image"
                run.save(task / "task.json", config)
                run.save(task / "trajectories/manifest.json", dict.fromkeys(trials, {}))

            def record(n, name, trial, stamp, binary="sha", tag="new", selection="all"):
                path = root / str(n) / ".work" / name / "summary.json"
                path.parent.mkdir(parents=True)
                run.save(
                    path,
                    dict(
                        number=n,
                        trial=trial,
                        mode="default",
                        selection=selection,
                        binary_sha256=binary,
                        round=tag,
                        runs=[],
                        error="pull failed",
                    ),
                )
                os.utime(path, (stamp, stamp))
                return path

            record(1, "batch-old/b", "b", 1)
            record(1, "batch-current/a", "a", 2)
            record(1, "batch-other/b", "b", 3, tag="other")
            record(1, "batch-single/a", "a", 4, selection="docker")
            record(1, "run-unrelated", "a", 5)
            record(13, "run-probe", "probe", 6)
            text = round_report.render_round(root, "new", multi=True)
            self.assertIn("**0/2** 条轨迹", text)
            self.assertIn("`batch-current`", text)
            self.assertIn("探针：准备异常", text)
            for excluded in (
                "excluded",
                "batch-old",
                "batch-other",
                "batch-single",
                "run-unrelated",
            ):
                self.assertNotIn(excluded, text)
            notes = {"batch-current": {"status": "新版状态", "trials": {"a": "新版结论"}}}
            path = root.parent / "multi-retests.json"
            run.save(path, {"other": notes})
            self.assertEqual(round_report.render_round(root, "new", multi=True), text)
            run.save(path, {"new": notes})
            updated = round_report.render_round(root, "new", multi=True)
            self.assertIn("新版状态", updated)
            self.assertIn("新版结论", updated)
            self.assertIn("**0/2** 条轨迹", updated)
            record(1, "batch-next/a", "a", 7)
            self.assertNotIn("新版", round_report.render_round(root, "new", multi=True))
            record(1, "batch-current/b", "b", 8, binary="other")
            with self.assertRaisesRegex(ValueError, "mixed binaries"):
                round_report.render_round(root, "new", multi=True)

    def test_round_counts_only_latest_attempt_per_task_across_modes(self):
        import round_report

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            task = root / "2"
            task.mkdir()
            run.save(
                task / "task.json", {"number": 2, "trial": "example__abc", "outputs": ["/out"]}
            )
            for stamp, mode in enumerate(("solution", "default"), 1):
                path = task / ".work" / mode / "summary.json"
                path.parent.mkdir(parents=True)
                run.save(
                    path,
                    dict(
                        number=2,
                        mode=mode,
                        selection="all",
                        round="new",
                        binary_sha256="abc",
                        runs=[],
                        error=mode == "default",
                    ),
                )
                os.utime(path, (stamp, stamp))
            text = round_report.render_round(root, "new")
            self.assertEqual(text.count("| 2 | `example__abc`"), 1)
            self.assertNotIn("官方", text)
            self.assertIn("| 回放 | 准备异常 |", text)
            self.assertIn("本轮共 **1** 题，**0** 题三端执行完整", text)

    def test_save_failure_still_removes_container(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.dict(os.environ),
            patch.object(run, "command", return_value=0) as command,
            patch.object(run.subprocess, "check_output", return_value=b'[{"State": {}}]'),
            patch.object(run, "save", side_effect=OSError("disk full")),
        ):
            with self.assertRaisesRegex(OSError, "disk full"):
                run.replay(
                    "docker",
                    "pvisor",
                    "image",
                    Path(tmp),
                    Path(tmp),
                    dict(trial="fixture", outputs=[], cpus="1", memory="2GiB", wait=0),
                    [],
                )
            launch, cleanup = command.call_args_list
            self.assertEqual(cleanup.args[0], ["docker", "rm", "-f", launch.args[0][3]])

    def test_docker_percentages_are_pairwise_and_ordered(self):
        runs = [
            dict(backend=a, calls=1, complete=True, seconds=s, files={})
            for a, s in zip(run.BACKENDS, (10, 12, 9))
        ]
        data = dict(binary_sha256="abc", runs=runs, expected=1, wait=0, outputs=[])
        records = [(1, "example", data)]
        self.assertIn("| -10.0% | +20.0% |", status.render(records))
        runs[-1]["complete"] = False
        runs[-1]["frame_matches"] = False
        runs[1]["frame_matches"] = True
        self.assertIn("| 一致 / — |", status.render(records))
        self.assertIn("| — | +20.0% |", status.render(records))
        runs[0]["complete"] = False
        self.assertIn("| — / — |", status.render(records))
        self.assertIn("| — | — | 未完成 / 未完成 |", status.render(records))
        self.assertEqual(status.delta(1, 0), "—")
        self.assertEqual(status.delta(1, 1), "0.0%")


if __name__ == "__main__":
    unittest.main()
