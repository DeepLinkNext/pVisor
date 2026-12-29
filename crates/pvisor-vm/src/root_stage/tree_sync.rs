//! Flush a private WAL candidate before exposing it at the published path.
use super::*;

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

// Bound both transient descriptor use and serialized fsync work on ext4.
const MAX_SYNC_HANDLES: usize = 1024;

pub(super) fn enabled(setting: Option<&std::ffi::OsStr>) -> bool {
    setting.is_none_or(|value| value == "tree")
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
        if paths.len() == MAX_SYNC_HANDLES {
            return Ok(None);
        }
        paths.push(path);
    }
    paths.sort_unstable_by_key(|p| std::cmp::Reverse(p.components().count()));
    let files = replica.sync_files();
    if !flush(&paths, files.as_deref(), File::sync_all)? {
        return Ok(None);
    }
    Ok(Some(slot))
}

fn readable(path: &Path, flags: i32) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | flags)
        .open(path)
}

#[derive(Default)]
struct Plan {
    files: Vec<File>,
    dirs: Vec<File>,
    seen: BTreeSet<(u64, u64)>,
}

impl Plan {
    fn add_file(&mut self, path: &Path) -> io::Result<bool> {
        if self.files.len() + self.dirs.len() >= MAX_SYNC_HANDLES {
            return Ok(false);
        }
        if !path.symlink_metadata()?.is_file() {
            return Ok(false);
        }
        let file = readable(path, libc::O_NONBLOCK)?;
        let attrs = file.metadata()?;
        if !attrs.is_file() {
            return Ok(false);
        }
        if self.seen.insert((attrs.dev(), attrs.ino())) {
            self.files.push(file);
        }
        Ok(true)
    }

    fn collect(paths: &[&PathBuf], files: Option<&[PathBuf]>) -> io::Result<Option<Self>> {
        if paths.len() > MAX_SYNC_HANDLES
            || files.is_some_and(|f| f.len() > MAX_SYNC_HANDLES - paths.len())
        {
            return Ok(None);
        }
        let mut plan = Self::default();
        for path in paths {
            plan.dirs.push(readable(path, libc::O_DIRECTORY)?);
        }
        if let Some(files) = files {
            for path in files {
                if !plan.add_file(path)? {
                    return Ok(None);
                }
            }
        } else {
            let mut remaining = MAX_ENTRIES;
            for path in paths {
                for item in fs::read_dir(path)? {
                    let item = item?;
                    if remaining == 0 {
                        return Ok(None);
                    }
                    remaining -= 1;
                    let kind = item.file_type()?;
                    if !kind.is_dir() && (!kind.is_file() || !plan.add_file(&item.path())?) {
                        return Ok(None);
                    }
                }
            }
        }
        Ok(Some(plan))
    }
}

