//! Synchronize a private root before exchange and pin the exchange directories for retries.
use super::{invalid, io, sync_volume, tree_sync, File, Replica, RootStage};
#[cfg(target_os = "linux")]
use std::path::Path;

pub(super) enum Barrier {
    Volume(File),
    ForkTree {
        slot: File,
        target: File,
    },
    #[cfg(target_os = "linux")]
    Tree {
        upper: File,
        source: File,
        target: File,
    },
}

impl Barrier {
    pub(super) fn prepare(
        root: &RootStage,
        replica: &mut Replica,
        incremental: bool,
    ) -> io::Result<Self> {
        let parent = root
            .target
            .parent()
            .ok_or_else(|| invalid("missing WAL target parent"))?;
        let target = File::open(parent)?;
        if root.template.fork_root.is_some() {
            if root.tree_sync && incremental {
                if let Some(slot) = tree_sync::prepare(replica)? {
                    return Ok(Self::ForkTree { slot, target });
                }
            }
            return Ok(Self::Volume(target));
        }
        #[cfg(target_os = "linux")]
        {
            use nix::sys::statfs::fstatfs;
            // EXT, XFS, Btrfs and tmpfs support directory fsync.
            let magic = fstatfs(&target)?.filesystem_type().0 as u64;
            if matches!(magic, 0xef53 | 0x5846_5342 | 0x9123_683e | 0x0102_1994) {
                if let Some((upper, source)) = linux::prepare(&replica.upper(), magic == 0xef53)? {
                    return Ok(Self::Tree {
                        upper,
                        source,
                        target,
                    });
                }
            }
        }
        Ok(Self::Volume(target))
    }

    pub(super) fn for_retry(self) -> Self {
        // The fork spare can refresh after a failed sync. Its dirty set no
        // longer describes the accepted publication, so retry the whole volume.
        match self {
            Self::ForkTree { target, .. } => Self::Volume(target),
            other => other,
        }
    }

