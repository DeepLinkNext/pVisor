//! Keep guest offsets stable across fork. The mapped ABI window is private,
//! the frozen tail is shared, and new frames append to a sparse private file.
use super::*;
use sha2::{Digest, Sha256};

const IDS: u64 = 16;
const CHUNK: usize = 256 * 1024;

pub(super) struct History {
    file: File,
    pub(super) end: u64,
}

fn open_history(root: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("window"))?;
    let info = file.metadata()?;
    if !info.is_file() || info.mode() & 0o222 != 0 || info.len() < IDS + WAL_WINDOW_SIZE as u64 {
        return Err(invalid("expected read-only WAL history"));
    }
    Ok(file)
}

pub(crate) fn load_fork_window(root: &Path, window: &File) -> io::Result<(u64, u64)> {
    let source = open_history(root)?;
    let mut ids = [0; IDS as usize];
    source.read_exact_at(&mut ids, 0)?;
    let mut mapped = vec![0; WAL_WINDOW_SIZE];
    source.read_exact_at(&mut mapped, IDS)?;
    let len = source.metadata()?.len() - IDS;
    validate_window(&mapped, len)?;
    window.set_len(len)?;
    window.write_all_at(&mapped, 0)?;
    Ok((
        u64::from_le_bytes(ids[..8].try_into().unwrap()),
        u64::from_le_bytes(ids[8..].try_into().unwrap()),
    ))
}

fn validate_window(mapped: &[u8], len: u64) -> io::Result<u64> {
    let end = u64::from_le_bytes(mapped[..8].try_into().unwrap());
    let staged = end.max(WAL_MAPPED_PAYLOAD as u64);
    if mapped[8..16] != wal_abi_version().to_le_bytes()
        || staged > i64::MAX as u64
        || wal_spool_offset(staged) != len
    {
        return Err(invalid("invalid WAL fork cursor, length or ABI"));
    }
    Ok(end)
}

impl ReplicaTemplate {
    pub(super) fn read_wal(&self, window: &File, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        if self.fork_root.is_none() {
            return read_staged_wal(window, 0, offset, bytes);
        }
        let history = self.history.read().unwrap();
        let Some(history) = history.as_ref() else {
            return read_staged_wal(window, 0, offset, bytes);
        };
        let count = history.end.saturating_sub(offset).min(bytes.len() as u64) as usize;
        read_staged_wal(&history.file, IDS, offset, &mut bytes[..count])?;
        read_staged_wal(window, 0, offset + count as u64, &mut bytes[count..])
    }
}

impl RootStage {
    // The guest retains object IDs in RAM. Bind both the mapped bytes and
    // the host-only revision and object table to the same fork.
    pub(crate) fn bind_image_index(&mut self, index: &File, mapped: usize) -> io::Result<()> {
        let info = index.metadata()?;
        if !info.is_file() || info.mode() & 0o222 != 0 || mapped == 0 || mapped as u64 > info.len()
        {
            return Err(invalid("invalid read-only fork image index"));
        }
        let mut hash = Sha256::new_with_prefix((mapped as u64).to_le_bytes());
        let mut buf = vec![0; CHUNK.min(info.len() as usize)];
        let mut at = 0;
        while at < info.len() {
            let n = buf.len().min((info.len() - at) as usize);
            index.read_exact_at(&mut buf[..n], at)?;
            hash.update(&buf[..n]);
            at += n as u64;
        }
        self.image_digest = Some(hash.finalize().into());
        Ok(())
    }

    fn fork_hash(&self, header: &[u8]) -> Sha256 {
        let mut hash = Sha256::new();
        if let Some(digest) = self.image_digest {
            hash.update(b"pvisor-fork-image-v1");
            hash.update(digest);
        }
        hash.update(header);
        hash
    }

    pub(crate) fn read_wal(&self, window: &File, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        #[cfg(test)]
        if let Some(index) = &self.handoff {
            return index.read(
                window,
                offset & !WAL_CHECKPOINT_READ,
                bytes,
                offset & WAL_CHECKPOINT_READ != 0,
            );
        }
        if let Some(branch) = self.segmented.get() {
            return branch.read(self, window, offset, bytes);
        }
        self.template.read_wal(window, offset, bytes)
    }

    fn fork_root(&self) -> io::Result<&Path> {
        self.template
            .fork_root
            .as_deref()
            .ok_or_else(|| invalid("live WAL spool requires fork mode"))
    }

    fn header(&self, window: &File) -> io::Result<Vec<u8>> {
        let mut data = vec![0; IDS as usize + WAL_WINDOW_SIZE];
        data[..8].copy_from_slice(&self.template.baseline.to_le_bytes());
        data[8..16].copy_from_slice(&self.template.generation.to_le_bytes());
        window.read_exact_at(&mut data[IDS as usize..], 0)?;
        validate_window(&data[IDS as usize..], window.metadata()?.len())?;
        Ok(data)
    }

