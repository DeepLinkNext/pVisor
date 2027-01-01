"""Exercise the standalone checker against committed base/head trees."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

MANIFEST = Path(__file__).resolve().with_name("Cargo.toml")
SRC = "crates/demo/src"
FILE = f"{SRC}/lib.rs"
MANIFEST_TEXT = '[workspace]\nmembers = ["crates/demo", "apps/tool", "guest/init"]\n'


def code(count):
    return "".join(f"const N{i}: usize = {i};\n" for i in range(count))


class Review(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.git("init", "-q")

    def git(self, *args):
        return subprocess.check_output(
            [
                "git",
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                *args,
            ],
            cwd=self.root,
            text=True,
        ).strip()

    def commit(self, changes):
        for name, content in changes.items():
            path = self.root / name
            if content is None:
                path.unlink()
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(content)
        self.git("add", "-A")
        self.git("commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def check(self, base):
        return subprocess.run(
            ["cargo", "run", "--locked", "--quiet", "--manifest-path", MANIFEST, "--", base],
            cwd=self.root,
            env={**os.environ, "GITHUB_STEP_SUMMARY": str(self.root / "summary")},
            text=True,
            capture_output=True,
            timeout=120,
        )

    def review(self, changes, *, before=None, success=True):
        base = self.commit({"Cargo.toml": MANIFEST_TEXT, **(before or {})})
        self.commit(changes)
        run = self.check(base)
        self.assertEqual(run.returncode, 0 if success else 1, run.stdout + run.stderr)
        return run.stdout, (self.root / "summary").read_text()

    def test_base_covers_earlier_commits_including_a_new_member(self):
        base = self.commit({"Cargo.toml": MANIFEST_TEXT})
        self.commit(
            {
                "Cargo.toml": MANIFEST_TEXT.replace('"apps/tool"', '"apps/tool", "./apps/agent/"'),
                "apps/agent/src/main.rs": "fn main() { unsafe { call() } }",
            }
        )
        self.commit({FILE: "fn unrelated() {}"})
        run = self.check(base)
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertIn("apps/agent/src/main.rs:1: unsafe block", run.stdout)

    def test_unparsable_input_cannot_pass(self):
        base = self.commit({"Cargo.toml": MANIFEST_TEXT})
        self.commit({FILE: "fn bad() { unsafe {"})
        run = self.check(base)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("cannot review HEAD:", run.stderr)

    def test_safety_and_public_declarations_remain_visible(self):
        out, summary = self.review(
            {
                FILE: """
pub trait Port {
    fn send(&self);
}
pub use crate::other::View;
pub struct Handle { pub fd: i32 }
impl Handle { pub fn close(self) {} }
pub(crate) fn internal() {}
/// # Safety
/// The caller must pass a pointer to a live u8.
pub unsafe fn byte(p: *const u8) -> u8 {
    // SAFETY: The caller keeps the byte
    // allocated and initialized throughout this read.
    let b =
        unsafe { *p };
    b
}
// SAFETY: Only the owning thread can access the descriptor.
unsafe impl Send for Handle {}
// SAFETY: Every shared access holds the same mutex.
unsafe impl std::marker::Sync for Handle {}
""",
            }
        )
        self.assertEqual(out.count("Review safety"), 4)
        self.assertIn("fn Port::send", summary)
        self.assertIn("fn byte", summary)
        self.assertIn("View", summary)
        self.assertIn("field fd", summary)
        self.assertIn("fn close", summary)
        self.assertNotIn("internal", out)
        self.assertIn("unsafe impl Send for Handle", out)
        self.assertIn("Sync for Handle", out)

    def test_missing_empty_trivial_and_misplaced_reasons_fail(self):
        out, summary = self.review(
            {
                FILE: """
