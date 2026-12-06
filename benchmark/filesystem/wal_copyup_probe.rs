//! B-FS-ENG: changes to frozen regular-file objects with existing descriptors.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{FileExt, MetadataExt},
    time::Instant,
};

const FILES: usize = 16;
const SIZE: usize = 24 * 1024;
const PATCH: usize = 2 * 1024;
const OFFSETS: [usize; 3] = [0, 8 * 1024, 16 * 1024];

fn wait() -> io::Result<()> {
    io::stdout().flush()?;
    let mut ack = [0];
    io::stdin().read_exact(&mut ack)?;
    assert_eq!(&ack, b"!");
    Ok(())
}

fn main() -> io::Result<()> {
    let mutations_only = std::env::args().nth(2).as_deref() == Some("mutations-only");
    println!("WAL_COPYUP_READY");
    wait()?;
    let start = Instant::now();
    let mut readers = Vec::new();
    for index in 0..FILES {
        let source = format!("/stage/source/file-{index:02}");
        let target = format!("/stage/target/file-{index:02}");
        let reader = File::open(&source)?;
        let source_file = OpenOptions::new().write(true).open(&source)?;
        let old_target = OpenOptions::new().read(true).write(true).open(&target)?;
        for (i, offset) in OFFSETS.into_iter().enumerate() {
            source_file.write_all_at(&vec![160 + i as u8; PATCH], offset as u64)?;
        }
        fs::rename(&source, &target)?;
        old_target.write_all_at(b"retired!", 0)?;
        if index % 2 == 0 {
            fs::remove_file(&target)?;
            source_file.write_all_at(b"unlinked", 0)?;
        }
        readers.push((reader, old_target));
    }
    let path = "/stage/source/truncate";
    let mut original = File::open(path)?;
    let mut replaced = OpenOptions::new().write(true).truncate(true).open(path)?;
    replaced.write_all(b"new-data")?;
    let elapsed = start.elapsed().as_nanos();
    if mutations_only {
        println!("WAL_COPYUP_DONE {elapsed}");
        return wait();
    }
    assert_eq!(original.seek(SeekFrom::End(0))?, 8);
    assert_eq!(original.metadata()?.len(), 8);
    assert_eq!(fs::read(path)?, b"new-data");
    for (index, (reader, old_target)) in readers.into_iter().enumerate() {
        let mut expected = vec![index as u8; SIZE];
        for (i, offset) in OFFSETS.into_iter().enumerate() {
            expected[offset..offset + PATCH].fill(160 + i as u8);
        }
        let name = format!("/stage/target/file-{index:02}");
        if index % 2 == 0 {
            expected[..8].copy_from_slice(b"unlinked");
            assert!(!std::path::Path::new(&name).try_exists()?);
            assert_eq!(reader.metadata()?.nlink(), 0);
        } else {
            assert_eq!(fs::read(&name)?, expected);
        }
        let mut got = vec![0; SIZE];
        reader.read_exact_at(&mut got, 0)?;
        assert_eq!(got, expected);
        old_target.read_exact_at(&mut got, 0)?;
        assert_eq!(&got[..8], b"retired!");
        assert!(got[8..].iter().all(|&b| b == 100 + index as u8));
        assert_eq!(old_target.metadata()?.nlink(), 0);
    }
    println!("WAL_COPYUP_DONE {elapsed}");
    wait()
}
