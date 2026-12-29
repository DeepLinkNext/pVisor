//! Sparse image uppers. The native inode owns modified bytes, length and metadata.
//! Missing ranges read from the pinned image. Bridged gaps are clean upper bytes.
use crate::{OverlayCore, PRIVATE_BACKING_XATTR, backend, profile::Profile, sys};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::{self, File, FileTimes, OpenOptions},
    io::{self, Write},
    ops::Range,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub(crate) const ROOT_FORMAT: &[u8] = b"pvisor.image-delta/1";
pub(crate) const INDEX: &str = "user.pvisor.image_delta_v1";
const MIN_SIZE: u64 = 1 << 20;
const MAX_FILES: usize = 128;
const MAX_INDEX_BYTES: usize = 64 << 10;
const MERGE_AT: usize = 32;
const MAX_GAP: u64 = 512 << 10;
const CHUNK: u64 = 128 << 10;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid or unbound image delta")
}

type Ranges = Vec<Range<u64>>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    revision: String,
    path: Vec<u8>,
    size: u64,
    inherit_end: u64,
    missing: Ranges,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    bridged: Ranges,
}

impl Index {
    fn path(&self) -> &Path {
        Path::new(OsStr::from_bytes(&self.path))
    }

    fn validate(&self) -> io::Result<()> {
        OverlayCore::validate_rel(self.path())?;
        if self.path.is_empty()
            || self.path.contains(&0)
            || self.revision.is_empty()
            || self.size < MIN_SIZE
            || self.size > i64::MAX as u64
            || self.inherit_end > self.size
        {
            return Err(invalid());
        }
        for ranges in [&self.missing, &self.bridged] {
            if ranges
                .iter()
                .any(|r| r.is_empty() || r.end > self.inherit_end)
                || ranges.windows(2).any(|w| w[0].end >= w[1].start)
            {
                return Err(invalid());
            }
        }
        let mut pending = self.missing.iter().peekable();
        for gap in &self.bridged {
            while pending.next_if(|r| r.end <= gap.start).is_some() {}
            if pending.peek().is_some_and(|r| r.start < gap.end) {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn overwrite(&mut self, written: Range<u64>) -> Option<(Ranges, Ranges)> {
        if written.is_empty()
            || !self
                .missing
                .iter()
                .chain(&self.bridged)
                .any(|r| written.start < r.end && written.end > r.start)
        {
            return None;
        }
        let cut = |ranges: &mut Ranges| {
            let mut next = Vec::with_capacity(ranges.len());
            for range in ranges.iter() {
                let left = range.start..range.end.min(written.start);
                let right = range.start.max(written.end)..range.end;
                if !left.is_empty() {
                    next.push(left);
                }
                if !right.is_empty() {
                    next.push(right);
                }
            }
            std::mem::replace(ranges, next)
        };
        Some((cut(&mut self.missing), cut(&mut self.bridged)))
    }

    fn remaining(&self) -> u64 {
        self.missing
            .iter()
            .chain(&self.bridged)
            .map(|r| r.end - r.start)
            .sum()
    }

    fn shortest_gap(&self) -> Option<usize> {
        if self.missing.len() < MERGE_AT {
            return None;
        }
        self.missing
            .iter()
            .enumerate()
            .filter(|(_, r)| r.start > 0 && r.end < self.inherit_end && r.end - r.start <= MAX_GAP)
            .min_by_key(|(_, r)| r.end - r.start)
            .map(|(i, _)| i)
    }

    fn encode(&self) -> io::Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(io::Error::other)
    }
}

fn persist(file: &File, index: Option<&Index>) -> io::Result<()> {
    let fd = file.as_raw_fd();
    let name = c"user.pvisor.image_delta_v1".as_ptr();
    let result = if let Some(index) = index {
        let bytes = index.encode()?;
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(io::Error::from_raw_os_error(libc::E2BIG));
        }
        // SAFETY: the descriptor, NUL-terminated name and bytes remain live for the call.
        unsafe {
            #[cfg(target_os = "macos")]
            {
                libc::fsetxattr(fd, name, bytes.as_ptr().cast(), bytes.len(), 0, 0)
            }
            #[cfg(not(target_os = "macos"))]
            {
                libc::fsetxattr(fd, name, bytes.as_ptr().cast(), bytes.len(), 0)
            }
        }
    } else {
        // SAFETY: the file pins the descriptor across rename and unlink.
        unsafe {
            #[cfg(target_os = "macos")]
            {
                libc::fremovexattr(fd, name, 0)
            }
            #[cfg(not(target_os = "macos"))]
            {
                libc::fremovexattr(fd, name)
            }
        }
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct Base {
    root: PathBuf,
    revision: String,
    lease: backend::StableNamespaceLease,
}

fn bases(lowers: &[PathBuf]) -> io::Result<Vec<Arc<Base>>> {
    let mut result = Vec::new();
    for root in lowers {
        if let Some(lease) = backend::stable_namespace(root)?
            && let Some(revision) = lease.delta_revision()?
            && !revision.is_empty()
        {
            result.push(Arc::new(Base {
                root: root.clone(),
                revision,
                lease,
            }));
        }
    }
    Ok(result)
}

struct Pending {
    file: File,
    base: Arc<Base>,
    index: Index,
    marker_removed: bool,
}

impl Pending {
    fn clip(&mut self, len: u64) -> io::Result<()> {
        if len >= self.index.inherit_end {
            return Ok(());
        }
        let old_end = self.index.inherit_end;
        let previous = self.index.overwrite(len..old_end);
        self.index.inherit_end = len;
        if let Err(error) = persist(&self.file, Some(&self.index)) {
            if let Some(previous) = previous {
                (self.index.missing, self.index.bridged) = previous;
            }
            self.index.inherit_end = old_end;
            return Err(error);
        }
        Ok(())
    }

    fn read(&self, sink: &mut dyn Write, offset: u64, size: u32) -> io::Result<usize> {
        let end = self
            .file
            .metadata()?
            .len()
            .min(offset.saturating_add(size.into()));
        let mut at = offset;
        let mut parts = self
            .index
            .missing
            .iter()
            .filter(|r| r.end > offset)
            .peekable();
        while at < end {
            let mut next = end.min(at + CHUNK);
            if let Some(r) = parts.peek() {
                if at >= r.start {
                    next = next.min(r.end);
                    let bytes =
                        self.base
                            .lease
                            .read_base(self.index.path(), at, (next - at) as u32)?;
                    sink.write_all(&bytes)?;
                    if next == r.end {
                        parts.next();
                    }
                    at = next;
                    continue;
                }
                next = next.min(r.start);
            }
            let mut bytes = vec![0; (next - at) as usize];
            self.file.read_exact_at(&mut bytes, at)?;
            sink.write_all(&bytes)?;
            at = next;
        }
        Ok((at - offset) as usize)
    }

    fn copy_ranges(
        &self,
        ranges: &[Range<u64>],
        profile: &Profile,
        counter: &'static str,
    ) -> io::Result<()> {
        let metadata = self.file.metadata()?;
        let times = FileTimes::new()
            .set_accessed(metadata.accessed()?)
            .set_modified(metadata.modified()?);
        let result = (|| {
            for range in ranges {
                let mut at = range.start;
                let end = range.end.min(metadata.len());
                while at < end {
                    let len = (end - at).min(CHUNK);
                    let bytes = self
                        .base
                        .lease
                        .read_base(self.index.path(), at, len as u32)?;
                    self.file.write_all_at(&bytes, at)?;
                    profile.add(counter, len);
                    at += len;
                }
            }
            Ok(())
        })();
        let restored = self.file.set_times(times);
        result.and(restored)
    }

    fn bridge(&mut self, slot: usize, profile: &Profile) -> io::Result<()> {
        let gap = &self.index.missing[slot];
        self.copy_ranges(std::slice::from_ref(gap), profile, "delta_bridge_bytes")?;
        let pos = self.index.bridged.partition_point(|r| r.start < gap.start);
        self.index
            .bridged
            .insert(pos, self.index.missing.remove(slot));
        if let Err(error) = persist(&self.file, Some(&self.index)) {
            self.index
                .missing
                .insert(slot, self.index.bridged.remove(pos));
            return Err(error);
        }
        profile.add("delta_bridges", 1);
        Ok(())
    }

    fn fill(&mut self, profile: &Profile) -> io::Result<()> {
        let _span = profile.span("delta_fill");
        if self.marker_removed {
            return self.file.sync_all();
        }
        self.copy_ranges(&self.index.missing, profile, "delta_fill_bytes")?;
        self.file.sync_all()?;
        persist(&self.file, None)?;
        self.marker_removed = true;
        self.file.sync_all()?;
        profile.add("delta_promotions", 1);
        Ok(())
    }
}

/// One sparse upper inode. Always obtain it using an authorized open descriptor.
/// A completed promotion leaves all outstanding references in native mode.
pub struct DeltaFile {
    state: Mutex<Option<Pending>>,
    percent: u8,
    profile: Profile,
}

impl std::fmt::Debug for DeltaFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeltaFile")
            .field("percent", &self.percent)
            .finish_non_exhaustive()
    }
}

impl DeltaFile {
    /// Read a checked open handle's logical bytes. None leaves the sink untouched
    /// and selects ordinary FD I/O. An error can leave a verified prefix in the sink.
    pub fn read(&self, sink: &mut dyn Write, offset: u64, size: u32) -> io::Result<Option<usize>> {
        let guard = self.state.lock().map_err(|_| invalid())?;
        guard
            .as_ref()
            .map(|s| s.read(sink, offset, size))
            .transpose()
    }

