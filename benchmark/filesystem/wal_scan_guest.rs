//! First repository scan, shared by the native and VM arms of B-FS-ENG.
use std::{env, fs, io, path::Path, time::Instant};

fn scan(dir: &Path, files: &mut u64, bytes: &mut u64) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            scan(&entry.path(), files, bytes)?;
        } else if kind.is_file() {
            let data = fs::read(entry.path())?;
            *files += 1;
            *bytes += data.len() as u64;
            std::hint::black_box(data);
        } else {
            return Err(io::Error::other("unexpected fixture entry"));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let dir = match args.as_slice() {
        [mode, dir] if mode == "native" => dir.as_str(),
        [mode, _] if mode == "vfs-wal" || mode == "vfs-control" => "/stage",
        _ => return Err(io::Error::other("expected scan arm and fixture")),
    };
    env::set_current_dir(dir)?;
    let (mut files, mut bytes) = (0, 0);
    let start = Instant::now();
    scan(Path::new("."), &mut files, &mut bytes)?;
    println!("SCAN {files} {bytes} {}", start.elapsed().as_nanos());
    Ok(())
}
