// SPDX-License-Identifier: MPL-2.0

use super::*;

pub(super) fn register(s: &mut Suite) {
    s.contract("devfs/ptmx/peer-lock", Scope::Portable, peer_lock);
    s.contract("devfs/ptmx/slave-reopen", Scope::Portable, slave_reopen);
    s.contract(
        "devfs/ptmx/canonical-count",
        Scope::Portable,
        canonical_count,
    );
    s.contract("devfs/ptmx/packet-flush", Scope::Portable, packet_flush);
    s.contract("devfs/ptmx/packet-toggle", Scope::Portable, packet_toggle);
}

fn peer(master: &File) -> io::Result<File> {
    // SAFETY: a successful peer open returns a fresh descriptor.
    unsafe {
        owned(libc::ioctl(
            master.as_raw_fd(),
            libc::TIOCGPTPEER,
            libc::O_RDWR | libc::O_NOCTTY,
        ))
    }
}

fn peer_lock() -> Result<()> {
    let mut p = Pty::user()?;
    let alias = p.master.try_clone()?;
    // SAFETY: the lock commands transfer one integer through live pointers.
    let lock = |value: i32| -> Result<()> {
        let mut state = -1i32;
        unsafe {
            ok(libc::ioctl(alias.as_raw_fd(), libc::TIOCSPTLCK, &value))?;
            ok(libc::ioctl(
                p.master.as_raw_fd(),
                libc::TIOCGPTLCK,
                &mut state,
            ))?;
        }
        ensure!(state == value, "lock={state}, requested={value}");
        Ok(())
    };
    lock(1)?;
    p.slave
        .write_all(b"locked")
        .context("write after locking")?;
    expect(&p.master, b"locked")?;
    ensure!(peer(&alias).unwrap_err().raw_os_error() == Some(libc::EIO));
    lock(0)?;
    let mut reopened = peer(&alias)?;
    p.slave.write_all(b"old").context("write after reopening")?;
    expect(&p.master, b"old")?;
    p.nonblocking()?;
    let duplicate = p.slave.try_clone()?;
    let nonblocking = |f: &File| -> Result<bool> {
        Ok(ok(unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETFL) })? & libc::O_NONBLOCK != 0)
    };
    ensure!(nonblocking(&duplicate)? && !nonblocking(&reopened)?);
    p.raw(1, 0)?;
    reopened.write_all(b"\n")?;
    expect(&p.master, b"\n")
}

fn slave_reopen() -> Result<()> {
    let Pty { master, slave } = Pty::user()?;
    let mut alias = slave.try_clone()?;
    drop(slave);
    ensure!(poll(&master, libc::POLLIN, 0)? == 0);
    alias.write_all(b"last")?;
    drop(alias);
    ensure!(poll(&master, 0, 1000)? & libc::POLLHUP != 0);
    expect(&master, b"last")?;
    ensure!(read_once(&master, 1).unwrap_err().raw_os_error() == Some(libc::EIO));
    let mut reopened = peer(&master)?;
    ensure!(poll(&master, libc::POLLIN, 0)? == 0);
    reopened.write_all(b"again")?;
    expect(&master, b"again")
}

fn canonical_count() -> Result<()> {
    let mut p = Pty::user()?;
    p.master.write_all(b"ab\npartial")?;
    // Echo through the last byte confirms the line discipline processed the input.
    expect(&p.master, b"ab\r\npartial")?;
    ensure!(available(&p.slave)? == 3);
    ensure!(read_once(&p.slave, 1)? == b"a" && available(&p.slave)? == 2);
    expect(&p.slave, b"b\n")?;
    ensure!(available(&p.slave)? == 0);
    idle(&p.slave)?;
    p.raw(1, 0)?;
    ensure!(available(&p.slave)? == 7);
    expect(&p.slave, b"partial")?;
    ensure!(available(&p.slave)? == 0);
    idle(&p.slave)
}

fn packet_mode(master: &File, enabled: bool) -> Result<()> {
    let value = i32::from(enabled);
    let mut state = -1i32;
    // SAFETY: both packet mode commands transfer a single integer.
    unsafe {
        ok(libc::ioctl(master.as_raw_fd(), libc::TIOCPKT, &value))?;
        ok(libc::ioctl(master.as_raw_fd(), libc::TIOCGPKT, &mut state))?;
    }
    ensure!(state == value);
    Ok(())
}

fn packet_flush() -> Result<()> {
    const FLUSHREAD: u8 = 1;
    const NOSTOP: u8 = 16;
    let mut p = Pty::user()?;
    p.configure(libc::TCSANOW, |t| {
        t.c_lflag &= !libc::ECHO;
        t.c_iflag |= libc::IXON;
    })?;
    packet_mode(&p.master, true)?;
    let events = libc::POLLIN | libc::POLLPRI;
    for expected in [FLUSHREAD, FLUSHREAD | NOSTOP] {
        p.master.write_all(b"discard\n")?;
        ensure!(poll(&p.slave, libc::POLLIN, 1000)? == libc::POLLIN);
        p.configure(libc::TCSAFLUSH, |t| {
            if expected & NOSTOP != 0 {
                t.c_iflag &= !libc::IXON;
            }
        })?;
        ensure!(available(&p.slave)? == 0 && poll(&p.slave, libc::POLLIN, 0)? == 0);
        ensure!(poll(&p.master, events, 1000)? == events);
        let status = read_once(&p.master, 8)?;
        ensure!(
            status == [expected],
            "status={status:?}, expected={expected}"
        );
        ensure!(poll(&p.master, events, 0)? == 0);
    }
    p.slave.write_all(b"x")?;
    expect(&p.master, b"\0x")
}

fn packet_toggle() -> Result<()> {
    let mut p = Pty::user()?;
    packet_mode(&p.master, true)?;
    p.configure(libc::TCSANOW, |t| t.c_iflag &= !libc::IXON)?;
    ensure!(poll(&p.master, libc::POLLPRI, 1000)? == libc::POLLPRI);
    packet_mode(&p.master, false)?;
    ensure!(poll(&p.master, libc::POLLIN | libc::POLLPRI, 0)? == 0);
    p.slave.write_all(b"x")?;
    expect(&p.master, b"x")?;
    packet_mode(&p.master, true)?;
    ensure!(poll(&p.master, libc::POLLIN | libc::POLLPRI, 0)? == 0);
    p.slave.write_all(b"y")?;
    expect(&p.master, b"\0y")
}
