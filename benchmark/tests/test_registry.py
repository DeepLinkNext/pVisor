"""Criterion registration/retirement contracts, without product measurements."""

import csv
import json
import os
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def registry():
    with (ROOT / "registry.csv").open() as stream:
        reader = csv.DictReader(stream)
        rows = list(reader)
        return reader.fieldnames, rows


class CriterionRegistrationContracts(unittest.TestCase):
    def test_archive_has_no_measurement_api(self):
        archive = runpy.run_path(str(ROOT / "archive.py"))
        for name in ("repeat", "capture", "command_trial"):
            self.assertNotIn(name, archive)

    def test_all_registered_ids_entries_and_readiness_remain_explicit(self):
        fields, rows = registry()
        self.assertEqual(
            fields,
            [
                "benchmark_id",
                "role",
                "entry",
                "status",
                "implementation",
                "workloads",
                "gate",
                "question",
            ],
        )
        self.assertEqual(len(rows), 64)
        self.assertEqual(len({row["entry"] for row in rows}), len(rows))
        requirements = (ROOT / "REGISTRY.md").read_text()
        expected_ids = {
            line.split("：")[0].removeprefix("### ")
            for line in requirements.splitlines()
            if line.startswith("### B-")
        } - {"B-OVERVIEW / B-METHOD", "B-COMPARE", "B-CLUSTER"}
        self.assertEqual({row["benchmark_id"] for row in rows}, expected_ids)
        self.assertEqual(sum(row["status"] == "criterion-rust" for row in rows), 31)
        self.assertEqual(
            sum(row["status"] == "requires-single-condition-command" for row in rows), 33
        )
        for row in rows:
            with self.subTest(entry=row["entry"]):
                self.assertIn(row["role"], ("user-facing", "engineering A/B", "diagnostic"))
                entry = ROOT / row["entry"]
                self.assertNotIn("history", entry.relative_to(ROOT).parts)
                if row["status"] == "criterion-rust":
                    self.assertTrue(entry.is_file(), entry)
                    implementation = ROOT / row["implementation"]
                    self.assertTrue(implementation.is_file(), implementation)
                    self.assertEqual(implementation.suffix, ".rs")
                    self.assertTrue(
                        implementation.resolve().is_relative_to((ROOT / "criterion/src").resolve())
                    )
                else:
                    self.assertEqual(row["status"], "requires-single-condition-command")
                    self.assertEqual(row["implementation"], "")
                    self.assertEqual(entry.suffix, ".json")
                    self.assertFalse(entry.exists(), f"unprepared entry has a descriptor: {entry}")
                    self.assertIn(f"`{row['entry']}`", requirements)

    def test_all_active_descriptors_point_to_rust_not_python_commands(self):
        _, rows = registry()
        for row in rows:
            if row["status"] != "criterion-rust":
                continue
            with self.subTest(entry=row["entry"]):
                entry = ROOT / row["entry"]
                text = entry.read_text()
                self.assertNotIn("<!--", text)
                if entry.suffix == ".json":
                    descriptor = json.loads(text)
                    self.assertEqual(descriptor["engine"], "criterion")
                    self.assertEqual(descriptor["entry"], row["entry"])
                    self.assertEqual(
                        (entry.parent / descriptor["implementation"]).resolve(),
                        (ROOT / row["implementation"]).resolve(),
                    )
                    self.assertFalse(
                        any(
                            isinstance(value, str) and value.lstrip().startswith("$ ")
                            for value in descriptor.values()
                        )
                    )
                    self.assertNotIn("$ python", text)
                    self.assertNotIn("command_timing.py", text)
                else:
                    self.assertEqual(entry.suffix, ".md")
                    self.assertIn("Criterion", text)
                    self.assertIn("criterion/", text)

    def test_shared_rust_entry_owns_registry_and_safe_failure(self):
        source = (ROOT / "criterion/src/main.rs").read_text()
        shared = (ROOT / "criterion/src/registry.rs").read_text()
        self.assertIn("registry::resolve(", source)
        self.assertIn("registry::resolve", (ROOT / "criterion/src/compare.rs").read_text())
        self.assertIn('include_str!("../../registry.csv")', shared)
        for alias in ('"smoke"', '"nightly"', '"replay"'):
            self.assertIn(alias, shared)
        self.assertIn("requires-single-condition-command", shared)
        self.assertIn("unprepared", shared)
        self.assertIn("std::process::exit(1)", source)
        self.assertNotIn('Command::new("python', source + shared)
        self.assertNotIn("command_timing.py", source + shared)

    def test_every_workload_has_one_owner_and_gating_is_per_entry(self):
        _, rows = registry()
        names = set()
        for row in rows:
            self.assertTrue(row["question"])
            for name in row["workloads"].split("|"):
                self.assertRegex(name, r"^(micro|runtime|e2e|capacity)/[a-z0-9-]+$")
                self.assertNotIn(name, names)
                names.add(name)
        self.assertEqual(
            {r["entry"]: r["gate"] for r in rows if r["gate"]},
            {
                "process/smoke.md": "process",
                "process/nightly.md": "process-nightly",
                "vm/guest.md": "vm-guest",
                "vm/startup.md": "vm-startup",
            },
        )

    def test_no_python_measurement_dispatcher_or_timer_shims(self):
        for name in ("run.py", "command_timing.py", "filesystem/fs_timing.py"):
            self.assertFalse((ROOT / name).exists(), name)

    def test_startup_has_one_live_definition_and_separate_historical_bindings(self):
        _, rows = registry()
        entries = [r["entry"] for r in rows if r["benchmark_id"] == "B-STARTUP"]
        self.assertEqual(entries, ["startup/timing.json"])
        self.assertEqual(list((ROOT / "startup").glob("*_timing.json")), [])
        bindings = json.loads((ROOT / "docs.json").read_text())["bindings"]
        self.assertNotIn(entries[0], bindings)
        self.assertEqual(sum(b.get("kind") == "startup" for b in bindings.values()), 8)


