//! B-FS-ENG: standard VFS calls and a read-only observer for one enrolled mount.

extern crate alloc;

#[path = "wal_namespace_model.rs"]
pub mod namespace;

use namespace::{Namespace, wire::replay_prefix};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt},
    },
    path::Path,
    time::Instant,
};

const COUNT: usize = 64;
const BASELINE: u64 = 41;
const GENERATION: u64 = 31;

unsafe extern "C" {
    fn syncfs(fd: i32) -> i32;
}

fn wait() -> io::Result<()> {
    io::stdout().flush()?;
    let mut ack = [0];
    io::stdin().read_exact(&mut ack)?;
    assert_eq!(&ack, b"!");
    Ok(())
}

fn name(kind: &str, i: usize) -> String {
    format!("{kind}-{i:03}")
}

fn guest(wal: bool, checkpoint: bool) -> io::Result<()> {
    let root = Path::new("/stage");
    let old_source = File::open(root.join(name("src", 0)))?;
    let old_target = File::open(root.join(name("dst", 0)))?;
    if wal {
        assert_eq!(
            std::os::unix::fs::symlink("", root.join("empty-target"))
                .unwrap_err()
                .raw_os_error(),
            Some(2)
        );
    }
    println!("WAL_VFS_READY");
    wait()?;
    let start = Instant::now();
    for i in 0..COUNT {
        fs::rename(root.join(name("src", i)), root.join(name("dst", i)))?;
    }
    for i in (0..COUNT).step_by(2) {
        fs::remove_file(root.join(name("dst", i)))?;
    }
    let elapsed = start.elapsed().as_nanos();

    let mut old = [0; 8];
    old_source.read_exact_at(&mut old, 0)?;
    assert_eq!(&old, b"src-000\n");
    old_target.read_exact_at(&mut old, 0)?;
    assert_eq!(&old, b"dst-000\n");
    assert_eq!(old_source.metadata()?.nlink(), 0);
    assert_eq!(old_target.metadata()?.nlink(), 0);
    let mut entries = fs::read_dir(root)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort_unstable();
    let expected: Vec<_> = (1..COUNT)
        .step_by(2)
        .map(|i| std::ffi::OsString::from(name("dst", i)))
        .collect();
    assert_eq!(entries, expected);
    for i in (1..COUNT).step_by(2) {
        assert_eq!(
            fs::read_to_string(root.join(name("dst", i)))?,
            format!("{}\n", name("src", i))
        );
    }
    assert!(!root.join(name("src", 1)).try_exists()?);
    if wal {
        let directory = File::open(root)?;
        if checkpoint {
            old_source.sync_data()?;
            directory.sync_all()?;
            println!("WAL_VFS_BUFFERED");
            wait()?;
            if unsafe { syncfs(directory.as_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        } else {
            assert_eq!(directory.sync_all().unwrap_err().raw_os_error(), Some(95));
            assert_eq!(unsafe { syncfs(directory.as_raw_fd()) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(95));
        }
    }
    println!("WAL_VFS_DONE {elapsed}");
    wait()
}

fn observe(path: &str) -> io::Result<()> {
    let file = File::open(path)?;
    let mut end = [0; 8];
    file.read_exact_at(&mut end, 0)?;
    let length = u64::from_le_bytes(end);
    assert!(length <= 1024 * 1024);
    let mut bytes = vec![0; length as usize];
    file.read_exact_at(&mut bytes, 4096)?;
    let baseline = (0..COUNT)
        .map(|i| (1, name("dst", i).into_bytes(), i as u64 + 1))
        .chain((0..COUNT).map(|i| (1, name("src", i).into_bytes(), (COUNT + i) as u64 + 1)))
        .collect();
    let mut view = Namespace::new(BASELINE, GENERATION, vec![1], baseline, COUNT * 2).unwrap();
    let mut cursor = 0;
    replay_prefix(&mut view, &bytes, &mut cursor)
        .map_err(|err| io::Error::other(format!("{err:?}")))?;
    assert_eq!(view.records().len(), COUNT + COUNT / 2);
    for i in 0..COUNT {
        assert_eq!(view.lookup(1, name("src", i).as_bytes()), Ok(None));
        assert_eq!(
            view.lookup(1, name("dst", i).as_bytes()),
            Ok((i % 2 == 1).then_some((COUNT + i) as u64 + 1))
        );
    }
    assert_eq!(view.entries(1).count(), COUNT / 2);
    println!("WAL_VFS_VERIFIED {} {length}", COUNT + COUNT / 2);
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode, nonce] if mode == "vfs-wal" => guest(true, nonce == "checkpoint"),
        [mode, _] if mode == "vfs-control" => guest(false, false),
        [mode, path] if mode == "verify" => observe(path),
        _ => Err(io::Error::other(
            "expected vfs-wal|vfs-control or verify PATH",
        )),
    }
}