    /// Serialize a native positional write with index publication and reads.
    /// The callback must write only the returned prefix and must not reenter.
    /// A successful append starts at the locked EOF. A failed optional promotion
    /// leaves the committed sparse view readable and is retried on later writes.
    pub fn write(
        &self,
        offset: u64,
        append: bool,
        write: impl FnOnce() -> io::Result<usize>,
    ) -> io::Result<usize> {
        let mut guard = self.state.lock().map_err(|_| invalid())?;
        let Some(s) = guard.as_mut() else {
            drop(guard);
            return write();
        };
        if s.marker_removed {
            s.fill(&self.profile)?;
            *guard = None;
            return write();
        }
        let len = s.file.metadata()?.len();
        s.clip(len)?;
        let start = if append { len } else { offset };
        let count = write()?;
        if count == 0 {
            return Ok(0);
        }
        let before = s.index.remaining();
        let previous = s
            .index
            .overwrite(start..start.checked_add(count as u64).ok_or_else(invalid)?);
        let remaining = s.index.remaining();
        if let Some(previous) = previous {
            if let Err(error) = persist(&s.file, Some(&s.index)) {
                self.profile.add("delta_index_fallbacks", 1);
                // The native write already completed. Try committing it as a
                // complete file before falling back to the last published view.
                if s.fill(&self.profile).is_ok() {
                    *guard = None;
                    return Ok(count);
                }
                if !s.marker_removed {
                    (s.index.missing, s.index.bridged) = previous;
                }
                return Err(error);
            }
            self.profile.add("delta_covered_bytes", before - remaining);
        }
        let target = (u128::from(s.index.inherit_end) * u128::from(self.percent)).div_ceil(100);
        if u128::from(s.index.inherit_end - remaining) >= target {
            match s.fill(&self.profile) {
                Ok(()) => *guard = None,
                Err(_) => self.profile.add("delta_promotion_retries", 1),
            }
        } else if remaining < before
            && let Some(slot) = s.index.shortest_gap()
            && s.bridge(slot, &self.profile).is_err()
        {
            // The guest write is already indexed. A partial gap still reads from the image.
            self.profile.add("delta_bridge_retries", 1);
        }
        Ok(count)
    }

