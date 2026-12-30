//! Real controlling-terminal regressions, not isatty-only socket/pipe tests.
#![cfg(unix)]
#[cfg(target_os = "linux")]
#[path = "../../../tests/execution_fixture.rs"]
mod execution_fixture;
use std::process::Command;

const PTY: &str = r#"
import os, pty, select, signal, subprocess, sys, time
binary, root, mode = sys.argv[1:]
pid, master = pty.fork()
if pid == 0:
    os.chdir(root)
    original = os.tcgetpgrp(0)
    env = dict(os.environ, PVISOR_RUN_HOME=os.path.join(root, 'runs'), PVISOR_STARTUP_TIMING='0')
    # Replace the shell instead of racing Ctrl-C against a new child fork.
    script = "printf 'INPUT_READY\\n'; read value; printf 'GOT:%s\\n' \"$value\"; exec /bin/sleep 60"
    if mode == 'inspect':
        inspect = [binary, 'inspect', '--files', os.path.join(root, 'stage'), '--']
        failed = subprocess.run(inspect + [os.path.join(root, 'missing')], env=env,
                                timeout=10, stderr=subprocess.PIPE)
        assert failed.returncode != 0 and b'execute inspect command' in failed.stderr, failed
        assert os.tcgetpgrp(0) == original, 'failed exec did not return the terminal'
        signal.signal(signal.SIGTTIN, signal.SIG_IGN)
        args = inspect + ['/bin/sh', '-c', script]
    else:
        args = [binary, 'spawn', '--no-agent-defaults', '--overlaynet', 'off', '--', '/bin/sh', '-c', script]
    child = subprocess.Popen(args, env=env)
    try:
        code = child.wait(timeout=30)
        restored = os.tcgetpgrp(0) == original
        os.write(1, ('RESTORED:%s EXIT:%s\n' % (int(restored), code)).encode())
        os._exit(0 if restored and code == 130 else 31)
    except BaseException as e:
        os.write(2, ('PTY_CHILD_ERROR:%s\n' % e).encode())
        child.kill(); child.wait(); os._exit(32)
output = bytearray()
sent_input = sent_cancel = False
deadline = time.monotonic() + 35
try:
    while time.monotonic() < deadline:
        ready, _, _ = select.select([master], [], [], .1)
        if ready:
            try: chunk = os.read(master, 4096)
            except OSError: break
            if not chunk: break
            output.extend(chunk)
            if len(output) > 65536: raise AssertionError('unbounded PTY test output')
            if b'INPUT_READY' in output and not sent_input:
                os.write(master, b'hello tty\n'); sent_input = True
            if b'GOT:hello tty' in output and not sent_cancel:
                os.write(master, b'\x03'); sent_cancel = True
        if b'RESTORED:' in output: break
    else: raise AssertionError('PTY request timed out')
    _, status = os.waitpid(pid, 0)
    assert sent_input and sent_cancel, bytes(output)
    assert b'GOT:hello tty' in output, bytes(output)
    assert b'RESTORED:1 EXIT:130' in output, bytes(output)
    assert status == 0, (status, bytes(output))
except BaseException:
    try: os.kill(pid, signal.SIGKILL)
    except ProcessLookupError: pass
    raise
finally:
    os.close(master)
print(output.decode(errors='replace'))
"#;

