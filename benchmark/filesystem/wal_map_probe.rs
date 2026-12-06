//! Guest contract check for volatile WAL page sharing, COW and truncation.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::{fd::AsRawFd, unix::fs::FileExt},
};

const SIZE: usize = 8192;
const SHARED: i32 = 1;
const PRIVATE: i32 = 2;
const READ: i32 = 1;
const WRITE: i32 = 2;

unsafe extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

struct Map(*mut u8);

impl Map {
    fn new(file: &File, prot: i32, flags: i32) -> io::Result<Self> {
        let addr = unsafe { mmap(std::ptr::null_mut(), SIZE, prot, flags, file.as_raw_fd(), 0) };
        if addr.addr() == usize::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(addr))
    }

    fn bytes(&self) -> &[u8] {
        // The test reads only the backed pages of a private mapping it owns.
        unsafe { std::slice::from_raw_parts(self.0, SIZE) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        assert_eq!(unsafe { munmap(self.0, SIZE) }, 0);
    }
}

fn main() -> io::Result<()> {
    let base = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/stage/base")?;
    let old = Map::new(&base, READ, PRIVATE)?;
    assert!(old.bytes().iter().all(|&byte| byte == 3));
    base.write_all_at(&[7; 4096], 0)?;
    let current = Map::new(&base, READ, PRIVATE)?;
    assert_eq!(old.bytes(), current.bytes());
    assert!(current.bytes()[..4096].iter().all(|&byte| byte == 7));
    assert!(current.bytes()[4096..].iter().all(|&byte| byte == 3));
    base.set_len(5)?;
    base.set_len(SIZE as u64)?;
    let grown = Map::new(&base, READ, PRIVATE)?;
    assert_eq!(&grown.bytes()[..5], &[7; 5]);
    assert!(grown.bytes()[5..].iter().all(|&byte| byte == 0));
    assert_eq!(old.bytes(), grown.bytes());
    base.write_all_at(&[17], 4100)?;
    assert_eq!(old.bytes()[4100], 17);

    let mut new = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open("/stage/new")?;
    new.write_all(&[9; SIZE])?;
    let private = Map::new(&new, READ | WRITE, PRIVATE)?;
    unsafe { private.0.write(5) };
    assert_eq!(private.bytes()[0], 5);
    let observer = Map::new(&new, READ, PRIVATE)?;
    assert_eq!(observer.bytes()[0], 9);
    new.write_all_at(&[23], 0)?;
    new.write_all_at(&[42], 4096)?;
    assert_eq!(private.bytes()[0], 5);
    assert_eq!(private.bytes()[4096], 42);
    assert_eq!(observer.bytes()[0], 23);
    let mut bytes = [0; SIZE];
    new.read_exact_at(&mut bytes, 0)?;
    assert_eq!(observer.bytes(), bytes);
    assert_eq!(
        Map::new(&new, READ, SHARED).err().unwrap().raw_os_error(),
        Some(19)
    );
    assert_eq!(
        Map::new(&base, READ, SHARED).err().unwrap().raw_os_error(),
        Some(19)
    );
    println!("WAL_MAP_VERIFIED");
    Ok(())
}
