"""Run the review command on disposable Git histories, never on product cases."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[4] / "scripts/ci/scrut_spec_diff.py"
CASE = """# S-NEW-001: No writes

**Contract**: Refusal preserves
the previous result.

```scrut {output_stream: combined}
$ python3 "$TESTDIR/../fixture.py" none S-NEW-001 <<'CASE'
> test ! -e output
> CASE
PASS S-NEW-001
```
"""


class SpecDiffTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.repo = root / "repo"
        self.repo.mkdir()
        self.env = {
            **{key: value for key, value in os.environ.items() if not key.startswith("GIT_")},
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GITHUB_EVENT_PATH": str(root / "event.json"),
            "GITHUB_STEP_SUMMARY": str(root / "summary"),
        }
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Test")
        self.git("config", "user.email", "test@example.com")
        self.case = self.write("new/S-NEW-001.md", CASE)

    def git(self, *args):
        return subprocess.check_output(
            ["git", *args], cwd=self.repo, env=self.env, text=True, timeout=10
        ).strip()

    def write(self, path, text):
        target = self.repo / "tests/spec" / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)
        return target

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "snapshot")
        return self.git("rev-parse", "HEAD")

    def run_diff(self, *args, success=True):
        result = subprocess.run(
            [sys.executable, "-I", SCRIPT, *args],
            cwd=self.repo,
            env=self.env,
            capture_output=True,
            text=True,
            timeout=10,
        )
        if success:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Scrut diff unavailable", result.stderr)
            self.assertEqual(result.stdout, "")
        return result.stdout

    def github(self, event, **payload):
        self.env["GITHUB_EVENT_NAME"] = event
        Path(self.env["GITHUB_EVENT_PATH"]).write_text(json.dumps(payload))
        summary = Path(self.env["GITHUB_STEP_SUMMARY"])
        summary.write_text("Existing summary\n")
        self.assertEqual(self.run_diff("--github"), "")
        text = summary.read_text()
        self.assertTrue(text.startswith("Existing summary\n"))
        return text

    def test_committed_claim_assertion_expected_outcome_and_xfail(self):
        base = self.commit()
        changed = (
            CASE.replace("previous result", "current result")
            .replace("test ! -e output", "test -f output")
            .replace("<<", "--xfail-platform macos --xfail-reason 'known bug' <<")
            .replace("PASS S-NEW-001", "(PASS|XFAIL) S-NEW-001 (regex)")
        )
        self.case.write_text(changed)
        head = self.commit()
        self.case.write_text("Uncommitted")
        report = self.run_diff("--base", base)
        self.assertIn("Modified: 'tests/spec/new/S-NEW-001.md'", report)
        for cue in ("claim/other text", "commands/assertions", "expected outcome", "XFAIL"):
            self.assertIn(cue, report)
        for line in (
            "-the previous result.",
            "+the current result.",
            "-> test ! -e output",
            "+> test -f output",
            "-PASS S-NEW-001",
            "+(PASS|XFAIL) S-NEW-001 (regex)",
            "--xfail-platform macos --xfail-reason 'known bug'",
        ):
            self.assertIn(line, report)
        self.assertNotIn("Uncommitted", report)
        self.case.write_text(changed.replace("known bug", "different bug"))
        self.commit()
        reason = self.run_diff("--base", head)
        self.assertIn("XFAIL platform/reason", reason)
        self.assertIn("known bug", reason)
        self.assertIn("different bug", reason)
        self.assertNotIn("expected outcome", reason)

    def test_renamed_id_and_rewritten_move_do_not_hide_removal_or_addition(self):
        self.write("old/S-DELETE.md", "retired claim")
        self.write("old/S-STABLE.md", "earlier")
        base = self.commit()
        self.case.unlink()
        self.write("other/S-NEW-002.md", CASE.replace("NEW-001", "NEW-002"))
        (self.repo / "tests/spec/old").rename(self.repo / "tests/spec/moved")
        (self.repo / "tests/spec/moved/S-DELETE.md").unlink()
        self.write("moved/S-STABLE.md", "entirely rewritten")
        self.write("moved/S-ADD.md", "entirely new")
        self.write("moved/regression/S-IGNORE.md", "nested")
        self.write("moved/spec.md", "feature index")
        self.commit()
        report = self.run_diff("--base", base)
        self.assertIn("Deleted: 'tests/spec/old/S-DELETE.md'", report)
        self.assertIn("-retired claim", report)
        self.assertIn("Added: 'tests/spec/moved/S-ADD.md'", report)
        self.assertIn(
            "Moved: 'tests/spec/old/S-STABLE.md' → 'tests/spec/moved/S-STABLE.md'", report
        )
        self.assertIn("+entirely rewritten", report)
        self.assertIn("Possible ID rename", report)
        self.assertIn("'tests/spec/new/S-NEW-001.md' → 'tests/spec/other/S-NEW-002.md'", report)
        self.assertNotIn("S-IGNORE", report)
        self.assertNotIn("feature index", report)

    def test_id_reference_and_unrecognized_format_remain_visible(self):
        base = self.commit()
        self.case.write_text(CASE.replace("none S-NEW-001", "none S-OTHER-002") + "other format\n")
        self.commit()
        report = self.run_diff("--base", base)
        self.assertIn("ID references", report)
        self.assertIn("none S-OTHER-002", report)
        self.assertIn("+other format", report)

    def test_pr_uses_feature_head_and_merge_base_not_checkout_or_base_tip(self):
        common = self.commit()
        self.git("switch", "-qc", "topic")
        self.case.write_text("**语义**：没有写入。")
        topic = self.commit()
        self.git("switch", "-q", "main")
        self.write("new/S-MAIN.md", "base-only change")
        main = self.commit()
        self.case.write_text("checkout-only change")
        self.commit()
        report = self.github(
            "pull_request", pull_request={"base": {"sha": main}, "head": {"sha": topic}}
        )
        self.assertIn(f"PR merge base: `{common}` → `{topic}`", report)
        self.assertIn("+**语义**：没有写入。", report)
        self.assertNotIn("base-only", report)
        self.assertNotIn("checkout-only", report)

    def test_push_manual_root_and_empty_diff(self):
        root = self.commit()
        self.env["GITHUB_SHA"] = root
        self.assertIn("Root commit, empty tree", self.github("workflow_dispatch"))
        self.write("next/S-NEXT.md", "future format\n")
        before = self.commit()
        self.case.unlink()
        after = self.commit()
        self.env["GITHUB_SHA"] = after
        push = self.github("push", before=root, after=after)
        self.assertIn("Deleted:", push)
        self.assertIn("Added:", push)
        self.assertIn(f"Push: `{root}` → `{after}`", push)
        new = self.github("push", before="0" * 40, after=after)
        self.assertIn("New branch, empty tree", new)
        self.assertNotIn("Deleted:", new)
        self.assertIn("S-NEXT.md", new)
        manual = self.github("workflow_dispatch")
        self.assertIn(f"first parent: `{before}` → `{after}`", manual)
        self.assertIn("Deleted:", manual)
        self.assertNotIn("Added:", manual)
        self.assertIn("changes: 0", self.run_diff("--base", after))

    def test_summary_escapes_paths_and_content_without_executing_commands(self):
        base = self.commit()
        self.write(
            "new/S-<img>*\n::warning::unsafe.md",
            "$ touch executed\n</pre></details><img src=x>\n```\n::error::bad & worse\n\x1b[2J",
        )
        head = self.commit()
        self.git("config", "diff.external", "touch executed")
        summary = self.github("push", before=base, after=head)
        self.assertFalse((self.repo / "executed").exists())
        self.assertNotIn("<img", summary)
        self.assertNotIn("\x1b", summary)
        self.assertIn("&lt;/pre&gt;&lt;/details&gt;&lt;img src=x&gt;", summary)
        self.assertIn("bad &amp; worse", summary)
        self.assertEqual(summary.count("</details>"), 1)

    def test_summary_size_limit_points_to_complete_local_diff(self):
        base = self.commit()
        self.case.write_text("<" * 300_000)
        self.write("new/S-SECOND.md", "later change")
        head = self.commit()
        report = self.github("push", before=base, after=head)
        self.assertLess(len(report.encode()), 1024 * 1024)
        self.assertIn("truncated", report)
        self.assertIn("S-NEW-001.md", report)
        self.assertIn("+later change", report)
        self.assertIn(f"--base {base} --head {head}", report)

    def test_missing_revisions_are_not_an_empty_diff(self):
        self.commit()
        self.run_diff("--base", "missing", success=False)
        self.run_diff("--base", "HEAD", "--head", "missing", success=False)
