//! Redirect acknowledged live payloads to immutable private checkpoint inodes.
use super::*;
use model::handoff as wire;
use std::sync::{RwLock, Weak};

const BLOCK: u64 = model::WAL_BLOCK as u64;
const MAX_SLICES: usize = 1 << 20;

struct Version {
    path: PathBuf,
    pin: Arc<shared_checkpoint::SharedFile>,
}

impl Drop for Version {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct Slice {
    version: Arc<Version>,
    wal: u64,
    file: u64,
    len: u64,
}

#[derive(Default)]
struct State {
    blocks: BTreeMap<u64, Vec<Slice>>,
    versions: BTreeMap<(u64, u64), Weak<Version>>,
    slices: usize,
}

#[derive(Default)]
pub(in crate::root_stage) struct Index(RwLock<State>, std::sync::atomic::AtomicBool);

fn open(path: &Path) -> io::Result<File> {
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    #[cfg(target_os = "linux")]
    let flags = flags | libc::O_NOATIME;
    OpenOptions::new().read(true).custom_flags(flags).open(path)
}

fn word(data: &[u8], field: usize) -> u64 {
    u64::from_le_bytes(data[field * 8..][..8].try_into().unwrap())
}

impl RootStage {
    pub(crate) fn handoff_enabled(&self) -> bool {
        self.handoff.is_some()
    }

