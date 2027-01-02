//! Redo records reference synced append-only data in either WAL layout.
use super::{
    Changes, Commit, Extent, Kind, MAX_BYTES, Revision, invalid,
    pack::{Delta, Pack},
    wal,
};
use crate::stage::open;
use pvisor_core::persistence::Persistence;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const FORMAT: &[u8; 8] = b"PVSTOR01";
const SEGMENTED: &[u8; 8] = b"PVSTOR02";
const LEGACY: &[u8; 8] = b"PVREDO01";
const MAGIC: &[u8; 8] = b"PVREDO02";
pub(super) const MAX_RECORD: usize = 32 << 20;

pub(super) struct Storage {
    wal: PathBuf,
    segments: Option<wal::Segments>,
    root: PathBuf,
    identity: [u8; 32],
    data: File,
    _lease: File,
}

pub(super) fn check_file(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(invalid("expected private stage file"));
    }
    Ok(())
}

fn header(magic: &[u8; 8], previous: Revision) -> Vec<u8> {
    let mut bytes = magic.to_vec();
    bytes.extend(previous.number.to_le_bytes());
    bytes.extend(previous.digest);
    bytes
}

pub(super) fn encode(
    previous: Revision,
    commit: &Commit,
    changes: &Changes,
) -> io::Result<Vec<u8>> {
    let mut bytes = header(MAGIC, previous);
    bytes.extend(commit.parent.to_le_bytes());
    bytes.extend(
        commit
            .time_ms
            .ok_or_else(|| invalid("missing publication time"))?
            .to_le_bytes(),
    );
    bytes.push(match commit.kind {
        Kind::Edit => 0,
        Kind::Fork => 1,
        Kind::Baseline => 2,
        Kind::Pack(_) => 3,
        Kind::Delta(_) => 4,
    });
    if let Kind::Pack(digest) | Kind::Delta(digest) = commit.kind {
        bytes.extend(digest);
    }
    bytes.push(u8::from(commit.source.is_some()));
    if let Some(source) = commit.source {
        bytes.extend(source.number.to_le_bytes());
        bytes.extend(source.digest);
    }
    for (path, value) in changes {
        bytes.extend((path.len() as u16).to_le_bytes());
        bytes.extend(path);
        if let Some(extent) = value {
            let encoded = extent.encode()?;
            if encoded.len() == 48 {
                bytes.push(1);
            } else {
                bytes.push(2);
                bytes.extend((encoded.len() as u32).to_le_bytes());
            }
            bytes.extend(encoded);
        } else {
            bytes.push(0);
        }
        if bytes.len() + 32 > MAX_RECORD {
            return Err(invalid("stage redo exceeds 32 MiB"));
        }
    }
    bytes.extend(Sha256::digest(&bytes));
    Ok(bytes)
}

pub(super) fn receipt(parent: Revision, record: &[u8]) -> io::Result<Revision> {
    let digest = record
        .last_chunk::<32>()
        .ok_or_else(|| invalid("short stage record"))?;
    Ok(Revision {
        number: parent
            .number
            .checked_add(1)
            .ok_or_else(|| invalid("stage revision overflow"))?,
        digest: *digest,
    })
}