    /// Fence prior truncations before native extension. Call under the adapter's
    /// exclusive inode I/O fence. A failure must abort the extension.
    pub fn before_extend(&self) -> io::Result<()> {
        let mut guard = self.state.lock().map_err(|_| invalid())?;
        if let Some(s) = guard.as_mut() {
            if s.marker_removed {
                s.file.sync_all()?;
                *guard = None;
            } else {
                s.clip(s.file.metadata()?.len())?;
            }
        }
        Ok(())
    }

    /// Fill the remaining ranges in place under the inode lock. Errors leave
    /// the old index authoritative, including across a partial fill.
    pub fn promote(&self) -> io::Result<()> {
        let mut guard = self.state.lock().map_err(|_| invalid())?;
        if let Some(s) = guard.as_mut() {
            s.fill(&self.profile)?;
            *guard = None;
        }
        Ok(())
    }

    /// Synchronize data and the index together. The caller retains the native
    /// descriptor and must also check its own writeback errors.
    pub fn sync(&self) -> io::Result<()> {
        if let Some(s) = self.state.lock().map_err(|_| invalid())?.as_ref() {
            s.file.sync_all()?;
        }
        Ok(())
    }
}

type Identity = (u64, u64);

pub(crate) struct Store {
    bases: Vec<Arc<Base>>,
    cold: bool,
    percent: u8,
    files: Mutex<HashMap<Identity, Arc<DeltaFile>>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeltaStore")
            .field("percent", &self.percent)
            .finish_non_exhaustive()
    }
}