    pub(super) fn finish(&self) -> io::Result<()> {
        match self {
            Self::Volume(target) => sync_volume(target),
            Self::ForkTree { slot, target } => tree_sync::finish(slot, target, File::sync_all),
            #[cfg(target_os = "linux")]
            Self::Tree {
                upper,
                source,
                target,
            } => {
                // The exchange changes ".." and both directory entries.
                upper.sync_all()?;
                source.sync_all()?;
                target.sync_all()
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use nix::{
        dir::{Dir, Type},
        fcntl::{openat, AtFlags, OFlag},
        sys::stat::{fstatat, Mode},
    };
    use std::{
        fs::OpenOptions,
        os::{
            fd::AsRawFd,
            unix::fs::{MetadataExt, OpenOptionsExt},
        },
        thread,
    };

    const DIR: i32 = libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_NOATIME;
    const MAX_DEPTH: usize = 64;

    fn ordered_journal(dir: &File) -> Option<bool> {
        let dev = dir.metadata().ok()?.dev();
        let device = std::fs::read_link(format!(
            "/sys/dev/block/{}:{}",
            libc::major(dev),
            libc::minor(dev)
        ))
        .ok()?;
        let name = device.file_name()?.to_str()?;
        let options = std::fs::read_to_string(format!("/proc/fs/ext4/{name}/options")).ok()?;
        let journal = format!("/proc/fs/jbd2/{name}-8/info");
        Some(Path::new(&journal).is_file() && ordered(&options))
    }

    fn ordered(options: &str) -> bool {
        let has = |key| options.lines().any(|line| line == key);
        has("data=ordered") && has("barrier") && !has("fast_commit")
    }

    pub(super) fn prepare(path: &Path, ext: bool) -> io::Result<Option<(File, File)>> {
        let parent = path
            .parent()
            .ok_or_else(|| invalid("missing WAL source parent"))?;
        let open = |p| OpenOptions::new().read(true).custom_flags(DIR).open(p);
        let (upper, source) = match open(path).and_then(|dir| Ok((dir, open(parent)?))) {
            Ok(pair) => pair,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => return Ok(None),
            Err(err) => return Err(err),
        };
        let mut links = None;
        if !flush(&upper, MAX_DEPTH, &File::sync_all, &mut || {
            *links.get_or_insert_with(|| ext && ordered_journal(&upper) == Some(true))
        })? {
            return Ok(None);
        }
        if links == Some(true) {
            // Pin a directory transaction after all inline link metadata changes.
            // Its fsync waits for that journal commit before exchange.
            tempfile::tempdir_in(parent)?.close()?;
            source.sync_all()?;
        }
        Ok(Some((upper, source)))
    }

    const BATCH: usize = 256;
    const WORKERS: usize = 16;
    type Entry = (usize, File);

    fn flush_group(
        files: &[Entry],
        sync: &(impl Fn(&File) -> io::Result<()> + Sync),
    ) -> io::Result<()> {
        let run = |chunk: &[Entry]| chunk.iter().try_for_each(|(_, file)| sync(file));
        if files.len() < 4 {
            return run(files);
        }
        if files[0].0 == 0 {
            // Start writeback together. Only fsync on these same descriptors
            // establishes durability and reports asynchronous write errors.
            for (_, file) in files {
                // SAFETY: the borrowed descriptor remains open throughout the batch.
                let rc = unsafe {
                    libc::sync_file_range(file.as_raw_fd(), 0, 0, libc::SYNC_FILE_RANGE_WRITE)
                };
                if rc != 0 {
                    let err = io::Error::last_os_error();
                    match err.raw_os_error() {
                        Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM) => break,
                        _ => return Err(err),
                    }
                }
            }
        }
        thread::scope(|scope| {
            let mut workers = Vec::new();
            let mut chunks = files.chunks(files.len().div_ceil(WORKERS));
            let first = chunks.next().unwrap();
            let mut result = Ok(());
            for chunk in chunks {
                match thread::Builder::new().spawn_scoped(scope, move || run(chunk)) {
                    Ok(worker) => workers.push(worker),
                    Err(_) => result = result.and(run(chunk)),
                }
            }
            result = result.and(run(first));
            for worker in workers {
                result = result.and(
                    worker
                        .join()
                        .unwrap_or_else(|_| Err(io::Error::other("WAL sync worker panicked"))),
                );
            }
            result
        })
    }

    // Enqueue directories only after their children. Earlier batches are complete,
    // and within this batch regular files precede directories from deepest to root.
    fn drain(
        pending: &mut Vec<Entry>,
        sync: &(impl Fn(&File) -> io::Result<()> + Sync),
    ) -> io::Result<()> {
        pending.sort_unstable_by_key(|(level, _)| *level);
        for group in pending.chunk_by(|a, b| a.0 == b.0) {
            flush_group(group, sync)?;
        }
        pending.clear();
        Ok(())
    }

    fn flush(
        dir: &File,
        depth: usize,
        sync: &(impl Fn(&File) -> io::Result<()> + Sync),
        allow_inline: &mut dyn FnMut() -> bool,
    ) -> io::Result<bool> {
        let mut pending = Vec::new();
        if !walk(dir, depth, &mut pending, sync, allow_inline)? {
            return Ok(false);
        }
        drain(&mut pending, sync)?;
        Ok(true)
    }

    // Only the unpublished replica is walked. Bound descriptor and stack use,
    // and use a volume barrier for objects that cannot be synced individually.
    fn walk(
        dir: &File,
        depth: usize,
        pending: &mut Vec<Entry>,
        sync: &(impl Fn(&File) -> io::Result<()> + Sync),
        allow_inline: &mut dyn FnMut() -> bool,
    ) -> io::Result<bool> {
        if depth == 0 {
            return Ok(false);
        }
        let entries = Dir::from_fd(dir.try_clone()?.into())?;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let directory = match entry.file_type() {
                Some(Type::Directory) => true,
                Some(Type::File) => false,
                Some(Type::Symlink) if allow_inline() => {
                    let st = fstatat(dir, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
                    if st.st_mode & libc::S_IFMT != libc::S_IFLNK
                        || !(1..60).contains(&st.st_size)
                        || st.st_blocks != 0
                    {
                        return Ok(false);
                    }
                    continue;
                }
                _ => return Ok(false),
            };
            let mut flags =
                OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_RDONLY;
            if directory {
                flags |= OFlag::O_DIRECTORY | OFlag::O_NOATIME;
            }
            if pending.len() == BATCH {
                drain(pending, sync)?;
            }
            let open = || openat(dir, name, flags, Mode::empty());
            let mut fd = open();
            if matches!(fd, Err(nix::errno::Errno::EMFILE)) && !pending.is_empty() {
                drain(pending, sync)?;
                fd = open();
            }
            let child = match fd {
                Ok(fd) => File::from(fd),
                Err(nix::errno::Errno::EACCES | nix::errno::Errno::EPERM) => return Ok(false),
                Err(err) => return Err(err.into()),
            };
            if directory {
                if !walk(&child, depth - 1, pending, sync, allow_inline)? {
                    return Ok(false);
                }
            } else {
                pending.push((0, child));
            }
        }
        if pending.len() == BATCH {
            drain(pending, sync)?;
        }
        pending.push((depth, dir.try_clone()?));
        Ok(true)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{
            fs,
            os::unix::fs::{symlink, MetadataExt},
            sync::Mutex,
        };

        fn flush(
            dir: &File,
            depth: usize,
            sync: &(impl Fn(&File) -> io::Result<()> + Sync),
        ) -> io::Result<bool> {
            super::flush(dir, depth, sync, &mut || false)
        }

        #[rstest::rstest]
        #[case::inline(59, true, true)]
        #[case::external(60, true, false)]
        #[case::unknown_journal(3, false, false)]
        fn link_barrier_never_opens_target(
            #[case] size: usize,
            #[case] allowed: bool,
            #[case] accepted: bool,
        ) -> io::Result<()> {
            let tree = tempfile::tempdir()?;
            let path = tree.path().join("link");
            symlink("x".repeat(size), &path)?;
            let inline = path.symlink_metadata()?.blocks() == 0;
            let root = File::open(tree.path())?;
            let ok = super::flush(
                &root,
                MAX_DEPTH,
                &|fd| {
                    assert!(fd.metadata()?.is_dir());
                    Ok(())
                },
                &mut || allowed,
            )?;
            assert_eq!(ok, accepted && inline);
            Ok(())
        }

        #[rstest::rstest]
        #[case::ordered("barrier\ndata=ordered\n", true)]
        #[case::no_barrier("data=ordered\n", false)]
        #[case::writeback("barrier\ndata=writeback\n", false)]
        #[case::fast("barrier\ndata=ordered\nfast_commit\n", false)]
        fn journal_options(#[case] options: &str, #[case] expected: bool) {
            assert_eq!(ordered(options), expected);
        }

        #[rstest::rstest]
        #[case::success(false)]
        #[case::writeback_error(true)]
        fn syncs_children_before_parents_and_propagates_io_errors(
            #[case] fail: bool,
        ) -> io::Result<()> {
            let tree = tempfile::tempdir()?;
            let root = File::open(tree.path())?;
            let sub = tree.path().join("sub");
            fs::create_dir(&sub)?;
            let file = sub.join("file");
            fs::write(&file, b"data")?;
            let seen = Mutex::new(Vec::new());
            let result = flush(&root, MAX_DEPTH, &|fd| {
                let meta = fd.metadata()?;
                seen.lock().unwrap().push(meta.ino());
                if fail && meta.is_file() {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                Ok(())
            });
            let mut expected = vec![fs::metadata(file)?.ino()];
            if fail {
                assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
            } else {
                assert!(result?);
                expected.extend([fs::metadata(sub)?.ino(), root.metadata()?.ino()]);
            }
            assert_eq!(seen.into_inner().unwrap(), expected);
            Ok(())
        }

        #[rstest::rstest]
        #[case::boundary(BATCH, false)]
        #[case::tail(BATCH + 1, false)]
        #[case::worker_error(BATCH, true)]
        fn batch_sync_checks_worker_results_before_parent(
            #[case] count: usize,
            #[case] fail: bool,
        ) -> io::Result<()> {
            let tree = tempfile::tempdir()?;
            for i in 0..count {
                fs::write(tree.path().join(i.to_string()), b"x")?;
            }
            let main = thread::current().id();
            let seen = Mutex::new(Vec::new());
            let result = flush(&File::open(tree.path())?, MAX_DEPTH, &|file| {
                let meta = file.metadata()?;
                if fail && thread::current().id() != main {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                let mut seen = seen.lock().unwrap();
                if meta.is_dir() {
                    assert!(!fail);
                    assert_eq!(seen.len(), count);
                }
                seen.push(meta.ino());
                Ok(())
            });
            if fail {
                assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
            } else {
                assert!(result?);
                let mut seen = seen.into_inner().unwrap();
                seen.sort_unstable();
                seen.dedup();
                assert_eq!(seen.len(), count + 1);
            }
            Ok(())
        }

        #[rstest::rstest]
        fn sibling_directories_wait_for_children_and_finish_before_root() -> io::Result<()> {
            let tree = tempfile::tempdir()?;
            let root = File::open(tree.path())?;
            let ino = root.metadata()?.ino();
            for i in 0..8 {
                let path = tree.path().join(i.to_string());
                fs::create_dir(&path)?;
                fs::write(path.join("data"), b"x")?;
            }
            let calls = Mutex::new((0, 0, 0));
            assert!(flush(&root, MAX_DEPTH, &|fd| {
                let meta = fd.metadata()?;
                let mut c = calls.lock().unwrap();
                if meta.ino() == ino {
                    assert_eq!(*c, (8, 8, 0));
                    c.2 += 1;
                } else if meta.is_dir() {
                    assert_eq!(c.0, 8);
                    c.1 += 1;
                } else {
                    c.0 += 1;
                }
                Ok(())
            })?);
            assert_eq!(calls.into_inner().unwrap(), (8, 8, 1));
            Ok(())
        }

        #[rstest::rstest]
        #[case::link(true)]
        #[case::depth_limit(false)]
        fn volume_fallback_never_follows_links_or_unbounded_paths(
            #[case] link: bool,
        ) -> io::Result<()> {
            let tree = tempfile::tempdir()?;
            let path = tree.path().join("child");
            if link {
                symlink(tree.path(), path)?;
            } else {
                fs::create_dir(path)?;
            }
            let depth = if link { MAX_DEPTH } else { 1 };
            assert!(!flush(&File::open(tree.path())?, depth, &|_| panic!(
                "unexpected sync"
            ))?);
            Ok(())
        }
    }
}
