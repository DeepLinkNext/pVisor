//! B-FS-ENG: real Git against the flat VFS WAL namespace.
//! Git metadata and object storage live on the same ordinary share in both arms.

extern crate alloc;

#[path = "wal_namespace_model.rs"]
pub mod namespace;

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::FileExt,
    process::{Command, Output},
    time::Instant,
};

const COUNT: usize = 1024;
const WORK: &str = "/stage";

fn observe(path: &str) -> io::Result<()> {
    let handle = File::open(path)?;
    let mut end = [0; 8];
    handle.read_exact_at(&mut end, 0)?;
    let length = u64::from_le_bytes(end);
    assert!(length <= 1024 * 1024);
    let mut records = vec![0; length as usize];
    handle.read_exact_at(&mut records, 4096)?;
    let baseline = (0..COUNT)
        .map(|i| (1, format!("file-{i:04}.txt").into_bytes(), i as u64 + 1))
        .collect();
    let mut namespace = namespace::Namespace::new(41, 31, vec![1], baseline, 2).unwrap();
    let mut cursor = 0;
    namespace::wire::replay_prefix(&mut namespace, &records, &mut cursor)
        .map_err(|error| io::Error::other(format!("{error:?}")))?;
    assert_eq!(namespace.records().len(), 2);
    assert_eq!(namespace.entries(1).count(), COUNT - 1);
    assert_eq!(namespace.lookup(1, b"renamed.txt"), Ok(Some(1)));
    assert_eq!(namespace.lookup(1, b"file-0000.txt"), Ok(None));
    assert_eq!(namespace.lookup(1, b"file-0001.txt"), Ok(None));
    assert_eq!(namespace.lookup(1, b"probe-index"), Ok(None));
    println!("WAL_GIT_REPLAY_OK");
    Ok(())
}

fn git(args: &[&str], index: Option<&str>) -> io::Result<Output> {
    let mut command = Command::new("/usr/bin/git");
    command
        .current_dir(WORK)
        .env_clear()
        .envs([
            ("LC_ALL", "C"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("HOME", "/root"),
        ])
        .args([
            "--no-optional-locks",
            "--git-dir=/git-metadata",
            "--work-tree=/stage",
            "-c",
            "safe.directory=*",
            "-c",
            "core.preloadIndex=false",
        ])
        .args(args);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    command.output()
}

fn success(output: Output) -> io::Result<Vec<u8>> {
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    Ok(output.stdout)
}

fn status() -> io::Result<Vec<u8>> {
    success(git(
        &["status", "--porcelain=v1", "--untracked-files=all"],
        None,
    )?)
}

fn wait() -> io::Result<()> {
    io::stdout().flush()?;
    let mut ack = [0];
    io::stdin().read_exact(&mut ack)?;
    if &ack != b"!" {
        return Err(io::Error::other("missing benchmark acknowledgement"));
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, phase] = args.as_slice() else {
        return Err(io::Error::other("expected mode and phase"));
    };
    if mode == "verify" {
        return observe(phase);
    }
    let wal = match mode.as_str() {
        "vfs-wal" => true,
        "vfs-control" => false,
        _ => return Err(io::Error::other("invalid arm")),
    };
    let expected: String = (0..COUNT).map(|i| format!("file-{i:04}.txt\n")).collect();
    println!("WAL_GIT_READY");
    wait()?;
    for round in 0..3 {
        let start = Instant::now();
        let clean = status()?;
        let status_ns = start.elapsed().as_nanos();
        let start = Instant::now();
        let matches = success(git(&["grep", "-l", "WAL_NEEDLE", "--", "."], None)?)?;
        let grep_ns = start.elapsed().as_nanos();
        assert!(clean.is_empty(), "worktree is not clean: {clean:?}");
        assert_eq!(matches, expected.as_bytes());
        println!("WAL_GIT_ROUND {round} {status_ns} {grep_ns}");
    }
    println!("WAL_GIT_DONE");
    wait()?;
    if phase == "capability" {
        fs::rename("/stage/file-0000.txt", "/stage/renamed.txt")?;
        fs::remove_file("/stage/file-0001.txt")?;
        assert_eq!(
            status()?,
            b" D file-0000.txt\n D file-0001.txt\n?? renamed.txt\n"
        );

        // The primary index is deliberately outside the WAL share.
        success(git(&["add", "-A"], None)?)?;
        let staged = success(git(
            &["diff", "--cached", "--name-status", "--no-renames"],
            None,
        )?)?;
        assert_eq!(
            staged,
            b"D\tfile-0000.txt\nD\tfile-0001.txt\nA\trenamed.txt\n"
        );
        println!("WAL_GIT_EXTERNAL_INDEX_OK");

        // A separate, initially absent index isolates creation of its lock
        // from any ordinary-share writes to the repository's primary index.
        let index = "/stage/probe-index";
        let result = git(&["add", "--", "file-0002.txt"], Some(index))?;
        if wal {
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(!result.status.success(), "unexpected WAL index creation");
            assert!(error.contains("probe-index.lock"), "{error}");
            assert!(
                error.to_ascii_lowercase().contains("not supported"),
                "{error}"
            );
            assert!(!std::path::Path::new(index).try_exists()?);
            assert!(!std::path::Path::new("/stage/probe-index.lock").try_exists()?);
            println!("WAL_GIT_INDEX_LOCK_UNSUPPORTED");
        } else {
            success(result)?;
            let names = success(git(&["ls-files"], Some(index))?)?;
            assert_eq!(names, b"file-0002.txt\n");
            println!("WAL_GIT_INDEX_WRITTEN");
        }
        println!("WAL_GIT_CAPABILITIES_OK");
    } else if phase != "timing" {
        return Err(io::Error::other("invalid phase"));
    }
    Ok(())
}
