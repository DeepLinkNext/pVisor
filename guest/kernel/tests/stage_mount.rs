// SPDX-License-Identifier: MPL-2.0
//! Static guest payload for the rngk_stage example.
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

fn main() -> io::Result<()> {
    let root = Path::new("/pvisor-stage");
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode != "verify" {
        let metadata = fs::metadata(root)?;
        assert_eq!(
            (metadata.mtime(), metadata.mtime_nsec()),
            (1_234_567_890, 6789)
        );
    }
    let count = std::env::args()
        .nth(2)
        .unwrap_or_default()
        .parse::<usize>()
        .unwrap_or(128);
    if mode == "write" || mode == "verify" {
        return exercise(root, count, mode == "write");
    }
    let mut names = fs::read_dir(root)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    assert_eq!(names, ["alias", "cache", "current", "data", "version"]);
    assert_eq!(fs::read(root.join("version"))?, b"second");
    assert_eq!(fs::read_link(root.join("current"))?, Path::new("version"));
    assert_eq!(fs::read(root.join("current"))?, b"second");
    assert_eq!(fs::read(root.join("cache/new"))?, b"fresh");
    for name in ["removed", "cache/old", "missing"] {
        assert_eq!(
            fs::metadata(root.join(name)).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
    let data = root.join("data");
    let stat = fs::metadata(&data)?;
    assert_eq!(stat.ino(), fs::metadata(root.join("alias"))?.ino());
    assert_eq!(stat.nlink(), 2);
    assert_eq!(fs::read(&data)?, vec![42; 8193]);
    assert_eq!(
        fs::write(&data, b"bad").unwrap_err().kind(),
        io::ErrorKind::ReadOnlyFilesystem
    );
    assert!(fs::remove_file(&data).is_err());
    assert!(fs::write(root.join("created"), b"bad").is_err());
    assert_eq!(fs::read(&data)?, vec![42; 8193]);
    println!("rngk-stage-ok");
    Ok(())
}

fn exercise(root: &Path, count: usize, write: bool) -> io::Result<()> {
    let now = std::time::Instant::now();
    let build = root.join("build");
    if write {
        assert!(!Path::new("/.pvisor-wal/upper").exists());
        assert_eq!(fs::read(root.join("version"))?, b"second");
        fs::write(root.join("version"), b"modified")?;
        fs::remove_file(root.join("cache/new"))?;
        fs::create_dir(&build)?;
        fs::File::open(&build)?.set_modified(std::time::UNIX_EPOCH)?;
        std::thread::scope(|scope| -> io::Result<()> {
            let mut writers = Vec::new();
            for worker in 0..4 {
                let build = &build;
                writers.push(scope.spawn(move || -> io::Result<()> {
                    for i in (worker..count).step_by(4) {
                        let tmp = build.join(format!("tmp-{i}"));
                        fs::write(&tmp, vec![(i % 251) as u8; 4096])?;
                        let dest = build.join(i.to_string());
                        fs::rename(tmp, &dest)?;
                        if i % 8 == 0 {
                            fs::remove_file(dest)?;
                        } else if i % 256 == 1 {
                            fs::File::open(dest)?.sync_all()?;
                        }
                    }
                    Ok(())
                }));
            }
            for writer in writers {
                writer.join().unwrap()?;
            }
            Ok(())
        })?;
        fs::hard_link(build.join("1"), build.join("linked"))?;
        std::os::unix::fs::symlink("1", build.join("symbolic"))?;
        fs::File::open(build.join("1"))?.sync_all()?;
    }
    assert!(fs::metadata(&build)?.mtime() > 0);
    assert_eq!(fs::read(root.join("current"))?, b"modified");
    assert!(!root.join("cache/new").try_exists()?);
    assert_eq!(fs::read(root.join("data"))?, vec![42; 8193]);
    assert_eq!(
        fs::metadata(build.join("1"))?.ino(),
        fs::metadata(build.join("linked"))?.ino()
    );
    assert_eq!(fs::read(build.join("symbolic"))?, vec![1; 4096]);
    let mut names = fs::read_dir(&build)?.collect::<io::Result<Vec<_>>>()?;
    names.sort_by_key(|e| e.file_name());
    assert_eq!(names.len(), count - count.div_ceil(8) + 2);
    for i in 0..count {
        let name = build.join(i.to_string());
        if i % 8 == 0 {
            assert!(!name.try_exists()?);
        } else {
            assert_eq!(fs::read(&name)?, vec![(i % 251) as u8; 4096]);
        }
    }
    println!(
        "rngk-stage-ok files={count} guest_us={}",
        now.elapsed().as_micros()
    );
    Ok(())
}