impl Store {
    pub(crate) fn new(lowers: &[PathBuf], percent: u8, cold: bool) -> io::Result<Option<Self>> {
        if !cold && percent == 0 {
            return Ok(None);
        }
        let bases = bases(lowers)?;
        Ok((cold || !bases.is_empty()).then(|| Self {
            bases,
            cold,
            percent,
            files: Mutex::default(),
        }))
    }

    pub(crate) fn lookup(
        &self,
        path: &Path,
        meta: &fs::Metadata,
        profile: &Profile,
    ) -> io::Result<Option<Arc<DeltaFile>>> {
        let key = (meta.dev(), meta.ino());
        let mut files = self.files.lock().map_err(|_| invalid())?;
        if let Some(file) = files.get(&key) {
            return Ok(Some(file.clone()));
        }
        if !self.cold || !meta.is_file() || meta.nlink() == 0 {
            return Ok(None);
        }
        let Some(pending) = load(path, &self.bases)? else {
            return Ok(None);
        };
        let actual = pending.file.metadata()?;
        if (actual.dev(), actual.ino()) != key {
            return Err(invalid());
        }
        if files.len() >= MAX_FILES {
            // Cold owners can reload unpinned indexes, including at snapshot.
            files.retain(|_, file| Arc::strong_count(file) > 1);
            if files.len() >= MAX_FILES {
                return Err(io::Error::from_raw_os_error(libc::EMFILE));
            }
        }
        let file = Arc::new(DeltaFile {
            state: Mutex::new(Some(pending)),
            percent: if self.percent == 0 { 100 } else { self.percent },
            profile: profile.clone(),
        });
        files.insert(key, file.clone());
        profile.add("delta_reopens", 1);
        Ok(Some(file))
    }

