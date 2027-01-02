//! Host-only immutable metadata: header, sorted fixed-size rows, raw path bytes.
use super::{Extent, MAX_BYTES, Revision, Storage, invalid, key, storage::check_file};
use crate::{core::hex_digest, stage::open};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap},
    ffi::OsStr,
    fs::{self, File},
    io::{self, BufWriter, Write},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::PermissionsExt},
    },
    path::{Path, PathBuf},
    ptr::NonNull,
    sync::Arc,
};

#[cfg(target_os = "linux")]
mod projection;

const LEGACY: &[u8; 8] = b"PVSTPK01";
const MAGIC: &[u8; 8] = b"PVSTPK02";
const DELTA: &[u8; 8] = b"PVSTDL01";
const PATCH: &[u8; 8] = b"PVSTDL02";
const MAX_PATCH_DEPTH: usize = 12;
const HEADER: usize = 48; // magic, store identity, count
const LEGACY_ROW: usize = 56;
const ROW: usize = 16; // exclusive path and value ends in the variable record area
const LIMIT: usize = 1 << 30;

/// Read-only host view of one compacted baseline. No LSM, writer lock or
/// history replay is required. Never modify or truncate published packs or
/// referenced data while in use. This view is not a guest authorization grant.
pub struct StagePack {
    layers: Vec<Pack>,
    data: File,
}

impl StagePack {
    /// Open using the trusted external receipt of a packed root, not a later
    /// edit. Verifies the referenced packs and their log records down to the
    /// full baseline, not unrelated history. Payloads are verified on read.
    pub fn open(stage: &Path, root: Revision) -> io::Result<Self> {
        let (layers, data) = Storage::open_pack(stage, root)?;
        Ok(Self { layers, data })
    }

    /// Exact parent receipt for a delta, or `None` for a full snapshot.
    pub fn delta_base(&self) -> Option<Revision> {
        self.layers[0].base
    }

    fn get(&self, name: &[u8]) -> io::Result<Option<Extent>> {
        for layer in &self.layers {
            if let Some(value) = layer.get(name)? {
                return Ok(Some(value));
            }
            if layer.masks(name) {
                break;
            }
        }
        Ok(None)
    }

    /// Number of visible entries, including the root for tree captures.
    /// Counting a delta traverses the merged path index.
    pub fn len(&self) -> usize {
        if self.layers.len() == 1 {
            self.layers[0].count
        } else {
            self.paths().count()
        }
    }

    /// Whether the baseline contains no entries.
    pub fn is_empty(&self) -> bool {
        self.paths().next().is_none()
    }

    /// Iterate visible paths in raw byte order with one cursor per pack.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        let mut cursors = BinaryHeap::new();
        for (layer, pack) in self.layers.iter().enumerate() {
            if pack.count != 0 {
                cursors.push(Reverse((pack.name(0), layer, 0)));
            }
        }
        let mut previous = None;
        std::iter::from_fn(move || {
            while let Some(Reverse((name, layer, row))) = cursors.pop() {
                let pack = &self.layers[layer];
                if row + 1 < pack.count {
                    cursors.push(Reverse((pack.name(row + 1), layer, row + 1)));
                }
                // For equal names the youngest layer sorts first.
                if previous.replace(name) != Some(name)
                    && !self.layers[..layer].iter().any(|newer| newer.masks(name))
                {
                    return Some(Path::new(OsStr::from_bytes(name)));
                }
            }
            None
        })
    }

    /// Binary-search a canonical path and verify its full contents. Absence
    /// returns `None`; malformed paths and damaged files return errors.
    pub fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        self.get(key(path)?)?
            .map(|e| {
                e.require_file()?;
                Storage::read_data(&self.data, &e)
            })
            .transpose()
    }

    /// Captured no-follow attributes, including the root at `""`. Plain
    /// content-only entries and implicit directories have no metadata.
    pub fn metadata(&self, path: &Path) -> io::Result<Option<super::StageMetadata>> {
        let name = super::namespace::lookup_key(path)?;
        Ok(self
            .get(name)?
            .and_then(|e| e.metadata.map(|m| (*m).clone())))
    }
}

struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping is read-only, has no thread affinity and remains
// owned until the last borrow ends. Published pack inodes are never rewritten.
unsafe impl Send for Mapping {}
// SAFETY: concurrent readers only borrow immutable bytes; unmapping requires exclusive ownership.
unsafe impl Sync for Mapping {}

