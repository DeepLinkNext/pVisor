"""Guard CI and publication gates using parsed workflow dependencies."""

import unittest

import yaml

from scripts.ci import ci_scope
from tests.fixtures import ROOT


def dependencies(job):
    needs = job.get("needs", [])
    return {needs} if isinstance(needs, str) else set(needs)


class CiWorkflowTests(unittest.TestCase):
    def test_compose_source_matrix_uses_verified_nightly_runtime_and_only_uploads_report(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/nightly.yml").read_text())
        jobs = workflow["jobs"]
        job = jobs["compose-source"]
        self.assertEqual(dependencies(job), {"regression-runtime", "compose-plan"})
        self.assertFalse(job["strategy"]["fail-fast"])
        self.assertIn("needs.compose-plan.outputs.projects", job["strategy"]["matrix"]["project"])
        self.assertNotIn("continue-on-error", job)
        steps = job["steps"]
        prepare = next(
            i for i, step in enumerate(steps) if step.get("uses") == "./.github/actions/nightly-kvm"
        )
        launch = next(
            i for i, step in enumerate(steps) if "source_matrix.py run" in step.get("run", "")
        )
        self.assertLess(prepare, launch)
        self.assertNotIn("continue-on-error", steps[launch])
        self.assertNotIn("secrets.", str(job))
        uploads = [
            step["with"]["path"]
            for step in steps
            if step.get("uses", "").startswith("actions/upload-artifact@")
        ]
        self.assertEqual(uploads, ["${{ runner.temp }}/compose-source.json"])

    def test_shared_database_runs_on_linux_docker_cli_with_kvm(self):
        path = ROOT / ".github/workflows/ci-product.yml"
        job = yaml.safe_load(path.read_text())["jobs"]["feature-native"]
        self.assertIn("docker-cli", job["strategy"]["matrix"]["feature"])
        steps = [
            step for step in job["steps"] if step.get("if") == "matrix.feature == 'docker-cli'"
        ]
        setup = next(
            i
            for i, step in enumerate(steps)
            if step.get("uses") == "./.github/actions/setup-rootless-kvm"
        )
        gate = next(
            step
            for step in steps[setup + 1 :]
            if "docker_native_shared_database" in step.get("run", "")
        )
        self.assertFalse(gate.get("continue-on-error"))
        self.assertEqual(gate["env"]["PVISOR_GUEST_KERNEL"], "linux")
        for required in [
            "python-rootfs.sh",
            "docker_native_rootless_bind_checkpoint",
            "--test docker_cli",
            "--run-ignored only",
            "--no-tests fail",
        ]:
            self.assertIn(required, gate["run"])

    def test_image_vm_jobs_require_rootless_kvm_before_launch(self):
        for workflow, job, launch in [
            ("ci-product", "podman-contracts", "test-feature-contracts"),
            ("root-stage", "kvm", "root_stage.py"),
            ("wal-cold-scan", "scan", '"$SCAN_DOCKER" build'),
        ]:
            with self.subTest(workflow=workflow, job=job):
                path = ROOT / f".github/workflows/{workflow}.yml"
                steps = yaml.safe_load(path.read_text())["jobs"][job]["steps"]
                first_launch = next(
                    i for i, step in enumerate(steps) if launch in step.get("run", "")
                )
                required = [
                    step.get("uses")
                    for step in steps[:first_launch]
                    if "if" not in step and not step.get("continue-on-error")
                ]
                self.assertIn("./.github/actions/setup-rootless-kvm", required)

    def test_nightly_linux_replays_and_chaos_do_not_wait_for_macos(self):
        root_stage = (ROOT / ".github/workflows/root-stage.yml").read_text()
        self.assertNotIn("root_stage.py chaos", root_stage)
        self.assertIn("root_stage.py pipeline", root_stage)
        workflow = yaml.safe_load((ROOT / ".github/workflows/nightly.yml").read_text())
        self.assertEqual(workflow[True]["schedule"], [{"cron": "0 3 * * *"}])
        jobs = workflow["jobs"]
        self.assertEqual(dependencies(jobs["regression-runtime"]), set())
        for job in ("trajectory-replay", "rngk-chaos"):
            self.assertEqual(dependencies(jobs[job]), {"regression-runtime"})
            self.assertIn(
                "./.github/actions/nightly-kvm", [s.get("uses") for s in jobs[job]["steps"]]
            )
        self.assertEqual(
            jobs["trajectory-replay"]["strategy"]["matrix"]["shard"],
            [*range(10), "rngk-pilot"],
        )
        self.assertEqual(dependencies(jobs["publish"]), {"meta", "verify"})
        self.assertEqual(
            dependencies(jobs["report-trajectory-failure"]),
            {"regression-runtime", "trajectory-replay", "rngk-chaos"},
        )

    def test_build_only_candidates_cannot_publish_or_restore_channels(self):
        jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text())["jobs"]
        select = next(step for step in jobs["validate"]["steps"] if step.get("id") == "mode")
        self.assertIn('[[ "$GITHUB_REF" == refs/heads/main ]]', select["run"])
        for job in ("github-release", "pypi-publish", "homebrew-test", "homebrew-publish"):
            condition = jobs[job]["if"]
            values = {
                "github.event_name": "workflow_dispatch",
                "inputs.channel": "build",
                "needs.validate.result": "success",
                "needs.verify.result": "success",
                "needs.restore.result": "skipped",
                "needs.github-release.result": "success",
                "needs.homebrew-test.result": "success",
                "vars.HOMEBREW_TAP_REPOSITORY": "owner/tap",
                "needs.validate.outputs.prerelease": "false",
            }
            expression = condition.replace("!cancelled()", "True")
            for name, value in values.items():
                expression = expression.replace(name, repr(value))
            expression = expression.replace("&&", " and ").replace("||", " or ")
            with self.subTest(job=job):
                self.assertFalse(eval(expression, {"__builtins__": {}}))
        self.assertEqual(jobs["restore"]["if"], "needs.validate.outputs.recovery == 'true'")

    def test_prerelease_uses_prerelease_publisher_and_skips_homebrew(self):
        jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text())["jobs"]
        self.assertEqual(
            jobs["verify"]["with"]["stable"],
            "${{ needs.validate.outputs.prerelease != 'true' }}",
        )
        self.assertEqual(
            jobs["verify"]["with"]["prerelease"],
            "${{ needs.validate.outputs.prerelease == 'true' }}",
        )
        for job in ("homebrew-test", "homebrew-publish"):
            self.assertIn("needs.validate.outputs.prerelease != 'true'", jobs[job]["if"])
        publish = next(
            step
            for step in jobs["github-release"]["steps"]
            if step.get("name") == "Publish immutable GitHub Release"
        )
        self.assertIn("PRERELEASE", publish["env"])
        self.assertIn("--prerelease", publish["run"])
        version = next(step for step in jobs["validate"]["steps"] if step.get("id") == "version")
        self.assertIn('echo "prerelease=$prerelease"', version["run"])
        self.assertIn('echo "prerelease=false"', version["run"])
        distribution = yaml.safe_load((ROOT / ".github/workflows/distribution.yml").read_text())
        self.assertIn("prerelease", distribution[True]["workflow_call"]["inputs"])
        installer = next(
            step
            for step in distribution["jobs"]["installer"]["steps"]
            if step.get("name") == "Install and run the native CLI from candidate artifacts"
        )
        self.assertIn("channel=prerelease", installer["run"])

    def test_every_ci_job_is_required_by_the_aggregate(self):
        for filename, name in [
            ("ci.yml", "ci"),
            ("ci-product.yml", "ci"),
            ("ci-preflight.yml", "gate"),
        ]:
            jobs = yaml.safe_load((ROOT / ".github/workflows" / filename).read_text())["jobs"]
            gate = jobs[name]
            self.assertEqual(gate["if"], "always()")
            self.assertEqual(set(gate["needs"]), set(jobs) - {name})
            self.assertEqual(len(gate["needs"]), len(set(gate["needs"])))

    def test_expensive_branches_wait_only_for_fast_checks(self):
        workflows = ROOT / ".github/workflows"
        pipeline = yaml.safe_load((workflows / "pvisor-benchmark.yml").read_text())
        jobs = pipeline["jobs"]
        self.assertEqual(set(jobs["build"]["strategy"]["matrix"]["cohort"]), {"main", "candidate"})
        self.assertEqual(dependencies(jobs["repository-checks"]), set())
        self.assertEqual(dependencies(jobs["fast"]), {"repository-checks"})
        self.assertEqual(jobs["fast"]["uses"], "./.github/workflows/ci-fast.yml")
        self.assertEqual(
            jobs["fast"]["with"]["plan"], "${{ needs.repository-checks.outputs.plan }}"
        )
        fast = yaml.safe_load((workflows / "ci-fast.yml").read_text())["jobs"]["fast"]
        self.assertIn("mise run ci-fast", [step.get("run") for step in fast["steps"]])
        self.assertEqual(dependencies(jobs["preflight"]), {"fast"})
        self.assertEqual(jobs["preflight"]["uses"], "./.github/workflows/ci-preflight.yml")
        for job in ("preflight", "product-tests"):
            self.assertEqual(jobs[job]["with"]["plan"], "${{ needs.fast.outputs.plan }}")
        for job in ("build", "macos", "product-tests"):
            self.assertEqual(dependencies(jobs[job]), {"fast"})
            self.assertIn("fromJSON(needs.fast.outputs.plan)", jobs[job]["if"])
            self.assertNotIn("!cancelled()", jobs[job]["if"])
        self.assertEqual(dependencies(jobs["vm-guest"]), {"build"})
        self.assertEqual(
            set(jobs["vm-guest"]["strategy"]["matrix"]["kind"]), {"guest", "io", "startup"}
        )
        self.assertFalse(jobs["vm-guest"]["strategy"]["fail-fast"])
        self.assertLessEqual(jobs["vm-guest"]["timeout-minutes"], 30)
        self.assertEqual(dependencies(jobs["compare"]), {"build"})
        self.assertEqual(jobs["macos"]["uses"], "./.github/workflows/macos.yml")
        self.assertEqual(jobs["product-tests"]["uses"], "./.github/workflows/ci-product.yml")
        self.assertEqual(
            dependencies(jobs["ci"]),
            set(jobs) - {"ci", "pr-report"},
        )
        for event in ("push", "pull_request"):
            self.assertEqual(set(pipeline[True][event]), {"branches"})
        standalone = yaml.safe_load((workflows / "ci.yml").read_text())
        self.assertEqual(set(standalone[True]), {"workflow_call", "workflow_dispatch"})
        self.assertEqual(standalone["jobs"]["fast"], {"uses": jobs["fast"]["uses"]})
        self.assertEqual(standalone["jobs"]["preflight"], jobs["preflight"])
        self.assertEqual(dependencies(standalone["jobs"]["product"]), {"fast"})
        self.assertEqual(standalone["jobs"]["product"]["with"], jobs["product-tests"]["with"])
        self.assertEqual(dependencies(standalone["jobs"]["macos"]), {"fast"})
        self.assertEqual(standalone["jobs"]["macos"]["uses"], jobs["macos"]["uses"])
        self.assertNotIn("macos-latest", str(standalone["jobs"]))

    def test_benchmarks_and_examples_build_only_the_release_product(self):
        workflows = ROOT / ".github/workflows"
        for workflow, job in (
            ("pvisor-benchmark", "build"),
            ("ci-product", "pvisor-isolation-regression"),
        ):
            with self.subTest(workflow=workflow):
                jobs = yaml.safe_load((workflows / f"{workflow}.yml").read_text())["jobs"]
                commands = [
                    line.strip()
                    for step in jobs[job]["steps"]
                    for line in step.get("run", "").splitlines()
                ]
                builds = [line for line in commands if line.startswith("mise run build")]
                self.assertEqual(builds, ["mise run build:product -- release"])
                for line in commands:
                    if "stage_wheel_binaries.py" in line:
                        self.assertNotIn("--all", line)

    def test_planner_owns_all_job_conditions_and_runtime_dependencies(self):
        workflows = ROOT / ".github/workflows"
        preflight = yaml.safe_load((workflows / "ci-preflight.yml").read_text())["jobs"]
        product = yaml.safe_load((workflows / "ci-product.yml").read_text())["jobs"]
        self.assertEqual(set(preflight) - {"gate"}, ci_scope.PREFLIGHT)
        self.assertEqual(set(product) - {"ci"}, ci_scope.PRODUCT)
        for job in ci_scope.PREFLIGHT:
            self.assertEqual(dependencies(preflight[job]), set())
            self.assertEqual(
                preflight[job]["if"], f"contains(fromJSON(inputs.plan).preflight, '{job}')"
            )
        for job in ci_scope.PRODUCT:
            self.assertEqual(
                product[job]["if"], f"contains(fromJSON(inputs.plan).product, '{job}')"
            )
            expected = set()
            if job == "feature-cases":
                expected.add("spec-fixtures")
            if job in ci_scope.RUNTIME_USERS:
                expected.add("linux-product")
            if job in ci_scope.GUEST_USERS:
                expected.update(["linux-kernel", "linux-firmware"])
            if job in ci_scope.KERNEL_USERS:
                expected.add("linux-kernel")
            self.assertEqual(dependencies(product[job]), expected)
        self.assertEqual(
            product["feature-cases"]["strategy"]["matrix"], "${{ fromJSON(inputs.plan).features }}"
        )
        fixtures = product["spec-fixtures"]["steps"]
        self.assertIn("mise run test-spec-fixtures", [step.get("run") for step in fixtures])
        self.assertEqual(fixtures[-1]["with"]["name"], "scrut-linux")
        self.assertEqual(
            {
                step["with"]["name"]
                for step in product["feature-cases"]["steps"]
                if step.get("uses", "").startswith("actions/download-artifact@")
            },
            {"scrut-linux", "podman-runtime"},
        )
        self.assertNotIn("mise run smoke", str(product))
        self.assertEqual(str(product).count("mise run ci-runtime"), 1)
        for job in ("root-stage", "wal-cold-scan"):
            events = yaml.safe_load((workflows / f"{job}.yml").read_text())[True]
            self.assertEqual(set(events), {"workflow_call", "workflow_dispatch"})
        windows = yaml.safe_load((workflows / "windows-vm.yml").read_text())["jobs"]
        self.assertEqual(dependencies(windows["whp"]), {"native", "firmware"})
        self.assertNotIn("if", windows["whp"])

    def test_macos_only_prepares_firmware_for_product_builds(self):
        root = ROOT / ".github"
        setup = yaml.safe_load((root / "actions/setup-build-env/action.yml").read_text())
        defaults = setup["inputs"]
        for workflow, job, firmware in (
            ("macos", "core", "false"),
            ("macos", "runtime", "true"),
            ("wheel", "build", "true"),
        ):
            with self.subTest(workflow=workflow, job=job):
                jobs = yaml.safe_load((root / f"workflows/{workflow}.yml").read_text())["jobs"]
                step = next(
                    step
                    for step in jobs[job]["steps"]
                    if step.get("uses") == "./.github/actions/setup-build-env"
                )
                inputs = step.get("with", {})
                self.assertEqual(
                    inputs.get("native-firmware", defaults["native-firmware"]["default"]), firmware
                )
                self.assertEqual(inputs.get("setup", defaults["setup"]["default"]), "full")

    def test_macos_shares_one_product_build_across_runtime_suites(self):
        jobs = yaml.safe_load((ROOT / ".github/workflows/macos.yml").read_text())["jobs"]
        self.assertEqual(set(jobs), {"core", "runtime"})
        for group, job in jobs.items():
            self.assertEqual(job["if"], f"inputs.run_{group}")
            self.assertEqual(job["runs-on"], "macos-latest")
            self.assertNotIn("strategy", job)
            self.assertEqual(dependencies(job), set())
            self.assertFalse(any("continue-on-error" in step for step in job["steps"]))
        core = jobs["core"]["steps"]
        runtime = jobs["runtime"]["steps"]
        commands = [step.get("run", "") for step in core + runtime]
        self.assertEqual(commands.count("mise run smoke"), 1)
        self.assertIn("mise run test-spec-fixtures", commands)
        self.assertIn("mise run test-doc", commands)
        self.assertIn("mise run test -- pvisor-core", commands)
        self.assertIn("mise run test-rust -- pvisor pvisor-vm", commands)
        self.assertTrue(
            any(cmd.startswith("mise run test-rust -- pvisor-cli -- -E") for cmd in commands)
        )
        self.assertTrue(
            any("--features pvisor/gateway,pvisor-cli/gateway" in cmd for cmd in commands)
        )
        self.assertEqual(
            [
                s["with"]["node"]
                for s in core
                if s.get("uses") == "./.github/actions/test-agent-plugins"
            ],
            ["22.19.0", "24"],
        )
        self.assertEqual(
            [
                s["with"]["feature"]
                for s in runtime
                if s.get("uses") == "./.github/actions/test-feature-native"
            ],
            ["docker-cli", "docker-compose"],
        )

    def test_wheel_smoke_uses_the_complete_distribution_version(self):
        workflows = ROOT / ".github/workflows"
        distribution = yaml.safe_load((workflows / "distribution.yml").read_text())
        inputs = distribution["jobs"]["wheels"]["with"]
        self.assertEqual(inputs["version"], "${{ inputs.version }}")
        self.assertEqual(inputs["local_version"], "${{ inputs.local_version }}")
        wheel = yaml.safe_load((workflows / "wheel.yml").read_text())
        self.assertTrue(wheel[True]["workflow_call"]["inputs"]["version"]["required"])
        smoke = next(
            step
            for step in wheel["jobs"]["build"]["steps"]
            if "--smoke-wheel" in step.get("run", "")
        )
        self.assertEqual(smoke["env"]["EXPECTED_VERSION"], "${{ inputs.version }}")
        self.assertIn('--version "$EXPECTED_VERSION"', smoke["run"])
        self.assertNotIn("import pvisor", smoke["run"])
        self.assertNotIn("from pvisor", smoke["run"])

    def test_publication_consumes_shared_verified_artifacts_after_acceptance(self):
        workflows = ROOT / ".github/workflows"
        shared = yaml.safe_load((workflows / "distribution.yml").read_text())["jobs"]
        standalone = yaml.safe_load((workflows / "ci.yml").read_text())["jobs"]
        self.assertEqual(shared["fast"], standalone["fast"])
        self.assertEqual(shared["preflight"], standalone["preflight"])
        self.assertEqual(shared["macos"], standalone["macos"])
        self.assertEqual(shared["quality"]["uses"], standalone["product"]["uses"])
        self.assertEqual(shared["quality"]["with"], standalone["product"]["with"])
        self.assertEqual(dependencies(shared["quality"]), {"fast"})
        self.assertEqual(shared["wheels"]["uses"], "./.github/workflows/wheel.yml")
        self.assertEqual(dependencies(shared["wheels"]), {"fast"})
        self.assertEqual(dependencies(shared["acceptance"]), {"wheels"})
        self.assertEqual(dependencies(shared["prepare-native"]), {"wheels"})
        self.assertEqual(dependencies(shared["installer"]), {"prepare-native"})
        self.assertEqual(
            dependencies(shared["verify"]),
            {"fast", "preflight", "quality", "macos", "acceptance", "installer"},
        )
        self.assertEqual(shared["verify"]["name"], "Verify release artifact set")
        self.assertEqual(
            {row["platform"] for row in shared["installer"]["strategy"]["matrix"]["include"]},
            {"linux-x86_64", "macos-arm64"},
        )
        uploads = {
            step["with"]["name"]
            for step in shared["prepare-native"]["steps"]
            if step.get("uses", "").startswith("actions/upload-artifact@")
        }
        inputs = {
            step["with"]["name"]
            for step in shared["installer"]["steps"]
            if step.get("uses", "").startswith("actions/download-artifact@")
        }
        self.assertEqual(uploads, {"${{ inputs.artifact_prefix }}-native"})
        self.assertEqual(inputs, uploads)
        for channel, publisher in [("nightly", "publish"), ("release", "github-release")]:
            with self.subTest(channel=channel):
                jobs = yaml.safe_load((workflows / f"{channel}.yml").read_text())["jobs"]
                self.assertEqual(jobs["verify"]["uses"], "./.github/workflows/distribution.yml")
                self.assertIn("verify", dependencies(jobs[publisher]))
                downloads = {
                    step["with"]["name"]
                    for step in jobs[publisher]["steps"]
                    if step.get("uses", "").startswith("actions/download-artifact@")
                }
                self.assertEqual(downloads, {f"{channel}-wheels", f"{channel}-native"})
        release = yaml.safe_load((workflows / "release.yml").read_text())["jobs"]
        self.assertIn("github-release", dependencies(release["pypi-publish"]))