fn flush(
    paths: &[&PathBuf],
    files: Option<&[PathBuf]>,
    sync: impl Fn(&File) -> io::Result<()>,
) -> io::Result<bool> {
    // Pin the complete plan before issuing the first irreversible sync.
    let plan = match Plan::collect(paths, files) {
        Ok(Some(plan)) => plan,
        Ok(None) => return Ok(false),
        Err(e)
            if e.kind() == io::ErrorKind::PermissionDenied
                || matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) =>
        {
            return Ok(false)
        }
        Err(e) => return Err(e),
    };
    for handle in plan.files.iter().chain(&plan.dirs) {
        sync(handle)?;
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
    #[case::default_on(None, true)]
    #[case::explicit_tree(Some("tree"), true)]
    #[case::explicit_volume(Some("volume"), false)]
    #[case::unknown_keeps_volume(Some("other"), false)]
    fn fork_barrier_selection(#[case] value: Option<&str>, #[case] tree: bool) {
        assert_eq!(super::enabled(value.map(std::ffi::OsStr::new)), tree);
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
        replica.begin_incremental_sync();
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
        assert_eq!(replica.sync_files().unwrap(), [visible.join("alias")]);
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
        assert!(last.active.as_ref().unwrap().sync_files().is_none());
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
        assert!(flush(&[&path], None, |file| {
            order.borrow_mut().push(file.metadata()?.is_dir());
            Ok(())
        })?);
        assert_eq!(*order.borrow(), [false, true]);
        let fail = flush(&[&path], None, |_| {
            Err(io::Error::from_raw_os_error(libc::EIO))
        });
        assert_eq!(fail.unwrap_err().raw_os_error(), Some(libc::EIO));
        Ok(())
    }

    #[rstest::rstest]
    fn symlink_requires_volume_barrier_without_following_it() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        std::os::unix::fs::symlink("absent", root.path().join("link"))?;
        assert!(!flush(&[&root.path().to_path_buf()], None, |_| panic!(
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

    fn replay(replica: &mut Replica, writer: &model::wire::Writer) -> io::Result<()> {
        let bytes = writer.bytes();
        replica.advance(bytes.len(), replica.end, Versions::None, |buf, pos| {
            buf.copy_from_slice(&bytes[pos..pos + buf.len()]);
            Ok(())
        })
    }

    fn create(name: &[u8]) -> Operation {
        Operation::Create {
            directory: 2,
            name: name.to_vec(),
            mode: 0o644,
            owner: None,
        }
    }

    #[rstest::rstest]
    #[case::write(Operation::Write { object: 3, offset: 0, data: vec![9] })]
    #[case::resize(Operation::Resize { object: 3, size: 3 })]
    #[case::metadata(Operation::Chmod { object: 3, mode: 0o600 })]
    #[case::xattr(Operation::FileXattr { object: 3, name: b"user.changed".to_vec(), value: Some(vec![4]) })]
    fn incremental_sync_skips_clean_siblings(#[case] op: Operation) -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let mut replica = Replica::new(&root.template)?;
        writer.commit(create(b"first")).unwrap();
        writer.commit(create(b"second")).unwrap();
        replay(&mut replica, &writer)?;
        assert!(replica.sync_files().is_none());
        replica.begin_incremental_sync();
        writer.commit(op).unwrap();
        replay(&mut replica, &writer)?;
        let files = replica.sync_files().unwrap();
        assert_eq!(files, [replica.upper().join("first")]);
        let order = RefCell::new(Vec::new());
        let dirs = replica.sync_dirs().collect::<Vec<_>>();
        assert!(flush(&dirs, Some(&files), |f| {
            order.borrow_mut().push(f.metadata()?.ino());
            Ok(())
        })?);
        assert_eq!(
            *order.borrow(),
            [
                files[0].metadata()?.ino(),
                replica.upper().metadata()?.ino()
            ]
        );
        Ok(())
    }

    #[rstest::rstest]
    fn dirty_identity_follows_replace_link_and_last_unlink() -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let mut replica = Replica::new(&root.template)?;
        writer.commit(create(b"old")).unwrap();
        writer.commit(create(b"taken")).unwrap();
        replay(&mut replica, &writer)?;
        replica.begin_incremental_sync();
        writer
            .commit(Operation::Write {
                object: 3,
                offset: 0,
                data: b"valid".to_vec(),
            })
            .unwrap();
        replay(&mut replica, &writer)?;
        writer
            .commit(Operation::Link {
                object: 3,
                directory: 2,
                name: b"alias".to_vec(),
            })
            .unwrap();
        writer
            .commit(Operation::Rename {
                from_directory: 2,
                from: b"old".to_vec(),
                to_directory: 2,
                to: b"taken".to_vec(),
                replace: true,
                whiteout: None,
            })
            .unwrap();
        replay(&mut replica, &writer)?;
        let paths = replica.sync_files().unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(fs::read(&paths[0])?, b"valid");
        writer
            .commit(Operation::Unlink {
                directory: 2,
                name: b"alias".to_vec(),
            })
            .unwrap();
        replay(&mut replica, &writer)?;
        assert_eq!(
            replica.sync_files().unwrap(),
            [replica.upper().join("taken")]
        );
        writer
            .commit(Operation::Unlink {
                directory: 2,
                name: b"taken".to_vec(),
            })
            .unwrap();
        replay(&mut replica, &writer)?;
        assert!(replica.sync_files().unwrap().is_empty());
        assert_eq!(replica.sync_dirs().count(), 1);
        Ok(())
    }

    #[rstest::rstest]
    fn marker_creation_invalidates_the_file_list() -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let mut replica = Replica::new(&root.template)?;
        replay(&mut replica, &writer)?;
        replica.begin_incremental_sync();
        writer
            .commit(Operation::Whiteout {
                directory: 2,
                name: b"masked".to_vec(),
            })
            .unwrap();
        replay(&mut replica, &writer)?;
        assert!(replica.sync_files().is_none());
        assert!(replica.upper().join(".wh.masked").is_file());
        Ok(())
    }

    #[rstest::rstest]
    fn preflight_rejects_late_symlinks_and_oversized_plans_before_any_sync() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().to_owned();
        let good = path.join("data");
        let bad = path.join("link");
        File::create_new(&good)?;
        std::os::unix::fs::symlink(&good, &bad)?;
        assert!(!flush(&[&path], Some(&[good.clone(), bad]), |_| panic!(
            "partial tree sync"
        ))?);
        assert!(!flush(
            &[&path],
            Some(&vec![good; MAX_SYNC_HANDLES]),
            |_| panic!("oversized tree")
        )?);
        Ok(())
    }

    #[rstest::rstest]
    fn full_scan_syncs_a_linked_inode_once_before_both_directories() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().to_owned();
        let child = path.join("child");
        fs::create_dir(&child)?;
        File::create_new(path.join("data"))?;
        fs::hard_link(path.join("data"), child.join("link"))?;
        let order = RefCell::new(Vec::new());
        assert!(flush(&[&child, &path], None, |f| {
            order.borrow_mut().push(f.metadata()?.ino());
            Ok(())
        })?);
        assert_eq!(
            *order.borrow(),
            [
                path.join("data").metadata()?.ino(),
                child.metadata()?.ino(),
                path.metadata()?.ino()
            ]
        );
        Ok(())
    }
}
