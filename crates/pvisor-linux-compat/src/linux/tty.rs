// SPDX-License-Identifier: MPL-2.0

use super::{support::*, *};
use std::{
    fs::File,
    io::{IoSliceMut, Read, Write},
    mem,
    os::fd::AsRawFd,
    ptr,
    time::Instant,
};

mod lifecycle;
mod signals;

struct Pty {
    master: File,
    slave: File,
}

impl Pty {
    fn user() -> Result<Self> {
        unprivileged()?;
        Self::open()
    }

    fn open() -> Result<Self> {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: openpty fills both slots and does not write a name.
        unsafe {
            ok(libc::openpty(
                &mut master,
                &mut slave,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ))?;
            Ok(Self {
                master: owned(master)?,
                slave: owned(slave)?,
            })
        }
    }

    fn configure(&self, action: i32, edit: impl FnOnce(&mut libc::termios)) -> Result<()> {
        // SAFETY: get and set the same terminal using a complete termios.
        unsafe {
            let mut term = mem::zeroed();
            ok(libc::tcgetattr(self.slave.as_raw_fd(), &mut term))?;
            edit(&mut term);
            ok(libc::tcsetattr(self.slave.as_raw_fd(), action, &term))?;
        }
        Ok(())
    }

    fn raw(&self, min: u8, time: u8) -> Result<()> {
        self.configure(libc::TCSANOW, |t| {
            unsafe { libc::cfmakeraw(t) };
            t.c_cc[libc::VMIN] = min;
            t.c_cc[libc::VTIME] = time;
        })
    }

    fn readv(&mut self) -> Result<Vec<u8>> {
        let mut buf = [0u8; 4];
        let (a, b) = buf.split_at_mut(2);
        let n = self
            .slave
            .read_vectored(&mut [IoSliceMut::new(a), IoSliceMut::new(b)])?;
        Ok(buf[..n].to_vec())
    }

    fn nonblocking(&self) -> Result<()> {
        ok(unsafe { libc::fcntl(self.slave.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) })?;
        Ok(())
    }
}

fn expect(file: &File, expected: &[u8]) -> Result<()> {
    let mut bytes = vec![];
    loop {
        ensure!(
            poll(file, libc::POLLIN, 1000)? & libc::POLLIN != 0,
            "timeout after {bytes:?}"
        );
        let part = read_once(file, 128)?;
        ensure!(!part.is_empty() || expected.is_empty(), "early EOF");
        bytes.extend(part);
        ensure!(
            expected.starts_with(&bytes),
            "expected {expected:?}, got {bytes:?}"
        );
        if bytes == expected {
            return Ok(());
        }
    }
}

fn idle(file: &File) -> Result<()> {
    ensure!(poll(file, libc::POLLIN, 20)? == 0, "unexpected readiness");
    Ok(())
}