    pub(crate) fn handoff(&self, wal: &File, data: &[u8]) -> io::Result<()> {
        let index = self
            .handoff
            .as_ref()
            .ok_or_else(|| invalid("WAL handoff disabled"))?;
        if data.len() <= wire::HEADER
            || data.len() > wire::MAX_REQUEST
            || !(data.len() - wire::HEADER).is_multiple_of(wire::ENTRY)
        {
            return Err(invalid("malformed WAL handoff"));
        }
        let (through, first, end) = (word(data, 0), word(data, 1), word(data, 2));
        let mut publication = self.cursor.lock().unwrap();
        if through != self.synced()
            || through != publication.end as u64
            || first < WAL_MAPPED_PAYLOAD as u64 / BLOCK
            || first >= end
            || end > through / BLOCK
            || end - first > wire::MAX_BLOCKS as u64
        {
            return Err(invalid("unsynchronized WAL handoff"));
        }
        self.advance_recovery(&mut publication, wal, through as usize)?;
        let base = publication
            .recovery
            .as_mut()
            .filter(|r| r.end as u64 == through)
            .ok_or_else(|| invalid("no exact WAL checkpoint"))?;
        let mut state = index.0.write().unwrap();
        let entries = &data[wire::HEADER..];
        if state.blocks.range(first..end).next().is_some()
            || state.slices + entries.len() / wire::ENTRY > MAX_SLICES
        {
            return Err(invalid("overlapping or full checkpoint index"));
        }
        if state.versions.len() > state.slices + 1024 {
            state.versions.retain(|_, v| v.strong_count() > 0);
        }
        let mut blocks: BTreeMap<u64, Vec<Slice>> = BTreeMap::new();
        let mut prior = first * BLOCK;
        let mut cache: Option<(u64, Arc<Version>, File)> = None;
        let mut source = vec![0; model::CHUNK_BYTES];
        let mut target = vec![0; model::CHUNK_BYTES];
        for record in entries.as_chunks::<{ wire::ENTRY }>().0 {
            let (at, len, object, file) = (
                word(record, 0),
                word(record, 1),
                word(record, 2),
                word(record, 3),
            );
            if at < prior
                || at >= end * BLOCK
                || len == 0
                || len > model::CHUNK_BYTES as u64
                || at % BLOCK + len > BLOCK
                || file
                    .checked_add(len)
                    .is_none_or(|n| n > model::MAX_FILE_BYTES)
            {
                return Err(invalid("bad WAL handoff extent"));
            }
            prior = at + len;
            if cache.as_ref().is_none_or(|v| v.0 != object) {
                let path = base
                    .stage
                    .tree
                    .file_path(object)
                    .ok_or_else(|| io::Error::from_raw_os_error(libc::ESTALE))?;
                let pin = shared_checkpoint::SharedFile::local(&path)?;
                let version = match state.versions.get(&pin.key).and_then(Weak::upgrade) {
                    Some(v) => v,
                    None => {
                        let link = self
                            .template
                            .scratch
                            .path()
                            .join(format!("live-{}-{}", pin.key.0, pin.key.1));
                        fs::hard_link(&path, &link)?;
                        let v = Arc::new(Version { path: link, pin });
                        state.versions.insert(v.pin.key, Arc::downgrade(&v));
                        v
                    }
                };
                let fd = open(&version.path)?;
                let m = fd.metadata()?;
                if (m.dev(), m.ino()) != version.pin.key || !m.is_file() {
                    return Err(invalid("bad checkpoint inode"));
                }
                base.shared.insert(object, version.pin.clone());
                cache = Some((object, version, fd));
            }
            let (_, version, fd) = cache.as_ref().unwrap();
            let n = len as usize;
            wal.read_exact_at(&mut source[..n], wal_spool_offset(at))?;
            if let Err(e) = fd.read_exact_at(&mut target[..n], file) {
                if e.kind() != io::ErrorKind::UnexpectedEof {
                    return Err(e);
                }
                return Err(io::Error::from_raw_os_error(libc::ESTALE));
            }
            if source[..n] != target[..n] {
                return Err(io::Error::from_raw_os_error(libc::ESTALE));
            }
            blocks.entry(at / BLOCK).or_default().push(Slice {
                version: version.clone(),
                wal: at,
                file,
                len,
            });
        }
        if blocks.len() != (end - first) as usize {
            return Err(invalid("missing live WAL block"));
        }
        // Retain replacements even if the filesystem punched only part of the range.
        state.slices += entries.len() / wire::ENTRY;
        state.blocks.extend(blocks);
        punch(wal, wal_spool_offset(first * BLOCK), (end - first) * BLOCK)?;
        if std::env::var_os("PVISOR_EXPERIMENTAL_MEMORY_METRICS").is_some() {
            eprintln!(
                "pvisor-wal-handoff through={through} retired_bytes={} live_blocks={} slices={}",
                (end - first) * BLOCK,
                state.blocks.len(),
                state.slices
            );
        }
        Ok(())
    }
}

impl Index {
    pub(in crate::root_stage) fn read(
        &self,
        wal: &File,
        mut at: u64,
        mut dst: &mut [u8],
        tagged: bool,
    ) -> io::Result<()> {
        let state = self.0.read().unwrap();
        // A legacy read can already be queued at installation or its ACK can be lost.
        while !dst.is_empty() {
            let n = dst.len().min((BLOCK - at % BLOCK) as usize);
            let (buf, tail) = dst.split_at_mut(n);
            if let Some(slices) = state.blocks.get(&(at / BLOCK)) {
                buf.fill(0);
                let mut cache: Option<(&Arc<Version>, File)> = None;
                for s in slices {
                    let lo = at.max(s.wal);
                    let hi = (at + n as u64).min(s.wal + s.len);
                    if lo >= hi {
                        continue;
                    }
                    if cache
                        .as_ref()
                        .is_none_or(|(v, _)| !Arc::ptr_eq(v, &s.version))
                    {
                        cache = Some((&s.version, open(&s.version.path)?));
                    }
                    cache.as_ref().unwrap().1.read_exact_at(
                        &mut buf[(lo - at) as usize..(hi - at) as usize],
                        s.file + (lo - s.wal),
                    )?;
                }
            } else if tagged {
                return Err(invalid("unknown checkpoint token"));
            } else {
                read_staged_wal(wal, 0, at, buf)?;
            }
            at += n as u64;
            dst = tail;
        }
        if tagged
            && !self.1.load(std::sync::atomic::Ordering::Relaxed)
            && !self.1.swap(true, std::sync::atomic::Ordering::Relaxed)
            && std::env::var_os("PVISOR_EXPERIMENTAL_MEMORY_METRICS").is_some()
        {
            eprintln!("pvisor-wal-checkpoint-read first_success=1");
        }
        Ok(())
    }

