//! Real guest acceptance of restart ownership, generation waits and file streams.
use super::*;

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires rootless Linux/KVM and a Linux guest with /usr/bin/python3"]
fn docker_native_rootless_bind_checkpoint() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let native = Native::new();
    let data = tempfile::tempdir().unwrap();
    let output = data.path().join("out");
    fs::create_dir(&output).unwrap();
    fs::set_permissions(&output, fs::Permissions::from_mode(0o777)).unwrap();
    let mount = format!("{}:/out:rw", output.display());
    let run = |user: &str, code: &str, exit: i32| {
        native.call(
            &[
                "run",
                "--rm",
                "--network",
                "none",
                "-u",
                user,
                "-v",
                &mount,
                "fixture:latest",
                "/usr/bin/python3",
                "-c",
                code,
            ],
            None,
            exit,
        )
    };
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    assert_ne!(uid, 0, "requires a rootless runner");
    let other = if uid == 65534 {
        "10001:10001"
    } else {
        "65534:65534"
    };
    let denied = run(
        other,
        r#"
import errno
for name in ('checkpoint.tmp', 'retry.tmp'):
    try:
        open('/out/' + name, 'wb')
    except OSError as e:
        assert e.errno == errno.EPERM, e
    else:
        raise AssertionError('unmapped user created a file')
"#,
        0,
    );
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert_eq!(stderr.matches("PVFS_UNMAPPED_OWNER").count(), 1, "{stderr}");
    assert!(stderr.contains("--user @host"));
    assert_eq!(fs::read_dir(&output).unwrap().count(), 0);
    let saved = run(
        "@host",
        r#"
import os, sys
os.umask(0o077)
with open('/out/checkpoint.tmp', 'w') as f:
    f.write('epoch=5')
    f.flush()
    os.fsync(f.fileno())
os.replace('/out/checkpoint.tmp', '/out/checkpoint')
print(os.getuid(), os.getgid())
sys.exit(42)
"#,
        42,
    );
    assert_eq!(saved.stdout, format!("{uid} {gid}\n").as_bytes());
    let checkpoint = output.join("checkpoint");
    let file = fs::metadata(&checkpoint).unwrap();
    assert_eq!((file.uid(), file.gid()), (uid, gid));
    assert_eq!(file.mode() & 0o777, 0o600);
    assert_eq!(fs::read(&checkpoint).unwrap(), b"epoch=5");
    run(
        "@host",
        "assert open('/out/checkpoint').read() == 'epoch=5'; open('/out/final', 'w').write('epoch=40')",
        0,
    );
    assert_eq!(fs::read(output.join("final")).unwrap(), b"epoch=40");
}

