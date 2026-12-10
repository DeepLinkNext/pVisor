//! First repository scan, shared by the native and VM arms of B-FS-ENG.
use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Read},
    path::Path,
    time::Instant,
};

fn scan(dir: &Path, visit: &mut impl FnMut(&Path) -> io::Result<()>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            scan(&path, visit)?;
        } else if kind.is_file() {
            visit(&path)?;
        } else {
            return Err(io::Error::other("unexpected fixture entry"));
        }
    }
    Ok(())
}

#[cfg(scan_libc_profile)]
unsafe extern "C" {
    fn scan_profile_begin();
    fn scan_profile_end();
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [arm, operation] = args.as_slice() else {
        return Err(io::Error::other("expected scan arm and operation"));
    };
    let dir = match arm.as_str() {
        "native" => ".",
        "vfs-control" => "/stage",
        "rootfs-wal"
        | "rootfs-wal-zstd"
        | "rootfs-control"
        | "rootfs-wal-legacy"
        | "rootfs-wal-unbatched"
        | "rootfs-wal-dir-legacy" => {
            let cmdline = fs::read_to_string("/proc/cmdline")?;
            let wal = cmdline
                .split_ascii_whitespace()
                .any(|word| word == "PVISOR_ROOT_WAL=1");
            let mapped = cmdline
                .split_ascii_whitespace()
                .any(|word| word.starts_with("pvisor_image_index="));
            assert_eq!(
                wal,
                arm != "rootfs-control",
                "unexpected root stage: {cmdline}"
            );
            assert_eq!(
                mapped,
                matches!(arm.as_str(), "rootfs-wal" | "rootfs-wal-zstd"),
                "unexpected image lower: {cmdline}"
            );
            "/repo"
        }
        _ => return Err(io::Error::other("unknown scan arm")),
    };
    env::set_current_dir(dir)?;
    if operation == "verify" {
        let mut manifest = Vec::new();
        let mut verified = 0usize;
        scan(Path::new("."), &mut |path| {
            let data = fs::read(path).map_err(|error| {
                io::Error::new(error.kind(), format!("read {}: {error}", path.display()))
            })?;
            let mut hash = DefaultHasher::new();
            data.hash(&mut hash);
            manifest.push((path.to_owned(), hash.finish()));
            verified += 1;
            if verified.is_multiple_of(128) {
                eprintln!("verified {verified}: {}", path.display());
            }
            Ok(())
        })?;
        manifest.sort_unstable();
        let mut hash = DefaultHasher::new();
        manifest.hash(&mut hash);
        println!("VERIFIED {} {:016x}", manifest.len(), hash.finish());
        return Ok(());
    }
    if operation == "idle" {
        println!("IDLE");
        return Ok(());
    }
    if operation == "walk" {
        let mut files = 0;
        scan(Path::new("."), &mut |_| {
            files += 1;
            Ok(())
        })?;
        println!("WALK {files}");
        return Ok(());
    }
    if operation == "single" {
        let mut candidate = None;
        scan(Path::new("."), &mut |path| {
            if candidate.is_none() && (1..=4096).contains(&fs::metadata(path)?.len()) {
                candidate = Some(path.to_path_buf());
            }
            Ok(())
        })?;
        let data = fs::read(candidate.expect("fixture has single-page regular files"))?;
        println!("SINGLE {}", data.len());
        return Ok(());
    }
    let passes = match operation.as_str() {
        "scan" => 1,
        "scan-twice" => 2,
        _ => return Err(io::Error::other("unexpected scan operation")),
    };
    for _ in 0..passes {
        timed_scan()?;
    }
    Ok(())
}

fn timed_scan() -> io::Result<()> {
    #[cfg(scan_libc_profile)]
    unsafe {
        scan_profile_begin()
    };
    let (mut files, mut bytes) = (0u64, 0u64);
    let mut buffer = [0; 64 * 1024];
    let start = Instant::now();
    scan(Path::new("."), &mut |path| {
        let mut file = fs::File::open(path).map_err(|error| {
            io::Error::new(error.kind(), format!("open {}: {error}", path.display()))
        })?;
        file.metadata()?;
        loop {
            let count = file.read(&mut buffer).map_err(|error| {
                io::Error::new(error.kind(), format!("read {}: {error}", path.display()))
            })?;
            if count == 0 {
                break;
            }
            bytes += count as u64;
            std::hint::black_box(&buffer[..count]);
        }
        files += 1;
        Ok(())
    })?;
    let elapsed = start.elapsed().as_nanos();
    #[cfg(scan_libc_profile)]
    unsafe {
        scan_profile_end()
    };
    println!("SCAN {files} {bytes} {elapsed}");
    Ok(())
}