const BACKGROUND_PTY: &str = r#"
import os, pty, select, signal, subprocess, sys, time
binary, root = sys.argv[1:]
pid, master = pty.fork()
if pid == 0:
    os.chdir(root)
    original = os.tcgetpgrp(0)
    env = dict(os.environ, PVISOR_RUN_HOME=os.path.join(root, 'runs'), PVISOR_STARTUP_TIMING='0')
    run = [binary, 'spawn', '--no-agent-defaults', '--overlaynet', 'off', '--', '/bin/sh', '-c', 'exit 0']
    try:
        seed = subprocess.run(run, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, timeout=20)
        assert seed.returncode == 0, seed.stderr
        for options in [dict(process_group=0), dict(start_new_session=True)]:
            child = subprocess.Popen([binary, 'status', 'last', '--json'], env=env,
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE, **options)
            while child.poll() is None:
                assert os.tcgetpgrp(0) == original, 'status stole foreground terminal'
                time.sleep(.005)
            out, err = child.communicate(timeout=10)
            assert child.returncode == 0, (out, err)
            assert os.tcgetpgrp(0) == original
        background = subprocess.run(run, process_group=0, env=env,
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=10)
        assert background.returncode != 0, background.stderr
        assert b'frontend foreground process group' in background.stderr, background.stderr
        assert os.tcgetpgrp(0) == original
        if sys.platform == 'linux':
            workspace = os.path.join(root, 'project')
            os.mkdir(workspace)
            host = [binary, 'run', '--network', 'none', '--no-agent-defaults', '--name', 'demo']
            host_env = dict(HOME=root, PATH='/usr/bin:/bin', PVISOR_RUN_HOME=env['PVISOR_RUN_HOME'],
                            PVISOR_DOCKER_HOME=os.path.join(root, 'docker'))
            def invoke_host(opts, script, **extra):
                return subprocess.run(host + opts + ['@host', '/bin/sh', '-c', script],
                                      cwd=workspace, process_group=0, env=host_env,
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                      timeout=12, **extra)
            interactive = invoke_host(['-i'], 'exit 1')
            assert b'frontend foreground process group' in interactive.stderr, interactive.stderr
            detached = invoke_host([], 'if read x; then exit 1; fi; echo OK')
            assert detached.returncode == 0 and detached.stdout == b'OK\n', detached.stderr
            assert b'Review: pvisor review demo --diff' in detached.stderr
            assert b'network=none' in detached.stderr and b'network=Proxy' not in detached.stderr
            assert b'common parent' in detached.stderr
            host[-1] = 'pipe'
            piped = invoke_host([], 'read x; echo "$x"', input=b'pipe-input\n')
            assert piped.returncode == 0 and piped.stdout == b'pipe-input\n', piped.stderr
            assert os.tcgetpgrp(0) == original
        os.write(1, b'BACKGROUND_OK\n'); os._exit(0)
    except BaseException as e:
        os.write(2, ('BACKGROUND_ERROR:%r\n' % (e,)).encode()); os._exit(33)
output = bytearray()
deadline = time.monotonic() + 40
try:
    while time.monotonic() < deadline:
        ready, _, _ = select.select([master], [], [], .1)
        if ready:
            try: chunk = os.read(master, 4096)
            except OSError: break
            if not chunk: break
            output.extend(chunk)
            assert len(output) <= 65536
        if b'BACKGROUND_OK' in output or b'BACKGROUND_ERROR' in output: break
    else: raise AssertionError('background PTY test timed out')
    _, status = os.waitpid(pid, 0)
    assert status == 0 and b'BACKGROUND_OK' in output, (status, bytes(output))
except BaseException:
    try: os.kill(pid, signal.SIGKILL)
    except ProcessLookupError: pass
    raise
finally:
    os.close(master)
"#;

#[test]
fn background_status_and_noncontrolling_pty_do_not_handoff() {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new("python3")
        .args(["-c", BACKGROUND_PTY, env!("CARGO_BIN_EXE_pvisor")])
        .arg(root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_pty(root: &std::path::Path, mode: &str) {
    let output = Command::new("python3")
        .args(["-c", PTY, env!("CARGO_BIN_EXE_pvisor")])
        .arg(root)
        .arg(mode)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
#[test]
fn host_run_reads_controlling_terminal_ctrl_c_and_restores_foreground() {
    let root = tempfile::tempdir().unwrap();
    run_pty(root.path(), "spawn");
}
#[cfg(target_os = "linux")]
#[test]
fn inspect_reads_controlling_terminal_ctrl_c_and_restores_foreground() {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    let target = root.path().join("target");
    std::fs::create_dir_all(stage.join("upper")).unwrap();
    std::fs::create_dir(&target).unwrap();
    let mut record = execution_fixture::record(
        &stage,
        "session-pty-inspect",
        "execution-pty",
        Some(&target),
    );
    record.workspace = None;
    record.agent = "sh".into();
    record.command = vec!["/bin/sh".into()];
    execution_fixture::publish(&record, None);
    run_pty(root.path(), "inspect");
}
