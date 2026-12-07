//! Materialize a guest-published prefix into an independently replaceable root upper.
#[allow(dead_code)]
#[path = "../../../pvisor-kernel/kernel/core/src/fs/fs_impls/virtiofs/wal_namespace.rs"]
mod model;
include!("root_stage/replay.rs");

#[derive(Default)]
struct Publication {
    end: usize,
    mapped: Vec<u8>,
}

pub(crate) struct RootStage {
    scratch: tempfile::TempDir,
    mask: Option<String>,
    target: PathBuf,
    baseline: u64,
    generation: u64,
    cursor: std::sync::Mutex<Publication>,
}

impl RootStage {
    pub(crate) fn new(
        scratch: tempfile::TempDir,
        target: PathBuf,
        baseline: u64,
        generation: u64,
        mask: Option<String>,
    ) -> Self {
        Self {
            scratch,
            mask,
            target,
            baseline,
            generation,
            cursor: Default::default(),
        }
    }

    pub(crate) fn write_masks(&self, window: &File) -> io::Result<()> {
        if let Some(mask) = &self.mask {
            window.write_all_at(mask.as_bytes(), model::ROOT_MASK_OFFSET as u64 + 8)?;
            window.write_all_at(
                &(mask.len() as u64).to_le_bytes(),
                model::ROOT_MASK_OFFSET as u64,
            )?;
        }
        Ok(())
    }

    pub(crate) const MASK_CAPACITY: usize = model::ROOT_MASK_CAPACITY;

    pub(crate) fn supports_replay(work: &Path) -> io::Result<bool> {
        let probe = tempfile::tempdir_in(work)?;
        let directory = probe.path().join("directory");
        let file = probe.path().join("file");
        fs::create_dir(&directory)?;
        File::create_new(&file)?;
        let result = guest_stat::write_named(&directory, c"user.overlay.opaque", b"y")
            .and_then(|()| exchange(&file, &directory));
        match result {
            Ok(()) => Ok(true),
            Err(err)
                if err.kind() == io::ErrorKind::Unsupported
                    || matches!(
                        err.raw_os_error(),
                        Some(libc::ENOSYS | libc::EINVAL | libc::EPERM | libc::EACCES)
                    ) =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }

    pub(crate) fn cleanup(&self) {
        let _guard = self.cursor.lock().unwrap();
        if let Err(err) = fs::remove_dir_all(self.scratch.path()) {
            log::warn!("remove root WAL scratch: {err}");
        }
    }

    pub(crate) fn checkpoint(&self, window: &File) -> io::Result<()> {
        let mut last = self.cursor.lock().unwrap();
        let end = published_end(window, last.end, true)?;
        if last.end == end {
            return Ok(());
        }
        let scratch = tempfile::tempdir_in(self.scratch.path())?;
        let tree = scratch.path().join("tree");
        let mut stage = Stage::create(
            &self.scratch.path().join("wal"),
            &tree,
            self.baseline,
            self.generation,
            false,
        )?;
        if let Some(spec) = &self.mask {
            stage
                .view
                .set_root_masks(spec)
                .map_err(|_| invalid("invalid root exclusions"))?;
        }
        let mut cursor = 0;
        // The guest can still write its mapped pages after publication. Retain their accepted bytes.
        // Bytes beyond the mapping live in the host's append-only spool.
        let old_len = last.mapped.len();
        let size = end.min(crate::vmm::ram::WAL_WINDOW_SIZE - 4096);
        last.mapped.resize(size, 0);
        let result = (|| {
            window.read_exact_at(&mut last.mapped[old_len..], 4096 + old_len as u64)?;
            stage.replay_frames(&mut cursor, end, None, |buf, offset| {
                let copied = buf.len().min(size.saturating_sub(offset));
                if copied > 0 {
                    buf[..copied].copy_from_slice(&last.mapped[offset..offset + copied]);
                }
                window.read_exact_at(&mut buf[copied..], 4096 + (offset + copied) as u64)
            })?;
            stage.prepare_root_upper(&tree)?;
            stage.finish(cursor)?;
            exchange(&tree.join("upper"), &self.target)?;
            Ok(())
        })();
        if let Err(err) = result {
            last.mapped.truncate(old_len);
            return Err(err);
        }
        last.end = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    fn checkpoint_keeps_the_last_publication_on_failure_and_retries() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let scratch = tempfile::tempdir_in(temp.path())?;
        let base = scratch.path().join("wal");
        for name in ["upper", "work"] {
            fs::create_dir_all(base.join(name))?;
        }
        let target = temp.path().join("upper");
        fs::create_dir(&target)?;
        let root = RootStage::new(scratch, target.clone(), 1, 2, None);
        let view = Namespace::new(
            1,
            2,
            vec![1, 2, 3],
            vec![(1, b"upper".to_vec(), 1), (1, b"work".to_vec(), 2)],
            32,
        )
        .unwrap();
        let mut writer = model::wire::Writer::new(view, 64 * 1024);
        writer
            .commit(Operation::Mkdir {
                directory: 2,
                name: b"rebuilt".to_vec(),
                mode: 0o755,
                owner: None,
            })
            .unwrap();
        writer
            .commit(Operation::DirectoryXattr {
                directory: 4,
                name: b"user.overlay.opaque".to_vec(),
                value: Some(b"y".to_vec()),
            })
            .unwrap();
        writer
            .commit(Operation::Whiteout {
                directory: 3,
                name: b"tmp".to_vec(),
            })
            .unwrap();
        writer
            .commit(Operation::Exchange {
                from_directory: 2,
                from: b"rebuilt".to_vec(),
                to_directory: 3,
                to: b"tmp".to_vec(),
            })
            .unwrap();
        let file = tempfile::tempfile()?;
        file.write_all_at(writer.bytes(), 4096)?;
        let first = writer.bytes().len();
        file.write_all_at(&(first as u64).to_le_bytes(), 0)?;
        root.checkpoint(&file)?;
        assert!(target.join(".wh.rebuilt").is_file());
        assert_eq!(fs::read_dir(&target)?.count(), 1);
        // A subsequent publication cannot revise already acknowledged mapped frames.
        file.write_all_at(b"abcd", 4096)?;
        writer
            .commit(Operation::Rename {
                from_directory: 3,
                from: b"tmp".to_vec(),
                to_directory: 2,
                to: b"new".to_vec(),
                replace: false,
            })
            .unwrap();
        let end = writer.bytes().len();
        file.write_all_at(&vec![0; end - first], 4096 + first as u64)?;
        file.write_all_at(&(end as u64).to_le_bytes(), 0)?;
        assert!(root.checkpoint(&file).is_err());
        assert!(target.join(".wh.rebuilt").is_file());
        assert!(!target.join("new").exists());
        file.write_all_at(&writer.bytes()[first..], 4096 + first as u64)?;
        root.checkpoint(&file)?;
        root.checkpoint(&file)?;
        assert!(target.join("new/.wh..wh..opq").is_file());
        assert!(target.join(".wh.rebuilt").is_file());
        Ok(())
    }
}
