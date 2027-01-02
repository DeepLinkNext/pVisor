//! Opt-in filesystem stage with durable revision receipts and historical reads.
//! All revisions are retained. This is not a host writeback or authorization API.
//!
//! ```
//! use pvisor_overlay_core::stage::lsm::{Edit, LsmStage};
//! use std::path::Path;
//! # fn main() -> std::io::Result<()> {
//! let root = tempfile::tempdir()?;
//! let mut stage = LsmStage::create(root.path())?;
//! let file = Path::new("src/main.rs");
//! let first = stage.commit(&[Edit::Put(file, b"before")])?;
//! let second = stage.commit(&[Edit::Put(file, b"after")])?;
//! let child = stage.fork(first)?;
//! let tip = stage.commit_on(child, &[Edit::Put(file, b"child")])?;
//! assert_eq!(stage.head(), second);
//! drop(stage);
//! let mut stage = LsmStage::open(root.path(), tip)?;
//! assert_eq!(stage.read(tip, file)?.as_deref(), Some(b"child".as_slice()));
//! let third = stage.restore(first)?;
//! assert_eq!(stage.read(third, file)?.as_deref(), Some(b"before".as_slice()));
//! assert_eq!(stage.read(second, file)?.as_deref(), Some(b"after".as_slice()));
//! let baseline = stage.compact_range(first, tip)?;
//! drop(stage);
//! let pack = pvisor_overlay_core::stage::lsm::StagePack::open(root.path(), baseline)?;
//! assert_eq!(pack.read(file)?.as_deref(), Some(b"child".as_slice()));
//! # Ok(()) }
//! ```

mod auto;
mod delta;
mod index;
mod namespace;
mod pack;
mod storage;
#[cfg(test)]
mod tests;
mod timeline;
mod wal;

use super::invalid;
use crate::OverlayCore;
pub use auto::{AutoCompact, CompactPolicy, CompactStatus};
pub use delta::UpperEntry;
use index::Index;
pub use namespace::StageMetadata;
pub use pack::StagePack;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};
use storage::Storage;
use timeline::{Commit, Kind, Published, View};

const MAX_BYTES: usize = 64 << 20;
const MAX_EDITS: usize = 65_536;
type Changes = BTreeMap<Vec<u8>, Option<Extent>>;

/// A store-specific, serializable receipt. Keep the latest global receipt outside the
/// workspace to detect rollback or replacement on reopen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    number: u64,
    digest: [u8; 32],
}

impl Revision {
    /// Monotonic position in this store; zero is its empty initial state.
    pub fn number(self) -> u64 {
        self.number
    }
}

/// One ordered file edit. Paths must be canonical, non-reserved relative Unix
/// paths. Directories are implicit; empty files are distinct from absent files.
#[derive(Clone, Copy, Debug)]
pub enum Edit<'a> {
    /// Replace a name with a content-only file. Does not follow links or
    /// preserve attributes of a replaced inode.
    Put(&'a Path, &'a [u8]),
    /// Hide a file or empty directory. Removing an absent file is idempotent.
    Remove(&'a Path),
    /// Move an existing file, replacing any file at the destination.
    Rename(&'a Path, &'a Path),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Extent {
    offset: u64,
    length: u64,
    digest: [u8; 32],
    metadata: Option<std::sync::Arc<StageMetadata>>,
}

impl Extent {
    fn encode(&self) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; 48];
        bytes[..8].copy_from_slice(&self.offset.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.length.to_le_bytes());
        bytes[16..].copy_from_slice(&self.digest);
        if let Some(metadata) = self.metadata.as_deref() {
            serde_json::to_writer(&mut bytes, metadata)?;
        }
        if bytes.len() > namespace::MAX_VALUE {
            return Err(invalid("stage metadata exceeds entry budget"));
        }
        Ok(bytes)
    }

    fn decode(mut bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() > namespace::MAX_VALUE {
            return Err(invalid("oversize stage value"));
        }
        let mut offset = [0; 8];
        let mut length = [0; 8];
        let mut digest = [0; 32];
        bytes.read_exact(&mut offset)?;
        bytes.read_exact(&mut length)?;
        bytes.read_exact(&mut digest)?;
        let length = u64::from_le_bytes(length);
        let metadata = if bytes.is_empty() {
            None
        } else {
            let metadata: StageMetadata = serde_json::from_slice(bytes)?;
            metadata.validate(length)?;
            Some(metadata.into())
        };
        Ok(Self {
            offset: u64::from_le_bytes(offset),
            length,
            digest,
            metadata,
        })
    }

    fn same_entry(&self, other: &Self) -> bool {
        self.digest == other.digest && self.metadata == other.metadata
    }

    fn directory(&self) -> bool {
        self.metadata.as_ref().is_some_and(|m| m.is_dir())
    }

    fn require_file(&self) -> io::Result<()> {
        if self.directory() {
            return Err(io::Error::from_raw_os_error(libc::EISDIR));
        }
        if self.metadata.as_ref().is_some_and(|m| m.target.is_some()) {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
        if self
            .metadata
            .as_ref()
            .is_some_and(|m| m.mode & 0o170000 != 0o100000)
        {
            return Err(io::Error::from_raw_os_error(libc::ENXIO));
        }
        Ok(())
    }
}

