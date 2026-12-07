//! B-FS-ENG: real VFS metadata traversal of a frozen directory tree.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{
            DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt, chown, fchown,
            lchown, symlink,
        },
    },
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

fn checkpoint_directories() -> io::Result<()> {
    unsafe extern "C" {
        fn umask(mask: u32) -> u32;
    }
    let root = Path::new("/stage");
    let outer = root.join("build");
    let inner = outer.join("obj");
    let scratch = root.join("scratch");
    let payload = b"object\0data\n";
    unsafe {
        umask(0o027);
    }
    fs::DirBuilder::new().mode(0o777).create(&outer)?;
    fs::DirBuilder::new().mode(0o717).create(&inner)?;
    assert_eq!(fs::metadata(&outer)?.mode() & 0o777, 0o750);
    assert_eq!(fs::metadata(&inner)?.mode() & 0o777, 0o710);
    let handle = File::open(&inner)?;
    let denied = std::process::Command::new("/probe")
        .arg("foreign-chmod")
        .arg(&inner)
        .status()?;
    assert!(denied.success());
    assert_eq!(handle.metadata()?.mode() & 0o777, 0o710);
    fs::write(inner.join("result"), payload)?;
    fs::set_permissions(inner.join("result"), fs::Permissions::from_mode(0o640))?;
    fs::set_permissions(&inner, fs::Permissions::from_mode(0o751))?;
    assert_eq!(handle.metadata()?.mode() & 0o777, 0o751);
    assert_eq!(
        fs::create_dir(&outer).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::remove_dir(&inner).unwrap_err().raw_os_error(), Some(39));
    fs::create_dir(&scratch)?;
    fs::rename(&inner, &scratch)?;
    fs::rename(&scratch, &inner)?;
    fs::create_dir(inner.join("empty"))?;
    fs::remove_dir(inner.join("empty"))?;
    assert_eq!(fs::read(inner.join("result"))?, payload);
    assert_eq!(fs::metadata(inner.join("result"))?.mode() & 0o777, 0o640);
    assert!(!scratch.try_exists()?);
    assert!(!inner.join("empty").try_exists()?);
    assert_eq!(fs::read_dir(&inner)?.count(), 1);
    checkpoint(&handle, "DIRECTORY")
}

fn checkpoint_links() -> io::Result<()> {
    let root = Path::new("/stage");
    let dir = root.join("links");
    fs::create_dir(&dir)?;
    let base = root.join("base");
    let fd = File::options().read(true).write(true).open(&base)?;
    let one = dir.join("one");
    let two = dir.join("two");
    fs::hard_link(&base, &one)?;
    fs::hard_link(&one, &two)?;
    fs::rename(&one, &two)?;
    assert_eq!(fd.metadata()?.nlink(), 3);
    fs::remove_file(&base)?;
    fd.write_all_at(b"edited", 0)?;
    assert_eq!(fs::read(&one)?, b"edited");
    assert_eq!(fs::metadata(&two)?.ino(), fd.metadata()?.ino());
    assert_eq!(fd.metadata()?.nlink(), 2);

    let relative = dir.join("relative");
    symlink("two", &relative)?;
    assert_eq!(fs::read_link(&relative)?, Path::new("two"));
    assert_eq!(fs::read(&relative)?, b"edited");
    #[cfg(target_arch = "aarch64")]
    {
        let nofollow = 0x8000;
        let directory = 0x4000;
        assert_eq!(
            File::options()
                .read(true)
                .custom_flags(nofollow)
                .open(&relative)
                .unwrap_err()
                .raw_os_error(),
            Some(40)
        );
        assert_eq!(
            File::options()
                .read(true)
                .custom_flags(directory)
                .open(&two)
                .unwrap_err()
                .raw_os_error(),
            Some(20)
        );
    }
    fs::rename(&relative, dir.join("renamed"))?;
    assert!(fs::symlink_metadata(dir.join("renamed"))?.is_symlink());
    symlink("/missing-pvisor-guest-target", root.join("dangling"))?;
    assert!(!root.join("dangling").try_exists()?);
    symlink("../dangling", dir.join("temporary"))?;
    fs::remove_file(dir.join("temporary"))?;

    let fresh = root.join("fresh");
    fs::write(&fresh, b"replacement")?;
    fs::hard_link(&fresh, dir.join("kept"))?;
    fs::rename(&fresh, &one)?;
    assert_eq!(fs::read(&one)?, b"replacement");
    assert_eq!(fs::metadata(&one)?.nlink(), 2);
    assert_eq!(fd.metadata()?.nlink(), 1);
    fs::hard_link(&two, dir.join("three"))?;
    assert_eq!(fs::metadata(dir.join("three"))?.ino(), fd.metadata()?.ino());
    assert_eq!(fd.metadata()?.nlink(), 2);
    checkpoint(&File::open(root)?, "LINK")
}

fn owner_is(attrs: fs::Metadata, uid: u32, gid: u32) {
    assert_eq!((attrs.uid(), attrs.gid()), (uid, gid));
}