// SAFETY:
unsafe impl Send for Handle {}
// SAFETY: TODO explain this at some point
unsafe impl Sync for Handle {}
unsafe trait Transfer {}
unsafe extern "C" { fn call(); }
unsafe fn read(p: *const u8) {
    // SAFETY: The pointer is valid for this scope.
    let unrelated = 1;
    unsafe { *p };
    // SAFETY: safe!
    assert!(unsafe { *p } > 0);
    let s = r#"
// SAFETY: not actually a comment
"#; unsafe { call() };
}
""",
            },
            success=False,
        )
        self.assertIn("missing safety rationales: 8", out)
        self.assertIn("unsafe block (macro)", out)
        self.assertIn(f"{FILE}:3: unsafe impl Send", summary)
        self.assertIn("unsafe impl Sync", summary)

    def test_test_code_text_and_nonmembers_do_not_count(self):
        out, _ = self.review(
            {
                FILE: """
/* pub unsafe fn fake() {} */
const S: &str = r#"unsafe impl Send for Demo {}"#;
type Callback = unsafe fn();
#[tokio::test] async fn test() { unsafe { example() } }
#[cfg(all(unix, test))]
mod tests { pub fn demo() { unsafe { example() } } }
#[cfg(test)] mod more {
"""
                + code(1100)
                + "}\n"
                + "/// pub unsafe fn fake()\n" * 1100
                + "fn demo() {}\n",
                f"{SRC}/unit_tests.rs": "not a source file",
                "apps/tool/tests/it.rs": "not a source file",
                "guest/init/examples/demo.rs": "not a source file",
                "guest/kernel/src/lib.rs": "not a source file",
                "vendor/demo/src/lib.rs": "not a source file",
            }
        )
        self.assertIn("files checked: 1; missing safety rationales: 0; advisories: 0", out)

    def test_generated_notice_is_visible(self):
        out, _ = self.review(
            {
                f"{SRC}/bindings.rs": "/* automatically generated by rust-bindgen */\n"
                + code(1001),
                "guest/init/src/new.rs": "// @generated\nunsafe impl Send for Handle {}",
            }
        )
        self.assertEqual(out.count("Check generated-code exclusion"), 2)
        self.assertNotIn("Review size", out)

    def test_budget_boundaries_are_advisory(self):
        out, _ = self.review(
            {
                f"{SRC}/ok.rs": code(1000) + "// comment\n" * 200,
                f"{SRC}/large.rs": code(1001),
                f"{SRC}/small_growth.rs": code(2100),
                f"{SRC}/growth.rs": code(2101),
            },
            before={f"{SRC}/small_growth.rs": code(2001), f"{SRC}/growth.rs": code(2001)},
        )
        self.assertEqual(out.count("Review size"), 2)
        self.assertIn("large.rs: 0 -> 1001", out)
        self.assertIn("growth.rs: 2001 -> 2101", out)

    def test_rename_and_reformat_preserve_legacy_sites_not_copies(self):
        legacy = "pub fn f() { unsafe { read() } }\n"
        out, _ = self.review(
            {
                FILE: None,
                f"{SRC}/moved.rs": code(1001) + legacy.replace("read()", "read( )") + legacy,
                "apps/tool/build.rs": "fn main() { unsafe { load() } }",
            },
            before={FILE: code(1001) + legacy},
            success=False,
        )
        self.assertEqual(out.count("ERROR:"), 2)
        self.assertIn("apps/tool/build.rs", out)
        self.assertEqual(out.count("Review public declaration"), 1)
        self.assertNotIn("Review size", out)

    def test_changed_block_and_removed_rationale_are_checked(self):
        before = """fn f() {
    unsafe { read() };
    // SAFETY: The caller holds the write lock.
    unsafe { write() };
}"""
        out, _ = self.review(
            {FILE: before.replace("read()", "read(); call()").replace("SAFETY:", "")},
            before={FILE: before},
            success=False,
        )
        self.assertEqual(out.count("ERROR:"), 2)

    def test_summary_escapes_untrusted_paths(self):
        out, summary = self.review({f"{SRC}/<b>\n::error::&.rs": "pub fn demo() {}"})
        self.assertNotIn("\n::error::", out)
        self.assertIn("&lt;b&gt;", summary)
        self.assertNotIn("<b>", summary)


if __name__ == "__main__":
    unittest.main()
