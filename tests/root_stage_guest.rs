use std::{
    ffi::c_void,
    fs,
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirEntryExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
    thread,
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn futimens(fd: i32, times: *const [i64; 2]) -> i32;
    fn syncfs(fd: i32) -> i32;
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64)
    -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    fn write(fd: i32, data: *const c_void, len: usize) -> isize;
}

const FAULT_PREFIX: usize = 20 * 1024;
const SYNC_FLAGS: [i32; 2] = [0o4010000, 0o10000]; // Linux O_SYNC, O_DSYNC

mod root_wal_chaos_guest;

fn assert_fault_bytes(path: &str, prefix_len: usize) -> io::Result<()> {
    let bytes = fs::read(path)?;
    assert_eq!(bytes.len(), prefix_len + 1);
    assert!(bytes[..prefix_len].iter().all(|&byte| byte == 0x53));
    assert_eq!(bytes[prefix_len], b'!');
    Ok(())
}

fn write_across_fault(path: &str, prefix_len: usize) -> io::Result<()> {
    const PAGE: usize = 4096;
    const PROT_NONE: i32 = 0;
    const PROT_READ_WRITE: i32 = 3;
    const MAP_PRIVATE_ANONYMOUS: i32 = 0x22;
    const EFAULT: i32 = 14;
    let mut file = fs::File::create(path)?;
    let len = prefix_len + PAGE;
    // SAFETY: Request a new private anonymous mapping owned by this probe.
    let addr = unsafe {
        mmap(
            std::ptr::null_mut(),
            len,
            PROT_READ_WRITE,
            MAP_PRIVATE_ANONYMOUS,
            -1,
            0,
        )
    }
    .cast::<u8>();
    assert!(
        !addr.is_null() && addr as usize != usize::MAX,
        "mmap failed"
    );
    // SAFETY: Initialize the mapped prefix before protecting the last page.
    let guard = unsafe {
        addr.write_bytes(0x53, prefix_len);
        addr.add(prefix_len)
    };
    // SAFETY: The guard is a page-aligned subrange of our mapping.
    assert_eq!(unsafe { mprotect(guard.cast(), PAGE, PROT_NONE) }, 0);
    let fd = file.as_raw_fd();
    // SAFETY: Raw write lets the guest kernel handle the fault without a Rust slice
    // over the guard page. The file descriptor and mapping stay live until return.
    let (prefix, rejected, error) = unsafe {
        let prefix = write(fd, addr.cast(), len);
        let rejected = write(fd, guard.cast(), 1);
        (prefix, rejected, io::Error::last_os_error())
    };
    // SAFETY: Release exactly the range returned by mmap.
    assert_eq!(unsafe { munmap(addr.cast(), len) }, 0);
    assert_eq!(prefix, prefix_len as isize);
    assert_eq!(rejected, -1);
    assert_eq!(error.raw_os_error(), Some(EFAULT));
    file.write_all(b"!")?;
    assert_fault_bytes(path, prefix_len)
}

fn check_batched_append() -> io::Result<()> {
    const PATH: &str = "/batched-append";
    const LEN: usize = 1024 * 1024 + 1;
    fs::File::create_new(PATH)?;
    let writers = [0x31, 0x52].map(|value| {
        thread::spawn(move || -> io::Result<()> {
            let mut file = fs::OpenOptions::new().append(true).open(PATH)?;
            assert_eq!(file.write(&vec![value; LEN])?, LEN);
            Ok(())
        })
    });
    for writer in writers {
        writer.join().unwrap()?;
    }
    let bytes = fs::read(PATH)?;
    assert_eq!(bytes.len(), 2 * LEN);
    let (first, second) = bytes.split_at(LEN);
    assert!(matches!((first[0], second[0]), (0x31, 0x52) | (0x52, 0x31)));
    assert!(first.iter().all(|&b| b == first[0]));
    assert!(second.iter().all(|&b| b == second[0]));
    fs::remove_file(PATH)
}

fn commit(root: &fs::File) -> io::Result<()> {
    if unsafe { syncfs(root.as_raw_fd()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn detached_file(root: &fs::File, blocks: usize) -> io::Result<()> {
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open("/orphan")?;
    file.write_all_at(b"old", 0)?;
    fs::hard_link("/orphan", "/orphan-alias")?;
    fs::remove_file("/orphan")?;
    assert_eq!(fs::read("/orphan-alias")?, b"old");
    fs::write("/replacement", b"new")?;
    fs::rename("/replacement", "/orphan-alias")?;
    commit(root)?;

    file.set_permissions(fs::Permissions::from_mode(0o640))?;
    assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o640);
    assert_eq!(fs::read("/orphan-alias")?, b"new");
    file.set_len(4096)?;
    assert_eq!(file.metadata()?.len(), 4096);
    file.write_all_at(b"tail", 4092)?;
    let mut bytes = [0; 4];
    file.read_exact_at(&mut bytes, 4092)?;
    assert_eq!(&bytes, b"tail");
    // SAFETY: The private read-only mapping covers one full page of this file.
    let page = unsafe { mmap(std::ptr::null_mut(), 4096, 1, 2, file.as_raw_fd(), 0) };
    assert_ne!(page as isize, -1);
    drop(file);
    fs::remove_file("/orphan-alias")?;
    commit(root)?;
    let mut pressure = fs::File::create_new("/detached-pressure")?;
    let block = [0xa6; 64 * 1024];
    for _ in 0..blocks {
        pressure.write_all(&block)?;
    }
    drop(pressure);
    fs::remove_file("/detached-pressure")?;
    commit(root)?;
    // SAFETY: The mapping remains live through both reads and is then unmapped once.
    unsafe {
        let data = std::slice::from_raw_parts(page.cast::<u8>(), 4096);
        assert_eq!(&data[..3], b"old");
        assert_eq!(&data[4092..], b"tail");
        assert_eq!(munmap(page, 4096), 0);
    }
    Ok(())
}

fn detached_directory(root: &fs::File) -> io::Result<()> {
    let path = "/detached-dir";
    fs::create_dir(path)?;
    let dir = fs::File::open(path)?;
    fs::remove_dir(path)?;
    fs::create_dir(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    dir.set_permissions(fs::Permissions::from_mode(0o710))?;
    commit(root)?;
    assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o710);
    assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o755);
    fs::remove_dir(path)
}

fn assert_children(dir: &str, expected: &[&str]) -> io::Result<()> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    assert_eq!(names, expected, "{dir}");
    Ok(())
}