#[cfg(target_os = "linux")]
#[rstest::rstest]
#[case::named_wal("WAL", false)]
#[case::bind_wal("WAL", true)]
#[case::named_rollback("DELETE", false)]
#[case::bind_rollback("DELETE", true)]
#[ignore = "requires Linux/KVM, Linux guest and /usr/bin/python3 with sqlite3"]
fn docker_native_shared_database_preserves_acknowledged_commits(
    #[case] mode: &str,
    #[case] bind: bool,
) {
    let native = Native::new();
    let control = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let source = if bind {
        data.path().to_str().unwrap()
    } else {
        "ledger"
    };
    let mount = format!("{source}:/data");
    let sync = format!("{}:/sync", control.path().display());
    let run = |options: &[&str], code: &str| {
        let mut args = vec!["run", "--network", "none", "-v", &mount, "-v", &sync];
        args.extend_from_slice(options);
        args.extend(["fixture:latest", "/usr/bin/python3", "-c", code, mode]);
        native.call(&args, None, 0)
    };
    run(
        &["-d", "--name", "native-test"],
        r#"
import fcntl, pathlib, sqlite3, sys, time
db = sqlite3.connect('/data/bank')
assert db.execute('pragma journal_mode=' + sys.argv[1]).fetchone()[0].upper() == sys.argv[1]
db.execute('create table ops(id text primary key)')
locks = [open('/data/' + f.__name__, 'a+') for f in (fcntl.lockf, fcntl.flock)]
for f, fd in zip((fcntl.lockf, fcntl.flock), locks):
    f(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
db.execute('begin immediate')
db.execute("insert into ops values ('A')")
pathlib.Path('/sync/ready').touch()
for _ in range(600):
    if pathlib.Path('/sync/go').exists():
        break
    time.sleep(.05)
else:
    raise TimeoutError()
db.commit()
if sys.argv[1] == 'WAL':
    pathlib.Path('/sync/idle').touch()
    for _ in range(600):
        if pathlib.Path('/sync/close').exists():
            break
        time.sleep(.05)
    else:
        raise TimeoutError()
db.close()
print('ACK A')
"#,
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while !control.path().join("ready").exists() {
        assert!(
            Instant::now() < deadline,
            "writer did not enter its transaction"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let contender = r#"
import fcntl, sqlite3, sys
for f in (fcntl.lockf, fcntl.flock):
    with open('/data/' + f.__name__, 'a+') as fd:
        try:
            f(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            continue
        raise AssertionError(f.__name__)
if sys.argv[1] == 'WAL':
    try:
        open('/data/bank-shm', 'r+b')
    except BlockingIOError:
        pass
    else:
        raise AssertionError('second guest admitted to a mapped WAL index')
db = sqlite3.connect('/data/bank', timeout=.2)
try:
    db.execute('begin immediate')
except sqlite3.OperationalError as e:
    if sys.argv[1] == 'WAL':
        assert e.sqlite_errorname in ('SQLITE_IOERR_LOCK', 'SQLITE_IOERR_SHMOPEN'), e.sqlite_errorname
    else:
        assert e.sqlite_errorname == 'SQLITE_BUSY', e.sqlite_errorname
else:
    raise AssertionError('second writer admitted')
"#;
    let check_contention = || {
        let output = run(&["--rm"], contender);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.matches("PVFS_WAL_CONFLICT").count(),
            usize::from(mode == "WAL"),
            "{stderr}"
        );
    };
    check_contention();
    fs::write(control.path().join("go"), []).unwrap();
    if mode == "WAL" {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !control.path().join("idle").exists() {
            assert!(Instant::now() < deadline, "writer did not commit");
            std::thread::sleep(Duration::from_millis(20));
        }
        check_contention();
        fs::write(control.path().join("close"), []).unwrap();
    }
    assert_eq!(
        native.call(&["wait", "native-test"], None, 0).stdout,
        b"0\n"
    );
    assert_eq!(
        native.call(&["logs", "native-test"], None, 0).stdout,
        b"ACK A\n"
    );
    let result = run(
        &["--rm"],
        r#"
import sqlite3
db = sqlite3.connect('/data/bank')
db.execute("insert into ops values ('B')")
db.commit()
db.close()
print('ACK B')
"#,
    );
    assert_eq!(result.stdout, b"ACK B\n");
    run(
        &["--rm"],
        r#"
import sqlite3
db = sqlite3.connect('/data/bank')
assert db.execute('pragma integrity_check').fetchall() == [('ok',)]
assert db.execute('select id from ops order by id').fetchall() == [('A',), ('B',)]
"#,
    );
}

fn observe(
    native: &Native,
    predicate: impl Fn(&pvisor::docker::Instance) -> bool,
) -> pvisor::docker::Instance {
    let store = pvisor::docker::Store::open(native.home.clone()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let instance = store.resolve("native-test").unwrap();
        if predicate(&instance) {
            return instance;
        }
        assert!(Instant::now() < deadline, "last state: {instance:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires Linux/KVM or Apple Silicon/HVF, firmware and a native Alpine fixture"]
fn docker_native_p0_port_queries_follow_the_running_execution() {
    let native = Native::new();
    let output = |args: &[&str]| String::from_utf8(native.call(args, None, 0).stdout).unwrap();
    let id = output(&[
        "network",
        "create",
        "--subnet",
        "172.29.149.0/24",
        "test-dev",
    ]);
    output(&[
        "run",
        "-d",
        "--name",
        "native-test",
        "--network",
        "test-dev",
        "--ip",
        "172.29.149.19",
        "-p",
        "127.0.0.1::8000",
        "fixture:latest",
        "/bin/sh",
        "-c",
        "sleep 60",
    ]);
    let lookup = r#"{{(index (index .NetworkSettings.Ports "8000/tcp") 0).HostPort}}"#;
    let address = output(&["port", "native-test", "8000/tcp"]);
    let port = address.trim().strip_prefix("127.0.0.1:").unwrap();
    assert_ne!(port.parse::<u16>().unwrap(), 0);
    let filter = format!("publish={port}/tcp");
    let network = format!("network={}", &id[..12]);
    for running in [true, false] {
        if !running {
            output(&["stop", "-t", "1", "native-test"]);
        }
        let inspect = |fmt: &str| output(&["inspect", "--format", fmt, "native-test"]);
        let expected_ip = if running { "172.29.149.19\n" } else { "\n" };
        assert_eq!(
            inspect("{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}"),
            expected_ip
        );
        assert_eq!(
            inspect(r#"{{(index .NetworkSettings.Networks "test-dev").IPAddress}}"#),
            expected_ip
        );
        assert_eq!(
            inspect(r#"{{(index .HostConfig.PortBindings "8000/tcp" 0).HostPort}}"#),
            "\n"
        );
        assert_eq!(
            output(&["ps", "-a", "-f", &network, "--format", "{{.Names}}"]),
            "native-test\n"
        );
        let names = output(&[
            "ps",
            "-a",
            "-f",
            &filter,
            "-f",
            "network=test-dev",
            "--format",
            "{{.Names}}",
        ]);
        let ports = output(&["ps", "-a", "--format", "{{.Ports}}"]);
        let net: serde_json::Value =
            serde_json::from_str(&output(&["network", "inspect", "test-dev"])).unwrap();
        assert_eq!(
            net[0]["Containers"].as_object().unwrap().len(),
            usize::from(running)
        );
        if running {
            assert_eq!(names, "native-test\n");
            assert_eq!(ports, format!("127.0.0.1:{port}->8000/tcp\n"));
            assert_eq!(inspect(lookup).trim(), port);
            let removal = native.call(&["network", "rm", "-f", "test-dev"], None, 1);
            assert!(
                String::from_utf8_lossy(&removal.stderr)
                    .contains(&format!("ps -a --filter network={}", id.trim()))
            );
        } else {
            assert!(names.is_empty());
            assert_eq!(ports, "\n");
            assert!(output(&["port", "native-test"]).is_empty());
            assert_eq!(inspect("{{json .NetworkSettings.Ports}}"), "{}\n");
            native.call(&["inspect", "--format", lookup, "native-test"], None, 1);
            output(&["network", "rm", "test-dev"]);
            let replacement = output(&[
                "network",
                "create",
                "--subnet",
                "172.29.149.0/24",
                "test-dev",
            ]);
            assert_ne!(replacement, id);
            let failure = native.call(&["start", "native-test"], None, 1);
            assert!(String::from_utf8_lossy(&failure.stderr).contains(id.trim()));
            assert_eq!(
                output(&["ps", "-a", "-f", &network, "--format", "{{.Names}}"]),
                "native-test\n"
            );
            assert!(
                output(&[
                    "ps",
                    "-aq",
                    "-f",
                    &format!("network={}", replacement.trim())
                ])
                .is_empty()
            );
            output(&["network", "rm", "test-dev"]);
        }
    }
}

#[test]
#[ignore = "requires Linux/KVM or Apple Silicon/HVF, firmware and a native Alpine fixture"]
fn docker_native_p0_on_failure_bounds_restarts_and_wait_returns_exit_as_data() {
    let native = Native::new();
    native.call(&["run","-d","--name","native-test","--cpus","1","-m","64m",
        "--restart","on-failure:2","--label","role=worker","fixture:latest",
        "/bin/sh","-c",
        "n=$(cat /counter 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" >/counter; echo \"$n\"; exit 7"],
        None,0);
    let output = native.call(&["wait", "native-test"], None, 0);
    assert_eq!(output.stdout, b"7\n");
    let final_state = observe(&native, |i| i.restart_count == 2 && i.state == "exited");
    assert_eq!(final_state.exit_code, Some(7));
    // Wait for the continuously held owner lease to release, not just the
    // intermediate exited projection published between automatic generations.
    let deadline = Instant::now() + Duration::from_secs(5);
    let path = native._temporary.path().join("counter");
    loop {
        let output = Command::new(&native.binary)
            .env("PVISOR_DOCKER_HOME", &native.home)
            .args(["cp", "native-test:/counter"])
            .arg(&path)
            .output()
            .unwrap();
        if output.status.success() {
            break;
        }
        assert!(Instant::now() < deadline, "{output:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fs::read(path).unwrap(), b"3\n");
    let metadata = native.call(&["container", "inspect", "native-test"], None, 0);
    let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
    assert_eq!(metadata[0]["RestartCount"], 2);
    assert_eq!(metadata[0]["Config"]["Labels"]["role"], "worker");
    assert_eq!(
        native.call(&["logs", "native-test"], None, 0).stdout,
        b"1\n2\n3\n"
    );
    for count in ["-1", "all", "many", "18446744073709551616"] {
        assert_eq!(
            native
                .call(&["logs", "--tail", count, "native-test"], None, 0)
                .stdout,
            b"1\n2\n3\n"
        );
    }
    assert!(
        native
            .call(&["logs", "--tail=0", "native-test"], None, 0)
            .stdout
            .is_empty()
    );
    assert_eq!(
        native
            .call(&["logs", "--latest-run", "native-test"], None, 0)
            .stdout,
        b"3\n"
    );
    let timed = native.call(
        &["container", "logs", "-t", "-n", "2", "native-test"],
        None,
        0,
    );
    let text = String::from_utf8(timed.stdout).unwrap();
    let lines: Vec<_> = text
        .lines()
        .map(|line| line.split_once(' ').unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!((lines[0].1, lines[1].1), ("2", "3"));
    assert_eq!(
        native
            .call(
                &["logs", "--details", "--since", "1h20m", "native-test"],
                None,
                0
            )
            .stdout,
        b" 1\n 2\n 3\n"
    );
    assert!(
        native
            .call(
                &["logs", "--until", lines[0].0, "--tail", "1", "native-test"],
                None,
                0
            )
            .stdout
            .is_empty()
    );
    assert_eq!(
        native
            .call(&["logs", "--since", lines[1].0, "native-test"], None, 0)
            .stdout,
        b"3\n"
    );
    assert_eq!(
        native
            .call(&["logs", "--until", lines[0].0, "native-test"], None, 0)
            .stdout,
        b"1\n2\n"
    );
}

#[test]
#[ignore = "requires Linux/KVM or Apple Silicon/HVF, firmware and a native Alpine fixture"]
fn docker_native_p0_manual_stop_suppresses_always_and_manual_restart_preserves_files() {
    let native = Native::new();
    native.call(
        &[
            "run",
            "-d",
            "--name",
            "native-test",
            "--cpus",
            "1",
            "-m",
            "64m",
            "--restart",
            "always",
            "fixture:latest",
            "/bin/sh",
            "-c",
            "echo boot >>/boots; sleep 0.2; exit 0",
        ],
        None,
        0,
    );
    observe(&native, |i| i.restart_count >= 1);
    native.call(&["stop", "-t", "0", "native-test"], None, 0);
    let stopped = observe(&native, |i| i.state == "exited");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(observe(&native, |_| true).generation, stopped.generation);
    native.call(&["container", "restart", "-t", "0", "native-test"], None, 0);
    let restarted = observe(&native, |i| i.generation != stopped.generation);
    assert_ne!(restarted.generation, stopped.generation);
    native.call(&["stop", "-t", "0", "native-test"], None, 0);
    let path = native._temporary.path().join("boots");
    native.call(
        &["cp", "native-test:/boots", path.to_str().unwrap()],
        None,
        0,
    );
    assert!(fs::read_to_string(path).unwrap().lines().count() >= 2);
}

#[test]
#[ignore = "requires Linux/KVM or Apple Silicon/HVF, firmware and a native Alpine fixture"]
fn docker_native_p0_live_copy_preserves_binary_streams_and_ro_mount_authority() {
    let native = Native::new();
    let source = native._temporary.path().join("input");
    let bytes: Vec<_> = (0..=255).cycle().take(1024 * 1024 + 17).collect();
    fs::write(&source, &bytes).unwrap();
    let mount = native._temporary.path().join("readonly");
    fs::create_dir(&mount).unwrap();
    fs::write(mount.join("keep"), b"keep").unwrap();
    native.call(
        &[
            "run",
            "-d",
            "--name",
            "native-test",
            "--cpus",
            "1",
            "-m",
            "64m",
            "-v",
            &format!("{}:/readonly:ro", mount.display()),
            "fixture:latest",
            "/bin/sleep",
            "60",
        ],
        None,
        0,
    );
    native.call(
        &["cp", source.to_str().unwrap(), "native-test:/binary"],
        None,
        0,
    );
    let output = native._temporary.path().join("output");
    native.call(
        &[
            "container",
            "cp",
            "native-test:/binary",
            output.to_str().unwrap(),
        ],
        None,
        0,
    );
    assert_eq!(fs::read(&output).unwrap(), bytes);
    native.call(
        &["cp", source.to_str().unwrap(), "native-test:/readonly/keep"],
        None,
        1,
    );
    assert_eq!(fs::read(mount.join("keep")).unwrap(), b"keep");
    native.call(&["stop", "-t", "0", "native-test"], None, 0);
    native.call(
        &["cp", "native-test:/binary", output.to_str().unwrap()],
        None,
        0,
    );
    assert_eq!(fs::read(output).unwrap(), bytes);
    let staged = native._temporary.path().join("staged");
    fs::write(&staged, b"offline update").unwrap();
    native.call(
        &["cp", staged.to_str().unwrap(), "native-test:/offline"],
        None,
        0,
    );
    native.call(&["restart", "-t", "0", "native-test"], None, 0);
    assert_eq!(
        native
            .call(&["exec", "native-test", "/bin/cat", "/offline"], None, 0)
            .stdout,
        b"offline update"
    );
}

#[test]
#[ignore = "requires Linux/KVM or Apple Silicon/HVF, firmware and a native Alpine fixture"]
fn docker_native_p0_compose_honors_stop_signal_and_grace_without_restarting() {
    let native = Native::new();
    let file = native._temporary.path().join("compose.yaml");
    fs::write(&file,r#"
name: p0
services:
  app:
    image: fixture:latest
    cpus: 1
    mem_limit: 64m
    restart: always
    stop_signal: SIGUSR1
    stop_grace_period: 2s
    labels: {role: service}
    command: ["/bin/sh", "-c", "trap 'echo graceful >/stopped; exit 0' USR1; echo ready >/ready; while :; do sleep 0.1; done"]
"#).unwrap();
    struct Cleanup<'a>(&'a Native, &'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = Command::new(&self.0.binary)
                .env("PVISOR_DOCKER_HOME", &self.0.home)
                .args(["compose", "-f"])
                .arg(self.1)
                .args(["down", "-t", "0", "-v"])
                .output();
        }
    }
    let _cleanup = Cleanup(&native, &file);
    let prefix = ["compose", "-f", file.to_str().unwrap()];
    native.call(&[&prefix[..], &["up", "--wait"]].concat(), None, 0);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let output = Command::new(&native.binary)
            .env("PVISOR_DOCKER_HOME", &native.home)
            .args(["exec", "p0-app-1", "/bin/cat", "/ready"])
            .output()
            .unwrap();
        if output.status.success() && output.stdout == b"ready\n" {
            break;
        }
        assert!(Instant::now() < deadline, "{output:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    native.call(&[&prefix[..], &["stop"]].concat(), None, 0);
    let store = pvisor::docker::Store::open(native.home.clone()).unwrap();
    let stopped = store.resolve("p0-app-1").unwrap();
    assert_eq!(stopped.exit_code, Some(0));
    assert_eq!(stopped.config.stop_timeout_ms, 2000);
    assert_eq!(stopped.config.labels["com.docker.compose.project"], "p0");
    assert_eq!(stopped.config.labels["role"], "service");
    let output = native._temporary.path().join("stopped");
    native.call(
        &["cp", "p0-app-1:/stopped", output.to_str().unwrap()],
        None,
        0,
    );
    assert_eq!(fs::read(output).unwrap(), b"graceful\n");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        store.resolve("p0-app-1").unwrap().generation,
        stopped.generation
    );
}

#[test]
#[ignore = "requires Linux/KVM or Apple Silicon/HVF, firmware and a native Alpine fixture"]
fn compose_native_session_retry_waits_for_health_before_starting_dependents() {
    let native = Native::new();
    let file = native._temporary.path().join("compose.yaml");
    fs::write(&file,r#"
name: retry-session
services:
  db:
    image: fixture:latest
    cpus: 1
    mem_limit: 64m
    restart: on-failure:1
    command: ["/bin/sh", "-c", "if [ ! -f /attempt ]; then touch /attempt; sleep 1; exit 7; fi; touch /ready; exec sleep 60"]
    healthcheck:
      test: ["CMD", "test", "-f", "/ready"]
      interval: 100ms
      timeout: 1s
      retries: 1000
  app:
    image: fixture:latest
    cpus: 1
    mem_limit: 64m
    depends_on:
      db: {condition: service_healthy}
    command: ["sleep", "60"]
"#).unwrap();
    struct Cleanup<'a>(&'a Native, &'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = Command::new(&self.0.binary)
                .env("PVISOR_DOCKER_HOME", &self.0.home)
                .args(["compose", "-f"])
                .arg(self.1)
                .args(["down", "-t", "0", "-v"])
                .output();
        }
    }
    let _cleanup = Cleanup(&native, &file);
    native.call(
        &[
            "compose",
            "-f",
            file.to_str().unwrap(),
            "up",
            "--wait",
            "--wait-timeout",
            "15",
        ],
        None,
        0,
    );
    let store = pvisor::docker::Store::open(native.home.clone()).unwrap();
    let db = store.resolve("retry-session-db-1").unwrap();
    assert_eq!(db.restart_count, 1);
    assert_ne!(db.owner_epoch, db.generation);
    assert_eq!(
        store.health(&db.id).unwrap().unwrap().state,
        pvisor::docker::health::State::Healthy
    );
    assert_eq!(
        store.resolve("retry-session-app-1").unwrap().state,
        "running"
    );
    let session = store.session(&db.id).unwrap();
    assert_eq!(session.session_id(), db.id);
    assert_eq!(session.owner_epoch(), db.owner_epoch);
    assert_eq!(session.active_execution(), db.generation);
}

#[test]
#[ignore = "requires Linux/KVM or Apple Silicon/HVF, firmware and a native Alpine fixture"]
fn docker_native_session_inherits_image_health_and_can_explicitly_disable_it() {
    let native = Native::new();
    let context = native._temporary.path().join("health-image");
    fs::create_dir(&context).unwrap();
    fs::write(context.join("Dockerfile"),
        "FROM fixture:latest\nHEALTHCHECK --interval=100ms --timeout=1s --retries=3 CMD [\"test\", \"-f\", \"/ready\"]\nCMD [\"sleep\", \"60\"]\n").unwrap();
    native.call(
        &["build", "-t", "health:test", context.to_str().unwrap()],
        None,
        0,
    );
    native.call(
        &[
            "run",
            "-d",
            "--name",
            "native-test",
            "--cpus",
            "1",
            "-m",
            "64m",
            "health:test",
        ],
        None,
        0,
    );
    let store = pvisor::docker::Store::open(native.home.clone()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if store.health("native-test").unwrap().unwrap().state
            == pvisor::docker::health::State::Unhealthy
        {
            break;
        }
        assert!(Instant::now() < deadline, "image check did not run");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        store.resolve("native-test").unwrap().state,
        "running",
        "unhealthy does not terminate the workload"
    );
    native.call(&["exec", "native-test", "touch", "/ready"], None, 0);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if store.health("native-test").unwrap().unwrap().state
            == pvisor::docker::health::State::Healthy
        {
            break;
        }
        assert!(Instant::now() < deadline, "health did not recover");
        std::thread::sleep(Duration::from_millis(20));
    }
    native.call(&["rm", "-f", "native-test"], None, 0);
    native.call(
        &[
            "run",
            "-d",
            "--name",
            "native-test",
            "--cpus",
            "1",
            "-m",
            "64m",
            "--no-healthcheck",
            "health:test",
        ],
        None,
        0,
    );
    assert!(store.health("native-test").unwrap().is_none());
}