impl Mapping {
    fn new(file: &File) -> io::Result<Self> {
        let len = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
        if !(HEADER..=LIMIT).contains(&len) {
            return Err(invalid("invalid stage pack size"));
        }
        // SAFETY: the private store publishes complete immutable files only.
        // The descriptor is open for reading and the kernel pins its inode.
        let addr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let Some(ptr) = NonNull::new(addr.cast()) else {
            // SAFETY: successful mapping at address zero cannot back a Rust slice.
            unsafe { libc::munmap(addr, len) };
            return Err(invalid("null stage mapping"));
        };
        Ok(Self { ptr, len })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the map spans len initialized bytes and outlives this borrow.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this is the unique owner of the original mapping.
        unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

// Flatten row references when opening a patch, not on every lookup.
#[derive(Clone)]
struct SharedRow {
    map: Arc<Mapping>,
    start: usize,
    split: usize,
    end: usize,
}

impl SharedRow {
    fn name(&self) -> &[u8] {
        &self.map.bytes()[self.start..self.split]
    }
}

pub(super) struct Pack {
    map: Arc<Mapping>,
    digest: [u8; 32],
    depth: usize,
    total_bytes: usize,
    shared: Vec<SharedRow>,
    pub(super) base: Option<Revision>,
    cuts: BTreeSet<Vec<u8>>,
    table: usize,
    count: usize,
    strings: usize,
    row_size: usize,
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Delta {
    pub entries: BTreeMap<Vec<u8>, Extent>,
    // A cut hides the inherited name and subtree. A directory at the same
    // name turns a whiteout into an opaque directory.
    pub cuts: BTreeSet<Vec<u8>>,
}

fn masked(cuts: &BTreeSet<Vec<u8>>, name: &[u8]) -> bool {
    !cuts.is_empty()
        && (cuts.contains(&[][..])
            || cuts.contains(name)
            || name
                .iter()
                .enumerate()
                .any(|(i, c)| *c == b'/' && cuts.contains(&name[..i])))
}

impl Delta {
    pub(super) fn prune(&mut self) {
        // Ancestors sort before descendants. One cut hides the entire subtree.
        for name in std::mem::take(&mut self.cuts) {
            if !masked(&self.cuts, &name) {
                self.cuts.insert(name);
            }
        }
    }
}

fn filename(directory: &Path, digest: &[u8; 32]) -> PathBuf {
    directory.join(format!("{}.pack", hex_digest(digest)))
}

fn integer(bytes: &[u8]) -> io::Result<usize> {
    let word = bytes
        .try_into()
        .map_err(|_| invalid("invalid stage pack integer"))?;
    usize::try_from(u64::from_le_bytes(word)).map_err(io::Error::other)
}

impl Pack {
    pub(super) fn encoded_len(&self) -> usize {
        self.total_bytes
    }

    pub(super) fn retention_map(&self) -> Vec<u8> {
        if self.depth >= MAX_PATCH_DEPTH || self.count > super::MAX_EDITS {
            return Vec::new();
        }
        vec![0; self.count.div_ceil(8)]
    }

    pub(super) fn publish(
        root: &Path,
        identity: [u8; 32],
        entries: &BTreeMap<Vec<u8>, Extent>,
        data_len: u64,
    ) -> io::Result<([u8; 32], Self)> {
        Self::publish_layer(root, identity, entries, data_len, None, None)
    }

    pub(super) fn publish_layer(
        root: &Path,
        identity: [u8; 32],
        entries: &BTreeMap<Vec<u8>, Extent>,
        data_len: u64,
        delta: Option<(Revision, &BTreeSet<Vec<u8>>)>,
        patch: Option<(&Pack, &[u8])>,
    ) -> io::Result<([u8; 32], Self)> {
        let directory = root.join("packs");
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let parent = open(&directory, true)?;
        open(root, true)?.sync_all()?;
        let mut temp = tempfile::NamedTempFile::new_in(&directory)?;
        let mut hash = Sha256::new();
        {
            let mut writer = BufWriter::new(temp.as_file_mut());
            let mut write = |bytes: &[u8]| -> io::Result<()> {
                hash.update(bytes);
                writer.write_all(bytes)
            };
            let typed = delta.is_some() || entries.values().any(|e| e.metadata.is_some());
            let row_size = if typed { ROW } else { LEGACY_ROW };
            write(if patch.is_some() {
                PATCH
            } else if delta.is_some() {
                DELTA
            } else if typed {
                MAGIC
            } else {
                LEGACY
            })?;
            write(&identity)?;
            write(&(entries.len() as u64).to_le_bytes())?;
            let mut strings = HEADER + entries.len() * row_size;
            if let Some((base, cuts)) = delta {
                write(&base.number.to_le_bytes())?;
                write(&base.digest)?;
                if let Some((previous, retained)) = patch {
                    write(&previous.digest)?;
                    write(retained)?;
                    strings += 32 + retained.len();
                }
                write(&(cuts.len() as u64).to_le_bytes())?;
                strings += 48;
                for name in cuts {
                    strings += 2 + name.len();
                    if strings > LIMIT {
                        return Err(invalid("oversize delta pack"));
                    }
                    write(&(name.len() as u16).to_le_bytes())?;
                    write(name)?;
                }
            }
            let mut end = 0usize;
            for (name, extent) in entries {
                end += name.len();
                if strings + end > LIMIT {
                    return Err(invalid("stage pack exceeds 1 GiB"));
                }
                write(&(end as u64).to_le_bytes())?;
                let value = extent.encode()?;
                if typed {
                    end += value.len();
                    if strings + end > LIMIT {
                        return Err(invalid("stage pack exceeds 1 GiB"));
                    }
                    write(&(end as u64).to_le_bytes())?;
                } else {
                    write(&value)?;
                }
            }
            for (name, extent) in entries {
                write(name)?;
                if typed {
                    write(&extent.encode()?)?;
                }
            }
            writer.flush()?;
        }
        let digest = hash.finalize().into();
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o400))?;
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(filename(&directory, &digest)) {
            Ok(_) => {}
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.error),
        }
        parent.sync_all()?;
        let pack = Self::load_at(root, identity, digest, data_len, patch.map(|p| p.0), 0)?;
        Ok((digest, pack))
    }