    pub(crate) fn freeze_spool(&self, window: &File, staged: u64) -> io::Result<[u8; 32]> {
        if self.segmented.get().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot capture a frozen fork upper",
            ));
        }
        let root = self.fork_root()?;
        let mut last = self.cursor.lock().unwrap();
        let end = published_end(window, last.end)?;
        if end != last.end
            || self.synced() != end as u64
            || staged != (end as u64).max(WAL_MAPPED_PAYLOAD as u64)
            || last.recovery.is_some()
        {
            return Err(invalid(
                "WAL fork requires a synced publication and unreclaimed history",
            ));
        }
        last.ready = last.wait_for_spare(REFRESH_TIMEOUT)?;
        if last.ready.is_none() {
            let mut spare = Replica::new(&self.template)?;
            if end > 0 {
                spare.apply_batch(
                    end,
                    end,
                    &last.mapped,
                    window,
                    &self.template,
                    Versions::None,
                )?;
            }
            last.ready = Some(spare);
        }
        let spare = last
            .ready
            .as_ref()
            .filter(|r| r.end == end)
            .ok_or_else(|| invalid("stale WAL checkpoint"))?;
        let mut header = self.header(window)?;
        // The private restore seed must never enter shared history.
        header[IDS as usize + model::FORK_SEED_OFFSET..IDS as usize + model::ROOT_MASK_OFFSET]
            .fill(0);
        let prefix = &header[IDS as usize + WAL_HEADER_SIZE..][..end.min(WAL_MAPPED_PAYLOAD)];
        let unchanged = match self.template.checkpoint.get().and_then(|c| c.mapped_digest) {
            Some(digest) => <[u8; 32]>::from(Sha256::digest(prefix)) == digest,
            None => prefix == last.mapped.as_slice(),
        };
        if !unchanged {
            return Err(invalid("accepted WAL prefix changed"));
        }
        let tmp = tempfile::NamedTempFile::new_in(root)?;
        tmp.as_file().write_all_at(&header, 0)?;
        let mut hash = self.fork_hash(&header);
        let mut buf = vec![0; CHUNK];
        let mut at = WAL_MAPPED_PAYLOAD as u64;
        while at < staged {
            let n = buf.len().min((staged - at) as usize);
            self.read_wal(window, at, &mut buf[..n])?;
            tmp.as_file()
                .write_all_at(&buf[..n], IDS + wal_spool_offset(at))?;
            hash.update(&buf[..n]);
            at += n as u64;
        }
        hash.update(spare.export(root)?);
        tmp.as_file()
            .set_permissions(Permissions::from_mode(0o400))?;
        let file = File::open(tmp.path())?;
        if file.metadata()?.ino() != tmp.as_file().metadata()?.ino() {
            return Err(invalid("WAL fork staging file changed"));
        }
        drop(tmp.persist(root.join("window")).map_err(|e| e.error)?);
        // Install the read path before discarding the parent's private tail.
        let mut history = self.template.history.write().unwrap();
        *history = Some(History {
            file,
            end: end as u64,
        });
        if staged > WAL_MAPPED_PAYLOAD as u64 {
            punch(
                window,
                WAL_WINDOW_SIZE as u64,
                staged - WAL_MAPPED_PAYLOAD as u64,
            )?;
        }
        Ok(hash.finalize().into())
    }

    pub(crate) fn restore_spool(&self, window: &Arc<File>, expected: [u8; 32]) -> io::Result<u64> {
        let staged = self.restore_spool_with_barrier(window, expected, Barrier::finish)?;
        self.configure_segments()?;
        Ok(staged)
    }

    pub(super) fn restore_spool_with_barrier(
        &self,
        window: &Arc<File>,
        expected: [u8; 32],
        barrier: impl FnOnce(&Barrier) -> io::Result<()>,
    ) -> io::Result<u64> {
        let file = open_history(self.fork_root()?)?;
        let header = self.header(window)?;
        let end = published_end(window, 0)? as u64;
        let len = IDS + window.metadata()?.len();
        if file.metadata()?.len() != len {
            return Err(invalid("WAL fork size mismatch"));
        }
        let mut stored = vec![0; header.len()];
        file.read_exact_at(&mut stored, 0)?;
        if stored != header {
            return Err(invalid("WAL fork header changed"));
        }
        let mut hash = self.fork_hash(&header);
        let mut buf = vec![0; CHUNK];
        let mut at = header.len() as u64;
        while at < len {
            let n = buf.len().min((len - at) as usize);
            file.read_exact_at(&mut buf[..n], at)?;
            hash.update(&buf[..n]);
            at += n as u64;
        }
        // Keep a capture-time integrity check even when replay no longer
        // needs a private copy. Exclude the mutable ABI header and padding.
        let mapped_digest = (end >= WAL_MAPPED_PAYLOAD as u64).then(|| {
            let payload = &header[IDS as usize + WAL_HEADER_SIZE..][..WAL_MAPPED_PAYLOAD];
            Sha256::digest(payload).into()
        });
        drop((header, stored, buf));
        let checkpoint = batch::Checkpoint::open(
            self.fork_root()?,
            end as usize,
            hash,
            expected,
            mapped_digest,
        )?;
        // Set the private slot after verifying the frozen header and before
        // any restored vCPU runs. A nonzero first word signals a pending seed.
        use rand::TryRngCore;
        let mut seed = [0; model::FORK_SEED_BYTES];
        while seed[..8] == [0; 8] {
            rand::rngs::OsRng
                .try_fill_bytes(&mut seed)
                .map_err(io::Error::other)?;
        }
        window.write_all_at(&seed, model::FORK_SEED_OFFSET as u64)?;
        let mut restore = crate::startup_profile::Span::new("root_wal.restore_replay", "runner");
        let replay = &self.template.replay_bytes;
        self.template
            .checkpoint
            .set(checkpoint)
            .map_err(|_| invalid("duplicate WAL checkpoint"))?;
        *self.template.history.write().unwrap() = Some(History { file, end });
        let staged = end.max(WAL_MAPPED_PAYLOAD as u64);
        self.commit_batch_with_barrier(window, staged, barrier)?;
        restore.complete(Some(replay.load(std::sync::atomic::Ordering::Relaxed)));
        Ok(staged)
    }
}
