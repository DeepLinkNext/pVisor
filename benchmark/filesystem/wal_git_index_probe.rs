//! B-FS-ENG: repeated real Git index replacement on the volatile WAL mount.

use std::{
    io::{self, Read, Write},
    process::Command,
    time::Instant,
};

const ADDITIONS: usize = 12;

fn git(args: &[&str], alternate_index: bool) -> io::Result<Vec<u8>> {
    let mut command = Command::new("/usr/bin/git");
    command
        .current_dir("/stage")
        .env_clear()
        .envs([
            ("LC_ALL", "C"),
            ("HOME", "/root"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ])
        .args([
            "--no-optional-locks",
            "--git-dir=/git-metadata",
            "--work-tree=/stage",
            "-c",
            "safe.directory=*",
            "-c",
            "core.fsync=none",
        ])
        .args(args);
    if alternate_index {
        command.env("GIT_INDEX_FILE", "/stage/alternate-index");
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    Ok(output.stdout)
}

fn wait() -> io::Result<()> {
    io::stdout().flush()?;
    let mut ack = [0];
    io::stdin().read_exact(&mut ack)?;
    assert_eq!(&ack, b"!");
    Ok(())
}

fn main() -> io::Result<()> {
    let status_then_add = std::env::args().nth(2).as_deref() == Some("status-add");
    println!("WAL_GIT_INDEX_READY");
    wait()?;
    let start = Instant::now();
    if status_then_add {
        let status = git(
            &["status", "--porcelain=v1", "--untracked-files=all"],
            false,
        )?;
        assert!(
            status.is_empty(),
            "expected the frozen repository to be clean"
        );
    }
    for i in 0..ADDITIONS {
        git(&["add", "--", &format!("file-{i:04}.txt")], true)?;
    }
    let elapsed = start.elapsed().as_nanos();
    let expected: String = (0..ADDITIONS)
        .map(|i| format!("file-{i:04}.txt\n"))
        .collect();
    assert_eq!(git(&["ls-files"], true)?, expected.as_bytes());
    assert!(!std::path::Path::new("/stage/alternate-index.lock").try_exists()?);
    println!("WAL_GIT_INDEX_DONE {elapsed}");
    wait()
}
