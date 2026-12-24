// SPDX-License-Identifier: MPL-2.0

use super::*;
use libc::{
    O_CLOEXEC, O_CREAT, O_DIRECTORY, O_EXCL, O_NOFOLLOW, O_PATH, O_RDWR, O_TRUNC, O_WRONLY,
    RESOLVE_BENEATH as BELOW, RESOLVE_NO_SYMLINKS as STRICT,
};
use std::{
    ffi::CString,
    os::unix::fs::{PermissionsExt, symlink},
};

const DIR: i32 = O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;

#[repr(C)]
#[derive(Default)]
struct How {
    flags: u64,
    mode: u64,
    resolve: u64,
    extra: u64,
}

fn open(dir: &File, name: &str, how: Option<&How>, len: usize) -> Result<File, io::Error> {
    let name = CString::new(name)?;
    assert!(len <= size_of::<How>());
    // SAFETY: the request is initialized for at least len bytes, or a deliberately
    // null syscall argument. A successful syscall returns a fresh descriptor.
    unsafe {
        owned(libc::syscall(
            libc::SYS_openat2,
            dir.as_raw_fd(),
            name.as_ptr(),
            how.map_or(ptr::null(), ptr::from_ref),
            len,
        ) as i32)
    }
}

fn request(flags: i32, resolve: u64) -> How {
    How {
        flags: flags as u64,
        mode: if flags & O_CREAT != 0 { 0o600 } else { 0 },
        resolve,
        extra: 0,
    }
}

fn outcome(result: io::Result<File>) -> Result<Value> {
    match result {
        Ok(_) => Ok(json!(0)),
        Err(e) => Ok(json!(e.raw_os_error().context("not an errno")?)),
    }
}

