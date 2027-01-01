#![cfg(target_os = "macos")]

use pvisor::ExecutionBundle;
use pvisor_core::IsolationKind;
use std::fs;
use std::net::TcpListener;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;

fn only_run(root: &Path) -> PathBuf {
    let runs = fs::read_dir(root)
        .expect("read Run root")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("run-bundle.json").is_file())
        .collect::<Vec<_>>();
    assert_eq!(runs.len(), 1, "expected one finalized Run in {root:?}");
    runs.into_iter().next().unwrap()
}

#[test]
fn sandbox_run_can_write_home_aliases_and_sqlite_state() {
    let temp = tempfile::Builder::new()
        .prefix("pvstate")
        .tempdir_in("/tmp")
        .unwrap();
    let home = temp.path().join("home");
    let data = temp.path().join("external-data");
    let xdg = temp.path().join("external-state");
    let workspace = temp.path().join("workspace");
    for path in [&home, &data, &xdg, &workspace] {
        fs::create_dir(path).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .current_dir(&workspace)
        .env("HOME", &home)
        .env("CODEX_HOME", temp.path().join("not-projected"))
        .env("XDG_DATA_HOME", &data)
        .env("XDG_STATE_HOME", &xdg)
        .env("PVISOR_RUN_HOME", temp.path().join("runs"))
        .args([
            "spawn",
            "--stdio",
            "capture",
            "--filesystem",
            "sandbox",
            "--",
            "/usr/bin/python3",
            "-c",
            r#"
import os, pathlib, sqlite3
assert os.environ['PVISOR_SANDBOX_FILESYSTEM'] == 'seatbelt-write'
assert 'CODEX_HOME' not in os.environ
aliases = pathlib.Path(os.environ['HOME']) / '.codex/tmp/aliases'
aliases.mkdir(parents=True)
(aliases / 'tool').symlink_to('/usr/bin/true')
for root in [os.environ['XDG_DATA_HOME'], os.environ['XDG_STATE_HOME']]:
    path = pathlib.Path(root) / 'state_5.sqlite'
    db = sqlite3.connect(path)
    db.execute('CREATE TABLE state (value TEXT)')
    db.commit()
    db.close()
    db = sqlite3.connect(path)
    assert db.execute('PRAGMA journal_mode=WAL').fetchone()[0] == 'wal'
    db.execute("INSERT INTO state VALUES ('persisted')")
    db.commit()
    assert db.execute('SELECT value FROM state').fetchone()[0] == 'persisted'
    db.close()
print('state-write-ok')
"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(home.join(".codex/tmp/aliases/tool").is_symlink());
    for root in [&data, &xdg] {
        assert!(root.join("state_5.sqlite").is_file());
    }
}

#[test]
fn host_staging_refuses_before_execution_instead_of_writing_through() {
    for options in [vec!["--safe"], vec!["--stage", "../stage"]] {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("host.toml"), "[run]\nexecutor = 'host'\n").unwrap();
        let workspace = temp.path().join("project");
        fs::create_dir(&workspace).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(&workspace)
            .env("HOME", temp.path())
            .env("PVISOR_RUN_HOME", temp.path().join("runs"))
            .args(["run", "--config", "../host.toml", "--no-agent-defaults"])
            .args(options)
            .args(["--", "/usr/bin/touch", "unexpected"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("Host staging requires Linux FUSE"),
            "{output:?}"
        );
        assert!(!workspace.join("unexpected").exists());
        assert!(!temp.path().join("stage").exists());
    }
}

#[test]
fn deny_all_blocks_ip_and_host_unix_sockets_on_macos() {
    let temporary = tempfile::Builder::new()
        .prefix("pvmacnet")
        .tempdir_in("/tmp")
        .expect("create short macOS network fixture path");
    let workspace = temporary.path().join("workspace");
    let run_home = temporary.path().join("runs");
    let outside_socket = temporary.path().join("host.sock");
    let loopback_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let loopback_port = loopback_listener.local_addr().unwrap().port();
    fs::create_dir(&workspace).unwrap();
    let _listener = UnixListener::bind(&outside_socket).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .current_dir(&workspace)
        .env("PVISOR_RUN_HOME", &run_home)
        .env("LOOPBACK_PORT", loopback_port.to_string())
        .args([
            "spawn",
            "--overlaynet-deny-all",
            "--filesystem",
            "sandbox",
            "--stdio",
            "capture",
            "--no-agent-defaults",
            "--pass-env",
            "LOOPBACK_PORT",
            "--",
            "/usr/bin/python3",
            "-c",
            r#"import errno, os, socket, sys
denied = (errno.EPERM, errno.EACCES)
assert os.environ["PVISOR_SANDBOX_FILESYSTEM"] == "seatbelt-write"
assert os.environ["PVISOR_SANDBOX_NETWORK"] == "deny"
assert not any(k.startswith("PVISOR_AGENTCTL_") for k in os.environ)

try:
    inet = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    inet_code = inet.connect_ex(("192.0.2.1", 9))
except PermissionError as error:
    inet_code = error.errno

loopback = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
loopback_code = loopback.connect_ex(("127.0.0.1", int(os.environ["LOOPBACK_PORT"])))

try:
    host = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    host_code = host.connect_ex(sys.argv[1])
except PermissionError as error:
    host_code = error.errno

local = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
local.bind(os.path.join(os.environ["TMPDIR"], "local.sock"))
local.close()
print(inet_code, loopback_code, host_code)
raise SystemExit(0 if inet_code in denied and loopback_code == 0 and host_code in denied else 1)"#,
        ])
        .arg(&outside_socket)
        .output()
        .expect("run macOS deny-all profile");
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let run = only_run(&run_home);
    let bundle = ExecutionBundle::read(&run).unwrap();
    assert_eq!(
        bundle
            .execution
            .executor
            .as_ref()
            .map(|executor| executor.isolation),
        Some(IsolationKind::SandboxedProcess)
    );
    assert!(bundle.safety.filesystem_write_non_bypassable);
    assert!(bundle.safety.network_non_bypassable);
    assert!(
        bundle
            .safety
            .warnings
            .iter()
            .all(|warning| !warning.contains("direct sockets may bypass"))
    );
}
