"""Real Cargo, linker-process and executable-replacement regressions."""

import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import unittest
import zipfile

import tomllib
import yaml

from tests.fixtures import ROOT, workspace
from tests.packaging_fixtures import release_version, wheel_stage


class ReleasePackagingTests(unittest.TestCase):
    def test_sdist_contains_embedded_codex_adapter_and_guest_build_inputs(self):
        adapter = (ROOT / "apps/agent/src/delegate.rs").read_text(encoding="utf-8")
        unpack = adapter.split("unpack!(", 1)[1].split(");", 1)[0]
        inputs = {f"plugins/{name}" for name in re.findall(r'"([^"]+)"', unpack)}
        self.assertIn("plugins/paths.mjs", inputs)
        inputs.add("mise.toml")
        inputs.update(tomllib.loads((ROOT / "mise.toml").read_text())["task_config"]["includes"])
        inputs.update(
            {
                "scripts/packaging/artifacts.py",
                "scripts/packaging/build_backend.py",
                "scripts/packaging/firmware.py",
                "scripts/packaging/product-binaries.txt",
                "apps/agent/Cargo.toml",
                "apps/agent/images/codex/Dockerfile",
                "apps/agent/src/delegate.rs",
                "apps/agent/src/main.rs",
                "guest/pvisor-init/Cargo.toml",
                "guest/pvisor-init/src/main.rs",
                "guest/pvisor-init/allocator-reclaim/Cargo.toml",
                "guest/kernel/Cargo.toml",
                "guest/kernel/vdso/vdso_x86_64.so",
                "guest/firmware/Makefile",
                "python/pvisor/__init__.py",
                "python/README.md",
            }
        )
        with workspace() as (root, _):
            cached = "crates/pvisor-gateway/fuzz/target/debug/local-build"
            (root / cached).parent.mkdir(parents=True)
            (root / cached).touch()
            for name in (
                "pyproject.toml",
                "setup.py",
                "MANIFEST.in",
                "README.md",
                "LICENSE",
                "NOTICE",
                *inputs,
            ):
                (root / name).parent.mkdir(exist_ok=True, parents=True)
                shutil.copyfile(ROOT / name, root / name)
            result = subprocess.run(
                [
                    sys.executable,
                    "-c",
                    "from setuptools.build_meta import build_sdist; build_sdist('dist')",
                ],
                cwd=root,
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            (archive,) = (root / "dist").glob("*.tar.gz")
            with tarfile.open(archive) as package:
                files = {m.name.partition("/")[2] for m in package if m.isfile()}
            self.assertEqual(inputs - files, set())
            self.assertNotIn(cached, files)

    @unittest.skipUnless(shutil.which("cc") and os.name == "posix", "requires a C compiler")
    def test_export_firmware_bundle_without_overwriting_an_existing_export(self):
        with workspace() as (root, _):
            library = root / "fixture.so"
            subprocess.run(
                ["cc", "-shared", "-fPIC", "-x", "c", "-", "-o", library],
                input=b"""
                #include <stddef.h>
                const char *krunfw_get_kernel(size_t *base, size_t *entry, size_t *size) {
                    *base = 0x1000000;
                    *entry = 0x1000010;
                    *size = 4;
                    return "a\\0bc";
                }
                """,
                check=True,
                timeout=30,
            )
            bundle = root / "raw bundle"
            command = [
                sys.executable,
                ROOT / "scripts/packaging/extract_kernel.py",
                library,
                bundle,
            ]
            result = subprocess.run(command, capture_output=True, text=True, timeout=10, check=True)
            self.assertEqual(result.stdout.strip(), str(bundle))
            self.assertEqual((bundle / "kernel.bin").read_bytes(), b"a\0bc")
            self.assertEqual(
                json.loads((bundle / "kernel.json").read_text()),
                {"guest_addr": 0x1000000, "entry_addr": 0x1000010, "size": 4},
            )
            (bundle / "kernel.bin").write_bytes(b"preserve")
            retry = subprocess.run(command, capture_output=True, text=True, timeout=10)
            self.assertNotEqual(retry.returncode, 0)
            self.assertIn("empty bundle directory", retry.stderr)
            self.assertEqual((bundle / "kernel.bin").read_bytes(), b"preserve")

    def test_wheel_contains_version_marker_but_not_kernel_build_inputs(self):
        with workspace() as (root, _):
            for name in (
                "pyproject.toml",
                "setup.py",
                "MANIFEST.in",
                "README.md",
                "LICENSE",
                "NOTICE",
            ):
                shutil.copyfile(ROOT / name, root / name)
            (root / "python/pvisor").mkdir(parents=True)
            shutil.copyfile(ROOT / "python/README.md", root / "python/README.md")
            shutil.copyfile(ROOT / "python/pvisor/__init__.py", root / "python/pvisor/__init__.py")
            vdso = root / "guest/kernel/vdso"
            vdso.mkdir(parents=True)
            for target in ("x86_64", "aarch64"):
                (vdso / f"vdso_{target}.so").write_bytes(b"guest assembly build input")

            inventory = root / "scripts/packaging/product-binaries.txt"
            inventory.parent.mkdir(parents=True)
            inventory.write_text("cli pvisor\n")
            product = root / "target/wheel-data/scripts/pvisor"
            product.parent.mkdir(parents=True)
            product.write_bytes(b"verified product")
            os.utime(product, (100, 100))
            stale = root / f"build/scripts-{sys.version_info.major}.{sys.version_info.minor}/pvisor"
            stale.parent.mkdir(parents=True)
            stale.write_bytes(b"newer timestamp, wrong profile")

            # Test the wheel packager without rebuilding native executables.
            result = subprocess.run(
                [
                    sys.executable,
                    "-c",
                    "from setuptools.build_meta import build_wheel; build_wheel('dist')",
                ],
                cwd=root,
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            (wheel,) = (root / "dist").glob("*.whl")
            with zipfile.ZipFile(wheel) as archive:
                (metadata,) = (n for n in archive.namelist() if n.endswith(".dist-info/METADATA"))
                description = archive.read(metadata).decode("utf-8")
                self.assertIn((ROOT / "python/README.md").read_text().strip(), description)
                self.assertNotIn("deeplink-org.github.io/pvisor", description)
                (script,) = (
                    name for name in archive.namelist() if name.endswith("/scripts/pvisor")
                )
                self.assertEqual(archive.read(script), b"verified product")
                modules = set()
                for entry in archive.namelist():
                    root_name, _, member = entry.partition("/")
                    if root_name.endswith(".dist-info"):
                        continue
                    if root_name.endswith(".data"):
                        scheme, _, member = member.partition("/")
                        if scheme not in ("purelib", "platlib"):
                            continue
                        entry = member
                    modules.add(entry)
                self.assertEqual(modules, {"pvisor/__init__.py"})

    def test_candidate_build_validates_versions_without_relaxing_tag_ancestry(self):
        jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text())["jobs"]
        steps = jobs["validate"]["steps"]
        validate = next(step for step in steps if step.get("id") == "version")["run"]
        fetch = next(step for step in steps if step.get("name") == "Fetch main release boundary")
        self.assertEqual(fetch["if"], "github.event_name == 'push'")
        for event, expected in (
            ("workflow_dispatch", ["run", "check-release-version"]),
            (
                "push",
                [
                    "run",
                    "check-release-version",
                    "--",
                    "--tag",
                    "v1.2.3",
                    "--main-ref",
                    "origin/main",
                ],
            ),
        ):
            with self.subTest(event=event), workspace() as (root, _):
                executable = root / "mise"
                executable.write_text(
                    '#!/bin/sh\nprintf "%s\\n" "$@" > "$ARGUMENTS"\nprintf "1.2.3\\n"\n'
                )
                executable.chmod(0o755)
                arguments, output = root / "arguments", root / "output"
                env = {
                    **os.environ,
                    "PATH": str(root) + os.pathsep + os.environ["PATH"],
                    "EVENT": event,
                    "RECOVERY": "false",
                    "RELEASE_TAG": "",
                    "GITHUB_REF_NAME": "v1.2.3",
                    "GITHUB_OUTPUT": str(output),
                    "ARGUMENTS": str(arguments),
                }
                subprocess.run(
                    ["bash", "-euo", "pipefail", "-c", validate], env=env, check=True, timeout=10
                )
                self.assertEqual(arguments.read_text().splitlines(), expected)
                self.assertIn("version=1.2.3", output.read_text())

    @unittest.skipIf(shutil.which("cargo") is None, "Cargo is needed to check lockfiles")
    def test_release_lockfile_rejects_stale_workspace_version(self):
        with workspace() as (tmp_path, resources):
            manifest = tmp_path / "Cargo.toml"
            manifest.write_text('[package]\nname = "lockfile-check"\nversion = "1.2.3"\n')
            (tmp_path / "src").mkdir()
            (tmp_path / "src/lib.rs").write_text("")
            subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=tmp_path, check=True)
            release_version.validate_lockfile(tmp_path)

            manifest.write_text(manifest.read_text().replace("1.2.3", "1.2.4"))
            with self.assertRaisesRegex(release_version.ReleaseValidationError, "--locked"):
                release_version.validate_lockfile(tmp_path)

    def test_zig_linker_inherits_file_limit_without_changing_callers_limit(self):
        for soft, hard, expected_soft in [
            (1024, 32768, 16384),
            (1024, 4096, 4096),
            (32768, 32768, 32768),
        ]:
            with self.subTest(soft=soft, hard=hard, expected_soft=expected_soft):
                resource = __import__("resource")
                caller_limits = resource.getrlimit(resource.RLIMIT_NOFILE)
                if caller_limits[1] != resource.RLIM_INFINITY and caller_limits[1] < hard:
                    self.skipTest("test requires a sufficient open-file hard limit")
                # Lower limits only in a disposable build process, then observe what its
                # linker child inherits. The calling shell/test-runner limit must stay intact.
                code = (
                    "import json, resource, subprocess, sys\n"
                    f"sys.path.insert(0, {str(ROOT / 'scripts/packaging')!r})\n"
                    "from build_backend import _prepare_zig_file_limit\n"
                    f"resource.setrlimit(resource.RLIMIT_NOFILE, ({soft}, {hard}))\n"
                    "_prepare_zig_file_limit()\n"
                    "child = subprocess.check_output([sys.executable, '-c', "
                    "'import json, resource; print(json.dumps(resource.getrlimit(resource.RLIMIT_NOFILE)))'])\n"
                    "print(child.decode().strip())\n"
                )
                result = subprocess.run(
                    [sys.executable, "-c", code],
                    capture_output=True,
                    text=True,
                    check=True,
                    timeout=30,
                )
                self.assertEqual(json.loads(result.stdout), [expected_soft, hard])
                self.assertEqual(resource.getrlimit(resource.RLIMIT_NOFILE), caller_limits)

    @unittest.skipIf(os.name != "posix", "uses POSIX executable lifecycle")
    def test_native_artifact_replacement_preserves_a_running_image(self):
        with workspace() as (tmp_path, _):
            destination = tmp_path / "pvisor"
            source = tmp_path / "replacement"
            # Multicall utilities can dispatch on the executable path even with a custom argv[0].
            for path, body in (
                (destination, "return getchar() != 'x';"),
                (source, 'puts("replacement"); return 0;'),
            ):
                subprocess.run(
                    ["cc", "-x", "c", "-", "-o", path],
                    input=f"#include <stdio.h>\nint main(void) {{ {body} }}\n",
                    text=True,
                    check=True,
                    timeout=30,
                )
            old_inode = destination.stat().st_ino
            with subprocess.Popen([destination], stdin=subprocess.PIPE) as process:
                try:
                    wheel_stage.artifacts.copy_artifact(source, destination)
                    self.assertNotEqual(destination.stat().st_ino, old_inode)
                    self.assertIsNone(process.poll())
                    output = subprocess.check_output(
                        [destination], stdin=subprocess.DEVNULL, timeout=3
                    )
                    self.assertEqual(output, b"replacement\n")
                    process.communicate(b"x", timeout=3)
                    self.assertEqual(process.returncode, 0)
                finally:
                    if process.poll() is None:
                        process.kill()