pub(super) fn register(s: &mut Suite) {
    for (item, size, flags, mode, resolve, extra, expected) in [
        ("short-how", 23, O_PATH as u64, 0, BELOW, 0, libc::EINVAL),
        ("null-how", 24, 0, 0, 0, 0, libc::EFAULT),
        ("zero-tail", 32, O_PATH as u64, 0, BELOW, 0, 0),
        ("nonzero-tail", 32, O_PATH as u64, 0, BELOW, 1, libc::E2BIG),
        (
            "unknown-resolve",
            24,
            O_PATH as u64,
            0,
            BELOW | 1 << 63,
            0,
            libc::EINVAL,
        ),
        (
            "mode-without-create",
            24,
            O_PATH as u64,
            0o600,
            0,
            0,
            libc::EINVAL,
        ),
        (
            "path-rdwr",
            24,
            (O_PATH | O_RDWR) as u64,
            0,
            BELOW,
            0,
            libc::EINVAL,
        ),
        ("unknown-flag", 24, 1 << 40, 0, BELOW, 0, libc::EINVAL),
    ] {
        s.case(format!("syscall/openat2/{item}"), expected, move || {
            let how = How {
                flags,
                mode,
                resolve,
                extra,
            };
            outcome(open(
                &File::open(".")?,
                ".",
                (item != "null-how").then_some(&how),
                size,
            ))
        });
    }
    for (item, name, flags, resolve, expected) in [
        ("inside", "inside/../sub/back/data", 0, BELOW, 0),
        ("missing", "missing/", DIR, BELOW, libc::ENOENT),
        ("not-dir", "sub/data/", DIR, BELOW, libc::ENOTDIR),
        ("escape-sub", "../sub", O_PATH, BELOW, libc::EXDEV),
        ("escape-root", "sub/../../root", O_PATH, BELOW, libc::EXDEV),
        ("absolute", "/tmp", O_PATH, BELOW, libc::EXDEV),
        ("absolute-link", "absolute", O_PATH, BELOW, libc::EXDEV),
        (
            "escape-create",
            "sub/out/escaped",
            O_WRONLY | O_CREAT,
            BELOW,
            libc::EXDEV,
        ),
        (
            "escape-truncate",
            "../sub/data",
            O_WRONLY | O_TRUNC,
            BELOW,
            libc::EXDEV,
        ),
        (
            "nofollow-absolute",
            "absolute",
            O_PATH | O_NOFOLLOW,
            BELOW,
            0,
        ),
        ("strict-file", "sub/data", 0, STRICT, 0),
        ("strict-link", "inside", 0, STRICT, libc::ELOOP),
        (
            "strict-truncate",
            "inside/data",
            O_WRONLY | O_TRUNC,
            STRICT | BELOW,
            libc::ELOOP,
        ),
        (
            "strict-nofollow",
            "inside",
            O_PATH | O_NOFOLLOW,
            STRICT | BELOW,
            0,
        ),
        (
            "strict-slash",
            "inside/",
            O_PATH | O_NOFOLLOW,
            STRICT | BELOW,
            libc::ELOOP,
        ),
        (
            "strict-escape",
            "../root",
            O_PATH | O_NOFOLLOW,
            STRICT | BELOW,
            libc::EXDEV,
        ),
        ("unrestricted", "../sub/data", O_PATH, 0, 0),
    ] {
        s.case(format!("syscall/openat2/{item}"), expected, move || {
            let tmp = scratch()?;
            let base = tmp.path();
            fs::create_dir_all(base.join("root/sub"))?;
            symlink("sub", base.join("root/inside"))?;
            symlink("../sub", base.join("root/sub/back"))?;
            symlink("../..", base.join("root/sub/out"))?;
            symlink("/tmp", base.join("root/absolute"))?;
            let root = open(&File::open(base)?, "root/", Some(&request(DIR, BELOW)), 24)?;
            ensure!(unsafe { libc::fcntl(root.as_raw_fd(), libc::F_GETFD) } == libc::FD_CLOEXEC);
            let sub = open(&root, "sub/", Some(&request(DIR, BELOW)), 24)?;
            let mut data = open(
                &sub,
                "data",
                Some(&request(O_WRONLY | O_CREAT | O_EXCL, BELOW)),
                24,
            )?;
            data.write_all(b"x")?;
            drop(data);
            let dir = if matches!(item, "escape-sub" | "escape-truncate" | "unrestricted") {
                &sub
            } else {
                &root
            };
            let result = open(dir, name, Some(&request(flags, resolve)), 24);
            ensure!(
                !base.join("escaped").try_exists()?
                    && fs::read(base.join("root/sub/data"))? == b"x"
            );
            if let Ok(f) = &result {
                if flags == O_PATH | O_NOFOLLOW {
                    ensure!(f.metadata()?.is_symlink());
                }
                if item == "inside" {
                    ensure!(read_once(f, 1)? == b"x");
                }
            }
            outcome(result)
        });
    }
    for (name, resolve, err) in [
        ("magic-link", BELOW, libc::EXDEV),
        ("strict-magic", STRICT | BELOW, libc::ELOOP),
    ] {
        s.case(format!("syscall/openat2/{name}"), err, move || {
            let root = File::open("/")?;
            let proc = File::open("/proc/self/fd")?;
            outcome(open(
                &proc,
                &root.as_raw_fd().to_string(),
                Some(&request(O_PATH, resolve)),
                24,
            ))
        });
    }
    s.case(
        "syscall/fchmodat2/nofollow-symlink",
        libc::EOPNOTSUPP,
        || {
            let tmp = scratch()?;
            let sub = tmp.path().join("sub");
            fs::create_dir(&sub)?;
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o700))?;
            symlink("sub", tmp.path().join("inside"))?;
            let root = File::open(tmp.path())?;
            let r = unsafe {
                rc(libc::syscall(
                    libc::SYS_fchmodat2,
                    root.as_raw_fd(),
                    c"inside".as_ptr(),
                    0o777,
                    libc::AT_SYMLINK_NOFOLLOW,
                ))
            };
            ensure!(fs::metadata(&sub)?.permissions().mode() & 0o777 == 0o700);
            Ok(json!(-r))
        },
    );
}