    pub(super) fn load(
        root: &Path,
        identity: [u8; 32],
        digest: [u8; 32],
        data_len: u64,
    ) -> io::Result<Self> {
        Self::load_at(root, identity, digest, data_len, None, 0)
    }

    fn load_at(
        root: &Path,
        identity: [u8; 32],
        digest: [u8; 32],
        data_len: u64,
        cached: Option<&Pack>,
        depth: usize,
    ) -> io::Result<Self> {
        let directory = root.join("packs");
        open(&directory, true)?;
        let file = open(&filename(&directory, &digest), false)?;
        check_file(&file)?;
        if file.metadata()?.permissions().mode() & 0o222 != 0 {
            return Err(invalid("writable stage pack"));
        }
        let map = Arc::new(Mapping::new(&file)?);
        let bytes = map.bytes();
        let patch = bytes.starts_with(PATCH);
        let row_size = if bytes.starts_with(MAGIC) || bytes.starts_with(DELTA) || patch {
            ROW
        } else if bytes.starts_with(LEGACY) {
            LEGACY_ROW
        } else {
            return Err(invalid("unknown stage pack format"));
        };
        if bytes[8..40] != identity || Sha256::digest(bytes).as_slice() != digest {
            return Err(invalid("stage pack identity or digest mismatch"));
        }
        let count = integer(&bytes[40..HEADER])?;
        let mut table = HEADER;
        let mut cuts = BTreeSet::new();
        let mut base = None;
        let mut inherited = Vec::new();
        let mut total_bytes = map.len;
        let mut patch_depth = 0;
        if bytes.starts_with(DELTA) || patch {
            let mut input = &bytes[HEADER..];
            use std::io::Read;
            let mut number = [0; 8];
            let mut digest = [0; 32];
            let mut size = [0; 8];
            input.read_exact(&mut number)?;
            input.read_exact(&mut digest)?;
            base = Some(Revision {
                number: u64::from_le_bytes(number),
                digest,
            });
            if patch {
                if depth >= MAX_PATCH_DEPTH || count > super::MAX_EDITS {
                    return Err(invalid("excessive upper patch"));
                }
                let mut source = [0; 32];
                input.read_exact(&mut source)?;
                let loaded;
                let prior = match cached {
                    Some(p) if p.digest == source => p,
                    _ => {
                        loaded = Self::load_at(root, identity, source, data_len, None, depth + 1)?;
                        &loaded
                    }
                };
                if prior.base != base
                    || prior.depth >= MAX_PATCH_DEPTH
                    || prior.count > super::MAX_EDITS
                {
                    return Err(invalid("invalid upper patch source"));
                }
                patch_depth = prior.depth + 1;
                total_bytes = total_bytes.saturating_add(prior.total_bytes);
                let (bits, rest) = input
                    .split_at_checked(prior.count.div_ceil(8))
                    .ok_or_else(|| invalid("truncated upper patch"))?;
                input = rest;
                for (byte, bits) in bits.iter().enumerate() {
                    for bit in 0..8 {
                        if bits & (1 << bit) == 0 {
                            continue;
                        }
                        let i = byte * 8 + bit;
                        if i >= prior.count || !prior.masks(prior.name(i)) {
                            return Err(invalid("invalid retained upper row"));
                        }
                        inherited.push(prior.share(i));
                    }
                }
                if inherited.is_empty() || inherited.len() + count > super::MAX_EDITS {
                    return Err(invalid("invalid retained upper count"));
                }
            }
            input.read_exact(&mut size)?;
            for _ in 0..integer(&size)? {
                let mut len = [0; 2];
                input.read_exact(&mut len)?;
                let (name, rest) = input
                    .split_at_checked(u16::from_le_bytes(len) as usize)
                    .ok_or_else(|| invalid("truncated delta cut"))?;
                super::namespace::lookup_key(Path::new(OsStr::from_bytes(name)))?;
                if cuts
                    .last()
                    .is_some_and(|last: &Vec<u8>| last.as_slice() >= name)
                {
                    return Err(invalid("unordered delta cuts"));
                }
                cuts.insert(name.to_vec());
                input = rest;
            }
            table = bytes.len() - input.len();
        }
        if count > (bytes.len() - table) / row_size {
            return Err(invalid("truncated stage pack table"));
        }
        let strings = table + count * row_size;
        let names = &bytes[strings..];
        let mut start = 0;
        let mut last = None;
        for row in bytes[table..strings].chunks_exact(row_size) {
            let end = integer(&row[..8])?;
            let name = names
                .get(start..end)
                .ok_or_else(|| invalid("invalid stage pack path range"))?;
            let (value, next) = if row_size == ROW {
                let next = integer(&row[8..])?;
                (
                    names
                        .get(end..next)
                        .ok_or_else(|| invalid("invalid pack metadata range"))?,
                    next,
                )
            } else {
                (&row[8..], end)
            };
            let extent = Extent::decode(value)?;
            if base.is_some() && !extent.directory() && !masked(&cuts, name) {
                return Err(invalid("delta leaf does not mask inherited subtree"));
            }
            if !name.is_empty() || !extent.directory() {
                key(Path::new(OsStr::from_bytes(name)))?;
            }
            if last >= Some(name)
                || extent.length > MAX_BYTES as u64
                || extent
                    .offset
                    .checked_add(extent.length)
                    .is_none_or(|end| end > data_len)
            {
                return Err(invalid("invalid stage pack row"));
            }
            last = Some(name);
            start = next;
        }
        if start != names.len() {
            return Err(invalid("unreferenced stage pack bytes"));
        }
        let mut pack = Self {
            map,
            digest,
            depth: patch_depth,
            total_bytes,
            shared: Vec::new(),
            base,
            cuts,
            table,
            count,
            strings,
            row_size,
        };
        if patch {
            let mut merged = Vec::with_capacity(count + inherited.len());
            let mut inline = 0;
            for row in inherited {
                while inline < count && pack.name(inline) < row.name() {
                    merged.push(pack.share(inline));
                    inline += 1;
                }
                if inline < count && pack.name(inline) == row.name() {
                    return Err(invalid("duplicate upper patch row"));
                }
                pack.cuts.insert(row.name().to_vec());
                merged.push(row);
            }
            merged.extend((inline..count).map(|i| pack.share(i)));
            pack.count = merged.len();
            pack.shared = merged;
        }
        Ok(pack)
    }