fn key(path: &Path) -> io::Result<&[u8]> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() > 4096 {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    for name in bytes.split(|&b| b == b'/') {
        OverlayCore::validate_name(OsStr::from_bytes(name))?;
        if name.len() > 255 {
            return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
        }
    }
    Ok(bytes)
}

/// Single writer for a private `workspace/`. Hold the enclosing stage lease,
/// keep directory bindings stable and exclude external mutations until drop.
/// Dropping releases the nonblocking writer lock and disposable LSM index.
pub struct LsmStage {
    index: Index,
    storage: Storage,
    history: Vec<Published>,
    heads: BTreeMap<u64, Revision>,
    times: BTreeMap<(u64, u64, u64), Revision>,
    poisoned: bool,
}

enum OpenMode {
    Create,
    Segmented,
    Open(Revision),
    Published(Revision),
    RecoverTail(Revision),
}

/// Read-only replay through one externally acknowledged receipt. The owner
/// must keep published files stable; appending later groups is permitted.
pub struct PublishedStage(LsmStage);

impl From<LsmStage> for PublishedStage {
    fn from(store: LsmStage) -> Self {
        Self(store)
    }
}

impl std::ops::Deref for PublishedStage {
    type Target = LsmStage;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl LsmStage {
    /// Exclusively create `workspace/` in an existing, caller-owned stage.
    /// Never adopts an existing workspace. Failure can leave an unpublished
    /// directory; do not expose it as a successful creation.
    pub fn create(stage: &Path) -> io::Result<Self> {
        Self::load(stage, OpenMode::Create)
    }

    /// Create a store using bounded append-only WAL segments and group commits.
    /// Same ownership and failure rules as `create`. Older readers reject this
    /// format. `open` detects the format without migrating existing stores.
    ///
    /// ```
    /// use pvisor_overlay_core::stage::lsm::{Edit, LsmStage};
    /// use std::path::Path;
    /// # fn main() -> std::io::Result<()> {
    /// let dir = tempfile::tempdir()?;
    /// let mut stage = LsmStage::create_segmented(dir.path())?;
    /// let name = Path::new("output");
    /// let cuts = stage.commit_group_on(stage.head(), &[
    ///     &[Edit::Put(name, b"first")],
    ///     &[Edit::Put(name, b"second")],
    /// ])?;
    /// drop(stage);
    /// let stage = LsmStage::open(dir.path(), cuts[1])?;
    /// assert_eq!(stage.read(cuts[0], name)?, Some(b"first".to_vec()));
    /// assert_eq!(stage.head(), cuts[1]);
    /// # Ok(()) }
    /// ```
    pub fn create_segmented(stage: &Path) -> io::Result<Self> {
        Self::load(stage, OpenMode::Segmented)
    }

    /// Lock and rebuild from checked redo records. `minimum` must be a trusted
    /// receipt from this store. Complete later commits are recovered, including
    /// commits whose acknowledgement was lost. Missing or corrupt history fails
    /// closed. Does not repair or truncate the log.
    pub fn open(stage: &Path, minimum: Revision) -> io::Result<Self> {
        Self::load(stage, OpenMode::Open(minimum))
    }

    /// Verify exactly the acknowledged prefix of an append-only segmented
    /// workspace. Does not take the writer lock, recover tails or expose writes.
    /// The caller must prevent replacement, pruning and truncation during use.
    pub fn published_view(stage: &Path, tip: Revision) -> io::Result<PublishedStage> {
        Self::load(stage, OpenMode::Published(tip)).map(PublishedStage)
    }

    /// Explicitly discard an incomplete final append in a segmented store.
    /// Supply the latest externally acknowledged global receipt. Under the
    /// exclusive writer lease, verify every complete group and that floor
    /// before truncating. Never repair checksum errors or interior damage.
    /// A sync failure may leave the shortened tail visible; reopen to inspect.
    pub fn recover_tail(stage: &Path, minimum: Revision) -> io::Result<Self> {
        Self::load(stage, OpenMode::RecoverTail(minimum))
    }

    fn load(stage: &Path, mode: OpenMode) -> io::Result<Self> {
        let recover = matches!(mode, OpenMode::RecoverTail(_));
        let (storage, genesis) = Storage::open(stage, &mode)?;
        if recover && !storage.segmented() {
            return Err(invalid("tail recovery requires segmented WAL"));
        }
        let mut store = Self {
            index: if matches!(mode, OpenMode::Published(_)) {
                Index::reader()?
            } else {
                Index::new(stage)?
            },
            storage,
            history: vec![Published::genesis(genesis)],
            heads: BTreeMap::from([(0, genesis)]),
            times: BTreeMap::new(),
            poisoned: false,
        };
        let starts = store.storage.starts()?;
        let mut verified = std::collections::BTreeSet::new();
        let mut reader = wal::PackReader::default();
        for (index, &start) in starts.iter().enumerate() {
            if let OpenMode::Published(tip) = mode
                && start > tip.number
            {
                break;
            }
            if store.latest().number.checked_add(1) != Some(start) {
                return Err(invalid("missing or overlapping WAL segment"));
            }
            let records = if let OpenMode::Published(tip) = mode {
                let end = starts
                    .get(index + 1)
                    .copied()
                    .map_or(tip.number, |n| tip.number.min(n - 1));
                (start..=end)
                    .map(|n| store.storage.published_record(&mut reader, &starts, n))
                    .collect::<io::Result<Vec<_>>>()?
            } else {
                store
                    .storage
                    .records(start, Some(&start) == starts.last(), recover)?
            };
            for record in records {
                let (revision, commit, changes) = store.storage.replay(store.latest(), &record)?;
                let branch = store.validate(&commit, &changes)?;
                match commit.kind {
                    Kind::Baseline => store.verify_baseline(&commit, &changes)?,
                    Kind::Pack(digest) => {
                        let pack = store.storage.load_pack(digest)?;
                        if pack.base.is_some() {
                            return Err(invalid("expected full pack"));
                        }
                        let tip = commit
                            .source
                            .ok_or_else(|| invalid("missing pack source"))?;
                        pack.verify(&store.index.entries(&store.view(tip)?)?)?;
                        store.index.attach(branch, pack);
                    }
                    Kind::Delta(digest) => {
                        let pack = store.storage.load_pack(digest)?;
                        store.verify_delta(&commit, &pack, &mut verified)?;
                        store.index.attach(branch, pack);
                    }
                    _ => {}
                }
                store.install(revision, branch, commit, &changes)?;
            }
        }
        if let OpenMode::Published(tip) = mode {
            if store.latest() != tip {
                return Err(invalid("published receipt mismatch"));
            }
            return Ok(store);
        }
        if let OpenMode::Open(receipt) | OpenMode::RecoverTail(receipt) = mode {
            store.published(receipt)?;
        }
        store.storage.finish_replay(recover)?;
        Ok(store)
    }

    /// Main branch tip. Child writes do not advance this receipt.
    pub fn head(&self) -> Revision {
        self.heads[&0]
    }

    /// Latest receipt across all branches. Use this as the recovery floor.
    pub fn latest(&self) -> Revision {
        self.history[self.history.len() - 1].revision
    }

    /// Enumerate receipts in commit order, including the empty initial state.
    pub fn history(&self) -> impl DoubleEndedIterator<Item = Revision> + '_ {
        self.history.iter().map(|entry| entry.revision)
    }