fn wait_for(path: &str) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !Path::new(path).try_exists()? {
        assert!(Instant::now() < deadline, "timed out waiting for {path}");
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn wal_pipeline(action: &str) -> io::Result<()> {
    eprintln!("WAL_PIPELINE_START {action}");
    fs::rename("/rename-source", "/wal-barrier")?;
    if action == "kill" || action == "late" {
        let start = Instant::now();
        if action == "kill" {
            use std::os::unix::process::ExitStatusExt;
            let mut child = std::process::Command::new("/probe")
                .arg("wal-sync-child")
                .spawn()?;
            wait_for("/readonly/go")?;
            child.kill()?;
            assert_eq!(child.wait()?.signal(), Some(9));
        } else {
            let error = fs::File::open("/wal-barrier")?.sync_all().unwrap_err();
            assert_eq!(error.raw_os_error(), Some(110));
            assert!(start.elapsed() >= Duration::from_secs(29));
        }
        fs::write("/later", b"next")?;
        println!("WAL_RESUME");
        io::stdout().flush()?;
        let later = fs::File::open("/later")?;
        if action == "kill" {
            // A failed reply still belongs to the abandoned barrier.
            assert_eq!(later.sync_all().unwrap_err().raw_os_error(), Some(5));
        }
        later.sync_all()?;
        println!("WAL_PIPELINE_OK");
        return Ok(());
    }
    if action == "tail" {
        let mut file = fs::File::create_new("/tail")?;
        for _ in 0..32 {
            file.write_all(&[1; 65536])?;
        }
        file.sync_all()?;
        println!("WAL_TAIL_READY");
        io::stdout().flush()?;
        wait_for("/readonly/go")?;
        file.write_all(b"last")?;
        assert_eq!(file.sync_all().unwrap_err().raw_os_error(), Some(5));
        println!("WAL_TAIL_FAILED");
        io::stdout().flush()?;
        wait_for("/readonly/retry")?;
        file.sync_all()?;
        println!("WAL_PIPELINE_OK");
        return Ok(());
    }
    if action == "budget" {
        return wal_budget();
    }
    let first = thread::spawn(|| {
        let file = fs::File::open("/wal-barrier")?;
        eprintln!("WAL_SYNC_START");
        let result = file.sync_all();
        eprintln!("WAL_SYNC_DONE {result:?}");
        result
    });
    wait_for("/readonly/go")?;
    if action == "transfer" {
        let mut file = fs::File::create_new("/backpressure")?;
        let mut accepted = 0;
        loop {
            match file.write(&[0x5a; 65536]) {
                Ok(n) => {
                    assert_eq!(n, 65536);
                    accepted += n;
                    // The mapped prefix plus the bounded transient queue.
                    assert!(accepted <= 3 << 20);
                }
                Err(e) => {
                    assert_eq!(e.raw_os_error(), Some(5));
                    break;
                }
            }
        }
        assert!(accepted >= 2 << 20);
        assert!(
            !first.is_finished(),
            "suffix failure completed the earlier sync"
        );
        println!("WAL_BACKPRESSURE {accepted}");
        io::stdout().flush()?;
        first.join().unwrap()?;
        file.sync_all()?;
        println!("WAL_PIPELINE_OK");
        return Ok(());
    }
    let start = Instant::now();
    // Each writer alone exceeds the transient queue. Each append has one
    // distinctive record, so the host can check for holes and interleaving.
    fs::File::create_new("/append")?;
    let mut workers = Vec::new();
    for id in 0..2u8 {
        workers.push(thread::spawn(move || -> io::Result<()> {
            let mut private = fs::File::create_new(format!("/private-{id}"))?;
            let mut shared = fs::OpenOptions::new().append(true).open("/append")?;
            for seq in 0..48u8 {
                private.write_all(&[id + 1; 65536])?;
                let record = [id * 48 + seq; 4096];
                assert_eq!(shared.write(&record)?, record.len());
            }
            Ok(())
        }));
    }
    for worker in workers {
        worker.join().unwrap()?;
    }
    assert!(
        !first.is_finished(),
        "sync returned before the host barrier"
    );
    println!("WAL_STAGED {}", start.elapsed().as_micros());
    io::stdout().flush()?;
    let second = fs::File::open("/append")?.sync_all();
    let result = first.join().unwrap();
    if action == "fail" {
        assert_eq!(result.unwrap_err().raw_os_error(), Some(5));
    } else {
        result?;
    }
    second?;
    println!("WAL_PIPELINE_OK");
    Ok(())
}

fn kill_budget_waiter(file: fs::File) -> io::Result<()> {
    use std::{io::Read, os::unix::process::ExitStatusExt, process::Stdio};

    let mut child = std::process::Command::new("/probe")
        .arg("wal-budget-child")
        .stdin(file)
        .stdout(Stdio::piped())
        .spawn()?;
    let mut ready = [0];
    child.stdout.take().unwrap().read_exact(&mut ready)?;
    assert_eq!(ready, [1]);
    let stat = format!("/proc/{}/stat", child.id());
    let start = Instant::now();
    while !fs::read_to_string(&stat)?.contains(") D ") {
        assert!(start.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(5));
    }
    child.kill()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            assert_eq!(status.signal(), Some(9));
            return Ok(());
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "blocked WAL writer survived SIGKILL"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn wal_budget() -> io::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static WRITES: AtomicUsize = AtomicUsize::new(0);

    let reader = fs::File::open("/wal-barrier")?;
    let other = fs::File::create_new("/budget-waiter")?;
    let first = thread::spawn(|| fs::File::open("/wal-barrier")?.sync_all());
    wait_for("/readonly/go")?;
    let writer = thread::spawn(|| -> io::Result<()> {
        let file = fs::File::create_new("/budget")?;
        // Reuse one extent. Framing pushes the stream past 256 MiB.
        for i in 1..=4096 {
            file.write_all_at(&[0x5a; 65536], 0)?;
            WRITES.store(i, Ordering::Release);
        }
        file.sync_all()
    });
    loop {
        let n = WRITES.load(Ordering::Acquire);
        thread::sleep(Duration::from_millis(300));
        if n >= 4000 && n == WRITES.load(Ordering::Acquire) {
            assert!(n < 4096 && !writer.is_finished());
            break;
        }
    }
    assert_eq!(reader.metadata()?.len(), 6);
    assert!(!first.is_finished());
    kill_budget_waiter(other)?;
    assert_eq!(fs::metadata("/budget-waiter")?.len(), 0);
    assert!(!writer.is_finished());
    println!("WAL_STAGED budget");
    io::stdout().flush()?;
    first.join().unwrap()?;
    writer.join().unwrap()?;
    println!("WAL_PIPELINE_OK");
    Ok(())
}

fn async_writeback() -> io::Result<()> {
    let root = fs::File::open("/")?;
    fs::write("/prior", b"published")?;
    commit(&root)?;
    wait_for("/work/unavailable")?;
    for flag in SYNC_FLAGS {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(flag)
            .open(format!("/sync-{flag}"))?;
        assert_eq!(file.write(b"sync").unwrap_err().raw_os_error(), Some(2));
    }
    let mut queued = fs::File::create_new("/queued")?;
    queued.write_all(b"queued")?;
    assert_eq!(queued.sync_all().unwrap_err().raw_os_error(), Some(2));
    assert_eq!(commit(&root).unwrap_err().raw_os_error(), Some(2));
    assert_eq!(fs::read("/queued")?, b"queued");
    fs::write("/work/returned", b"")?;
    wait_for("/work/exit")?;
    fs::write("/final", b"without explicit syncfs")
}

fn check_wal_tail() -> io::Result<()> {
    const PAGE: usize = 4096;
    let path = "/wal-tail";
    let mut file = fs::File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(path)?;
    for _ in 0..65 {
        file.write_all(&[0x53; 64])?;
    }
    let mut append = fs::OpenOptions::new().append(true).open(path)?;
    append.write_all(b"appended")?;
    assert_eq!(file.metadata()?.len(), 65 * 64 + 8);
    file.set_len((2 * PAGE) as u64)?;
    let mut expected = vec![0; 2 * PAGE];
    expected[..65 * 64].fill(0x53);
    expected[65 * 64..65 * 64 + 8].copy_from_slice(b"appended");
    assert!(fs::read(path)? == expected, "nonzero append tail");
    file.set_len(73)?;
    file.write_all_at(&[0x37; 16 * 1024], 97)?;
    file.write_all_at(b"!", (6 * PAGE + 7) as u64)?;
    file.set_len((7 * PAGE) as u64)?;
    expected.truncate(73);
    expected.resize(7 * PAGE, 0);
    expected[97..97 + 16 * 1024].fill(0x37);
    expected[6 * PAGE + 7] = b'!';
    assert!(
        fs::read(path)? == expected,
        "WAL tail or sparse hole mismatch"
    );
    fs::remove_file(path)
}

fn read_wal_cache(mib: usize) -> io::Result<()> {
    const BLOCK: usize = 4096;
    let blocks = mib * 1024 * 1024 / BLOCK;
    // Force a mixed run out of cache before its first read. The suffix must
    // stay zero even when the preceding payloads are read across frame gaps.
    let mut mixed = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open("/mixed")?;
    let mut expected = vec![0; 65536];
    for (i, chunk) in expected.chunks_exact_mut(1024).enumerate() {
        chunk.fill(i as u8);
        mixed.write_all(chunk)?;
    }
    expected[2045..6222].fill(0xa5);
    mixed.write_all_at(&expected[2045..6222], 2045)?;
    mixed.set_len(49153)?;
    mixed.set_len(65536)?;
    expected[49153..].fill(0);
    fs::remove_file("/mixed")?;
    mixed.write_all_at(b"private", 60000)?;
    expected[60000..60007].copy_from_slice(b"private");
    let mut file = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open("/wal-cache-probe")?;
    let mut buf = [0; BLOCK];
    for block in 0..blocks {
        buf.fill((block % 251) as u8);
        buf[..4].copy_from_slice(&(block as u32).to_le_bytes());
        file.write_all(&buf)?;
    }
    file.sync_all()?;
    if mib == 40 {
        let mut run = [0; 65536];
        for _ in 0..2 {
            for first in (0..blocks).step_by(run.len() / BLOCK) {
                file.read_exact_at(&mut run, (first * BLOCK) as u64)?;
                for (i, page) in run.chunks_exact(BLOCK).enumerate() {
                    let block = first + i;
                    assert_eq!(page[..4], (block as u32).to_le_bytes());
                    assert!(page[4..].iter().all(|&byte| byte == (block % 251) as u8));
                }
            }
        }
    } else {
        let strides: &[usize] = match mib {
            32 => &[1],
            36 => &[641],
            _ => &[1, 641],
        };
        for &stride in strides {
            for i in 0..blocks {
                let block = i * stride % blocks;
                file.read_exact_at(&mut buf, (block * BLOCK) as u64)?;
                assert_eq!(buf[..4], (block as u32).to_le_bytes());
                assert!(buf[4..].iter().all(|&byte| byte == (block % 251) as u8));
            }
        }
    }
    let mut observed = vec![0; expected.len()];
    mixed.read_exact_at(&mut observed, 0)?;
    assert!(observed == expected, "mixed WAL refault mismatch");
    if mib == 32 {
        // Start a second cold run and change a predicted page before consuming it.
        let first = 512;
        for i in first..first + 11 {
            file.read_exact_at(&mut buf, (i * BLOCK) as u64)?;
            assert_eq!(buf[..4], (i as u32).to_le_bytes());
        }
        let changed = first + 11;
        let offset = (changed * BLOCK) as u64;
        file.write_all_at(b"X", offset + 123)?;
        file.set_len(offset + 2 * BLOCK as u64 + 99)?;
        file.set_len(offset + 6 * BLOCK as u64)?;
        fs::remove_file("/wal-cache-probe")?;
        file.write_all_at(b"private", offset + 4 * BLOCK as u64)?;
        let mut pressure = fs::File::create_new("/evict")?;
        for _ in 0..288 {
            pressure.write_all(&[0; 65536])?;
        }
        for i in 0..6 {
            let mut page = [0; BLOCK];
            if i <= 2 {
                page.fill(((changed + i) % 251) as u8);
                page[..4].copy_from_slice(&((changed + i) as u32).to_le_bytes());
            }
            match i {
                0 => page[123] = b'X',
                2 => page[99..].fill(0),
                4 => page[..7].copy_from_slice(b"private"),
                _ => {}
            }
            file.read_exact_at(&mut buf, offset + (i * BLOCK) as u64)?;
            assert!(buf == page, "stale read-ahead page {i}");
        }
        assert_eq!(file.read_at(&mut buf, offset + 6 * BLOCK as u64)?, 0);
    }
    // The next host request emits a cumulative filesystem profile.
    thread::sleep(Duration::from_millis(300));
    commit(&fs::File::open("/")?)?;
    println!("WAL_CACHE_OK {mib}");
    Ok(())
}

fn wal_metadata() -> io::Result<()> {
    use std::time::UNIX_EPOCH;

    fs::create_dir("/dest")?;
    fs::write("/dest/moved", b"target")?;
    let max = if Path::new("/work/observe").try_exists()? {
        255
    } else {
        251
    };
    for size in 251..=max {
        let name = format!("/{}{}", "界".repeat(83), "x".repeat(size - 249));
        if size == 251 {
            fs::remove_file(&name)?;
        } else {
            for result in [fs::remove_file(&name), fs::rename(&name, "/dest/moved")] {
                assert_eq!(result.unwrap_err().raw_os_error(), Some(36));
            }
            assert_eq!(fs::read(&name)?, b"lower");
            assert_eq!(fs::read("/dest/moved")?, b"target");
        }
    }
    fs::rename("/rename-source", "/dest/moved")?;
    assert!(!Path::new("/rename-source").try_exists()?);
    let file = fs::File::open("/dest/moved")?;
    let time = UNIX_EPOCH + Duration::new(1700000001, 123456789);
    file.set_modified(time)?;
    file.set_times(fs::FileTimes::new().set_accessed(UNIX_EPOCH + Duration::from_secs(123)))?;
    const NOW: i64 = (1 << 30) - 1;
    const OMIT: i64 = NOW - 1;
    let times = [[0, NOW], [0, OMIT]];
    // SAFETY: two Linux x86_64 timespecs are live through the syscall.
    assert_eq!(unsafe { futimens(file.as_raw_fd(), times.as_ptr()) }, 0);
    assert!(file.metadata()?.atime() > 1700000001);
    assert_eq!(file.metadata()?.modified()?, time);
    file.sync_data()?;
    for flag in SYNC_FLAGS {
        let file = fs::OpenOptions::new()
            .write(true)
            .custom_flags(flag)
            .open("/sync-source")?;
        file.write_all_at(b"Upp", 0)?;
        assert!(file.metadata()?.mtime() > 1700000001);
    }
    fs::File::open("/dest")?.sync_all()
}

fn wal_identity(wal: bool) -> io::Result<()> {
    use std::os::unix::{fs::chown, process::CommandExt};
    if wal {
        fs::create_dir("/identity")?;
        fs::set_permissions("/identity", fs::Permissions::from_mode(0o777))?;
        fs::write("/identity/file", b"owned")?;
        fs::hard_link("/identity/file", "/identity/alias")?;
        let file = fs::File::open("/identity/file")?;
        for mode in [0o4755, 0o1755] {
            assert!(
                file.set_permissions(fs::Permissions::from_mode(mode))
                    .is_err()
            );
        }
        file.set_permissions(fs::Permissions::from_mode(0o640))?;
        chown("/identity/file", Some(4567), Some(5678))?;
        let status = std::process::Command::new("/probe")
            .arg("identity-child")
            .uid(1234)
            .gid(2345)
            .status()?;
        assert!(status.success());
        fs::rename("/identity/link", "/identity/renamed")?;
        file.sync_all()?;
    }
    let link = fs::symlink_metadata("/identity/renamed")?;
    assert_eq!((link.uid(), link.gid()), (1234, 2345));
    let alias = fs::metadata("/identity/alias")?;
    assert_eq!(alias.ino(), fs::metadata("/identity/file")?.ino());
    assert_eq!(
        (alias.uid(), alias.gid(), alias.mode() & 0o7777),
        (4567, 5678, 0o640)
    );
    println!("IDENTITY_OK");
    Ok(())
}

fn socket_pages() -> io::Result<()> {
    use std::{io::Read, os::fd::FromRawFd};
    unsafe extern "C" {
        fn socketpair(domain: i32, ty: i32, protocol: i32, fds: *mut i32) -> i32;
        fn recv(fd: i32, buf: *mut u8, len: usize, flags: i32) -> isize;
    }
    for ty in [1, 5] {
        // SOCK_STREAM and SOCK_SEQPACKET
        let mut fds = [-1; 2];
        // SAFETY: The AF_UNIX call writes two fresh descriptors on success.
        if unsafe { socketpair(1, ty, 0, fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Each returned descriptor is transferred to one File.
        let (mut a, mut b) =
            unsafe { (fs::File::from_raw_fd(fds[0]), fs::File::from_raw_fd(fds[1])) };
        let data: Vec<_> = (0..65533).map(|i| (i % 251) as u8).collect();
        for len in [65533, 8193, 4097] {
            assert_eq!(a.write(&data[..len])?, len);
            let mut copy = vec![0u8; len];
            // SAFETY: MSG_PEEK writes at most len bytes to this live buffer.
            assert_eq!(
                unsafe { recv(b.as_raw_fd(), copy.as_mut_ptr(), len, 2) },
                len as isize
            );
            assert_eq!(copy, data[..len]);
            copy.fill(0);
            b.read_exact(&mut copy)?;
            assert_eq!(copy, data[..len]);
        }
        b.write_all(b"ok")?;
        let mut reply = [0; 2];
        a.read_exact(&mut reply)?;
        assert_eq!(&reply, b"ok");
    }
    Ok(())
}

fn timer_queue() -> io::Result<()> {
    use std::{io::Read, os::fd::FromRawFd};
    unsafe extern "C" {
        fn timerfd_create(clock: i32, flags: i32) -> i32;
        fn timerfd_settime(fd: i32, flags: i32, new: *const [i64; 4], old: *mut [i64; 4]) -> i32;
        fn clock_gettime(clock: i32, time: *mut [i64; 2]) -> i32;
    }
    fn create() -> io::Result<fs::File> {
        // SAFETY: CLOCK_MONOTONIC and TFD_NONBLOCK require no user buffers.
        let fd = unsafe { timerfd_create(1, 0o4000) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The descriptor is newly owned.
        Ok(unsafe { fs::File::from_raw_fd(fd) })
    }
    fn set(fd: &fs::File, flags: i32, sec: i64, nsec: i64) {
        let spec = [0, 0, sec, nsec];
        // SAFETY: Linux x86_64 itimerspec consists of two pairs of i64.
        assert_eq!(
            unsafe { timerfd_settime(fd.as_raw_fd(), flags, &spec, std::ptr::null_mut()) },
            0
        );
    }
    let mut a = create()?;
    let mut b = create()?;
    let mut c = create()?;
    set(&a, 0, 30, 0);
    // Keep an earlier timer pending while replacing a distant deadline.
    for ns in 0..70000 {
        set(&b, 0, 60, ns);
    }
    let mut now = [0; 2];
    // SAFETY: The output array has space for one Linux x86_64 timespec.
    assert_eq!(unsafe { clock_gettime(1, &mut now) }, 0);
    let ns = now[1] + 100_000_000;
    for fd in [&a, &b, &c] {
        set(fd, 1, now[0] + ns / 1_000_000_000, ns % 1_000_000_000);
    }
    set(&c, 0, 0, 0);
    thread::sleep(Duration::from_millis(150));
    let mut buf = [0; 8];
    for fd in [&mut a, &mut b] {
        fd.read_exact(&mut buf)?;
        assert_eq!(u64::from_ne_bytes(buf), 1);
    }
    assert_eq!(
        c.read(&mut buf).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    Ok(())
}

fn mounted_cache() -> io::Result<()> {
    use std::os::unix::fs::FileExt;

    const MIB: usize = 1 << 20;
    const LEN: usize = 160 * MIB;
    let file = fs::File::options()
        .read(true)
        .write(true)
        .open("/work/stream")?;
    assert_eq!(file.metadata()?.len(), LEN as u64);
    // SAFETY: Both mappings cover valid ranges of the same open file.
    let shared = unsafe { mmap(std::ptr::null_mut(), LEN, 3, 1, file.as_raw_fd(), 0) }.cast::<u8>();
    assert_ne!(shared as isize, -1);
    let private =
        unsafe { mmap(std::ptr::null_mut(), 4096, 3, 2, file.as_raw_fd(), 0) }.cast::<u8>();
    assert_ne!(private as isize, -1);
    // SAFETY: This thread is the sole writer and both mappings are live.
    unsafe {
        private.write_volatile(0xc5);
        shared.add(4096).write_volatile(0x59);
    }
    // The entire file is larger than RAM. Keep both mappings live across
    // read and fault passes so eviction has to preserve COW and dirty data.
    let mut buf = vec![0; 65536];
    for offset in (0..LEN).step_by(buf.len()) {
        file.read_exact_at(&mut buf, offset as u64)?;
        if offset == 0 {
            assert_eq!(buf[4096], 0x59);
            buf[4096] = 0;
        }
        assert!(buf.iter().all(|&b| b == (offset / MIB) as u8));
    }
    // The clean file cache is now resident. Demand more anonymous pages
    // than are free, without another file read to trigger admission trim.
    let info = fs::read_to_string("/proc/meminfo")?;
    let free_kib: usize = info
        .lines()
        .find_map(|line| line.strip_prefix("MemFree:"))
        .unwrap()
        .split_ascii_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let demand = free_kib * 1024 + 4 * MIB;
    // SAFETY: Only touch the starts of pages in this new private mapping.
    let pressure = unsafe { mmap(std::ptr::null_mut(), demand, 3, 0x22, -1, 0) }.cast::<u8>();
    assert_ne!(pressure as isize, -1);
    for i in (0..demand).step_by(4096) {
        unsafe { pressure.add(i).write_volatile(0x37) };
    }
    for i in (0..demand).step_by(4096) {
        assert_eq!(unsafe { pressure.add(i).read_volatile() }, 0x37);
    }
    // SAFETY: Drop the entire live mapping after verification.
    assert_eq!(unsafe { munmap(pressure.cast(), demand) }, 0);
    for offset in (0..LEN).step_by(4096).rev() {
        let expected = if offset == 4096 {
            0x59
        } else {
            (offset / MIB) as u8
        };
        // SAFETY: Every offset is inside the shared mapping.
        assert_eq!(unsafe { shared.add(offset).read_volatile() }, expected);
    }
    // SAFETY: The private page remains live through the last read.
    assert_eq!(unsafe { private.read_volatile() }, 0xc5);
    file.sync_all()?;
    // SAFETY: Release each mapping exactly once at its original length.
    assert_eq!(unsafe { munmap(private.cast(), 4096) }, 0);
    assert_eq!(unsafe { munmap(shared.cast(), LEN) }, 0);
    println!("MOUNTED_CACHE_OK");
    Ok(())
}

fn memory_pressure(child: bool) -> io::Result<()> {
    use std::{os::unix::process::ExitStatusExt, process::Command};
    const MIB: usize = 1 << 20;
    const PAGE: usize = 4096;
    let mem = fs::read_to_string("/proc/meminfo")?;
    let kib: usize = mem
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .unwrap()
        .split_ascii_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!((120 * 1024..=136 * 1024).contains(&kib));
    if !child {
        // Reading sparse anonymous memory must not consume a frame per page.
        let sparse = 2 * kib * 1024;
        // SAFETY: The anonymous mapping stays live for the entire check.
        let addr = unsafe { mmap(std::ptr::null_mut(), sparse, 1, 0x22, -1, 0) };
        assert_ne!(addr as isize, -1);
        // SAFETY: Access one byte per page, writing only after mprotect.
        unsafe {
            let start = addr.cast::<u8>();
            for i in (0..sparse).step_by(PAGE) {
                assert_eq!(start.add(i).read_volatile(), 0);
            }
            assert_eq!(mprotect(addr, sparse, 3), 0);
            for i in (0..sparse).step_by(64 * PAGE) {
                start.add(i).write_volatile(0xac);
            }
            for i in (0..sparse).step_by(PAGE) {
                let expected = if i % (64 * PAGE) == 0 { 0xac } else { 0 };
                assert_eq!(start.add(i).read_volatile(), expected);
            }
            assert_eq!(munmap(addr, sparse), 0);
        }
    }
    let len = if child {
        kib * 1024 + 16 * MIB
    } else {
        8 * MIB
    };
    for _ in 0..3 {
        if !child {
            // The child exceeds the entire guest's RAM. Confirm that it
            // actually populated pages before it failed and that we recover.
            let output = Command::new("/probe").arg("pressure-child").output()?;
            assert_eq!(output.stdout, b"POPULATED\n");
            assert!(matches!(output.status.signal(), Some(9 | 11)));
        }
        // SAFETY: Create a fresh private anonymous mapping, then access
        // only its page starts until the matching munmap below.
        let addr = unsafe { mmap(std::ptr::null_mut(), len, 3, 0x22, -1, 0) };
        assert_ne!(addr as isize, -1);
        for offset in (0..len).step_by(PAGE) {
            if child && offset == 64 * MIB {
                println!("POPULATED");
                io::stdout().flush()?;
            }
            // SAFETY: Each offset belongs to the live private mapping.
            unsafe { addr.cast::<u8>().add(offset).write_volatile(0xa5) };
        }
        assert!(!child);
        for offset in (0..len).step_by(PAGE) {
            // SAFETY: The page was initialized above and remains mapped.
            assert_eq!(
                unsafe { addr.cast::<u8>().add(offset).read_volatile() },
                0xa5
            );
        }
        // SAFETY: Release exactly the range returned by mmap.
        assert_eq!(unsafe { munmap(addr, len) }, 0);
    }
    println!("MEMORY_PRESSURE_OK");
    Ok(())
}

fn pipe_pressure() -> io::Result<()> {
    use std::io::Read;

    const RLIMIT_NOFILE: i32 = 7;
    unsafe extern "C" {
        fn getrlimit(resource: i32, limits: *mut [u64; 2]) -> i32;
        fn setrlimit(resource: i32, limits: *const [u64; 2]) -> i32;
    }
    // Exercise memory exhaustion, not the lower default descriptor limit.
    let mut limits = [0; 2];
    // SAFETY: Linux musl's struct rlimit is two consecutive 64-bit limits.
    if unsafe { getrlimit(RLIMIT_NOFILE, &mut limits) } != 0 {
        return Err(io::Error::last_os_error());
    }
    limits[0] = limits[1];
    // SAFETY: Preserve the inherited hard limit of this disposable guest process.
    if unsafe { setrlimit(RLIMIT_NOFILE, &limits) } != 0 {
        return Err(io::Error::last_os_error());
    }

    // The runner caps RAM at 128 MiB. Every live pipe owns 64 KiB.
    let mut pipes = Vec::with_capacity(2048);
    loop {
        match io::pipe() {
            Ok(pair) => {
                pipes.push(pair);
                assert!(pipes.len() < 2048);
            }
            Err(err) => {
                assert_eq!(err.raw_os_error(), Some(12));
                break;
            }
        }
    }
    assert!(!pipes.is_empty());
    drop(pipes);
    let (mut reader, mut writer) = io::pipe()?;
    writer.write_all(b"ready")?;
    drop(writer);
    let mut bytes = [0; 5];
    reader.read_exact(&mut bytes)?;
    assert_eq!(&bytes, b"ready");
    assert_eq!(reader.read(&mut bytes)?, 0);
    println!("PIPE_PRESSURE_OK");
    Ok(())
}

fn memory_batches() -> io::Result<()> {
    use std::{io::Read, os::fd::FromRawFd};
    unsafe extern "C" {
        fn pipe2(fds: *mut i32, flags: i32) -> i32;
    }
    let mut fds = [-1; 2];
    // SAFETY: pipe2 initializes exactly two fresh descriptors on success.
    if unsafe { pipe2(fds.as_mut_ptr(), 0o4000) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Transfer each newly created descriptor to one File.
    let (mut rx, mut tx) =
        unsafe { (fs::File::from_raw_fd(fds[0]), fs::File::from_raw_fd(fds[1])) };
    let bytes: Vec<_> = (0..65536).map(|i| (i % 251) as u8).collect();
    tx.write_all(&bytes)?;
    let mut first = [0; 4095];
    rx.read_exact(&mut first)?;
    assert_eq!(first, bytes[..4095]);
    assert_eq!(
        tx.write(&[0x77; 4096]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    // Start just before the end and cross both a page boundary and the ring end.
    let mut more = vec![0; 65536 - 4095];
    rx.read_exact(&mut more)?;
    assert_eq!(more, bytes[4095..]);
    tx.write_all(&bytes[..65533])?;
    rx.read_exact(&mut more)?;
    tx.write_all(&[0x55; 8192])?;
    drop(tx);
    let mut rest = Vec::new();
    rx.read_to_end(&mut rest)?;
    assert_eq!(rest[..65533 - more.len()], bytes[more.len()..65533]);
    assert_eq!(rest[65533 - more.len()..], [0x55; 8192]);

    const LEN: usize = 8 * 1024 * 1024;
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open("/work/mapped")?;
    file.set_len(LEN as u64)?;
    // SAFETY: The mapping is shared, writable and spans the initialized file.
    let ptr = unsafe { mmap(std::ptr::null_mut(), LEN, 3, 1, file.as_raw_fd(), 0) };
    assert_ne!(ptr as isize, -1);
    // SAFETY: Only this thread accesses the mapping before unmap.
    unsafe { ptr.cast::<u8>().write_bytes(0x69, LEN) };
    file.sync_all()?;
    // SAFETY: Release exactly the mapping returned above.
    assert_eq!(unsafe { munmap(ptr, LEN) }, 0);
    assert!(fs::read("/work/mapped")? == vec![0x69; LEN]);
    file.set_len(4097)?;
    file.set_len(LEN as u64)?;
    file.sync_all()?;
    socket_pages()?;
    println!("SOCKET_PAGES_OK");
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    for _ in 0..2 {
        let mut client = std::net::TcpStream::connect(listener.local_addr()?)?;
        let (mut server, _) = listener.accept()?;
        client.write_all(&bytes)?;
        let mut received = vec![0; bytes.len()];
        server.read_exact(&mut received)?;
        assert_eq!(received, bytes);
        server.write_all(b"ok")?;
        let mut reply = [0; 2];
        client.read_exact(&mut reply)?;
        assert_eq!(&reply, b"ok");
    }
    println!("TCP_LOOPBACK_OK");
    timer_queue()?;
    println!("MEMORY_BATCHES_OK");
    Ok(())
}

fn interrupt_copy(child: bool) -> io::Result<()> {
    use std::{
        io::Read,
        os::unix::process::ExitStatusExt,
        process::{Command, Stdio},
        time::UNIX_EPOCH,
    };
    let path = "/copy-interrupt";
    if child {
        io::stdout().write_all(b"!")?;
        io::stdout().flush()?;
        return fs::File::open(path)?.set_modified(UNIX_EPOCH);
    }
    let before = fs::metadata(path)?.modified()?;
    assert_ne!(before, UNIX_EPOCH);
    let mut child = Command::new("/probe")
        .arg("copy-child")
        .stdout(Stdio::piped())
        .spawn()?;
    let mut ready = [0];
    child.stdout.take().unwrap().read_exact(&mut ready)?;
    assert_eq!(ready, [b'!']);
    thread::sleep(Duration::from_millis(10));
    child.kill()?;
    assert_eq!(child.wait()?.signal(), Some(9));
    assert_eq!(fs::metadata(path)?.modified()?, before);

    fs::File::open(path)?.set_modified(UNIX_EPOCH)?;
    assert_eq!(fs::metadata(path)?.modified()?, UNIX_EPOCH);
    let mut file = fs::File::open(path)?;
    let mut block = vec![0u8; 1 << 20];
    for n in 0..48 {
        file.read_exact(&mut block)?;
        assert!(block.iter().all(|b| *b == n));
    }
    assert_eq!(file.read(&mut block)?, 0);
    println!("INTERRUPT_COPY_OK");
    Ok(())
}

fn main() -> io::Result<()> {
    let cmdline = fs::read_to_string("/proc/cmdline")?;
    let args = cmdline
        .split_ascii_whitespace()
        .take_while(|word| *word != "--");
    let wal = args.clone().any(|word| word == "PVISOR_ROOT_WAL=1");
    match std::env::args().nth(1).as_deref() {
        Some("wal-budget-child") => {
            use std::os::fd::AsFd;
            // The parent passes a separate writable WAL file as stdin.
            let mut file = fs::File::from(io::stdin().as_fd().try_clone_to_owned()?);
            io::stdout().write_all(&[1])?;
            io::stdout().flush()?;
            // Match the blocked writer so residual credit cannot admit a shorter write.
            return file.write_all(&[1; 65536]);
        }
        Some("wal-sync-child") => return fs::File::open("/wal-barrier")?.sync_all(),
        Some("wal-pipeline") => {
            assert!(wal);
            return wal_pipeline(&std::env::args().nth(2).unwrap());
        }
        Some("wal-layout") => {
            assert_eq!(fs::read("/rename-source")?, b"source");
            // Cross the mapped prefix so the host also receives WAL_APPEND.
            let data = vec![0x5a; (1 << 20) + 4096];
            if wal {
                assert!(
                    args.clone()
                        .any(|word| word.starts_with("pvisor_image_index="))
                );
                let mut file = fs::File::create("/persist")?;
                file.write_all(&data)?;
                file.sync_all()?;
                println!("LAYOUT_COMMIT_OK");
            } else {
                assert!(fs::read("/persist")? == data);
                println!("LAYOUT_RESTART_OK");
            }
            return Ok(());
        }
        Some("pipe-pressure") => return pipe_pressure(),
        Some("wal-identity") => return wal_identity(wal),
        Some("identity-child") => {
            let file = fs::File::open("/identity")?;
            assert_eq!(
                file.set_modified(std::time::UNIX_EPOCH)
                    .unwrap_err()
                    .raw_os_error(),
                Some(1)
            );
            return std::os::unix::fs::symlink("file", "/identity/link");
        }
        Some(mode @ ("interrupt-copy" | "copy-child")) => {
            assert!(wal);
            return interrupt_copy(mode == "copy-child");
        }
        Some("mounted-cache") => {
            assert!(wal);
            return mounted_cache();
        }
        Some(mode @ ("memory-pressure" | "pressure-child")) => {
            assert!(wal);
            return memory_pressure(mode == "pressure-child");
        }
        Some("memory-batches") => {
            assert!(wal);
            return memory_batches();
        }
        Some("wal-quota") => {
            assert!(wal);
            return root_wal_chaos_guest::exhaust_budget();
        }
        Some("wal-chaos") => {
            let mut args = std::env::args().skip(2);
            return root_wal_chaos_guest::run(
                wal,
                args.next().unwrap().parse().unwrap(),
                args.next().unwrap().parse().unwrap(),
            );
        }
        Some("async-writeback") => {
            assert!(wal);
            return async_writeback();
        }
        Some("wal-cache-4m") => {
            assert!(wal);
            return read_wal_cache(4);
        }
        Some("wal-cache-16m") => {
            assert!(wal);
            return read_wal_cache(16);
        }
        Some("wal-cache-24m") => {
            assert!(wal);
            return read_wal_cache(24);
        }
        Some("wal-cache-32m") => {
            assert!(wal);
            return read_wal_cache(32);
        }
        Some("wal-cache-36m") => {
            assert!(wal);
            return read_wal_cache(36);
        }
        Some("wal-cache-40m") => {
            assert!(wal);
            return read_wal_cache(40);
        }
        _ => {}
    }
    let wide: Vec<_> = (0..300)
        .map(|number| format!("entry-{number:03}"))
        .collect();
    let names: Vec<_> = wide.iter().map(String::as_str).collect();
    assert_children("/wide", &names)?;
    assert_eq!(fs::read("/wide/entry-299")?, b"299");
    assert_eq!(fs::read("/work/source")?, b"original");
    if Path::new("/work/restart").try_exists()? {
        assert!(!wal);
        assert!(!Path::new("/rename-source").try_exists()?);
        assert_eq!(fs::metadata("/dest/moved")?.mtime_nsec(), 123456789);
        assert_eq!(fs::read("/dest/moved")?, b"source");
        assert_eq!(fs::read("/sync-source")?, b"Upper");
        let mut expected = fs::read("/copy-original")?;
        expected[65534..65538].copy_from_slice(b"edit");
        assert!(
            fs::read("/copy-target")? == expected,
            "copy-up differs after restart"
        );
        assert!(!Path::new("/deleted").try_exists()?);
        assert!(!Path::new("/recreated/last").try_exists()?);
        assert_children("/recreated", &["new"])?;
        assert_eq!(fs::read("/recreated/new")?, b"root only");
        assert!(!Path::new("/work/volume-only").try_exists()?);
        assert_eq!(fs::read("/batch-alias")?, b"third");
        assert!(!Path::new("/batch-data").try_exists()?);
        assert_eq!(fs::read("/large-write")?, vec![0x73; 1024 * 1024]);
        assert_fault_bytes("/fault-write", FAULT_PREFIX)?;
        println!("RESTART_OK");
        return Ok(());
    }
    assert!(wal, "fresh RNGK root stage did not enable WAL");
    wal_metadata()?;
    check_wal_tail()?;
    for entry in fs::read_dir("/wide")? {
        let entry = entry?;
        assert_eq!(entry.ino(), fs::symlink_metadata(entry.path())?.ino());
    }
    let shadow = "/wide/entry-120";
    fs::remove_file(shadow)?;
    let mut visible = names.clone();
    visible.remove(120);
    assert_children("/wide", &visible)?;
    fs::create_dir(shadow)?;
    assert_children("/wide", &names)?;
    let winner = fs::read_dir("/wide")?
        .find_map(|entry| match entry {
            Ok(entry) if entry.file_name() == "entry-120" => Some(entry.file_type()),
            Ok(_) => None,
            Err(err) => Some(Err(err)),
        })
        .expect("missing upper entry")?;
    assert!(winner.is_dir());
    fs::remove_dir(shadow)?;
    fs::write(shadow, b"120")?;
    assert_children("/wide", &names)?;
    for dir in ["/deleted", "/recreated"] {
        assert_children(dir, &["last"])?;
        let last = Path::new(dir).join("last");
        assert_eq!(fs::read(&last)?, b"image");
        fs::remove_file(last)?;
        assert_children(dir, &[])?;
        fs::remove_dir(dir)?;
    }
    let root = fs::File::open("/")?;
    fs::OpenOptions::new()
        .write(true)
        .open("/copy-target")?
        .write_all_at(b"edit", 65534)?;
    fs::write("/batch-data", b"first")?;
    let data = vec![0x73; 1024 * 1024];
    assert_eq!(fs::File::create("/large-write")?.write(&data)?, data.len());
    assert_eq!(fs::read("/large-write")?, data);
    write_across_fault("/fault-write", FAULT_PREFIX)?;
    write_across_fault("/batch-fault", 256 * 1024 + FAULT_PREFIX)?;
    fs::remove_file("/batch-fault")?;
    check_batched_append()?;
    detached_file(&root, 640)?;
    detached_directory(&root)?;
    commit(&root)?;
    fs::hard_link("/batch-data", "/batch-alias")?;
    fs::write("/batch-data", b"second")?;
    commit(&root)?;
    fs::remove_file("/batch-data")?;
    fs::write("/batch-alias", b"third")?;
    commit(&root)?;
    fs::create_dir("/recreated")?;
    fs::write("/recreated/new", b"root only")?;
    assert_children("/recreated", &["new"])?;
    fs::write("/work/source", b"edited")?;
    fs::write("/work/volume-only", b"volume only")?;
    commit(&root)?;
    if Path::new("/work/observe").try_exists()? {
        wait_for("/work/observed")?;
    }
    println!("CHECKPOINT_OK");
    Ok(())
}
