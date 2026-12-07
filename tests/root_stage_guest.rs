use std::{
    fs, io,
    os::fd::AsRawFd,
    path::Path,
    thread,
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn syncfs(fd: i32) -> i32;
}

fn main() -> io::Result<()> {
    let wal = fs::read_to_string("/proc/cmdline")?
        .split_ascii_whitespace()
        .any(|word| word == "PVISOR_ROOT_WAL=1");
    assert_eq!(fs::read("/work/source")?, b"original");
    if Path::new("/work/restart").try_exists()? {
        assert!(!wal);
        assert!(!Path::new("/deleted").try_exists()?);
        assert!(!Path::new("/recreated/last").try_exists()?);
        assert_eq!(fs::read("/recreated/new")?, b"root only");
        assert!(!Path::new("/work/volume-only").try_exists()?);
        println!("RESTART_OK");
        return Ok(());
    }
    assert!(wal, "fresh RNGK root stage did not enable WAL");
    for dir in ["/deleted", "/recreated"] {
        let last = Path::new(dir).join("last");
        assert_eq!(fs::read(&last)?, b"image");
        fs::remove_file(last)?;
        fs::remove_dir(dir)?;
    }
    fs::create_dir("/recreated")?;
    fs::write("/recreated/new", b"root only")?;
    fs::write("/work/source", b"edited")?;
    fs::write("/work/volume-only", b"volume only")?;
    let root = fs::File::open("/")?;
    if unsafe { syncfs(root.as_raw_fd()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if Path::new("/work/observe").try_exists()? {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !Path::new("/work/observed").try_exists()? {
            assert!(Instant::now() < deadline, "host did not retain checkpoint");
            thread::sleep(Duration::from_millis(25));
        }
    }
    println!("CHECKPOINT_OK");
    Ok(())
}
