//! Pathname socket lifetime on a fresh WAL-backed guest root.

use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
};

fn main() -> std::io::Result<()> {
    for directory in ["/tmp", "/app"] {
        let path = format!("{directory}/pvisor-trajectory-replay.sock");
        let listener = UnixListener::bind(&path)?;
        assert!(fs::symlink_metadata(&path)?.file_type().is_socket());
        assert_eq!(
            UnixListener::bind(&path).unwrap_err().kind(),
            ErrorKind::AddrInUse
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o660))?;
        fs::File::open(directory)?.sync_all()?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o660);
        let mut client = UnixStream::connect(&path)?;
        let (mut peer, _) = listener.accept()?;
        fs::remove_file(&path)?;
        let replacement = UnixListener::bind(&path)?;
        client.write_all(b"A")?;
        let mut buf = [0];
        peer.read_exact(&mut buf)?;
        assert_eq!(buf, *b"A");
        let mut next = UnixStream::connect(&path)?;
        next.write_all(b"B")?;
        replacement.accept()?.0.read_exact(&mut buf)?;
        assert_eq!(buf, *b"B");
        fs::remove_file(&path)?;
    }
    println!("SOCKET_PATH_OK");
    Ok(())
}