    pub(crate) fn begin(
        &self,
        root: &Path,
        path: &Path,
        destination: &File,
        upper: &Path,
        profile: &Profile,
    ) -> io::Result<bool> {
        if self.percent == 0 {
            return Ok(false);
        }
        let Some(base) = self.bases.iter().find(|b| b.root == root) else {
            return Ok(false);
        };
        let Some(size) = base.lease.delta_size(path)? else {
            return Ok(false);
        };
        if size < MIN_SIZE {
            return Ok(false);
        }
        let index = Index {
            revision: base.revision.clone(),
            path: path.as_os_str().as_bytes().to_vec(),
            size,
            inherit_end: size,
            missing: std::iter::once(0..size).collect(),
            bridged: vec![],
        };
        if index.encode()?.len() > 1024 {
            return Ok(false);
        }
        let mut files = self.files.lock().map_err(|_| invalid())?;
        if files.len() >= MAX_FILES {
            files.retain(|_, file| Self::live(file));
            if files.len() >= MAX_FILES {
                return Ok(false);
            }
        }
        let first = files.is_empty();
        drop(files);
        let meta = destination.metadata()?;
        let file = destination.try_clone()?;
        if first {
            if let Err(err) =
                sys::set_xattr(upper, OsStr::new(PRIVATE_BACKING_XATTR), ROOT_FORMAT, 0)
            {
                if err.raw_os_error() == Some(libc::ENOTSUP) {
                    return Ok(false);
                }
                return Err(err);
            }
            File::open(upper)?.sync_all()?;
        }
        persist(&file, Some(&index))?;
        file.set_len(size)?;
        file.sync_all()?;
        self.files.lock().map_err(|_| invalid())?.insert(
            (meta.dev(), meta.ino()),
            Arc::new(DeltaFile {
                state: Mutex::new(Some(Pending {
                    file,
                    base: base.clone(),
                    index,
                    marker_removed: false,
                })),
                percent: self.percent,
                profile: profile.clone(),
            }),
        );
        profile.add("delta_files", 1);
        Ok(true)
    }

    fn live(file: &Arc<DeltaFile>) -> bool {
        let Ok(state) = file.state.try_lock() else {
            return true;
        };
        state.as_ref().is_some_and(|s| {
            Arc::strong_count(file) > 1 || !s.file.metadata().is_ok_and(|m| m.nlink() == 0)
        })
    }

    pub(crate) fn discard(&self, temporary: &Path) {
        if let Ok(meta) = fs::symlink_metadata(temporary)
            && let Ok(mut files) = self.files.lock()
        {
            files.remove(&(meta.dev(), meta.ino()));
        }
    }

    pub(crate) fn finish(&self, upper: &Path) -> io::Result<()> {
        let mut files = self.files.lock().map_err(|_| invalid())?;
        if files.is_empty()
            && crate::core::optional_metadata_xattr(upper, PRIVATE_BACKING_XATTR)?.is_none()
        {
            return Ok(());
        }
        files.retain(|_, file| Self::live(file));
        for file in files.values() {
            file.promote()?;
        }
        if self.cold {
            finish_tree(upper, &self.bases)?;
        } else {
            clear_root(upper)?;
        }
        files.clear();
        Ok(())
    }
}

fn load(path: &Path, bases: &[Arc<Base>]) -> io::Result<Option<Pending>> {
    let bytes = match sys::get_xattr(path, OsStr::new(INDEX)) {
        Ok(bytes) => bytes,
        #[cfg(target_os = "linux")]
        Err(e) if e.raw_os_error() == Some(libc::ENODATA) => return Ok(None),
        #[cfg(target_os = "macos")]
        Err(e) if e.raw_os_error() == Some(libc::ENOATTR) => return Ok(None),
        Err(e) => return Err(e),
    };
    if bytes.len() > MAX_INDEX_BYTES {
        return Err(invalid());
    }
    let index: Index = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    index.validate()?;
    let base = bases
        .iter()
        .find(|b| b.revision == index.revision)
        .ok_or_else(invalid)?;
    let id = base
        .lease
        .content_identity(index.path())?
        .ok_or_else(invalid)?;
    if id.size != index.size {
        return Err(invalid());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(invalid());
    }
    Ok(Some(Pending {
        file,
        base: base.clone(),
        index,
        marker_removed: false,
    }))
}

