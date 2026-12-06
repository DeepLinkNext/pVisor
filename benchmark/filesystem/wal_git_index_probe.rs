//! B-FS-ENG: repeated real Git index replacement on the volatile WAL mount.

use std::{
    io::{self, Read, Write},
    process::Command,
    time::Instant,
};

const ADDITIONS: usize = 12;

fn git(args: &[&str]) -> io::Result<Vec<u8>> {
    let output = Command::new("/usr/bin/git")
        .current_dir("/stage")
        .env_clear()
        .envs([
            ("LC_ALL", "C"),
            ("HOME", "/root"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_INDEX_FILE", "/stage/alternate-index"),
        ])
        .args([
            "--git-dir=/git-metadata",
            "--work-tree=/stage",
            "-c",
            "safe.directory=*",
            "-c",
            "core.fsync=none",
        ])
        .args(args)
        .output()?;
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
    println!("WAL_GIT_INDEX_READY");
    wait()?;
    let start = Instant::now();
    for i in 0..ADDITIONS {
        git(&["add", "--", &format!("file-{i:04}.txt")])?;
    }
    let elapsed = start.elapsed().as_nanos();
    let expected: String = (0..ADDITIONS)
        .map(|i| format!("file-{i:04}.txt\n"))
        .collect();
    assert_eq!(git(&["ls-files"])?, expected.as_bytes());
    assert!(!std::path::Path::new("/stage/alternate-index.lock").try_exists()?);
    println!("WAL_GIT_INDEX_DONE {elapsed}");
    wait()
}
