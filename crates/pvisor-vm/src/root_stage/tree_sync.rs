//! Flush a private WAL candidate before exposing it at the published path.
use super::*;

// A volume barrier can wait for other parents to finish unpacking their images.
// Check the actual filesystem and candidate in prepare() before narrowing the sync.
pub(super) fn enabled(setting: Option<&OsStr>) -> bool {
    cfg!(target_os = "linux") && setting.is_none_or(|value| value == "tree")
}

#[cfg(target_os = "linux")]
fn supported(dir: &File) -> io::Result<bool> {
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the descriptor is live and fstatfs initializes the buffer on success.
    if unsafe { libc::fstatfs(dir.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatfs succeeded.
    let magic = unsafe { stat.assume_init() }.f_type;
    // Serial file fsyncs on loop-backed XFS can exhaust the guest's
    // commit deadline. Keep other filesystems on the original barrier.
    Ok(i128::from(magic) == i128::from(libc::EXT4_SUPER_MAGIC))
}

#[cfg(not(target_os = "linux"))]
fn supported(_dir: &File) -> io::Result<bool> {
    Ok(false)
}

// A volume barrier remains necessary for entries we cannot safely flush by fd.
pub(super) fn prepare(replica: &mut Replica) -> io::Result<Option<File>> {
    let upper = replica.upper();
    let slot = File::open(
        upper
            .parent()
            .ok_or_else(|| invalid("missing WAL exchange parent"))?,
    )?;
    if !supported(&slot)? {
        return Ok(None);
    }
    let mut paths = Vec::new();
    for path in replica.sync_dirs() {
        if paths.len() == MAX_ENTRIES {
            return Ok(None);
        }
        paths.push(path);
    }
    paths.sort_unstable_by_key(|p| std::cmp::Reverse(p.components().count()));
    match flush(&paths, File::sync_all) {
        Ok(true) => {
            replica.dirty_dirs = Some(BTreeSet::new());
            Ok(Some(slot))
        }
        Ok(false) => Ok(None),
        Err(err) => Err(err),
    }
}

fn readable(path: &Path, flags: i32) -> io::Result<Option<File>> {
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | flags)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => Ok(None),
        Err(err) => Err(err),
    }
}

fn flush(paths: &[&PathBuf], sync: impl Fn(&File) -> io::Result<()>) -> io::Result<bool> {
    let mut remaining = MAX_ENTRIES;
    for dir in paths {
        let Some(handle) = readable(dir, libc::O_DIRECTORY)? else {
            return Ok(false);
        };
        for item in fs::read_dir(dir)? {
            let item = item?;
            if remaining == 0 {
                return Ok(false);
            }
            remaining -= 1;
            let kind = item.file_type()?;
            if kind.is_dir() {
                continue;
            }
            if !kind.is_file() {
                return Ok(false);
            }
            let Some(file) = readable(&item.path(), libc::O_NONBLOCK)? else {
                return Ok(false);
            };
            sync(&file)?;
        }
        sync(&handle)?;
    }
    Ok(true)
}