pub(super) fn register(s: &mut Suite) {
    lifecycle::register(s);
    signals::register(s);
    s.contract("devfs/ptmx/nonroot-peer", Scope::Portable, || {
        use std::os::unix::fs::MetadataExt;
        let p = Pty::user()?;
        let fd = p.master.as_raw_fd();
        let mut number = 0u32;
        // SAFETY: TIOCGPTN fills one unsigned int; TIOCGPTPEER returns a new FD.
        unsafe {
            ok(libc::ioctl(fd, libc::TIOCGPTN, &mut number))?;
            let peer = owned(libc::ioctl(
                fd,
                libc::TIOCGPTPEER,
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            ))?;
            ensure!(libc::fcntl(peer.as_raw_fd(), libc::F_GETFD) == libc::FD_CLOEXEC);
        }
        let path = format!("/dev/pts/{number}");
        let m = fs::metadata(&path)?;
        ensure!((m.mode() & 0o7777, m.uid(), m.gid()) == (0o600, 12345, 12345));
        drop(p.slave);
        drop(p.master);
        ensure!(fs::metadata(&path).unwrap_err().raw_os_error() == Some(libc::ENOENT));
        Ok(())
    });
    for (name, input, output, echo) in [
        (
            "utf8-tab-nul",
            "中文\t\0\x1b[A\r",
            "中文\t\0\x1b[A\n",
            "中文\t^@^[[A\r\n",
        ),
        (
            "erase-kill",
            "ab\x7fc\x15d\n",
            "d\n",
            "ab\x08 \x08c\x08 \x08\x08 \x08d\r\n",
        ),
        (
            "word-literal",
            "a b\x17x\x16\x04\n",
            "a x\x04\n",
            "a b\x08 \x08x^\x08^D\r\n",
        ),
    ] {
        s.contract(format!("devfs/ptmx/{name}"), Scope::Portable, move || {
            let mut p = Pty::open()?;
            p.master.write_all(input.as_bytes())?;
            expect(&p.slave, output.as_bytes())?;
            expect(&p.master, echo.as_bytes())
        });
    }
    s.contract("devfs/ptmx/utf8-erase-eol", Scope::Portable, || {
        let mut p = Pty::open()?;
        p.configure(libc::TCSANOW, |t| {
            t.c_iflag |= libc::IUTF8;
            t.c_cc[libc::VMIN] = 8;
            t.c_cc[libc::VEOL] = b';';
        })?;
        p.master.write_all("好\x7fx;y\n".as_bytes())?;
        expect(&p.slave, b"x;")?;
        expect(&p.slave, b"y\n")?;
        expect(&p.master, "好\x08 \x08x;y\r\n".as_bytes())
    });
    s.contract("devfs/ptmx/empty-eof", Scope::Portable, || {
        let mut p = Pty::open()?;
        p.master.write_all(b"abc\x04\x04")?;
        expect(&p.master, b"abc")?;
        ensure!(read_once(&p.slave, 3)? == b"abc");
        expect(&p.slave, b"")?;
        idle(&p.slave)?;
        idle(&p.master)
    });
    s.contract("devfs/ptmx/canonical-flags", Scope::Portable, || {
        let mut p = Pty::open()?;
        p.configure(libc::TCSANOW, |t| {
            t.c_lflag = (t.c_lflag & !libc::ECHO) | libc::ECHONL;
            t.c_iflag |= libc::IGNCR;
            t.c_oflag &= !libc::ONLCR;
            t.c_cc[libc::VMIN] = 0;
        })?;
        p.nonblocking()?;
        p.master.write_all(b"a\rb\n")?;
        expect(&p.slave, b"ab\n")?;
        expect(&p.master, b"\n")?;
        ensure!(read_once(&p.slave, 1).unwrap_err().raw_os_error() == Some(libc::EAGAIN));
        p.slave.write_all(b"x\n")?;
        expect(&p.master, b"x\n")
    });
    s.contract("devfs/ptmx/queued-eol-change", Scope::Portable, || {
        let mut p = Pty::open()?;
        p.configure(libc::TCSANOW, |t| {
            t.c_lflag = (t.c_lflag & !libc::ECHO) | libc::ECHONL;
            t.c_oflag &= !libc::ONLCR;
            t.c_cc[libc::VEOF] = 0;
            t.c_cc[libc::VEOL] = b';';
        })?;
        p.master.write_all(b"abc\0d;end\n")?;
        expect(&p.master, b"\n")?;
        p.configure(libc::TCSANOW, |t| t.c_cc[libc::VEOL] = 0)?;
        ensure!(read_once(&p.slave, 3)? == b"abc");
        expect(&p.slave, b"\0d;")?;
        expect(&p.slave, b"end\n")
    });
    s.contract("devfs/ptmx/mode-transition", Scope::Portable, || {
        let mut p = Pty::open()?;
        p.master.write_all(b"pending")?;
        idle(&p.slave)?;
        p.raw(3, 0)?;
        expect(&p.slave, b"pending")?;
        p.master.write_all(b"raw")?;
        ensure!(poll(&p.slave, libc::POLLIN, 1000)? == libc::POLLIN);
        p.configure(libc::TCSANOW, |t| t.c_lflag |= libc::ICANON)?;
        expect(&p.slave, b"raw")
    });
    s.contract("devfs/ptmx/raw-binary", Scope::Portable, || {
        let mut p = Pty::open()?;
        p.raw(3, 0)?;
        p.configure(libc::TCSANOW, |t| t.c_oflag |= libc::ONLCR)?;
        p.slave.write_all(b"\0\r\n\xff")?;
        expect(&p.master, b"\0\r\n\xff")?;
        p.nonblocking()?;
        p.master.write_all(b"ab")?;
        idle(&p.slave)?;
        ensure!(read_once(&p.slave, 3)? == b"ab");
        p.master.write_all(b"\0\x04\r")?;
        expect(&p.slave, b"\0\x04\r")?;
        p.configure(libc::TCSANOW, |t| {
            t.c_iflag |= libc::INLCR | libc::ISTRIP;
            t.c_oflag |= libc::OPOST | libc::OCRNL;
        })?;
        p.master.write_all(b"\xc1\nB")?;
        expect(&p.slave, b"A\rB")?;
        p.slave.write_all(b"\r\n")?;
        expect(&p.master, b"\n\r\n")
    });
    s.contract("devfs/ptmx/flush-drain", Scope::Portable, || {
        let mut p = Pty::user()?;
        p.configure(libc::TCSANOW, |t| t.c_cc[libc::VMIN] = 8)?;
        p.master.write_all(b"x\n")?;
        ensure!(read_once(&p.slave, 16)? == b"x\n");
        p.master.write_all(b"discard\n")?;
        ensure!(poll(&p.slave, libc::POLLIN, 500)? == libc::POLLIN);
        p.configure(libc::TCSAFLUSH, |_| {})?;
        ensure!(poll(&p.slave, libc::POLLIN, 0)? == 0);
        p.configure(libc::TCSADRAIN, |_| {})
    });
    s.contract(
        "devfs/ptmx/short-buffer-nonblocking",
        Scope::Portable,
        || {
            let mut p = Pty::user()?;
            p.raw(3, 0)?;
            p.master.write_all(b"b")?;
            idle(&p.slave)?;
            ensure!(read_once(&p.slave, 1)? == b"b");
            p.nonblocking()?;
            ensure!(read_once(&p.slave, 16).unwrap_err().raw_os_error() == Some(libc::EAGAIN));
            p.master.write_all(b"c")?;
            ensure!(read_once(&p.slave, 16)? == b"c");
            p.raw(0, 1)?;
            ensure!(read_once(&p.slave, 16).unwrap_err().raw_os_error() == Some(libc::EAGAIN));
            Ok(())
        },
    );
    s.contract("devfs/ptmx/interbyte-restart", Scope::Portable, || {
        let mut p = Pty::user()?;
        p.raw(3, 2)?;
        let start = Instant::now();
        let pid = child(|| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            p.master.write_all(b"d")?;
            std::thread::sleep(std::time::Duration::from_millis(100));
            p.master.write_all(b"e")?;
            Ok(())
        })?;
        let bytes = read_once(&p.slave, 16)?;
        let elapsed = start.elapsed();
        ensure!(
            wait(pid, 0)? == 0 && bytes == b"de" && elapsed.as_millis() >= 560,
            "{bytes:?} {elapsed:?}"
        );
        Ok(())
    });
    s.case("devfs/ptmx/canonical-readv", [b"a\n", b"b\n"], || {
        let mut p = Pty::user()?;
        p.configure(libc::TCSANOW, |t| t.c_cc[libc::VMIN] = 8)?;
        p.master.write_all(b"a\nb\n")?;
        Ok(json!([p.readv()?, p.readv()?]))
    });
    for (min, time, data) in [(1, 0, &b"ab"[..]), (4, 1, b"abcd")] {
        s.case(
            format!("devfs/ptmx/readv-min{min}-time{time}"),
            data,
            move || {
                let mut p = Pty::user()?;
                p.raw(min, time)?;
                p.master.write_all(data)?;
                Ok(json!(p.readv()?))
            },
        );
    }
    for (min, time, data) in [(0, 0, &b""[..]), (0, 1, b""), (2, 1, b"a")] {
        s.case(
            format!("devfs/ptmx/read-min{min}-time{time}"),
            data,
            move || {
                let mut p = Pty::user()?;
                p.raw(min, time)?;
                p.master.write_all(data)?;
                let start = Instant::now();
                let bytes = read_once(&p.slave, 16)?;
                if time != 0 {
                    ensure!(start.elapsed().as_millis() >= 80, "early return");
                }
                Ok(json!(bytes))
            },
        );
    }
}