@unittest.skipUnless(
    os.environ.get("PVISOR_BENCH_TEST_BINARY"),
    "optional prebuilt Criterion CLI; no product benchmark is run",
)
class NativeCriterionEntryContracts(unittest.TestCase):
    def invoke(self, *arguments, cwd, env=None):
        binary = Path(os.environ["PVISOR_BENCH_TEST_BINARY"]).resolve(strict=True)
        environment = os.environ.copy()
        for name in (
            "PVISOR_BENCH_BINARY",
            "PVISOR_BENCH_OUTPUT",
            "PVISOR_BENCH_CASE",
            "PVISOR_BENCH_BACKEND",
        ):
            environment.pop(name, None)
        environment.update(env or {})
        return subprocess.run(
            [str(binary), *arguments],
            cwd=cwd,
            env=environment,
            capture_output=True,
            text=True,
            timeout=10,
        )

    def test_list_is_exact_registry_and_has_no_side_effects(self):
        with tempfile.TemporaryDirectory() as directory:
            result = self.invoke("--list", cwd=directory)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, (ROOT / "registry.csv").read_text())
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_layer_catalogs_list_only_their_workloads_and_never_run_them(self):
        _, rows = registry()
        with tempfile.TemporaryDirectory() as directory:
            for layer in ("micro", "runtime", "e2e", "capacity"):
                result = self.invoke(layer, "--list", cwd=directory)
                self.assertEqual(result.returncode, 0, result.stderr)
                active, planned = result.stdout.split("Unprepared (not runnable)")
                for section, ready in ((active, True), (planned, False)):
                    expected = [
                        name
                        for row in rows
                        if bool(row["implementation"]) == ready
                        for name in row["workloads"].split("|")
                        if name.startswith(layer + "/")
                    ]
                    listed = [
                        line.split()[0]
                        for line in section.splitlines()
                        if line.strip() and "/" in line.split()[0]
                    ]
                    self.assertEqual(listed, expected)
                self.assertNotEqual(self.invoke(layer, cwd=directory).returncode, 0)
            gates = self.invoke("--list", "--gates", cwd=directory)
            self.assertEqual(gates.returncode, 0, gates.stderr)
            self.assertIn("micro/guest", gates.stdout)
            self.assertIn("runtime/command-start", gates.stdout)
            self.assertNotIn("runtime/startup", gates.stdout)
            self.assertNotIn("micro/tree-writes", gates.stdout)
            runtime = self.invoke("runtime", "--list", "--gates", cwd=directory)
            self.assertNotIn("micro/guest", runtime.stdout)
            self.assertIn("runtime/process", runtime.stdout)
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_layered_filesystem_selects_the_clock_not_the_cohort(self):
        with tempfile.TemporaryDirectory() as directory:
            for entry, default, selected in [
                ("micro/filesystem", "M01", "M12"),
                ("capacity/filesystem", "R01", "R04"),
                ("e2e/filesystem", "S01", "S03"),
                ("filesystem/user_workloads", "S01", "M07"),
            ]:
                result = self.invoke(entry, "--list", cwd=directory)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(f"selected: {default}/vm", result.stdout)
                self.assertIn("all 19 cases × 9 modes", result.stdout)
                env = {"PVISOR_BENCH_CASE": selected, "PVISOR_BENCH_BACKEND": "docker"}
                configured = self.invoke(entry, "--list", cwd=directory, env=env)
                self.assertIn(f"selected: {selected}/docker", configured.stdout)
                override = self.invoke(entry, "--list", "--case", default, cwd=directory, env=env)
                self.assertIn(f"selected: {default}/docker", override.stdout)
            for entry, case in [
                ("capacity/filesystem", "M01"),
                ("micro/filesystem", "M13"),
                ("e2e/filesystem", "R04"),
                ("runtime/files", "S01"),
            ]:
                result = self.invoke(entry, "--case", case, "--output", ".data/new", cwd=directory)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("case", result.stderr)
            self.assertEqual(list(Path(directory).iterdir()), [])

    @unittest.skipUnless(sys.platform == "linux", "Linux storage adapter")
    def test_container_metric_must_match_layer_before_preparation(self):
        with tempfile.TemporaryDirectory() as directory:
            config = Path(directory) / "config.json"
            output = Path(directory) / "evidence"
            for name in ("lazy-container", "native-container"):
                for layer, metric in [("runtime", "docker.four"), ("capacity", "pvisor.ready_ns")]:
                    config.write_text(
                        json.dumps({"metric": metric, "worker": "absent", "output": "unused"})
                    )
                    result = self.invoke(
                        f"{layer}/{name}",
                        "--output",
                        str(output),
                        cwd=directory,
                        env={"PVISOR_STORAGE_CONFIG": str(config)},
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(f"metric {metric} belongs to", result.stderr)
                    self.assertFalse(output.exists())

    @unittest.skipUnless(sys.platform == "linux" and os.uname().machine == "x86_64", "KVM suite")
    def test_layer_selection_narrows_cases_not_backends(self):
        with tempfile.TemporaryDirectory() as directory:
            for layer, count in (("micro", 22), ("runtime", 2), ("e2e", 2)):
                result = self.invoke(f"{layer}/paths", "--list", cwd=directory)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("Docker / pVisor + Linux FW / pVisor + RNGK", result.stdout)
                cases = result.stdout.splitlines()[2:]
                self.assertEqual(len(cases), count)
                self.assertTrue(all(line.split()[0] == layer for line in cases))
            for entry, selector in (("micro/vm", "micro"), ("runtime/vm", "startup")):
                selected = self.invoke(entry, "--list", cwd=directory)
                legacy = self.invoke("vm-micro", "--case", selector, "--list", cwd=directory)
                self.assertEqual(selected.returncode, 0, selected.stderr)
                self.assertEqual(selected.stdout, legacy.stdout)
            for args in (("micro/paths", "--case", "run"), ("runtime/vm", "--case", "cpu")):
                self.assertNotEqual(
                    self.invoke(*args, "--output", ".data/new", cwd=directory).returncode, 0
                )
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_startup_legacy_and_filtered_plans_match_without_preparing_inputs(self):
        bindings = json.loads((ROOT / "docs.json").read_text())["bindings"]
        with tempfile.TemporaryDirectory() as directory:

            def plan(*args):
                result = self.invoke(*args, "--list", cwd=directory)
                self.assertEqual(result.returncode, 0, result.stderr)
                return result.stdout.splitlines()

            full = plan("startup/timing")
            self.assertEqual(plan("runtime/startup"), full)
            by_backend = {}
            for entry, binding in bindings.items():
                if binding.get("kind") != "startup":
                    continue
                backend = Path(entry).stem.removesuffix("_timing").replace("_", "-")
                selected = plan("startup/timing", "--backend", backend)
                self.assertEqual(len(selected), 4)
                self.assertIn(f"startup/{backend}/ready", selected[2])
                self.assertIn(f"startup/{backend}/exit", selected[3])
                for spelling in (entry, entry.removesuffix(".json"), Path(entry).stem):
                    with self.subTest(spelling=spelling):
                        self.assertEqual(plan(spelling), selected)
                by_backend[backend] = selected[2:]
                for stream in by_backend[backend]:
                    self.assertEqual(full.count(stream), 1)
            self.assertEqual(plan("startup/timing", "pvisor vm"), plan("startup/pvisor_vm_timing"))
            self.assertEqual(plan("startup/timing", "--row", "pvisor vm"), plan("pvisor_vm_timing"))
            subset = plan("startup/timing", "--backend", "docker,native")
            self.assertEqual(subset[2:], by_backend["native"] + by_backend["docker"])
            self.assertEqual(
                plan("startup/timing", "--backend", "native", "--backend", "docker"), subset
            )
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_startup_invalid_selection_does_not_create_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            for args in (
                ("startup/timing", "--backend", "native,unknown"),
                ("startup/timing", "--backend", "native,native"),
                ("startup/native_timing", "--backend", "docker"),
                ("startup/timing", "--backend", "pvisor-vm", "native"),
                ("startup/daemon_warm_pool", "--backend", "native"),
                ("suite", "--backend", "docker"),
                ("smoke", "--backend", "native"),
                ("startup/timing", "--quick"),
            ):
                with self.subTest(args=args):
                    result = self.invoke(*args, "--output", ".data/new", cwd=directory)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertEqual(list(Path(directory).iterdir()), [])

    @unittest.skipUnless(sys.platform == "linux" and os.uname().machine == "x86_64", "KVM suite")
    def test_vm_micro_and_legacy_selectors_are_the_same_offline_plan(self):
        with tempfile.TemporaryDirectory() as directory:
            current = self.invoke("vm-micro", "--list", cwd=directory)
            legacy = self.invoke("vm/guest-kernels", "--micro", "list", cwd=directory)
            self.assertEqual(current.returncode, 0, current.stderr)
            self.assertEqual(legacy.returncode, 0, legacy.stderr)
            self.assertEqual(current.stdout, legacy.stdout)
            self.assertEqual(len(current.stdout.splitlines()), 45)
            control = self.invoke("vm-micro", "--case", "repair", "--list", cwd=directory)
            self.assertEqual(control.returncode, 0, control.stderr)
            self.assertEqual(len(control.stdout.splitlines()), 6)
            self.assertNotIn("run-bind", control.stdout)
            self.assertEqual(list(Path(directory).iterdir()), [])

    @unittest.skipUnless(sys.platform == "linux" and os.uname().machine == "x86_64", "KVM suite")
    def test_suite_selection_is_offline_and_refuses_incompatible_sampling(self):
        with tempfile.TemporaryDirectory() as directory:
            result = self.invoke("suite", "--case", "repair", "--list", cwd=directory)
            self.assertEqual(result.returncode, 0, result.stderr)
            for name in (
                "Docker",
                "Linux FW",
                "RNGK",
                "process-fork-wait",
                "run-bind",
                "repair-test",
            ):
                self.assertIn(name, result.stdout)
            self.assertNotIn("pack-verify", result.stdout)
            self.assertNotIn("Firecracker", result.stdout)
            for args in (
                ("suite", "--case", "bad-case", "--list"),
                ("vm-micro", "--case", "e2e", "--list"),
                ("vm-micro", "--criterion-output", "baseline"),
                ("suite", "--quick", "--", "--baseline", "main"),
                ("smoke", "--case", "micro"),
                ("vm/guest-kernels", "--quick"),
            ):
                with self.subTest(args=args):
                    self.assertNotEqual(self.invoke(*args, cwd=directory).returncode, 0)
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_unknown_and_unprepared_fail_before_subject_or_output_creation(self):
        _, rows = registry()
        cases = [
            ("not-a-real-entry", "unknown"),
            ("history/filesystem/curves.py", "unknown"),
            ("history/memory/pool_evidence.py", "unknown"),
            ("history/startup/publish.py", "unknown"),
        ]
        for row in rows:
            if row["status"] == "requires-single-condition-command":
                cases.append((row["entry"], "unprepared"))
                cases.append((row["entry"].removesuffix(".json"), "unprepared"))
                cases.extend((name, "unprepared") for name in row["workloads"].split("|"))
        for entry, message in cases:
            with self.subTest(entry=entry), tempfile.TemporaryDirectory() as directory:
                output = Path(directory) / "must-not-exist"
                result = self.invoke(entry, "--output", str(output), cwd=directory)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr.lower())
                self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
