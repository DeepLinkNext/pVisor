//! B-FS-ENG: real VFS metadata traversal of a frozen directory tree.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    time::Instant,
};

const GROUPS: usize = 16;
const FILES: usize = 32;

fn walk() -> io::Result<()> {
    for group in 0..GROUPS {
        let directory = format!("/stage/group-{group:02}/nested");
        std::env::set_current_dir(&directory)?;
        assert_eq!(std::env::current_dir()?, Path::new(&directory));
        let mut seen = [false; FILES];
        for child in fs::read_dir(".")? {
            let child = child?;
            let name = child.file_name();
            let name = name.to_str().unwrap();
            let index: usize = name.strip_prefix("file-").unwrap().parse().unwrap();
            assert!(!seen[index]);
            seen[index] = true;
            let attrs = fs::symlink_metadata(child.path())?;
            assert!(attrs.is_file());
            assert_eq!((attrs.mode() & 0o777, attrs.len()), (0o640, 8));
        }
        assert!(seen.into_iter().all(|present| present));
    }
    Ok(())
}

fn wait() -> io::Result<()> {
    io::stdout().flush()?;
    let mut ack = [0];
    io::stdin().read_exact(&mut ack)?;
    assert_eq!(&ack, b"!");
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [arm, phase] = args.as_slice() else {
        return Err(io::Error::other("expected vfs-wal|vfs-control PHASE"));
    };
    println!("WAL_TREE_READY");
    wait()?;
    let rounds = match phase.as_str() {
        "zero" => 0,
        "timing" => 4,
        "mutate" => 1,
        _ => return Err(io::Error::other("invalid phase")),
    };
    let start = Instant::now();
    for _ in 0..rounds {
        walk()?;
    }
    println!("WAL_TREE_DONE {}", start.elapsed().as_nanos());
    wait()?;

    if phase == "mutate" {
        let source = "/stage/group-00/nested/file-00";
        let target = "/stage/group-01/nested/file-00";
        let mut source_fd = File::open(source)?;
        let mut target_fd = File::open(target)?;
        fs::rename(source, target)?;
        assert!(!Path::new(source).try_exists()?);
        assert_eq!(fs::read(target)?, b"00:00!!!");
        fs::remove_file(target)?;
        assert!(!Path::new(target).try_exists()?);
        let mut bytes = [0; 8];
        source_fd.read_exact(&mut bytes)?;
        assert_eq!(&bytes, b"00:00!!!");
        target_fd.read_exact(&mut bytes)?;
        assert_eq!(&bytes, b"01:00!!!");
        assert_eq!(source_fd.metadata()?.nlink(), 0);
        assert_eq!(target_fd.metadata()?.nlink(), 0);
        if arm == "vfs-wal" {
            assert_eq!(
                fs::create_dir("/stage/group-00/nested/unsupported")
                    .unwrap_err()
                    .raw_os_error(),
                Some(95)
            );
        }
        println!("WAL_TREE_MUTATIONS_OK");
    }
    Ok(())
}
