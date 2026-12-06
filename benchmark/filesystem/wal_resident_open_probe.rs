//! B-FS-ENG: read authorization, page residency, and checkpoint visibility.

use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    os::fd::AsRawFd,
    os::unix::fs::{FileExt, OpenOptionsExt},
    process::Command,
};

unsafe extern "C" {
    fn setuid(u: u32) -> i32;
    fn setgid(g: u32) -> i32;
    fn mmap(address: usize, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn munmap(address: *mut u8, len: usize) -> i32;
    fn syncfs(fd: i32) -> i32;
}

fn mark(name: &str) {
    println!("{name}");
    std::io::stdout().flush().unwrap();
    let mut ack = [0];
    std::io::stdin().read_exact(&mut ack).unwrap();
    assert_eq!(ack, *b"!");
}

fn main() {
    if std::env::args().nth(2).as_deref() == Some("host-denied") {
        for _ in 0..2 {
            assert_eq!(
                fs::read("/stage/denied").unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
        }
        println!("HOST_DENIED_OK");
        return;
    }
    if let Some(role) = std::env::args().nth(1).filter(|s| s.starts_with("cred-")) {
        if role != "cred-same" {
            assert_eq!(unsafe { setgid(65534) }, 0);
        }
        if role == "cred-user" {
            assert_eq!(unsafe { setuid(65534) }, 0);

            assert_eq!(
                fs::read("/stage/secret").unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
        }
        for _ in 0..2 {
            assert_eq!(fs::read("/stage/world").unwrap(), b"public");
        }
        return;
    }
    assert_eq!(fs::read("/stage/secret").unwrap(), b"secret");
    assert_eq!(fs::read("/stage/world").unwrap(), b"public");

    mark("PRIMED");
    for role in ["cred-same", "cred-gid", "cred-user"] {
        assert!(Command::new("/probe").arg(role).status().unwrap().success());
        mark(role);
    }
    let partial = File::open("/stage/partial").unwrap();
    let mut byte = [0];
    partial.read_exact_at(&mut byte, 0).unwrap();
    assert_eq!(byte, [b'P']);
    drop(partial);
    mark("PARTIAL");
    assert_eq!(fs::read("/stage/partial").unwrap(), vec![b'P'; 12288]);
    mark("FILLED");
    let mut local = File::open("/stage/partial").unwrap();
    assert_eq!(local.seek(SeekFrom::End(0)).unwrap(), 12288);
    let map = unsafe { mmap(0, 4096, 3, 2, local.as_raw_fd(), 0) };
    assert_ne!(map as usize, usize::MAX);
    unsafe {
        *map = b'Q';
        assert_eq!(munmap(map, 4096), 0);
    }
    local.read_exact_at(&mut byte, 0).unwrap();
    assert_eq!(byte, [b'P']);
    mark("RESIDENT");
    const O_NONBLOCK: i32 = 0o4000;
    let flagged = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open("/stage/partial")
        .unwrap();
    flagged.read_exact_at(&mut byte, 0).unwrap();
    assert_eq!(byte, [b'P']);
    mark("FLAGGED");
    let writable = OpenOptions::new()
        .write(true)
        .open("/stage/partial")
        .unwrap();
    writable.set_len(2).unwrap();
    writable.write_all_at(b"A", 1).unwrap();
    writable.set_len(4).unwrap();
    assert_eq!(local.seek(SeekFrom::End(0)).unwrap(), 4);
    assert_eq!(fs::read("/stage/partial").unwrap(), b"PA\0\0");
    local.sync_all().unwrap();
    mark("PENDING");
    assert_eq!(unsafe { syncfs(local.as_raw_fd()) }, 0);
    mark("PUBLISHED");
}