impl Storage {
    pub(super) fn open(stage: &Path, mode: &super::OpenMode) -> io::Result<(Self, Revision)> {
        let create = matches!(mode, super::OpenMode::Create | super::OpenMode::Segmented);
        let dir = open(stage, true)?;
        let root = stage.canonicalize()?.join("workspace");
        let wal = root.join("wal");
        let format = root.join("FORMAT");
        if create {
            fs::DirBuilder::new().mode(0o700).create(&root)?;
        }
        let workspace = open(&root, true)?;
        if create {
            fs::create_dir(&wal)?;
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(root.join("1.seg"))?
                .sync_all()?;
            let mut identity = if matches!(mode, super::OpenMode::Segmented) {
                SEGMENTED
            } else {
                FORMAT
            }
            .to_vec();
            identity.extend(uuid::Uuid::new_v4().as_bytes());
            Persistence::atomic_write(&format, &identity, 0o600).map_err(io::Error::other)?;
            dir.sync_all()?;
        }
        let lease = open(&format, false)?;
        check_file(&lease)?;
        let published = matches!(mode, super::OpenMode::Published(_));
        if !published {
            fs2::FileExt::try_lock_exclusive(&lease)?;
        }
        let (digest, segmented) = identity(&lease)?;
        if published && !segmented {
            return Err(invalid("published view requires segmented WAL"));
        }
        let genesis = Revision { number: 0, digest };
        let data = OpenOptions::new()
            .read(true)
            .append(!published)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join("1.seg"))?;
        check_file(&data)?;
        // A previous writer may have lost the final directory sync acknowledgement.
        let logs = open(&wal, true)?;
        if !published {
            logs.sync_all()?;
            workspace.sync_all()?;
        }
        Ok((
            Self {
                wal,
                segments: segmented.then(wal::Segments::default),
                root,
                identity: genesis.digest,
                data,
                _lease: lease,
            },
            genesis,
        ))
    }

    pub(super) fn segmented(&self) -> bool {
        self.segments.is_some()
    }

    pub(super) fn published_record(
        &self,
        reader: &mut wal::PackReader,
        starts: &[u64],
        number: u64,
    ) -> io::Result<Vec<u8>> {
        reader.record(&self.wal, starts, number)
    }

    pub(super) fn starts(&self) -> io::Result<Vec<u64>> {
        wal::starts(&self.wal, self.segmented())
    }

    pub(super) fn records(
        &mut self,
        start: u64,
        last: bool,
        recover: bool,
    ) -> io::Result<Vec<Vec<u8>>> {
        if let Some(segments) = &mut self.segments {
            segments.replay(&self.wal, start, last, recover)
        } else {
            Ok(vec![Self::record(&self.wal, start)?])
        }
    }

    pub(super) fn finish_replay(&self, recover: bool) -> io::Result<()> {
        if let Some(segments) = &self.segments {
            segments.finish_replay(recover)?;
        }
        Ok(())
    }

    pub(super) fn end(&self) -> io::Result<u64> {
        self.data.metadata().map(|m| m.len())
    }

    pub(super) fn available_space(&self) -> io::Result<u64> {
        fs2::available_space(&self.root)
    }

    pub(super) fn reader(&self) -> io::Result<File> {
        self.data.try_clone()
    }

    pub(super) fn check_capture_root(&self, path: &Path) -> io::Result<()> {
        let path = path.canonicalize()?;
        if self.root.starts_with(&path) || path.starts_with(&self.root) {
            return Err(invalid("stage workspace overlaps capture source"));
        }
        Ok(())
    }

    pub(super) fn publish_pack(
        &self,
        entries: &BTreeMap<Vec<u8>, Extent>,
    ) -> io::Result<([u8; 32], Pack)> {
        Pack::publish(&self.root, self.identity, entries, self.end()?)
    }

    pub(super) fn load_pack(&self, digest: [u8; 32]) -> io::Result<Pack> {
        Pack::load(&self.root, self.identity, digest, self.end()?)
    }

    pub(super) fn publish_delta(
        &mut self,
        base: Revision,
        delta: &Delta,
        bytes: &[u8],
        patch: Option<(&Pack, &[u8])>,
    ) -> io::Result<([u8; 32], Pack)> {
        self.append_data(bytes)?;
        Pack::publish_layer(
            &self.root,
            self.identity,
            &delta.entries,
            self.end()?,
            Some((base, &delta.cuts)),
            patch,
        )
    }

    pub(super) fn destination(&self, path: &Path) -> io::Result<PathBuf> {
        let path = path.canonicalize()?;
        if self.wal.parent().is_none_or(|root| path.starts_with(root)) {
            return Err(invalid("destination overlaps stage storage"));
        }
        Ok(path)
    }

    pub(super) fn read(&self, extent: &Extent) -> io::Result<Vec<u8>> {
        Self::read_data(&self.data, extent)
    }

    pub(super) fn read_data(file: &File, extent: &Extent) -> io::Result<Vec<u8>> {
        let data = Self::payload(file, extent)?;
        if let Some(metadata) = &extent.metadata
            && let Some(runs) = &metadata.data_runs
        {
            metadata.validate(data.len() as u64)?;
            let mut logical = vec![0; metadata.size as usize];
            let mut cursor = 0;
            for &(offset, len) in runs {
                let next = cursor + len as usize;
                logical[offset as usize..(offset + len) as usize]
                    .copy_from_slice(&data[cursor..next]);
                cursor = next;
            }
            return Ok(logical);
        }
        Ok(data)
    }

    pub(super) fn payload(file: &File, extent: &Extent) -> io::Result<Vec<u8>> {
        let size = file.metadata()?.len();
        if extent.length > MAX_BYTES as u64
            || extent
                .offset
                .checked_add(extent.length)
                .is_none_or(|end| end > size)
        {
            return Err(invalid("stage extent out of bounds"));
        }
        let mut data = vec![0; extent.length as usize];
        file.read_exact_at(&mut data, extent.offset)?;
        if Sha256::digest(&data).as_slice() != extent.digest {
            return Err(invalid("corrupt stage extent"));
        }
        Ok(data)
    }

    pub(super) fn copy_live<'a>(
        &mut self,
        source: &Self,
        entries: impl Iterator<Item = &'a mut Extent>,
    ) -> io::Result<()> {
        let mut copied = BTreeMap::new();
        for extent in entries {
            let key = (extent.offset, extent.length, extent.digest);
            if let Some(offset) = copied.get(&key) {
                extent.offset = *offset;
                continue;
            }
            let data = Self::payload(&source.data, extent)?;
            extent.offset = self.end()?;
            copied.insert(key, extent.offset);
            self.data.write_all(&data)?;
        }
        self.data.sync_all()
    }

    fn append_data(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !bytes.is_empty() {
            self.data.write_all(bytes)?;
            self.data.sync_all()?;
        }
        Ok(())
    }

    pub(super) fn append(
        &mut self,
        previous: Revision,
        record: &[u8],
        bytes: &[u8],
    ) -> io::Result<Revision> {
        let revision = receipt(previous, record)?;
        self.append_group(revision.number, &[record], bytes)?;
        Ok(revision)
    }

    pub(super) fn append_group(
        &mut self,
        first: u64,
        records: &[&[u8]],
        bytes: &[u8],
    ) -> io::Result<()> {
        self.append_data(bytes)?;
        if let Some(segments) = &mut self.segments {
            segments.append(&self.wal, first, records)
        } else {
            let [record] = records else {
                return Err(invalid("group requires segmented WAL"));
            };
            let file = self.wal.join(format!("{first:016x}.log"));
            Persistence::atomic_write(&file, record, 0o600).map_err(io::Error::other)
        }
    }

    pub(super) fn replay(
        &self,
        previous: Revision,
        record: &[u8],
    ) -> io::Result<(Revision, Commit, Changes)> {
        let (revision, commit, changes) = Self::decode(previous, record)?;
        for extent in changes.values().flatten() {
            Self::payload(&self.data, extent)?;
        }
        Ok((revision, commit, changes))
    }

    pub(super) fn open_pack(stage: &Path, mut expected: Revision) -> io::Result<(Vec<Pack>, File)> {
        let root = stage.canonicalize()?.join("workspace");
        open(&root, true)?;
        let format = open(&root.join("FORMAT"), false)?;
        check_file(&format)?;
        let wal = root.join("wal");
        open(&wal, true)?;
        let data = open(&root.join("1.seg"), false)?;
        check_file(&data)?;
        let (identity, segmented) = identity(&format)?;
        let starts = segmented.then(|| wal::starts(&wal, true)).transpose()?;
        let mut reader = wal::PackReader::default();
        let size = data.metadata()?.len();
        let mut layers = Vec::new();
        loop {
            let record = match &starts {
                Some(starts) => reader.record(&wal, starts, expected.number)?,
                None => Self::record(&wal, expected.number)?,
            };
            let previous = Revision {
                number: expected
                    .number
                    .checked_sub(1)
                    .ok_or_else(|| invalid("genesis has no pack"))?,
                digest: record
                    .get(16..48)
                    .ok_or_else(|| invalid("short pack receipt"))?
                    .try_into()
                    .map_err(|_| invalid("invalid predecessor"))?,
            };
            let (actual, commit, changes) = Self::decode(previous, &record)?;
            let digest = match commit.kind {
                Kind::Pack(digest) if commit.source.is_some() => digest,
                Kind::Delta(digest) => digest,
                _ => return Err(invalid("revision is not a packed baseline")),
            };
            if actual != expected || !changes.is_empty() || commit.parent >= expected.number {
                return Err(invalid("invalid pack receipt"));
            }
            let pack = Pack::load(&root, identity, digest, size)?;
            let base = pack.base;
            layers.push(pack);
            match (commit.kind, base) {
                (Kind::Pack(_), None) => return Ok((layers, data)),
                (Kind::Delta(_), Some(parent)) if parent.number == commit.parent => {
                    expected = parent
                }
                _ => return Err(invalid("pack base mismatch")),
            }
        }
    }

    fn record(wal: &Path, number: u64) -> io::Result<Vec<u8>> {
        let file = open(&wal.join(format!("{number:016x}.log")), false)?;
        check_file(&file)?;
        let mut record = Vec::new();
        file.take(MAX_RECORD as u64 + 1).read_to_end(&mut record)?;
        Ok(record)
    }

    fn decode(previous: Revision, record: &[u8]) -> io::Result<(Revision, Commit, Changes)> {
        let legacy = record.starts_with(LEGACY);
        let prefix = header(if legacy { LEGACY } else { MAGIC }, previous);
        if record.len() > MAX_RECORD
            || record.len() < prefix.len() + 32
            || !record.starts_with(&prefix)
        {
            return Err(invalid("invalid stage commit chain"));
        }
        let revision = receipt(previous, record)?;
        let body = &record[..record.len() - 32];
        if Sha256::digest(body).as_slice() != revision.digest {
            return Err(invalid("corrupt stage redo"));
        }
        let mut input = &body[prefix.len()..];
        let (parent, time_ms, kind) = if legacy {
            (previous.number, None, Kind::Edit)
        } else {
            let mut parent = [0; 8];
            let mut time = [0; 8];
            let mut tag = [0];
            input.read_exact(&mut parent)?;
            input.read_exact(&mut time)?;
            input.read_exact(&mut tag)?;
            let kind = match tag[0] {
                0 => Kind::Edit,
                1 => Kind::Fork,
                2 => Kind::Baseline,
                3 | 4 => {
                    let mut digest = [0; 32];
                    input.read_exact(&mut digest)?;
                    if tag[0] == 3 {
                        Kind::Pack(digest)
                    } else {
                        Kind::Delta(digest)
                    }
                }
                _ => return Err(invalid("invalid branch operation")),
            };
            (
                u64::from_le_bytes(parent),
                Some(u64::from_le_bytes(time)),
                kind,
            )
        };
        let mut origin = [0];
        input.read_exact(&mut origin)?;
        let source = match origin[0] {
            0 => None,
            1 => {
                let mut number = [0; 8];
                let mut digest = [0; 32];
                input.read_exact(&mut number)?;
                input.read_exact(&mut digest)?;
                Some(Revision {
                    number: u64::from_le_bytes(number),
                    digest,
                })
            }
            _ => return Err(invalid("invalid stage origin tag")),
        };
        let mut changes = Changes::new();
        while !input.is_empty() {
            let mut size = [0; 2];
            input.read_exact(&mut size)?;
            let mut name = vec![0; u16::from_le_bytes(size) as usize];
            input.read_exact(&mut name)?;
            if changes
                .last_key_value()
                .is_some_and(|(last, _)| last >= &name)
            {
                return Err(invalid("unordered or duplicate stage key"));
            }
            let mut tag = [0];
            input.read_exact(&mut tag)?;
            let value = match tag[0] {
                0 => None,
                1 => {
                    let mut bytes = [0; 48];
                    input.read_exact(&mut bytes)?;
                    Some(Extent::decode(&bytes)?)
                }
                2 if !legacy => {
                    let mut len = [0; 4];
                    input.read_exact(&mut len)?;
                    let len = u32::from_le_bytes(len) as usize;
                    if len <= 48 || len > input.len() {
                        return Err(invalid("invalid metadata record length"));
                    }
                    let (encoded, rest) = input.split_at(len);
                    input = rest;
                    Some(Extent::decode(encoded)?)
                }
                _ => return Err(invalid("bad stage edit tag")),
            };
            changes.insert(name, value);
        }
        Ok((
            revision,
            Commit {
                parent,
                time_ms,
                kind,
                source,
            },
            changes,
        ))
    }
}

fn identity(file: &File) -> io::Result<([u8; 32], bool)> {
    let mut bytes = [0; 24];
    file.read_exact_at(&mut bytes, 0)?;
    if (!bytes.starts_with(FORMAT) && !bytes.starts_with(SEGMENTED)) || file.metadata()?.len() != 24
    {
        return Err(invalid("invalid stage format"));
    }
    Ok((Sha256::digest(bytes).into(), bytes.starts_with(SEGMENTED)))
}
