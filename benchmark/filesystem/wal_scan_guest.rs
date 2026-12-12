//! First repository scan, shared by the native and VM arms of B-FS-ENG.
use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Read, Write},
    path::Path,
    process::Command,
    time::{Duration, Instant, SystemTime},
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
    if operation == "zlib-build" {
        incremental_zlib_build()?;
        return Ok(());
    }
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

fn incremental_zlib_build() -> io::Result<()> {
    let baseline_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    for entry in fs::read_dir(".")? {
        let path = entry?.path();
        let extension = path.extension().and_then(|value| value.to_str());
        if matches!(extension, Some("c" | "h"))
            || path.file_name().is_some_and(|name| name == "Makefile.in")
        {
            fs::File::open(path)?.set_times(fs::FileTimes::new().set_modified(baseline_time))?;
        }
    }
    for entry in fs::read_dir(".")? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "o") {
            fs::remove_file(path)?;
        }
    }
    match fs::remove_file("libz.a") {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let make = || {
        Command::new("/usr/bin/make")
            .args([
                "-f",
                "Makefile.in",
                "CC=gcc",
                "CFLAGS=-O2 -DHAVE_UNISTD_H",
                "ARFLAGS=rcD",
                "libz.a",
            ])
            .output()
    };
    let priming = make()?;
    if !priming.status.success() {
        return Err(io::Error::other(format!(
            "zlib priming build failed: {}",
            String::from_utf8_lossy(&priming.stderr)
        )));
    }
    eprintln!(
        "ZLIB_PRIMING_STDOUT:\n{}",
        String::from_utf8_lossy(&priming.stdout)
    );
    eprintln!(
        "ZLIB_PRIMING_STDERR:\n{}",
        String::from_utf8_lossy(&priming.stderr)
    );
    let mut source = fs::OpenOptions::new().append(true).open("adler32.c")?;
    source.write_all(b"\n/* WAL incremental-build fixture */\n")?;
    source.set_times(
        fs::FileTimes::new()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(4_102_444_800)),
    )?;
    let start = Instant::now();
    let rebuilt = make()?;
    let elapsed = start.elapsed().as_nanos();
    if !rebuilt.status.success() {
        return Err(io::Error::other(format!(
            "zlib incremental build failed: {}",
            String::from_utf8_lossy(&rebuilt.stderr)
        )));
    }
    let stdout = String::from_utf8_lossy(&rebuilt.stdout);
    eprintln!("ZLIB_INCREMENTAL_STDOUT:\n{stdout}");
    eprintln!(
        "ZLIB_INCREMENTAL_STDERR:\n{}",
        String::from_utf8_lossy(&rebuilt.stderr)
    );
    let compiled_sources = stdout
        .lines()
        .filter(|line| line.contains(" -c ") && line.ends_with(".c"))
        .count();
    if compiled_sources != 1 || !stdout.lines().any(|line| line.contains("adler32.c")) {
        return Err(io::Error::other(format!(
            "expected one incremental adler32.c compile, got {compiled_sources}: {stdout}"
        )));
    }
    let object_bytes = fs::metadata("adler32.o")?.len();
    let archive_bytes = fs::metadata("libz.a")?.len();
    if object_bytes == 0 || archive_bytes == 0 {
        return Err(io::Error::other(
            "zlib incremental build produced empty artifacts",
        ));
    }
    println!("ZLIB_BUILD {elapsed} {object_bytes} {archive_bytes}");
    Ok(())
}