    fn published(&self, revision: Revision) -> io::Result<&Published> {
        usize::try_from(revision.number)
            .ok()
            .and_then(|n| self.history.get(n))
            .filter(|entry| entry.revision == revision)
            .ok_or_else(|| invalid("unknown or mismatched stage revision"))
    }

    /// Fixed parent of a fork, source of a baseline/restore/export, or `None` for
    /// normal commits. An exported source belongs to the original store.
    pub fn source(&self, revision: Revision) -> io::Result<Option<Revision>> {
        let commit = &self.published(revision)?.commit;
        if commit.kind == Kind::Fork {
            self.revision(commit.parent).map(Some)
        } else {
            Ok(commit.source)
        }
    }

    /// Read and verify the complete file at `revision`. Absence is `None`;
    /// invalid paths, foreign receipts and damaged payloads are errors.
    pub fn read(&self, revision: Revision, path: &Path) -> io::Result<Option<Vec<u8>>> {
        self.index
            .get(key(path)?, &self.view(revision)?)?
            .map(|extent| {
                extent.require_file()?;
                self.storage.read(&extent)
            })
            .transpose()
    }

    /// All explicit paths in raw byte order, including the empty root for a tree capture.
    pub fn paths(&self, revision: Revision) -> io::Result<Vec<PathBuf>> {
        Ok(self
            .index
            .entries(&self.view(revision)?)?
            .into_keys()
            .map(|name| PathBuf::from(OsStr::from_bytes(&name)))
            .collect())
    }

