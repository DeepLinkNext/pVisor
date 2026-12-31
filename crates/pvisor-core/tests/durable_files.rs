#![cfg(unix)]
use pvisor_core::persistence::Persistence;
use pvisor_core::trace::TraceFile;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;

#[test]
fn bare_relative_filename_syncs_current_directory() {
    const CHILD: &str = "PVISOR_TEST_RELATIVE_ATOMIC_WRITE";
    if std::env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "bare_relative_filename_syncs_current_directory"])
            .env(CHILD, "1")
            .current_dir(root.path())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let path = Path::new("record");
    Persistence::atomic_write(path, b"old", 0o600).unwrap();
    let mut phases = vec![];
    Persistence::atomic_write_observed(path, b"new", 0o640, |phase, _, ok| {
        phases.push((phase, ok))
    })
    .unwrap();
    assert_eq!(fs::read(path).unwrap(), b"new");
    assert_eq!(phases.last(), Some(&("directory_sync", true)));
    assert!(phases.iter().all(|(_, ok)| *ok));
    assert_eq!(fs::read_dir(".").unwrap().count(), 1);
}

#[test]
fn atomic_publication_allows_long_names_and_observes_after_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let leaf = root.path().join("a/b");
    Persistence::create_dir_all_durable(&leaf).unwrap();
    Persistence::create_dir_all_durable(&leaf).unwrap();
    Persistence::sync_directory(&leaf).unwrap();
    assert!(Persistence::sync_directory(&root.path().join("missing")).is_err());
    for name in ["x".repeat(240), "é".repeat(120)] {
        let path = leaf.join(name);
        fs::write(&path, b"original").unwrap();
        Persistence::atomic_write(&path, b"old", 0o640).unwrap();
        let mut phases = vec![];
        Persistence::atomic_write_observed(&path, b"new", 0o600, |phase, duration, ok| {
            assert_eq!(fs::read(&path).unwrap(), b"new");
            assert_eq!(fs::read_dir(&leaf).unwrap().count(), 1);
            phases.push((phase, duration, ok));
        })
        .unwrap();
        assert_eq!(
            phases.iter().map(|p| (p.0, p.2)).collect::<Vec<_>>(),
            [
                ("directory_prepare", true),
                ("directory_prepare_sync", true),
                ("file_write", true),
                ("file_sync", true),
                ("rename", true),
                ("directory_sync", true),
            ]
        );
        assert_eq!(phases[1].1, std::time::Duration::ZERO);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        phases.clear();
        assert!(Persistence::create_dir_all_durable(&path.join("child")).is_err());
        assert!(
            Persistence::atomic_write_observed(
                &path.join("child"),
                b"bad",
                0o600,
                |phase, duration, ok| phases.push((phase, duration, ok))
            )
            .is_err()
        );
        assert_eq!(
            phases.iter().map(|p| (p.0, p.2)).collect::<Vec<_>>(),
            [
                ("directory_prepare", false),
                ("directory_prepare_sync", false)
            ]
        );
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_file(path).unwrap();
    }
    let directory = leaf.join("destination");
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("keep"), b"keep").unwrap();
    let mut phases = vec![];
    assert!(
        Persistence::atomic_write_observed(&directory, b"bad", 0o600, |phase, _, ok| {
            assert_eq!(fs::read_dir(&leaf).unwrap().count(), 1);
            phases.push((phase, ok));
        })
        .is_err()
    );
    assert_eq!(phases.last(), Some(&("rename", false)));
    assert_eq!(fs::read(directory.join("keep")).unwrap(), b"keep");
}

#[test]
fn trace_requires_private_regular_files() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("new/trace");
    drop(TraceFile::open(&path).unwrap());
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let original = fs::read(&path).unwrap();
    let link = root.path().join("link");
    symlink(&path, &link).unwrap();
    assert!(TraceFile::open(&link).is_err());
    assert!(TraceFile::read(&link).is_err());
    assert!(TraceFile::open(&path.join("child")).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    for bytes in [
        b"{\"format\":\"pvisor.trace/5\",\"journal\":\"old\"}\n".as_slice(),
        b"{\"format\":",
    ] {
        fs::write(&path, bytes).unwrap();
        assert!(TraceFile::open(&path).is_err());
        assert!(TraceFile::read(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn trace_rejects_fifos_without_blocking_or_changing_permissions() {
    use std::os::unix::ffi::OsStrExt;
    const CHILD: &str = "PVISOR_TEST_FIFO_OPERATION";
    if let Ok(operation) = std::env::var(CHILD) {
        let path = Path::new("fifo");
        let before = fs::metadata(path).unwrap().permissions().mode();
        match operation.as_str() {
            "read" => assert!(TraceFile::read(path).is_err()),
            "open" => assert!(TraceFile::open(path).is_err()),
            _ => panic!("unknown operation"),
        }
        assert_eq!(fs::metadata(path).unwrap().permissions().mode(), before);
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("fifo");
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: c_path is NUL-terminated and remains alive for the syscall.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o640) }, 0);
    for operation in ["read", "open"] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "trace_rejects_fifos_without_blocking_or_changing_permissions",
            ])
            .env(CHILD, operation)
            .current_dir(root.path())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("blocked on {operation}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(child.wait().unwrap().success());
    }
}
