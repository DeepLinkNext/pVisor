//! B-FS-ENG: ordinary VFS create, offset writes and resize with a host WAL consumer.

use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    time::Instant,
};

const FILES: usize = 24;
const BYTES: usize = 24 * 1024;

fn wait() -> io::Result<()> {
    io::stdout().flush()?;
    let mut ack = [0];
    io::stdin().read_exact(&mut ack)?;
    assert_eq!(&ack, b"!");
    Ok(())
}

fn main() -> io::Result<()> {
    let arm = std::env::args().nth(1).unwrap();
    let wal = arm == "vfs-wal";
    println!("WAL_CONTENT_READY");
    wait()?;
    let start = Instant::now();
    for i in 0..FILES {
        let source = format!("/stage/source/file-{i:02}");
        let target = format!("/stage/target/file-{i:02}");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o640)
            .open(&source)?;
        if i == 0 {
            assert_eq!(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&source)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::AlreadyExists
            );
        }
        file.write_all(&vec![i as u8; BYTES])?;
        file.write_all_at(b"patched!", 12)?;
        file.set_len((BYTES - 8) as u64)?;
        OpenOptions::new()
            .append(true)
            .open(&source)?
            .write_all(b"appended")?;
        fs::rename(&source, &target)?;
        if i % 2 == 0 {
            fs::remove_file(&target)?;
            assert_eq!(file.metadata()?.nlink(), 0);
            file.write_all_at(b"held", 0)?;
            let mut data = [0; 4];
            file.read_exact_at(&mut data, 0)?;
            assert_eq!(&data, b"held");
        }
    }
    let elapsed = start.elapsed().as_nanos();
    assert_eq!(fs::read_dir("/stage/source")?.count(), 0);
    assert_eq!(fs::read_dir("/stage/target")?.count(), FILES / 2);
    for i in (1..FILES).step_by(2) {
        let target = format!("/stage/target/file-{i:02}");
        let mut expected = vec![i as u8; BYTES];
        expected[12..20].copy_from_slice(b"patched!");
        expected[BYTES - 8..].copy_from_slice(b"appended");
        assert_eq!(fs::read(&target)?, expected);
        assert_eq!(fs::metadata(&target)?.mode() & 0o777, 0o640);
    }
    if wal {
        let file = OpenOptions::new()
            .write(true)
            .open("/stage/target/file-01")?;
        assert_eq!(file.sync_all().unwrap_err().raw_os_error(), Some(95));
        assert_eq!(
            file.set_len(1024 * 1024).unwrap_err().raw_os_error(),
            Some(27)
        );
        assert_eq!(file.metadata()?.len(), BYTES as u64);
    }
    println!("WAL_CONTENT_DONE {elapsed}");
    wait()
}