fn checkpoint_ownership() -> io::Result<()> {
    let root = Path::new("/stage");
    let baseline = root.join("base");
    let dir = root.join("team");
    fs::create_dir(&dir)?;
    chown(&dir, Some(1101), Some(2202))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o2775))?;
    let old = File::open(&baseline)?;
    owner_is(old.metadata()?, 1100, 2201);
    assert_eq!(old.metadata()?.mode() & 0o7777, 0o6755);
    fchown(&old, Some(1101), Some(2202))?;
    owner_is(old.metadata()?, 1101, 2202);
    assert_eq!(old.metadata()?.mode() & 0o7777, 0o755);
    let alias = dir.join("alias");
    fs::hard_link(&baseline, &alias)?;
    symlink("base", root.join("link"))?;
    chown(root.join("link"), None, Some(2203))?;
    assert_eq!(
        lchown(root.join("link"), Some(1102), None)
            .unwrap_err()
            .raw_os_error(),
        Some(95)
    );
    owner_is(fs::metadata(&alias)?, 1101, 2203);
    fs::remove_file(&baseline)?;
    let child = std::process::Command::new("/probe")
        .arg("unprivileged-owner")
        .status()?;
    assert!(child.success());
    owner_is(old.metadata()?, 1101, 2202);
    fs::rename(&dir, root.join("moved"))?;
    owner_is(fs::metadata(root.join("moved/new"))?, 1101, 2202);
    checkpoint(&File::open(root)?, "OWNERSHIP")
}

fn unprivileged_owner() -> io::Result<()> {
    unsafe extern "C" {
        fn setuid(uid: u32) -> i32;
        fn setgid(gid: u32) -> i32;
        fn setgroups(count: usize, groups: *const u32) -> i32;
    }
    assert_eq!(unsafe { setgroups(1, &2202) }, 0);
    assert_eq!(unsafe { setgid(3303) }, 0);
    assert_eq!(unsafe { setuid(1101) }, 0);
    let alias = Path::new("/stage/team/alias");
    assert_eq!(
        chown(alias, Some(999), Some(2202))
            .unwrap_err()
            .raw_os_error(),
        Some(1)
    );
    owner_is(fs::metadata(alias)?, 1101, 2203);
    chown(alias, None, Some(2202))?;
    assert_eq!(
        chown(alias, None, Some(888)).unwrap_err().raw_os_error(),
        Some(1)
    );
    fs::write("/stage/team/new", b"private")?;
    fs::set_permissions("/stage/team/new", fs::Permissions::from_mode(0o400))?;
    Ok(())
}

fn checkpoint_large_file(mapping: bool) -> io::Result<()> {
    let file = File::options().read(true).write(true).open("/stage/base")?;
    let len = file.metadata()?.len();
    let middle = len / 2;
    if !mapping {
        file.write_all_at(&[0xa5; 4096], middle)?;
        let mut data = [0; 4096];
        file.read_exact_at(&mut data, middle)?;
        assert_eq!(data, [0xa5; 4096]);
        return checkpoint(&file, "LARGE");
    }
    unsafe extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
        fn munmap(addr: *mut u8, len: usize) -> i32;
    }
    drop(file);
    let read_fd = File::open("/stage/base")?;
    let addr = unsafe {
        mmap(
            std::ptr::null_mut(),
            len as usize,
            3,
            2,
            read_fd.as_raw_fd(),
            0,
        )
    };
    if addr as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    drop(read_fd);
    // The mapping outlives its descriptor. Its private store must survive later file writes.
    unsafe {
        assert_eq!(addr.add(middle as usize).read_volatile(), 0x53);
        addr.add(middle as usize).write_volatile(0xef);
        assert_eq!(addr.add(middle as usize + 4096).read_volatile(), 0);
    }
    let file = File::options().read(true).write(true).open("/stage/base")?;
    let mut scan = vec![0; 2 * 1024 * 1024];
    file.read_exact_at(&mut scan, middle)?;
    assert!(scan[..4096].iter().all(|&b| b == 0x53));
    assert!(scan[4096..].iter().all(|&b| b == 0));
    file.write_all_at(b"v", middle + 4096)?;
    unsafe {
        assert_eq!(addr.add(middle as usize + 4096).read_volatile(), b'v');
    }
    file.write_all_at(b"xy", middle + 1)?;
    let mut data = [0; 4];
    file.read_exact_at(&mut data, middle)?;
    assert_eq!(&data, b"SxyS");
    unsafe {
        assert_eq!(addr.add(middle as usize).read_volatile(), 0xef);
    }
    // Shrink inside an untouched baseline page, then regrow across the old private copy.
    file.set_len(17)?;
    file.set_len(len)?;
    file.read_exact_at(&mut data, 16)?;
    assert_eq!(data, [0x31, 0, 0, 0]);
    unsafe {
        assert_eq!(addr.add(middle as usize).read_volatile(), 0);
        assert_eq!(munmap(addr, len as usize), 0);
    }
    let sparse = File::create("/stage/sparse")?;
    sparse.set_len(len * 2)?;
    sparse.write_all_at(b"end", 2 * len - 3)?;
    let sparse = File::open("/stage/sparse")?;
    sparse.read_exact_at(&mut data, 2 * len - 4)?;
    assert_eq!(&data, b"\0end");
    checkpoint(&file, "MAPPING")
}

