// SPDX-License-Identifier: MPL-2.0
//! Force metadata patch rollover and restore old extents on partial writes.
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileExt, FileTypeExt, MetadataExt, PermissionsExt},
            net::UnixListener,
        },
    },
    path::Path,
    time::Instant,
};

unsafe extern "C" {
    fn mkfifo(path: *const i8, mode: u32) -> i32;
    fn fsetxattr(fd: i32, name: *const i8, value: *const u8, size: usize, flags: i32) -> i32;
    fn fgetxattr(fd: i32, name: *const i8, value: *mut u8, size: usize) -> isize;
    fn flistxattr(fd: i32, names: *mut u8, size: usize) -> isize;
    fn fremovexattr(fd: i32, name: *const i8) -> i32;
}

fn check_inodes(dir: &Path, writer: Option<&File>) -> io::Result<()> {
    std::env::set_current_dir(dir)?;
    let key = c"user.binary".as_ptr();
    let value = [0, 255, 0, 42];
    if let Some(file) = writer {
        let listener = UnixListener::bind("old.sock")?;
        fs::rename("old.sock", "server")?;
        let temp = UnixListener::bind("temporary")?;
        fs::remove_file("temporary")?;
        // SAFETY: names are terminated and all buffers match the supplied lengths.
        unsafe {
            assert_eq!(mkfifo(c"pipe".as_ptr(), 0o600), 0);
            let fd = file.as_raw_fd();
            assert_eq!(fsetxattr(fd, key, value.as_ptr(), value.len(), 0), 0);
            assert_eq!(
                fsetxattr(fd, c"user.drop".as_ptr(), value.as_ptr(), 1, 0),
                0
            );
            file.sync_all()?;
            assert_eq!(fremovexattr(fd, c"user.drop".as_ptr()), 0);
        }
        drop((listener, temp));
        file.sync_all()?;
    }
    assert!(!Path::new("temporary").try_exists()?);
    assert!(fs::metadata("server")?.file_type().is_socket());
    assert!(fs::metadata("pipe")?.file_type().is_fifo());
    let mut pipe = File::options().read(true).write(true).open("pipe")?;
    pipe.write_all(b"x")?;
    let mut bytes = [0; 32];
    pipe.read_exact(&mut bytes[..1])?;
    assert_eq!(bytes[0], b'x');
    let file = File::open("hot")?;
    let fd = file.as_raw_fd();
    // SAFETY: the file and output buffer stay alive through each call.
    unsafe {
        assert_eq!(fgetxattr(fd, key, bytes.as_mut_ptr(), 0), 4);
        assert_eq!(fgetxattr(fd, key, bytes.as_mut_ptr(), 2), -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(34));
        assert_eq!(fgetxattr(fd, key, bytes.as_mut_ptr(), bytes.len()), 4);
        assert_eq!(bytes[..4], value);
        assert_eq!(flistxattr(fd, bytes.as_mut_ptr(), bytes.len()), 12);
        assert_eq!(&bytes[..12], b"user.binary\0");
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let root = Path::new("/pvisor-stage");
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap();
    let count = args.next().unwrap().parse::<usize>().unwrap();
    let dir = root.join("replay");
    let root_pipe = root.join("root-pipe");
    if mode == "original" {
        assert!(!root_pipe.try_exists()?);
        assert!(!dir.try_exists()?);
        assert_eq!(fs::read(root.join("cache/new"))?, b"fresh");
        println!("rngk-stage-ok");
        return Ok(());
    }
    assert!(matches!(mode.as_str(), "write" | "verify"));
    let start = Instant::now();
    let path = dir.join("hot");
    let alias = dir.join("alias");
    let mut expected = vec![0x5a; 16385];
    let writer = if mode == "write" {
        // SAFETY: the absolute path is NUL-terminated.
        assert_eq!(
            unsafe { mkfifo(c"/pvisor-stage/root-pipe".as_ptr(), 0o600) },
            0
        );
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o2775))?;
        fs::create_dir(dir.join("objects"))?;
        fs::remove_file(root.join("cache/new"))?;
        for i in 0..count {
            fs::write(dir.join(i.to_string()), i.to_le_bytes())?;
        }
        fs::write(&path, &expected)?;
        fs::hard_link(&path, &alias)?;
        let file = File::options().write(true).open(&alias)?;
        file.sync_all()?;
        Some(file)
    } else {
        None
    };
    assert!(fs::metadata(root_pipe)?.file_type().is_fifo());
    check_inodes(&dir, writer.as_ref())?;
    assert_eq!(fs::metadata(&dir)?.mode() & 0o7777, 0o2775);
    assert_eq!(fs::metadata(dir.join("objects"))?.mode() & 0o2000, 0o2000);
    for step in 0..28 {
        let offset = (step * 1009 + 4093) % 16376;
        let bytes = (step as u64 + 1).to_be_bytes();
        if step % 4 == 3 {
            expected[8191..].fill(0);
        }
        expected[offset..offset + bytes.len()].copy_from_slice(&bytes);
        if let Some(file) = &writer {
            if step % 4 == 3 {
                file.set_len(8191)?;
                file.set_len(expected.len() as u64)?;
            }
            file.write_all_at(&bytes, offset as u64)?;
            file.sync_all()?;
            assert_eq!(fs::read(&path)?, expected);
        }
    }
    assert_eq!(fs::metadata(&path)?.ino(), fs::metadata(&alias)?.ino());
    assert_eq!(fs::read(&alias)?, expected);
    let times = [&path, &dir].map(|name| fs::metadata(name).map(|m| (m.mtime(), m.mtime_nsec())));
    let [file_time, dir_time] = times;
    let stamp = format!("{:?} {:?}", file_time?, dir_time?);
    if writer.is_some() {
        fs::write(root.join("build-stamp"), &stamp)?;
    }
    assert_eq!(fs::read_to_string(root.join("build-stamp"))?, stamp);
    assert!(!root.join("cache/new").try_exists()?);
    for i in 0..count {
        assert_eq!(fs::read(dir.join(i.to_string()))?, i.to_le_bytes());
    }
    println!(
        "rngk-stage-ok files={count} guest_us={}",
        start.elapsed().as_micros()
    );
    Ok(())
}
