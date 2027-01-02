// SPDX-License-Identifier: MPL-2.0

use super::*;

pub(super) fn register(s: &mut Suite) {
    s.contract(
        "syscall/shmget/shared-lifetime",
        Scope::Portable,
        shared_lifetime,
    );
    s.contract(
        "syscall/shmat/permissions",
        Scope::Portable,
        shared_permissions,
    );
    s.contract(
        "syscall/shmdt/partial-unmap",
        Scope::Portable,
        partial_detach,
    );
}

struct Segment(i32);

impl Segment {
    fn new(key: i32, bytes: usize) -> Result<Self> {
        // SAFETY: request a fresh segment owned by this disposable case.
        Ok(Self(ok(unsafe {
            libc::shmget(key, bytes, libc::IPC_CREAT | libc::IPC_EXCL | 0o600)
        })?))
    }

    fn stat(&self) -> Result<libc::shmid_ds> {
        // SAFETY: IPC_STAT initializes the output on success.
        unsafe {
            let mut status = mem::zeroed();
            ok(libc::shmctl(self.0, libc::IPC_STAT, &mut status))?;
            Ok(status)
        }
    }

    fn attach(&self, flags: i32) -> io::Result<*mut libc::c_void> {
        // SAFETY: the kernel chooses an unused mapping address.
        let p = unsafe { libc::shmat(self.0, ptr::null(), flags) };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(p)
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        // SAFETY: removal takes no input buffer. The segment may already be gone.
        unsafe { libc::shmctl(self.0, libc::IPC_RMID, ptr::null_mut()) };
    }
}

fn shared_lifetime() -> Result<()> {
    const KEY: i32 = 0x3e4d12;
    let segment = Segment::new(KEY, 123)?;
    let addr = segment.attach(0)?;
    ensure!(segment.stat()?.shm_segsz == 123 && segment.stat()?.shm_nattch == 1);
    // SAFETY: the mapping remains live in each process until its own shmdt.
    unsafe {
        ensure!(libc::shmget(KEY, 0, 0) == segment.0);
        ensure!(
            rc(libc::shmget(KEY, 123, libc::IPC_CREAT | libc::IPC_EXCL).into())
                == -i64::from(libc::EEXIST)
        );
        ensure!(addr.cast::<u8>().read_volatile() == 0);
        let pid = child(|| {
            ensure!(segment.stat()?.shm_nattch == 2);
            addr.cast::<u8>().write_volatile(71);
            Ok(())
        })?;
        ensure!(wait(pid, 0)? == 0);
        ensure!(addr.cast::<u8>().read_volatile() == 71 && segment.stat()?.shm_nattch == 1);
        ok(libc::shmctl(segment.0, libc::IPC_RMID, ptr::null_mut()))?;
        let other = Segment::new(KEY, 123)?;
        ensure!(other.0 != segment.0);
        ensure!(segment.stat()?.shm_nattch == 1);
        ok(libc::shmdt(addr))?;
        ensure!(segment.stat().is_err());
    }
    Ok(())
}

fn shared_permissions() -> Result<()> {
    let segment = Segment::new(libc::IPC_PRIVATE, page())?;
    let addr = segment.attach(libc::SHM_RDONLY)?;
    // SAFETY: neither an overlapping attachment nor a non-user address
    // may replace a mapping. No writes are issued to the read-only range.
    unsafe {
        for hint in [addr, (usize::MAX - page() + 1) as *mut libc::c_void] {
            ensure!(libc::shmat(segment.0, hint, 0) == libc::MAP_FAILED);
        }
        ensure!(segment.stat()?.shm_nattch == 1);
        ensure!(
            rc(libc::mprotect(addr, page(), libc::PROT_READ | libc::PROT_WRITE).into())
                == -i64::from(libc::EACCES)
        );
        ok(libc::shmdt(addr))?;
        let pid = child(|| {
            nobody()?;
            ensure!(segment.attach(0).unwrap_err().raw_os_error() == Some(libc::EACCES));
            ensure!(
                rc(libc::shmctl(segment.0, libc::IPC_RMID, ptr::null_mut()).into())
                    == -i64::from(libc::EPERM)
            );
            Ok(())
        })?;
        ensure!(wait(pid, 0)? == 0 && segment.stat()?.shm_nattch == 0);
    }
    Ok(())
}

fn partial_detach() -> Result<()> {
    let segment = Segment::new(libc::IPC_PRIVATE, 3 * page())?;
    let addr = segment.attach(0)?;
    // SAFETY: replace only the middle page of this case's own three-page range.
    unsafe {
        let middle = addr.add(page());
        ensure!(
            libc::mmap(
                middle,
                page(),
                libc::PROT_READ,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                -1,
                0
            ) == middle
        );
        ok(libc::shmdt(addr))?;
        ensure!(segment.stat()?.shm_nattch == 0);
        ok(libc::mprotect(middle, page(), libc::PROT_READ))?;
        ensure!(rc(libc::shmdt(middle).into()) == -i64::from(libc::EINVAL));
        ok(libc::munmap(middle, page()))?;
    }
    Ok(())
}