fn checkpoint_stream() -> io::Result<()> {
    const CHUNK: usize = 16 * 1024;
    const TOTAL: usize = 320 * 1024 * 1024 / CHUNK;
    let path = "/stage/output";
    let mut file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(path)?;
    let mut block = vec![0u8; CHUNK];
    for i in 0..TOTAL {
        block.fill((i % 251) as u8);
        block[..8].copy_from_slice(&(i as u64).to_le_bytes());
        file.write_all(&block)?;
        if (i + 1) * CHUNK == 4 * 1024 * 1024 {
            checkpoint(&file, "FIRST")?;
            file = File::options().read(true).append(true).open(path)?;
        }
    }
    let file = File::options().read(true).write(true).open(path)?;
    // Split old extents and overwrite across the boundary of two evicted pages.
    file.write_all_at(b"checkpoint", (CHUNK - 4) as u64)?;
    let mut actual = vec![0; CHUNK];
    for i in 0..TOTAL {
        block.fill((i % 251) as u8);
        block[..8].copy_from_slice(&(i as u64).to_le_bytes());
        if i == 0 {
            block[CHUNK - 4..].copy_from_slice(b"chec");
        }
        if i == 1 {
            block[..6].copy_from_slice(b"kpoint");
        }
        file.read_exact_at(&mut actual, (i * CHUNK) as u64)?;
        assert_eq!(actual, block, "WAL readback block {i}");
    }
    checkpoint(&file, "FINAL")
}

fn checkpoint_page_budget(streaming: bool) -> io::Result<()> {
    let file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open("/stage/budget")?;
    for page in 0..256 {
        file.write_all_at(b"a", page * 4096)?;
    }
    file.write_all_at(b"b", 0)?;
    let eof = file.metadata()?.len();
    if streaming {
        file.write_all_at(b"x", 256 * 4096)?;
    } else {
        assert_eq!(
            file.write_at(b"x", 256 * 4096).unwrap_err().raw_os_error(),
            Some(28)
        );
        assert_eq!(file.metadata()?.len(), eof);
    }
    file.set_len(4096)?;
    file.write_all_at(b"c", 256 * 4096)?;
    let mut byte = [1];
    file.read_exact_at(&mut byte, 4096)?;
    assert_eq!(byte, [0]);
    let mut block = [0u8; 4096];
    block[0] = b'b';
    if streaming {
        for _ in 0..512 {
            file.write_all_at(&block, 0)?;
        }
    } else {
        loop {
            match file.write_at(&block, 0) {
                Ok(4096) => (),
                Err(error) if error.raw_os_error() == Some(28) => break,
                other => panic!("unexpected WAL write {other:?}"),
            }
        }
        let eof = file.metadata()?.len();
        assert_eq!(
            file.write_at(&block, eof + 4096)
                .unwrap_err()
                .raw_os_error(),
            Some(28)
        );
        assert_eq!(file.metadata()?.len(), eof);
    }
    file.read_exact_at(&mut byte, 0)?;
    assert_eq!(byte, [b'b']);
    checkpoint(&file, "BUDGET")
}

fn checkpoint(handle: &File, marker: &str) -> io::Result<()> {
    unsafe extern "C" {
        fn syncfs(fd: i32) -> i32;
    }
    handle.sync_all()?;
    println!("WAL_{marker}_BUFFERED");
    wait()?;
    if unsafe { syncfs(handle.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    println!("WAL_{marker}_PUBLISHED");
    wait()
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["unprivileged-owner"] {
        return unprivileged_owner();
    }
    if let [role, directory] = args.as_slice()
        && role == "foreign-chmod"
    {
        unsafe extern "C" {
            fn setuid(uid: u32) -> i32;
        }
        let directory = File::open(directory)?;
        assert_eq!(unsafe { setuid(65534) }, 0);
        assert_eq!(
            directory
                .set_permissions(fs::Permissions::from_mode(0o777))
                .unwrap_err()
                .raw_os_error(),
            Some(1)
        );
        return Ok(());
    }
    let [_arm, phase] = args.as_slice() else {
        return Err(io::Error::other("expected vfs-wal|vfs-control PHASE"));
    };
    if phase == "stream" {
        return checkpoint_stream();
    }
    if phase == "budget" || phase == "stream-budget" {
        return checkpoint_page_budget(phase == "stream-budget");
    }
    if phase == "large" || phase == "mapping" {
        return checkpoint_large_file(phase == "mapping");
    }
    if phase == "directories" {
        return checkpoint_directories();
    }
    if phase == "ownership" {
        return checkpoint_ownership();
    }
    if phase == "links" {
        return checkpoint_links();
    }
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
        println!("WAL_TREE_MUTATIONS_OK");
    }
    Ok(())
}
