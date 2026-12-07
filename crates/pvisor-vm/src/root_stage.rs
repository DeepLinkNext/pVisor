//! Commit guest WAL batches to independently replaceable root uppers.
#[allow(dead_code)]
#[path = "../../../pvisor-kernel/kernel/core/src/fs/fs_impls/virtiofs/wal_namespace.rs"]
mod model;
include!("root_stage/replay.rs");
#[path = "root_stage/batch.rs"]
mod batch;
use batch::Replica;

#[derive(Default)]
struct Publication {
    end: usize,
    mapped: Vec<u8>,
    active: Option<Replica>,
    spare: Option<Replica>,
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

    pub(crate) fn commit_batch(&self, window: &File) -> io::Result<()> {
        let mut last = self.cursor.lock().unwrap();
        let end = published_end(window, last.end, true)?;
        if last.end == end {
            return Ok(());
        }
        let mut candidate = match last.spare.take() {
            Some(spare) => spare,
            None => Replica::new(self)?,
        };
        // Freeze accepted mapped bytes. The tail beyond the mapping is an immutable host spool.
        let old_len = last.mapped.len();
        let size = end.min(crate::vmm::ram::WAL_WINDOW_SIZE - 4096);
        last.mapped.resize(size, 0);
        let apply = |replica: &mut Replica, mapped: &[u8]| {
            replica.advance(end, |buf, offset| {
                let copied = buf.len().min(mapped.len().saturating_sub(offset));
                if copied > 0 {
                    buf[..copied].copy_from_slice(&mapped[offset..offset + copied]);
                }
                window.read_exact_at(&mut buf[copied..], 4096 + (offset + copied) as u64)
            })
        };
        let result = window
            .read_exact_at(&mut last.mapped[old_len..], 4096 + old_len as u64)
            .and_then(|()| apply(&mut candidate, &last.mapped))
            .and_then(|()| exchange(&candidate.upper(), &self.target));
        if let Err(err) = result {
            last.mapped.truncate(old_len);
            return Err(err);
        }
        last.end = end;
        // The retired upper is now private. Bring it to the same cursor before the next batch.
        let retired = last.active.replace(candidate);
        let refresh = || -> io::Result<Replica> {
            let mut spare = match retired {
                Some(spare) => {
                    exchange(&last.active.as_ref().unwrap().upper(), &spare.upper())?;
                    spare
                }
                None => Replica::new(self)?,
            };
            apply(&mut spare, &last.mapped)?;
            Ok(spare)
        };
        match refresh() {
            Ok(spare) => last.spare = Some(spare),
            Err(err) => {
                log::warn!("root WAL committed; rebuild private replica on next batch: {err}")
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> io::Result<(tempfile::TempDir, RootStage, model::wire::Writer)> {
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
        let writer = model::wire::Writer::new(view, 64 * 1024);
        Ok((temp, root, writer))
    }

    #[rstest::rstest]
    fn checkpoint_keeps_the_last_publication_on_failure_and_retries() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let target = &root.target;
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
        root.commit_batch(&file)?;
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
        assert!(root.commit_batch(&file).is_err());
        assert!(target.join(".wh.rebuilt").is_file());
        assert!(!target.join("new").exists());
        file.write_all_at(&writer.bytes()[first..], 4096 + first as u64)?;
        root.commit_batch(&file)?;
        root.commit_batch(&file)?;
        assert!(target.join("new/.wh..wh..opq").is_file());
        assert!(target.join(".wh.rebuilt").is_file());
        Ok(())
    }
    #[rstest::rstest]
    fn alternating_batches_reuse_uppers_and_retry_after_partial_application() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let window = tempfile::tempfile()?;
        let publish = |bytes: &[u8]| -> io::Result<()> {
            window.write_all_at(bytes, 4096)?;
            window.write_all_at(&(bytes.len() as u64).to_le_bytes(), 0)?;
            root.commit_batch(&window)
        };
        let id = match writer
            .commit(Operation::Create {
                directory: 2,
                name: b"data".to_vec(),
                mode: 0o640,
                owner: Some((42, 43)),
            })
            .unwrap()
        {
            Outcome::Created(id) => id,
            _ => unreachable!(),
        };
        writer
            .commit(Operation::Link {
                directory: 2,
                name: b"alias".to_vec(),
                object: id,
            })
            .unwrap();
        let mut ids = Vec::new();
        for byte in 0..5u8 {
            writer
                .commit(Operation::Write {
                    object: id,
                    offset: u64::from(byte),
                    data: vec![byte],
                })
                .unwrap();
            publish(writer.bytes())?;
            let data = root.target.join("data");
            let ino = fs::metadata(&data)?.ino();
            ids.push(ino);
            assert_eq!(fs::metadata(root.target.join("alias"))?.ino(), ino);
            assert_eq!(fs::read(&data)?, (0..=byte).collect::<Vec<_>>());
            assert_eq!(
                guest_stat::read(&data)?.as_deref(),
                Some(b"42:43:0640".as_slice())
            );
        }
        assert_ne!(ids[0], ids[1]);
        assert_eq!(ids[0..3], ids[2..5]);
        let end = writer.bytes().len();
        writer
            .commit(Operation::Resize {
                object: id,
                size: 1,
            })
            .unwrap();
        writer
            .commit(Operation::Write {
                object: id,
                offset: 4,
                data: vec![9],
            })
            .unwrap();
        let bytes = writer.bytes();
        assert!(bytes.len() > end);
        assert!(publish(&bytes[..bytes.len() - 1]).is_err());
        assert_eq!(fs::read(root.target.join("data"))?, [0, 1, 2, 3, 4]);
        publish(bytes)?;
        assert_eq!(fs::read(root.target.join("alias"))?, [0, 0, 0, 0, 9]);
        Ok(())
    }

    #[rstest::rstest]
    fn advanced_replica_reads_only_new_frames() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let mut replica = Replica::new(&root)?;
        let mut start = 0;
        for byte in b'a'..=b'f' {
            writer
                .commit(Operation::Create {
                    directory: 2,
                    name: vec![byte],
                    mode: 0o644,
                    owner: None,
                })
                .unwrap();
            let bytes = writer.bytes();
            let mut read = 0;
            replica.advance(bytes.len(), |buf, offset| {
                assert_eq!(offset, start + read);
                buf.copy_from_slice(&bytes[offset..offset + buf.len()]);
                read += buf.len();
                Ok(())
            })?;
            assert_eq!(read, bytes.len() - start);
            start = bytes.len();
        }
        Ok(())
    }
    #[rstest::rstest]
    fn retired_tree_failure_cannot_uncommit_a_batch() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let window = tempfile::tempfile()?;
        for (i, &name) in b"abc".iter().enumerate() {
            writer
                .commit(Operation::Mkdir {
                    directory: 2,
                    name: vec![name],
                    mode: 0o750,
                    owner: None,
                })
                .unwrap();
            window.write_all_at(writer.bytes(), 4096)?;
            window.write_all_at(&(writer.bytes().len() as u64).to_le_bytes(), 0)?;
            if i == 1 {
                let state = root.cursor.lock().unwrap();
                let retired_slot = state.active.as_ref().unwrap().upper();
                fs::rename(&retired_slot, retired_slot.with_file_name("unavailable"))?;
            }
            root.commit_batch(&window)?;
            assert_eq!(fs::read_dir(&root.target)?.count(), i + 1);
            let state = root.cursor.lock().unwrap();
            assert_eq!(state.end, writer.bytes().len());
            assert_eq!(state.spare.is_none(), i == 1);
        }
        Ok(())
    }

    #[rstest::rstest]
    fn moving_an_opaque_subtree_between_work_and_upper_updates_markers() -> io::Result<()> {
        let (_temp, root, mut writer) = fixture()?;
        let window = tempfile::tempfile()?;
        let publish = |bytes: &[u8]| -> io::Result<()> {
            window.write_all_at(bytes, 4096)?;
            window.write_all_at(&(bytes.len() as u64).to_le_bytes(), 0)?;
            root.commit_batch(&window)
        };
        writer
            .commit(Operation::Mkdir {
                directory: 3,
                name: b"dir".to_vec(),
                mode: 0o555,
                owner: None,
            })
            .unwrap();
        writer
            .commit(Operation::Whiteout {
                directory: 4,
                name: b"old".to_vec(),
            })
            .unwrap();
        writer
            .commit(Operation::DirectoryXattr {
                directory: 4,
                name: b"user.overlay.opaque".to_vec(),
                value: Some(b"y".to_vec()),
            })
            .unwrap();
        publish(writer.bytes())?;
        for (from, to) in [(3, 2), (2, 3), (3, 2)] {
            writer
                .commit(Operation::Rename {
                    from_directory: from,
                    from: b"dir".to_vec(),
                    to_directory: to,
                    to: b"dir".to_vec(),
                    replace: false,
                })
                .unwrap();
            publish(writer.bytes())?;
            for name in [".wh.old", ".wh..wh..opq"] {
                assert_eq!(root.target.join("dir").join(name).try_exists()?, to == 2);
            }
        }
        writer
            .commit(Operation::Unlink {
                directory: 4,
                name: b"old".to_vec(),
            })
            .unwrap();
        writer
            .commit(Operation::DirectoryXattr {
                directory: 4,
                name: b"user.overlay.opaque".to_vec(),
                value: None,
            })
            .unwrap();
        publish(writer.bytes())?;
        assert_eq!(fs::read_dir(root.target.join("dir"))?.count(), 0);
        Ok(())
    }
}