    fn share(&self, i: usize) -> SharedRow {
        if !self.shared.is_empty() {
            return self.shared[i].clone();
        }
        SharedRow {
            map: self.map.clone(),
            start: if i == 0 {
                self.strings
            } else {
                self.offset(i - 1, 8)
            },
            split: self.offset(i, 0),
            end: self.offset(i, 8),
        }
    }

    fn row(&self, i: usize) -> &[u8] {
        let offset = self.table + i * self.row_size;
        &self.map.bytes()[offset..offset + self.row_size]
    }

    fn offset(&self, i: usize, field: usize) -> usize {
        let mut word = [0; 8];
        word.copy_from_slice(&self.row(i)[field..field + 8]);
        self.strings + u64::from_le_bytes(word) as usize
    }

    fn name(&self, i: usize) -> &[u8] {
        if !self.shared.is_empty() {
            return self.shared[i].name();
        }
        let start = if i == 0 {
            self.strings
        } else {
            self.offset(i - 1, if self.row_size == ROW { 8 } else { 0 })
        };
        &self.map.bytes()[start..self.offset(i, 0)]
    }

    fn value(&self, i: usize) -> io::Result<Extent> {
        if !self.shared.is_empty() {
            let row = &self.shared[i];
            return Extent::decode(&row.map.bytes()[row.split..row.end]);
        }
        let bytes = if self.row_size == ROW {
            &self.map.bytes()[self.offset(i, 0)..self.offset(i, 8)]
        } else {
            &self.row(i)[8..]
        };
        Extent::decode(bytes)
    }

