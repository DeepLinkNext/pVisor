"""Run in a disposable guest with Bash, tmux, Vim, less and coreutils."""

import os
import select
import signal
import subprocess
import tempfile
import time
import unittest
from pathlib import Path


class ShellCompatibility(unittest.TestCase):
    def test_bash_readline_and_interrupt(self):
        pid, master = os.forkpty()
        if not pid:
            signal.alarm(8)
            try:
                os.execve("/bin/bash", ["bash", "--noprofile", "--norc", "-i"],
                          {"PS1": "ready> ", "TERM": "dumb", "HISTFILE": "/dev/null"})
            finally:
                os._exit(127)

        def receive_until(suffix):
            data = bytearray()
            deadline = time.monotonic() + 2
            while not data.endswith(suffix):
                remaining = deadline - time.monotonic()
                self.assertGreater(remaining, 0, data)
                self.assertTrue(select.select([master], [], [], remaining)[0], data)
                chunk = os.read(master, 4096)
                self.assertTrue(chunk, data)
                data.extend(chunk)
            return data

        try:
            prompt = b"ready> "
            self.assertNotIn(b"no job control", receive_until(prompt))
            os.write(master, b"echo discarded")
            receive_until(b"echo discarded")
            # Readline can still be redrawing after the last echoed byte.
            deadline = time.monotonic() + 2
            while "S (sleeping)" not in Path(f"/proc/{pid}/status").read_text():
                self.assertLess(time.monotonic(), deadline, "Bash did not wait for input")
                time.sleep(0.01)
            os.write(master, b"\x03")
            self.assertNotIn(b"\r\ndiscarded\r\n", receive_until(prompt))
            os.write(master, b"echo ACD\x1b[D\x1b[DB\r")
            self.assertIn(b"\r\nABCD\r\n", receive_until(prompt))
            os.write(master, b"\x04")
            _, status = os.waitpid(pid, 0)
            pid = None
            self.assertEqual(os.waitstatus_to_exitcode(status), 0)
        finally:
            os.close(master)
            if pid is not None:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.waitpid(pid, 0)

    def test_shell_handoff(self):
        with tempfile.TemporaryDirectory() as tmp:
            def tmux(*args, check=True):
                return subprocess.run(
                    ["tmux", "-S", str(Path(tmp) / "pty.sock"), *args],
                    env={**os.environ, "SHELL": "/bin/bash"},
                    capture_output=True, text=True, timeout=3, check=check,
                ).stdout

            def expect(suffix):
                deadline = time.monotonic() + 3
                while True:
                    text = tmux("capture-pane", "-p", "-t", "test").rstrip()
                    if text.endswith(suffix):
                        return
                    if time.monotonic() > deadline:
                        self.fail(text)
                    time.sleep(0.05)

            try:
                tmux("-f", "/dev/null", "new-session", "-d", "-s", "test",
                     "script -q -c \"env PS1=inner: /bin/bash --noprofile --norc -i\" /dev/null; "
                     "PS1=outer: exec /bin/bash --noprofile --norc -i")
                expect("inner:")
                tmux("send-keys", "-t", "test", "exit 7", "Enter")
                expect("outer:")
                tmux("send-keys", "-t", "test", "echo ACTIVE", "Enter")
                expect("\nACTIVE\nouter:")
            finally:
                tmux("kill-server", check=False)