    pub(in crate::root_stage) fn release(
        &self,
        wal: &File,
        start: u64,
        len: u64,
    ) -> io::Result<()> {
        let mut state = self.0.write().unwrap();
        punch(wal, wal_spool_offset(start), len)?;
        for id in start / BLOCK..(start + len) / BLOCK {
            if let Some(slices) = state.blocks.remove(&id) {
                state.slices -= slices.len();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    fn guest_preserves_private_split_and_unconfirmed_ranges() {
        let mut t = wire::Tracker::default();
        let mut request = Vec::new();
        let b = model::WAL_BLOCK;
        let _prefix = t.track(4, 4, Some(2), 0);
        let _shared = t.track(2 * b - 8, 16, Some(3), 7);
        let private = t.track(2 * b + 40, 16, None, 0);
        let _live = t.track(3 * b + 32, 100, Some(4), 0);
        let stale = t.track(3 * b + 160, 12, None, 0);
        drop(stale);
        assert!(t.next(2 * b - 1, b, &mut request).is_none());
        let range = t.next(4 * b, b, &mut request).unwrap();
        assert_eq!(range, 1..2);
        assert_eq!(word(&request, 4), 8);
        assert_eq!(t.address(b), b as u64);
        t.confirm(range);
        assert_eq!(t.address(b), wire::READ | b as u64);
        assert_eq!(t.next(4 * b, b, &mut request), Some(3..4));
        assert_eq!(request.len(), wire::HEADER + wire::ENTRY);
        assert_eq!(t.address(2 * b), (2 * b) as u64);
        t.forget(1);
        assert_eq!(t.address(b), b as u64);
        drop(private);
    }

    #[rstest]
    #[case::header(0, 68)]
    #[case::middle(101, 11)]
    #[case::boundary(256, 7)]
    #[case::tail(451, 61)]
    fn split_extents_offer_only_the_surviving_ranges(#[case] from: usize, #[case] len: usize) {
        let b = model::WAL_BLOCK;
        let at = 2 * b - 256;
        let mut t = wire::Tracker::default();
        let original = t.track(at, 512, Some(7), 400);
        let (left, middle) = if from == 0 {
            (None, original)
        } else {
            let right = t.split(&original, at + from, at + 512);
            (Some(original), right)
        };
        let _tail = (from + len < 512).then(|| t.split(&middle, at + from + len, at + 512));
        drop(middle);
        let mut buf = Vec::new();
        let mut actual = Vec::new();
        while t.next(3 * b, b, &mut buf).is_some() {
            for entry in buf[wire::HEADER..].as_chunks::<{ wire::ENTRY }>().0 {
                let offset = word(entry, 0) as usize - at;
                assert_eq!(word(entry, 2), 7);
                assert_eq!(word(entry, 3), 400 + offset as u64);
                actual.extend(offset..offset + word(entry, 1) as usize);
            }
        }
        drop(left);
        assert_eq!(actual, (0..from).chain(from + len..512).collect::<Vec<_>>());
    }

    #[rstest]
    fn single_block_retry_stops_on_transport_failure() {
        let b = model::WAL_BLOCK;
        let mut t = wire::Tracker::default();
        let pins: Vec<_> = (1..5).map(|i| t.track(i * b, 4, Some(7), 0)).collect();
        let mut buf = Vec::new();
        assert_eq!(t.next(5 * b, b, &mut buf), Some(1..5));
        let mut seen = Vec::new();
        assert!(!wire::retry_blocks(5 * b, &mut buf, |id, _| {
            seen.push(id);
            id < 2
        }));
        assert_eq!(seen, [1, 2]);
        drop(pins);
    }

    #[rstest]
    fn handoff_never_adopts_fork_history_or_disabled_sessions() -> io::Result<()> {
        let (_temp, root, _) = crate::root_stage::tests::root_fixture(true)?;
        assert!(!root.handoff_enabled());
        assert!(root.handoff(&tempfile::tempfile()?, &[0; 56]).is_err());
        Ok(())
    }

    #[rstest]
    fn checkpoint_tokens_survive_rewrites_unlink_lost_ack_and_spare_loss() -> io::Result<()> {
        let (_tmp, mut root, mut writer) =
            crate::root_stage::tests::root_fixture_with_limit(false, 4096)?;
        root.handoff = Some(Index::default());
        let wal = Arc::new(crate::vmm::ram::root_wal_window()?);
        let mut end = 0usize;
        let mut append = |op: Operation| {
            let start = end;
            let result = writer
                .commit_stream(op, |frame| {
                    let mapped = WAL_MAPPED_PAYLOAD.saturating_sub(end).min(frame.len());
                    if mapped != 0 {
                        wal.write_all_at(&frame[..mapped], (WAL_HEADER_SIZE + end) as u64)
                            .unwrap();
                    }
                    if mapped < frame.len() {
                        wal.write_all_at(&frame[mapped..], wal_spool_offset((end + mapped) as u64))
                            .unwrap();
                    }
                    end += frame.len();
                    Ok::<(), model::wire::WireError>(())
                })
                .unwrap();
            wal.write_all_at(&(end as u64).to_le_bytes(), 0).unwrap();
            (result, start, end)
        };
        let mut live = Vec::new();
        let mut tracker = wire::Tracker::default();
        let mut through = 0;
        let mut items = Vec::new();
        for i in 0..360 {
            let name = format!("file{i}").into_bytes();
            let (Outcome::Created(object), _, _) = append(Operation::Create {
                directory: 2,
                name,
                mode: 0o640,
                owner: Some((42, 43)),
            }) else {
                unreachable!()
            };
            let value = (i % 251 + 1) as u8;
            let (_, start, next) = append(Operation::Write {
                object,
                offset: 0,
                data: vec![value; model::CHUNK_BYTES],
            });
            let at = start + model::wire::WRITE_PAYLOAD_OFFSET;
            live.push(tracker.track(at, model::CHUNK_BYTES, Some(object), 0));
            items.push((object, at, value));
            through = next;
        }
        let mut buf = Vec::new();
        let first = tracker.next(through, WAL_MAPPED_PAYLOAD, &mut buf).unwrap();
        assert!(root
            .commit_batch_with_barrier(&wal, through as u64, |_| Err(io::Error::other("barrier")))
            .is_err());
        assert!(root.handoff(&wal, &buf).is_err());
        root.commit_batch(&wal, through as u64)?;
        let before = wal.metadata()?.blocks() * 512;
        let mut invalid = buf.clone();
        invalid[wire::HEADER + 24..wire::HEADER + 32].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(root.handoff(&wal, &invalid).is_err());
        let mut wrong = buf.clone();
        wrong[wire::HEADER + 16..wire::HEADER + 24].copy_from_slice(&items[0].0.to_le_bytes());
        assert!(root.handoff(&wal, &wrong).is_err());
        assert!(root.handoff(&wal, &buf[..buf.len() - 1]).is_err());
        assert_eq!(wal.metadata()?.blocks() * 512, before);
        let bad = first.start + first.len() / 2;
        let at = bad as u64 * BLOCK;
        let mut expected = vec![0; BLOCK as usize];
        root.read_wal(&wal, at, &mut expected)?;
        let mut mixed = buf.clone();
        let record = mixed[wire::HEADER..]
            .as_chunks_mut::<{ wire::ENTRY }>()
            .0
            .iter_mut()
            .find(|e| word(*e, 0) / BLOCK == bad as u64)
            .unwrap();
        record[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(
            root.handoff(&wal, &mixed).unwrap_err().raw_os_error(),
            Some(libc::ESTALE)
        );
        assert_eq!(wal.metadata()?.blocks() * 512, before);
        let mut accepted = 0;
        assert!(wire::retry_blocks(through, &mut mixed, |id, request| {
            if id == bad {
                assert_eq!(
                    root.handoff(&wal, request).unwrap_err().raw_os_error(),
                    Some(libc::ESTALE)
                );
            } else {
                root.handoff(&wal, request).unwrap();
                tracker.confirm(id..id + 1);
                accepted += 1;
            }
            true
        }));
        assert_eq!(accepted + 1, first.len());
        assert_eq!(tracker.address(at as usize), at);
        let mut actual = vec![0; BLOCK as usize];
        root.read_wal(&wal, at, &mut actual)?;
        assert_eq!(actual, expected);
        #[cfg(target_os = "linux")]
        assert_eq!(
            before - wal.metadata()?.blocks() * 512,
            accepted as u64 * BLOCK
        );
        let mut good = buf.clone();
        assert!(wire::retry_blocks(through, &mut good, |id, request| {
            if id == bad {
                root.handoff(&wal, request).unwrap();
                tracker.confirm(id..id + 1);
            }
            true
        }));
        assert!(root.handoff(&wal, &buf).is_err());
        let mut covered = first.len();
        while let Some(range) = tracker.next(through, WAL_MAPPED_PAYLOAD, &mut buf) {
            root.handoff(&wal, &buf)?;
            covered += range.len();
            tracker.confirm(range);
        }
        let after = wal.metadata()?.blocks() * 512;
        let index = root.handoff.as_ref().unwrap();
        let count = index
            .0
            .read()
            .unwrap()
            .versions
            .values()
            .filter(|v| v.strong_count() != 0)
            .count();
        assert!(count > 256);
        assert_eq!(covered, (through - WAL_MAPPED_PAYLOAD) / model::WAL_BLOCK);
        #[cfg(target_os = "linux")]
        assert_eq!(before - after, covered as u64 * BLOCK);
        eprintln!(
            "versions={count} blocks={covered} allocated_before={before} allocated_after={after}"
        );
        for &(_, pos, byte) in &items {
            let mut bytes = vec![0; model::CHUNK_BYTES];
            root.read_wal(&wal, pos as u64, &mut bytes)?;
            assert!(bytes.iter().all(|&v| v == byte));
            for delta in [0, model::CHUNK_BYTES / 2, model::CHUNK_BYTES - 1] {
                let mut seen = [0];
                root.read_wal(&wal, tracker.address(pos + delta), &mut seen)?;
                assert_eq!(seen, [byte]);
            }
        }
        let (object, pos, value) = items[100];
        let token = tracker.address(pos);
        assert_ne!(token & wire::READ, 0);
        drop(
            root.cursor
                .lock()
                .unwrap()
                .wait_for_spare(REFRESH_TIMEOUT)?
                .unwrap(),
        );
        append(Operation::Write {
            object,
            offset: 0,
            data: vec![42; 101],
        });
        let (_, _, n) = append(Operation::Resize { object, size: 16 });
        root.commit_batch(&wal, n as u64)?;
        assert_eq!(fs::read(root.target.join("file100"))?, [42; 16]);
        let (_, _, n) = append(Operation::Unlink {
            directory: 2,
            name: b"file100".to_vec(),
        });
        root.commit_batch(&wal, n as u64)?;
        let stale = buf.clone();
        assert!(root.handoff(&wal, &stale).is_err());
        let first = (WAL_MAPPED_PAYLOAD / model::WAL_BLOCK) as u64;
        root.reclaim(&wal, &first.to_le_bytes())?;
        assert!(!root.target.join("file100").exists());
        let mut old = [0; 101];
        root.read_wal(&wal, token, &mut old)?;
        assert_eq!(old, [value; 101]);
        let hints: Vec<_> = (first + 1..first + covered as u64)
            .flat_map(u64::to_le_bytes)
            .collect();
        drop(live);
        root.reclaim(&wal, &hints)?;
        assert!(root.read_wal(&wal, token, &mut old).is_err());
        let state = index.0.read().unwrap();
        assert_eq!(state.slices, 0);
        assert!(state.blocks.is_empty());
        assert!(state.versions.values().all(|v| v.strong_count() == 0));
        Ok(())
    }
}