    fn lower_bound(&self, name: &[u8]) -> usize {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.name(mid) < name {
                lo = mid + 1
            } else {
                hi = mid
            }
        }
        lo
    }

    pub(super) fn get(&self, name: &[u8]) -> io::Result<Option<Extent>> {
        Ok(self.find(name)?.map(|(_, value)| value))
    }

    pub(super) fn find(&self, name: &[u8]) -> io::Result<Option<(usize, Extent)>> {
        let i = self.lower_bound(name);
        if i == self.count || self.name(i) != name {
            return Ok(None);
        }
        Ok(Some((i, self.value(i)?)))
    }

    pub(super) fn masks(&self, name: &[u8]) -> bool {
        masked(&self.cuts, name)
    }

    pub(super) fn merge(&self, delta: &mut Delta) -> io::Result<()> {
        delta.entries.retain(|name, _| !self.masks(name));
        delta.cuts.extend(self.cuts.iter().cloned());
        self.extend(&[], &mut delta.entries)
    }

    pub(super) fn extend(
        &self,
        prefix: &[u8],
        entries: &mut BTreeMap<Vec<u8>, Extent>,
    ) -> io::Result<()> {
        for i in self.lower_bound(prefix)..self.count {
            let name = self.name(i);
            if !name.starts_with(prefix) {
                break;
            }
            entries.insert(name.to_vec(), self.value(i)?);
        }
        Ok(())
    }

    pub(super) fn verify(&self, entries: &BTreeMap<Vec<u8>, Extent>) -> io::Result<()> {
        if entries.len() != self.count {
            return Err(invalid("stage pack differs from source revision"));
        }
        for (i, (name, extent)) in entries.iter().enumerate() {
            if self.name(i) != name || &self.value(i)? != extent {
                return Err(invalid("stage pack differs from source revision"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[rstest::rstest]
#[case::count_overflow(40, u64::MAX)]
#[case::path_out_of_bounds(HEADER, 100)]
#[case::empty_path(HEADER, 0)]
#[case::extent_overflow(HEADER + 8, u64::MAX)]
#[case::oversize_file(HEADER + 16, MAX_BYTES as u64 + 1)]
fn malformed_pack_with_matching_digest_fails_before_lookup(
    #[case] offset: usize,
    #[case] value: u64,
) -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let entries = BTreeMap::from([(
        b"file".to_vec(),
        Extent {
            offset: 0,
            length: 1,
            digest: [1; 32],
            metadata: None,
        },
    )]);
    let (digest, pack) = Pack::publish(root.path(), [0; 32], &entries, 1)?;
    let mut bytes = pack.map.bytes().to_vec();
    drop(pack);
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    let changed = Sha256::digest(&bytes).into();
    assert_ne!(changed, digest);
    let path = filename(&root.path().join("packs"), &changed);
    fs::write(&path, bytes)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o400))?;
    assert!(Pack::load(root.path(), [0; 32], changed, 1).is_err());
    Ok(())
}