// Both exchange parents must be stable before the retired slot is reused.
pub(super) fn finish(
    slot: &File,
    parent: &File,
    sync: impl Fn(&File) -> io::Result<()>,
) -> io::Result<()> {
    sync(slot)?;
    sync(parent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[rstest::rstest]
    #[case::default(None, true)]
    #[case::explicit_tree(Some("tree"), true)]
    #[case::force_volume(Some("volume"), false)]
    #[case::unknown(Some("other"), false)]
    #[case::empty(Some(""), false)]
    fn fork_sync_selection(#[case] setting: Option<&str>, #[case] tree: bool) {
        assert_eq!(
            enabled(setting.map(OsStr::new)),
            cfg!(target_os = "linux") && tree
        );
    }

    #[rstest::rstest]
    fn work_alias_writes_include_the_published_directory() -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let mut replica = Replica::new(&root.template)?;
        let apply = |replica: &mut Replica, bytes: &[u8]| {
            replica.advance(bytes.len(), replica.end, Versions::None, |buf, pos| {
                buf.copy_from_slice(&bytes[pos..pos + buf.len()]);
                Ok(())
            })
        };
        writer
            .commit(Operation::Mkdir {
                directory: 2,
                name: b"visible".to_vec(),
                mode: 0o755,
                owner: None,
            })
            .unwrap();
        writer
            .commit(Operation::Create {
                directory: 3,
                name: b"private".to_vec(),
                mode: 0o644,
                owner: None,
            })
            .unwrap();
        writer
            .commit(Operation::Link {
                directory: 4,
                name: b"alias".to_vec(),
                object: 4,
            })
            .unwrap();
        apply(&mut replica, writer.bytes())?;
        replica.dirty_dirs = Some(BTreeSet::new());
        writer
            .commit(Operation::Write {
                object: 4,
                offset: 0,
                data: b"new".to_vec(),
            })
            .unwrap();
        apply(&mut replica, writer.bytes())?;
        let visible = replica.upper().join("visible");
        assert!(replica.sync_dirs().any(|path| *path == visible));
        assert_eq!(fs::read(visible.join("alias"))?, b"new");
        Ok(())
    }

    #[rstest::rstest]
    fn failed_exchange_sync_retries_the_volume_without_republishing() -> io::Result<()> {
        let (_temp, mut root, mut writer) = super::super::tests::root_fixture(true)?;
        root.tree_sync = true;
        writer
            .commit(Operation::Create {
                directory: 2,
                name: b"new".to_vec(),
                mode: 0o644,
                owner: None,
            })
            .unwrap();
        let window = Arc::new(tempfile::tempfile()?);
        let end = writer.bytes().len();
        window.write_all_at(writer.bytes(), WAL_HEADER_SIZE as u64)?;
        window.write_all_at(&(end as u64).to_le_bytes(), 0)?;
        let parent = File::open(root.target.parent().unwrap())?;
        let mut last = root.cursor.lock().unwrap();
        let error = root
            .publish(&mut last, &window, end, |prepared| {
                assert_eq!(
                    matches!(prepared, Barrier::ForkTree { .. }),
                    supported(&parent)?
                );
                let fail = |_: &File| Err(io::Error::from_raw_os_error(libc::EIO));
                match prepared {
                    Barrier::ForkTree { slot, target } => finish(slot, target, fail),
                    Barrier::Volume(target) => fail(target),
                    #[cfg(target_os = "linux")]
                    Barrier::Tree { .. } => panic!("fork used ordinary barrier"),
                }
            })
            .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
        assert_eq!(last.end, end);
        assert_eq!(root.synced(), 0);
        drop(last);
        let inode = root.target.join("new").metadata()?.ino();
        let mut retried = false;
        root.commit_batch_with_barrier(&window, end as u64, |retry| {
            assert!(matches!(retry, Barrier::Volume(_)));
            retried = true;
            Ok(())
        })?;
        assert!(retried);
        assert_eq!(root.synced(), end as u64);
        assert_eq!(root.target.join("new").metadata()?.ino(), inode);
        Ok(())
    }

    #[rstest::rstest]
    fn data_precedes_directory_and_errors_are_not_fallbacks() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().to_path_buf();
        File::create_new(path.join("data"))?;
        let order = RefCell::new(Vec::new());
        assert!(flush(&[&path], |file| {
            order.borrow_mut().push(file.metadata()?.is_dir());
            Ok(())
        })?);
        assert_eq!(*order.borrow(), [false, true]);
        let fail = flush(&[&path], |_| Err(io::Error::from_raw_os_error(libc::EIO)));
        assert_eq!(fail.unwrap_err().raw_os_error(), Some(libc::EIO));
        Ok(())
    }

    #[rstest::rstest]
    fn symlink_requires_volume_barrier_without_following_it() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        std::os::unix::fs::symlink("absent", root.path().join("link"))?;
        assert!(!flush(&[&root.path().to_path_buf()], |_| panic!(
            "followed link"
        ))?);
        Ok(())
    }

    #[rstest::rstest]
    #[case::slot(1)]
    #[case::target(2)]
    fn exchange_requires_both_directories(#[case] fail: usize) -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let slot = File::open(root.path())?;
        let target = File::open(root.path())?;
        let order = RefCell::new(Vec::new());
        let result = finish(&slot, &target, |dir| {
            order.borrow_mut().push(dir.as_raw_fd());
            if order.borrow().len() == fail {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
        assert_eq!(
            *order.borrow(),
            [slot.as_raw_fd(), target.as_raw_fd()][..fail]
        );
        Ok(())
    }
}