    /// Return paths with differing presence, metadata or content, ignoring physical
    /// extent relocation. Both receipts must belong to this store.
    pub fn diff(&self, from: Revision, to: Revision) -> io::Result<Vec<PathBuf>> {
        Ok(self
            .difference(from, to)?
            .into_keys()
            .map(|name| PathBuf::from(OsStr::from_bytes(&name)))
            .collect())
    }

    fn difference(&self, from: Revision, to: Revision) -> io::Result<Changes> {
        let mut old = self.index.entries(&self.view(from)?)?;
        let mut changes = Changes::new();
        for (name, extent) in self.index.entries(&self.view(to)?)? {
            if !old.remove(&name).is_some_and(|old| old.same_entry(&extent)) {
                changes.insert(name, Some(extent));
            }
        }
        changes.extend(old.into_keys().map(|name| (name, None)));
        Ok(changes)
    }

    /// Publish one atomic batch of 1–65,536 edits with at most 64 MiB of new
    /// data. Later edits see earlier ones. Validation errors publish nothing.
    /// After a persistence or installation error, drop and reopen with the
    /// previous receipt before retrying: the commit may already be durable.
    pub fn commit(&mut self, edits: &[Edit<'_>]) -> io::Result<Revision> {
        self.commit_on(self.head(), edits)
    }

    /// Commit to the branch whose current head is `expected`. A stale or
    /// foreign receipt fails without appending data. Same limits as `commit`.
    pub fn commit_on(&mut self, expected: Revision, edits: &[Edit<'_>]) -> io::Result<Revision> {
        let view = self.view(expected)?;
        let mut bytes = Vec::new();
        let changes = self.prepare_edits(
            &view,
            edits,
            &Changes::new(),
            self.storage.end()?,
            &mut bytes,
        )?;
        self.publish(changes, &bytes, Commit::new(expected, Kind::Edit, None)?)
    }

    /// Publish 1–256 ordered transactions on one current branch in a single
    /// segmented WAL frame. Each sees its predecessors and receives its own
    /// revision. The group shares a 65,536-edit, 64 MiB data and 32 MiB redo
    /// budget (including four bytes per additional record). Validation failure publishes nothing.
    /// Persist the last receipt as the recovery floor. After an I/O or install
    /// error reopen before retrying: the entire group may already be durable.
    pub fn commit_group_on(
        &mut self,
        expected: Revision,
        batches: &[&[Edit<'_>]],
    ) -> io::Result<Vec<Revision>> {
        if self.poisoned
            || !self.storage.segmented()
            || !(1..=wal::MAX_GROUP).contains(&batches.len())
        {
            return Err(invalid(
                "group requires a healthy segmented writer and 1-256 transactions",
            ));
        }
        if self.branch_head(expected)? != expected {
            return Err(invalid("stale stage branch head"));
        }
        let branch = self.published(expected)?.branch;
        let view = self.view(expected)?;
        let start = self.storage.end()?;
        let mut bytes = Vec::new();
        let mut prior = Changes::new();
        let mut records = Vec::new();
        let mut pending = Vec::new();
        let mut receipts = Vec::new();
        let mut parent = expected;
        let mut previous = self.latest();
        let mut edits_left = MAX_EDITS;
        let mut redo_left = wal::MAX_BODY;
        for edits in batches {
            edits_left = edits_left
                .checked_sub(edits.len())
                .ok_or_else(|| invalid("too many group edits"))?;
            let changes = self.prepare_edits(&view, edits, &prior, start, &mut bytes)?;
            self.index.validate_after(&changes, &view, &prior)?;
            let commit = Commit::new(parent, Kind::Edit, None)?;
            let record = storage::encode(previous, &commit, &changes)?;
            redo_left = redo_left
                .checked_sub(record.len() + 4)
                .ok_or_else(|| invalid("oversize WAL group"))?;
            let revision = storage::receipt(previous, &record)?;
            prior.extend(changes.clone());
            records.push(record);
            pending.push((commit, changes));
            receipts.push(revision);
            previous = revision;
            parent = revision;
        }
        let slices: Vec<_> = records.iter().map(Vec::as_slice).collect();
        self.poisoned = true;
        self.storage
            .append_group(receipts[0].number, &slices, &bytes)?;
        for (&revision, (commit, changes)) in receipts.iter().zip(pending) {
            self.install(revision, branch, commit, &changes)?;
        }
        self.poisoned = false;
        Ok(receipts)
    }

    fn prepare_edits(
        &self,
        view: &View,
        edits: &[Edit<'_>],
        prior: &Changes,
        start: u64,
        bytes: &mut Vec<u8>,
    ) -> io::Result<Changes> {
        if !(1..=MAX_EDITS).contains(&edits.len()) {
            return Err(invalid("invalid stage batch size"));
        }
        let mut changes = Changes::new();
        for &edit in edits {
            match edit {
                Edit::Put(path, data) => {
                    let name = key(path)?;
                    if data.len() > MAX_BYTES - bytes.len() {
                        return Err(invalid("stage batch exceeds 64 MiB"));
                    }
                    let offset = start
                        .checked_add(bytes.len() as u64)
                        .ok_or_else(|| invalid("stage segment overflow"))?;
                    changes.insert(
                        name.to_vec(),
                        Some(Extent {
                            offset,
                            length: data.len() as u64,
                            digest: Sha256::digest(data).into(),
                            metadata: None,
                        }),
                    );
                    bytes.extend_from_slice(data);
                }
                Edit::Remove(path) => {
                    changes.insert(key(path)?.to_vec(), None);
                }
                Edit::Rename(src, dst) => {
                    let src = key(src)?;
                    let dst = key(dst)?;
                    let value = match changes.get(src).or_else(|| prior.get(src)) {
                        Some(value) => value.clone(),
                        None => self.index.get(src, view)?,
                    }
                    .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))?;
                    if value.directory() {
                        return Err(io::Error::from(io::ErrorKind::Unsupported));
                    }
                    changes.insert(src.to_vec(), None);
                    changes.insert(dst.to_vec(), Some(value));
                }
            }
        }
        Ok(changes)
    }

    /// Record selected paths from a quiesced, authorized native OverlayCore
    /// view. Missing names become deletions. Reads may record observations in
    /// the source even on failure. No symlinks, special files or image deltas.
    pub fn capture(&mut self, core: &OverlayCore, paths: &[PathBuf]) -> io::Result<Revision> {
        if paths.len() > MAX_EDITS || core.delta.is_some() {
            return Err(invalid("invalid stage capture"));
        }
        let mut files = Vec::new();
        let mut remaining = MAX_BYTES;
        for path in paths {
            key(path)?;
            if core.metadata_for_backing_lookup_optional(path)?.is_none() {
                files.push((path, None));
                continue;
            }
            let entry = core.prepare_file_read(path)?;
            if !entry.metadata.is_file() {
                return Err(io::Error::from(io::ErrorKind::Unsupported));
            }
            crate::backend::materialize_file(&entry.resolved.path)?;
            let file = super::open(&entry.resolved.path, false)?;
            let mut data = Vec::new();
            file.take(remaining as u64 + 1).read_to_end(&mut data)?;
            remaining = remaining
                .checked_sub(data.len())
                .ok_or_else(|| invalid("capture exceeds 64 MiB"))?;
            files.push((path, Some(data)));
        }
        let edits: Vec<_> = files
            .iter()
            .map(|(path, data)| match data {
                Some(data) => Edit::Put(path, data),
                None => Edit::Remove(path),
            })
            .collect();
        self.commit(&edits)
    }

    /// Replace the complete regular-file projection with `paths` from a
    /// quiesced, authorized native upper. The caller must verify the sealed
    /// inventory and hold its lease. A missing or lower-only path is an error.
    /// Even an unchanged or empty projection creates a new revision.
    pub fn capture_upper(&mut self, core: &OverlayCore, paths: &[PathBuf]) -> io::Result<Revision> {
        self.capture_upper_on(self.head(), core, paths)
    }

    /// Replace a specific branch's proposal under the same lease and
    /// authorization requirements as `capture_upper`. Stale heads are rejected.
    pub fn capture_upper_on(
        &mut self,
        expected: Revision,
        core: &OverlayCore,
        paths: &[PathBuf],
    ) -> io::Result<Revision> {
        self.capture_native(expected, core, namespace::Capture::Proposal(paths))
    }

    /// Materialize verified contents under a fresh private directory in
    /// `parent` outside the store. Hold the returned owner and keep the tree
    /// immutable while using it as an OverlayCore lower. This is a disposable
    /// projection, not a durable checkpoint. Files have private permissions;
    /// symlinks are refused rather than exposing targets outside the tree.
    pub fn checkout(&self, target: Revision, parent: &Path) -> io::Result<tempfile::TempDir> {
        let entries = self.index.entries(&self.view(target)?)?;
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(self.storage.destination(parent)?)?;
        let mut aliases = BTreeMap::new();
        for (name, extent) in entries {
            let rel = Path::new(OsStr::from_bytes(&name));
            namespace::lookup_key(rel)?;
            let path = dir.path().join(rel);
            if extent.directory() {
                fs::create_dir_all(path)?;
                continue;
            }
            extent.require_file()?;
            fs::create_dir_all(
                path.parent()
                    .ok_or_else(|| invalid("missing checkout parent"))?,
            )?;
            if let Some(group) = extent.metadata.as_ref().and_then(|m| m.link_group) {
                if let Some(source) = aliases.get(&group) {
                    fs::hard_link(source, path)?;
                    continue;
                }
                aliases.insert(group, path.clone());
            }
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)?;
            let bytes = self.storage.read(&extent)?;
            if let Some(runs) = extent.metadata.as_ref().and_then(|m| m.data_runs.as_ref()) {
                use std::os::unix::fs::FileExt;
                file.set_len(bytes.len() as u64)?;
                for &(offset, len) in runs {
                    file.write_all_at(&bytes[offset as usize..(offset + len) as usize], offset)?;
                }
            } else {
                file.write_all(&bytes)?;
            }
        }
        Ok(dir)
    }

    /// Create a private timeline by durably referencing `target`. The
    /// returned receipt is its initial head. No files, index or logs are copied.
    /// The store owns every branch and pins all revisions.
    pub fn fork(&mut self, target: Revision) -> io::Result<Revision> {
        self.published(target)?;
        self.publish(Changes::new(), &[], Commit::new(target, Kind::Fork, None)?)
    }

    /// Rewrite `(base, tip]` as one new writable baseline. `base` must be a
    /// strict ancestor of `tip`. The logical parent is `base`, but lookups
    /// stop at this new root. `source` identifies the original `tip`.
    ///
    /// Verifies live payloads and publishes a read-only Stage Pack followed
    /// by a digest-bound redo record. No payload copies, head changes on existing
    /// branches, or history deletion. On publication failure reopen as for
    /// `commit`. Use `commit_on` to continue on the returned branch.
    pub fn compact_range(&mut self, base: Revision, tip: Revision) -> io::Result<Revision> {
        if self.poisoned {
            return Err(invalid("stage writer needs reopen"));
        }
        self.check_range(base, tip)?;
        let entries = self.index.entries(&self.view(tip)?)?;
        for extent in entries.values() {
            self.storage.read(extent)?;
        }
        let (digest, pack) = self.storage.publish_pack(&entries)?;
        let root = self.publish(
            Changes::new(),
            &[],
            Commit::new(base, Kind::Pack(digest), Some(tip))?,
        )?;
        self.index.attach(root.number, pack);
        Ok(root)
    }

    /// Original `(base, tip]` endpoints for a compacted root, otherwise `None`.
    pub fn baseline_range(&self, revision: Revision) -> io::Result<Option<(Revision, Revision)>> {
        let commit = &self.published(revision)?.commit;
        if !matches!(commit.kind, Kind::Baseline | Kind::Pack(_))
            && !(matches!(commit.kind, Kind::Delta(_)) && commit.source.is_some())
        {
            return Ok(None);
        }
        let tip = commit
            .source
            .ok_or_else(|| invalid("missing baseline source"))?;
        Ok(Some((self.revision(commit.parent)?, tip)))
    }

    /// Copy one revision into a fresh, independently writable store. The
    /// destination must be an existing private stage outside this store.
    /// Only live contents travel, not prior history or permissions. On error
    /// keep the destination unpublished. Never modifies the source.
    pub fn export(&self, target: Revision, destination: &Path) -> io::Result<Self> {
        let mut changes = self.difference(self.history[0].revision, target)?;
        let destination = self.storage.destination(destination)?;
        let mut child = if self.storage.segmented() {
            Self::create_segmented(&destination)?
        } else {
            Self::create(&destination)?
        };
        child
            .storage
            .copy_live(&self.storage, changes.values_mut().flatten())?;
        child.publish(
            changes,
            &[],
            Commit::new(child.head(), Kind::Edit, Some(target))?,
        )?;
        Ok(child)
    }

    /// Append a new revision with the target contents, sharing its extents.
    /// Prior receipts remain readable. Never reverts host writes or external effects.
    pub fn restore(&mut self, target: Revision) -> io::Result<Revision> {
        let changes = self.difference(self.head(), target)?;
        for extent in changes.values().flatten() {
            self.storage.read(extent)?;
        }
        self.publish(
            changes,
            &[],
            Commit::new(self.head(), Kind::Edit, Some(target))?,
        )
    }

    fn publish(&mut self, changes: Changes, bytes: &[u8], commit: Commit) -> io::Result<Revision> {
        if self.poisoned {
            return Err(invalid("stage writer needs reopen"));
        }
        let branch = self.validate(&commit, &changes)?;
        let previous = self.latest();
        let record = storage::encode(previous, &commit, &changes)?;
        self.poisoned = true;
        let revision = self.storage.append(previous, &record, bytes)?;
        self.install(revision, branch, commit, &changes)?;
        self.poisoned = false;
        Ok(revision)
    }

    fn install(
        &mut self,
        revision: Revision,
        branch: u64,
        commit: Commit,
        changes: &Changes,
    ) -> io::Result<()> {
        let parent = &self.history[commit.parent as usize];
        let clock_ok = parent.clock_ok
            && match (parent.commit.time_ms, commit.time_ms) {
                (Some(before), Some(now)) => before <= now,
                (Some(_), None) => false,
                _ => true,
            };
        let bound = self.index.install(branch, changes)?;
        if let Some(time) = commit.time_ms {
            self.times.insert((branch, time, revision.number), revision);
        }
        self.heads.insert(branch, revision);
        self.history.push(Published {
            revision,
            bound,
            branch,
            clock_ok,
            commit,
        });
        Ok(())
    }

    /// Flush and compact the disposable index without expiring any history.
    /// Reopen on failure. File data and the redo log are never reclaimed here.
    pub fn compact(&mut self) -> io::Result<()> {
        if self.poisoned {
            return Err(invalid("stage writer needs reopen"));
        }
        self.poisoned = true;
        self.index.compact()?;
        self.poisoned = false;
        Ok(())
    }
}