pub(crate) fn recover(upper: &Path, lowers: &[PathBuf]) -> io::Result<()> {
    finish_tree(upper, &bases(lowers)?)
}

fn finish_tree(upper: &Path, bases: &[Arc<Base>]) -> io::Result<()> {
    let mut dirs = vec![upper.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                dirs.push(entry.path());
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let path = entry.path();
            if let Some(mut pending) = load(&path, bases)? {
                pending.fill(&Profile::default())?;
            }
        }
    }
    clear_root(upper)
}

fn clear_root(upper: &Path) -> io::Result<()> {
    sys::remove_xattr(upper, OsStr::new(PRIVATE_BACKING_XATTR))?;
    File::open(upper)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn original() -> Index {
        Index {
            revision: "pinned".into(),
            path: b"file".to_vec(),
            size: MIN_SIZE,
            inherit_end: MIN_SIZE,
            missing: std::iter::once(0..MIN_SIZE).collect(),
            bridged: vec![],
        }
    }

    proptest! {
        #[test]
        fn image_delta_matches_byte_mask(
            changes in prop::collection::vec((0usize..80, 0usize..65), 0..100)
        ) {
            let mut index = original();
            index.inherit_end = 64;
            index.missing[0].end = 64;
            let mut mask = [true; 64];
            for (offset, len) in changes {
                mask[offset.min(64)..(offset+len).min(64)].fill(false);
                let _ = index.overwrite(offset as u64..(offset + len) as u64);
                prop_assert!(index.validate().is_ok());
                prop_assert_eq!(index.remaining(), mask.iter().filter(|b| **b).count() as u64);
                for (at, inherited) in mask.iter().enumerate() {
                    prop_assert_eq!(index.missing.iter().any(|r| r.contains(&(at as u64))), *inherited);
                }
            }
        }
    }

    #[rstest::rstest]
    #[case::escape(b"../outside", vec![0..1, 2..3])]
    #[case::absolute(b"/root", vec![0..1, 2..3])]
    #[case::nul(b"file\0name", vec![0..1, 2..3])]
    #[case::overlap(b"file", vec![0..2, 1..3])]
    #[case::outside(b"file", vec![0..2, 2..MIN_SIZE+1])]
    #[case::empty(b"file", vec![0..0, 2..3])]
    #[case::noncanonical(b"file", (0..=MERGE_AT as u64).map(|i| i..i+1).collect())]
    fn image_delta_rejects_invalid_index(#[case] path: &[u8], #[case] missing: Vec<Range<u64>>) {
        let mut index = original();
        index.path = path.to_vec();
        index.missing = missing;
        assert!(index.validate().is_err());
    }

    #[rstest::rstest]
    #[case::under_pressure_limit(MERGE_AT - 1, 2, None)]
    #[case::shortest_interior(MERGE_AT, 2, Some(3))]
    #[case::exact_limit(MERGE_AT, MAX_GAP, Some(3))]
    #[case::wide_gaps(MERGE_AT + 1, MAX_GAP + 1, None)]
    fn image_delta_bounds_gap_io(
        #[case] count: usize,
        #[case] width: u64,
        #[case] expected: Option<usize>,
    ) {
        let mut index = original();
        let mut at = 0;
        index.missing = (0..count)
            .map(|i| {
                let len = match i {
                    0 => 1,
                    3 => width,
                    _ if i == count - 1 => 1,
                    _ => MAX_GAP + 2,
                };
                let range = at..at + len;
                at = range.end + 1;
                range
            })
            .collect();
        index.size = at - 1;
        index.inherit_end = index.size;
        index.validate().unwrap();
        assert_eq!(index.shortest_gap(), expected);
    }

    #[test]
    fn image_delta_bridge_tracks_only_new_guest_bytes_across_reload() {
        let mut index = original();
        index.overwrite(1..3);
        index.overwrite(8..10);
        let legacy = index.encode().unwrap();
        assert!(!std::str::from_utf8(&legacy).unwrap().contains("bridged"));
        let mut index: Index = serde_json::from_slice(&legacy).unwrap();
        index.bridged.push(index.missing.remove(1));
        let mut index: Index = serde_json::from_slice(&index.encode().unwrap()).unwrap();
        index.validate().unwrap();
        assert_eq!(index.remaining(), MIN_SIZE - 4);
        index.overwrite(4..7);
        assert_eq!(index.bridged, [3..4, 7..8]);
        assert_eq!(index.remaining(), MIN_SIZE - 7);
        assert!(index.overwrite(4..7).is_none());
        index.overwrite(6..11);
        assert_eq!(index.remaining(), MIN_SIZE - 9);
        index.validate().unwrap();
        index.bridged.push(11..13);
        assert!(index.validate().is_err());
    }

    #[rstest::rstest]
    #[case::missing_base(false)]
    #[case::invalid_index(true)]
    fn image_delta_cold_open_checks_only_touched_files(#[case] malformed: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let upper = tmp.path().join("upper");
        let lower = tmp.path().join("lower");
        fs::create_dir(&upper).unwrap();
        fs::create_dir(&lower).unwrap();
        let path = upper.join("broken");
        let file = File::create(&path).unwrap();
        file.set_len(MIN_SIZE).unwrap();
        let other = File::create(upper.join("ordinary")).unwrap();
        sys::set_xattr(&upper, OsStr::new(PRIVATE_BACKING_XATTR), ROOT_FORMAT, 0).unwrap();
        let payload = if malformed {
            b"{".to_vec()
        } else {
            original().encode().unwrap()
        };
        sys::set_xattr(&path, OsStr::new(INDEX), &payload, 0).unwrap();
        let service = crate::service::FilesystemService::new_for_image(
            crate::OverlayLayout::new(vec![lower.clone()], lower).unwrap(),
            upper.clone(),
            tmp.path().join("work"),
            0,
        )
        .unwrap();
        assert!(
            service
                .delta_file(Path::new("ordinary"), &other.metadata().unwrap())
                .unwrap()
                .is_none()
        );
        let err = service
            .prepare_open(Path::new("broken"), libc::O_TRUNC | libc::O_WRONLY)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(file.metadata().unwrap().len(), MIN_SIZE);
        assert!(service.finish_image_deltas().is_err());
        assert_eq!(sys::get_xattr(&path, OsStr::new(INDEX)).unwrap(), payload);
        assert_eq!(
            sys::get_xattr(&upper, OsStr::new(PRIVATE_BACKING_XATTR)).unwrap(),
            ROOT_FORMAT
        );
    }

    #[test]
    fn image_delta_reopen_without_bound_revision_keeps_both_markers() {
        let root = tempfile::tempdir().unwrap();
        let upper = root.path().join("upper");
        let lower = root.path().join("lower");
        fs::create_dir(&upper).unwrap();
        fs::create_dir(&lower).unwrap();
        let path = upper.join("renamed");
        let file = File::create(&path).unwrap();
        file.set_len(MIN_SIZE).unwrap();
        sys::set_xattr(&upper, OsStr::new(PRIVATE_BACKING_XATTR), ROOT_FORMAT, 0).unwrap();
        let index = original();
        persist(&file, Some(&index)).unwrap();
        let error = OverlayCore::new(vec![lower], upper.clone(), Some(root.path().join("work")))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            sys::get_xattr(&upper, OsStr::new(PRIVATE_BACKING_XATTR)).unwrap(),
            ROOT_FORMAT
        );
        assert_eq!(
            sys::get_xattr(&path, OsStr::new(INDEX)).unwrap(),
            index.encode().unwrap()
        );
        assert!(crate::validate_guest_xattr(OsStr::new(INDEX)).is_err());
    }
}
