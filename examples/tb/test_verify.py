"""Offline regression cases for comparisons of saved Terminal-Bench records."""

import hashlib
import json
import tempfile
import unittest
from pathlib import Path

import verify


class SemanticTests(unittest.TestCase):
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
        self.assertEqual(result["official"], "not evaluated")
        self.assertFalse(verify.verify(self.folder, self.config, strict=True)["consistent"])

    def test_nonzero_status_is_not_normalized(self):
        path = self.folder / "rngk/replay.json"
        data = json.loads(path.read_text())
        data["calls"][0]["shell_status"] = 1
        path.write_text(json.dumps(data))
        result = verify.verify(self.folder, self.config)
        self.assertEqual(result["checks"]["checkpoints"]["rngk"], "different")
        self.assertFalse(result["consistent"])

    def test_corrupt_and_missing_artifacts_cannot_pass(self):
        (self.folder / "rngk/artifact-0").write_bytes(b"wrong")
        (self.folder / "linux-fw/artifact-0").unlink()
        result = verify.verify(self.folder, self.config)
        self.assertEqual(list(result["checks"]["/app/summary.csv"].values()), ["unverified"] * 2)
        self.assertFalse(result["consistent"])


if __name__ == "__main__":
    unittest.main()