class InteractiveApps(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="/dev/shm")
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.env = dict(
            HOME=tmp.name, SHELL="/bin/bash", LC_ALL="C.UTF-8", TERM="xterm-256color",
            HISTFILE="/dev/null", PATH=os.environ["PATH"],
        )
        if "LD_LIBRARY_PATH" in os.environ:
            self.env["LD_LIBRARY_PATH"] = os.environ["LD_LIBRARY_PATH"]
        self.addCleanup(self.tmux, "kill-server", check=False)
        self.tmux("-f", "/dev/null", "new-session", "-d", "-s", "test",
                  "-x", "80", "-y", "24", "-e", "PS1=ready> ",
                  "/bin/bash", "--noprofile", "--norc", "-i")
        self.expect("ready>")
        self.command("before=$(stty -g)")
        self.expect("before=$(stty -g)\nready>")

    def tmux(self, *args, check=True):
        result = subprocess.run(
            ["tmux", "-S", str(self.home / "server"), *args],
            cwd=self.home, env=self.env, capture_output=True, text=True, timeout=3,
        )
        if check and result.returncode:
            self.fail(f"tmux {args}: {result.stderr}")
        return result.stdout

    def expect(self, suffix, *, contains="", pane="0"):
        deadline = time.monotonic() + 3
        while True:
            screen = self.tmux("capture-pane", "-p", "-t", f"test:0.{pane}").rstrip()
            if screen.endswith(suffix) and contains in screen:
                return screen
            if time.monotonic() >= deadline:
                self.fail(f"expected {contains!r} and suffix {suffix!r}, got:\n{screen}")
            time.sleep(0.03)

    def command(self, text):
        self.tmux("send-keys", "-l", text)
        self.tmux("send-keys", "Enter")

    def check_restored(self):
        self.expect("ready>")
        self.command('[[ -n $before && $(stty -g) == "$before" ]] && echo RESTORED')
        self.expect("\nRESTORED\nready>")

    def test_vim_resize_edit_save(self):
        self.command("vim -Nu NONE -i NONE -n -N note")
        self.expect("[New]")
        self.tmux("resize-window", "-x", "96", "-y", "32")
        self.expect("", contains="~\n" * 28)
        self.command(":echo &columns . 'x' . &lines")
        self.expect("96x32")
        self.tmux("send-keys", "i", "alpha", "Enter", "beta", "Escape", "k", "A", "!", "Escape")
        self.command(":wq")
        self.check_restored()
        self.assertEqual((self.home / "note").read_bytes(), b"alpha!\nbeta\n")

    def test_less_search_and_navigation(self):
        (self.home / "rows").write_text("".join(f"row-{i:03}\n" for i in range(100)))
        self.command("less -P'PAGER' rows")
        self.expect("PAGER", contains="row-000")
        self.command("/row-050")
        self.expect("PAGER", contains="row-050")
        self.tmux("send-keys", "G")
        self.expect("PAGER", contains="row-099")
        self.tmux("send-keys", "g")
        self.expect("PAGER", contains="row-000")
        self.tmux("send-keys", "q")
        self.check_restored()

    def stopped_job(self, command):
        self.command(f"{command} &")
        self.expect("ready>", contains="[1] ")
        self.command("wait %1")
        self.expect("ready>", contains="wait %1")
        self.command("jobs")
        jobs = self.expect("ready>", contains="jobs\n")
        self.assertIn("Stopped", jobs.split("jobs\n")[-1])
        return jobs

    def test_bash_background_reader(self):
        self.stopped_job("cat")
        self.command("fg")
        self.expect("cat")
        self.command("resumed")
        self.expect("resumed\nresumed")
        self.tmux("send-keys", "C-z")
        stopped = self.expect("ready>")
        self.assertIn("Stopped", stopped.split("resumed\nresumed")[-1])
        self.command("fg")
        self.expect("cat")
        self.tmux("send-keys", "C-c")
        self.check_restored()

    def test_bash_background_writer(self):
        self.command("stty tostop")
        self.expect("stty tostop\nready>")
        jobs = self.stopped_job("echo background")
        self.assertNotIn("\nbackground\n", jobs)
        self.command("fg")
        self.expect("\nbackground\nready>")
        self.command("stty -tostop")
        self.expect("stty -tostop\nready>")
        self.check_restored()

    def wait_size(self, tty, columns):
        # tmux can acknowledge a layout change before applying the new PTY size.
        fd = os.open(tty, os.O_RDONLY | os.O_NOCTTY)
        try:
            deadline = time.monotonic() + 3
            while os.get_terminal_size(fd) != (columns, 24):
                self.assertLess(time.monotonic(), deadline, os.get_terminal_size(fd))
                time.sleep(0.03)
        finally:
            os.close(fd)

    def test_tmux_split_and_restore_size(self):
        tty = self.tmux("display-message", "-p", "#{pane_tty}").strip()
        self.tmux("split-window", "-h", "-l", "39", "-e", "PS1=second> ",
                  "/bin/bash", "--noprofile", "--norc", "-i")
        self.expect("second>", pane="1")
        self.command("stty size")
        self.expect("\n24 39\nsecond>", pane="1")
        self.wait_size(tty, 40)
        self.tmux("send-keys", "-t", "test:0.0", "stty size", "Enter")
        self.expect("\n24 40\nready>")
        self.tmux("kill-pane", "-t", "test:0.1")
        self.wait_size(tty, 80)
        self.command("stty size")
        self.expect("\n24 80\nready>")
        self.check_restored()


if __name__ == "__main__":
    unittest.main()
