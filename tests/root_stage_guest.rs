use std::{
    fs, io,
    os::{fd::AsRawFd, unix::fs::FileExt},
    path::Path,
    thread,
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn syncfs(fd: i32) -> i32;
}

fn commit(root: &fs::File) -> io::Result<()> {
    if unsafe { syncfs(root.as_raw_fd()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn assert_children(dir: &str, expected: &[&str]) -> io::Result<()> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    assert_eq!(names, expected, "{dir}");
    Ok(())
}

fn main() -> io::Result<()> {
    let wal = fs::read_to_string("/proc/cmdline")?
        .split_ascii_whitespace()
        .any(|word| word == "PVISOR_ROOT_WAL=1");
    let wide: Vec<_> = (0..300)
        .map(|number| format!("entry-{number:03}"))
        .collect();
    let names: Vec<_> = wide.iter().map(String::as_str).collect();
    assert_children("/wide", &names)?;
    assert_eq!(fs::read("/wide/entry-299")?, b"299");
    assert_eq!(fs::read("/work/source")?, b"original");
    if Path::new("/work/restart").try_exists()? {
        assert!(!wal);
        let mut expected = fs::read("/copy-original")?;
        expected[65534..65538].copy_from_slice(b"edit");
        assert!(
            fs::read("/copy-target")? == expected,
            "copy-up differs after restart"
        );
        assert!(!Path::new("/deleted").try_exists()?);
        assert!(!Path::new("/recreated/last").try_exists()?);
        assert_children("/recreated", &["new"])?;
        assert_eq!(fs::read("/recreated/new")?, b"root only");
        assert!(!Path::new("/work/volume-only").try_exists()?);
        assert_eq!(fs::read("/batch-alias")?, b"third");
        assert!(!Path::new("/batch-data").try_exists()?);
        println!("RESTART_OK");
        return Ok(());
    }
    assert!(wal, "fresh RNGK root stage did not enable WAL");
    for dir in ["/deleted", "/recreated"] {
        assert_children(dir, &["last"])?;
        let last = Path::new(dir).join("last");
        assert_eq!(fs::read(&last)?, b"image");
        fs::remove_file(last)?;
        assert_children(dir, &[])?;
        fs::remove_dir(dir)?;
    }
    let root = fs::File::open("/")?;
    fs::OpenOptions::new()
        .write(true)
        .open("/copy-target")?
        .write_all_at(b"edit", 65534)?;
    fs::write("/batch-data", b"first")?;
    commit(&root)?;
    fs::hard_link("/batch-data", "/batch-alias")?;
    fs::write("/batch-data", b"second")?;
    commit(&root)?;
    fs::remove_file("/batch-data")?;
    fs::write("/batch-alias", b"third")?;
    commit(&root)?;
    fs::create_dir("/recreated")?;
    fs::write("/recreated/new", b"root only")?;
    assert_children("/recreated", &["new"])?;
    fs::write("/work/source", b"edited")?;
    fs::write("/work/volume-only", b"volume only")?;
    commit(&root)?;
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
