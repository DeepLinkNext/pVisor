use super::{Changes, Extent, View, key, pack::Pack};
use lsm_tree::{AbstractTree, AnyTree, Config, Guard, SequenceNumberCounter};
use std::{collections::BTreeMap, ffi::OsStr, io, os::unix::ffi::OsStrExt, path::Path, sync::Arc};

pub(super) struct Index {
    packs: BTreeMap<u64, Arc<Pack>>,
    tree: AnyTree,
    seq: SequenceNumberCounter,
    visible: SequenceNumberCounter,
    _directory: tempfile::TempDir,
}

impl Index {
    pub(super) fn new(stage: &Path) -> io::Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("index-")
            .tempdir_in(stage.canonicalize()?.join("workspace"))?;
        Self::open(directory)
    }

    pub(super) fn reader() -> io::Result<Self> {
        Self::open(tempfile::tempdir()?)
    }

    fn open(directory: tempfile::TempDir) -> io::Result<Self> {
        let seq = SequenceNumberCounter::default();
        let visible = SequenceNumberCounter::default();
        let tree = Config::new(directory.path(), seq.clone(), visible.clone())
            .open()
            .map_err(io::Error::other)?;
        Ok(Self {
            packs: BTreeMap::new(),
            tree,
            seq,
            visible,
            _directory: directory,
        })
    }

    pub(super) fn attach(&mut self, branch: u64, pack: Pack) {
        self.packs.insert(branch, Arc::new(pack));
    }

    pub(super) fn pack(&self, branch: u64) -> io::Result<&Arc<Pack>> {
        self.packs
            .get(&branch)
            .ok_or_else(|| super::invalid("missing packed layer"))
    }

    fn key(branch: u64, name: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(8 + name.len());
        bytes.extend(branch.to_be_bytes());
        bytes.extend(name);
        bytes
    }

    pub(super) fn get(&self, name: &[u8], view: &View) -> io::Result<Option<Extent>> {
        for &(branch, bound) in view {
            if let Some(value) = self
                .tree
                .get(Self::key(branch, name), bound)
                .map_err(io::Error::other)?
            {
                // An empty index value masks inherited data. Empty files still have a 48-byte extent.
                return if value.is_empty() {
                    Ok(None)
                } else {
                    Extent::decode(&value).map(Some)
                };
            }
            if let Some(pack) = self.packs.get(&branch) {
                let value = pack.get(name)?;
                if value.is_some() || pack.base.is_none() || pack.masks(name) {
                    return Ok(value);
                }
            }
        }
        Ok(None)
    }

    pub(super) fn entries(&self, view: &View) -> io::Result<BTreeMap<Vec<u8>, Extent>> {
        self.prefix(view, &[])
    }

    fn prefix(&self, view: &View, prefix: &[u8]) -> io::Result<BTreeMap<Vec<u8>, Extent>> {
        let mut entries = BTreeMap::<Vec<u8>, Extent>::new();
        for &(branch, bound) in view.iter().rev() {
            if let Some(pack) = self.packs.get(&branch) {
                entries.retain(|name, _| !pack.masks(name));
                pack.extend(prefix, &mut entries)?;
            }
            for guard in self.tree.prefix(Self::key(branch, prefix), bound, None) {
                let (name, value) = guard.into_inner().map_err(io::Error::other)?;
                let name = &name[8..];
                if value.is_empty() {
                    entries.remove(name);
                } else {
                    entries.insert(name.to_vec(), Extent::decode(&value)?);
                }
            }
        }
        Ok(entries)
    }

    // Validate the resulting namespace, including files replaced by subtrees
    // and vice versa in the same transaction.
    pub(super) fn validate(&self, changes: &Changes, view: &View) -> io::Result<()> {
        self.validate_after(changes, view, &Changes::new())
    }

    pub(super) fn validate_after(
        &self,
        changes: &Changes,
        view: &View,
        prior: &Changes,
    ) -> io::Result<()> {
        let before = |name: &[u8]| match prior.get(name) {
            Some(value) => Ok(value.clone()),
            None => self.get(name, view),
        };
        for (name, extent) in changes {
            if name.is_empty() {
                if extent.as_ref().is_some_and(|e| !e.directory()) {
                    return Err(super::invalid("invalid stage root"));
                }
                continue;
            }
            key(Path::new(OsStr::from_bytes(name)))?;
            if extent.is_none() && !before(name)?.is_some_and(|e| e.directory()) {
                continue;
            }
            for (n, &byte) in name.iter().enumerate() {
                if byte == b'/' {
                    let parent = &name[..n];
                    let exists = match changes.get(parent) {
                        Some(change) => change.as_ref().is_some_and(|e| !e.directory()),
                        None => before(parent)?.is_some_and(|e| !e.directory()),
                    };
                    if exists {
                        return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
                    }
                }
            }
            if extent.as_ref().is_some_and(Extent::directory) {
                continue;
            }
            let mut prefix = name.clone();
            prefix.push(b'/');
            let inherited = self.prefix(view, &prefix)?;
            let staged = prior
                .range(prefix.clone()..)
                .take_while(|(k, _)| k.starts_with(&prefix))
                .map(|(k, _)| k);
            for child in inherited.keys().chain(staged) {
                if changes.get(child).or_else(|| prior.get(child)) != Some(&None) {
                    return Err(io::Error::from_raw_os_error(if extent.is_none() {
                        libc::ENOTEMPTY
                    } else {
                        libc::EISDIR
                    }));
                }
            }
        }
        Ok(())
    }

    pub(super) fn install(&self, branch: u64, changes: &Changes) -> io::Result<u64> {
        let seq = self.seq.next();
        for (name, value) in changes {
            let bytes = value.as_ref().map(Extent::encode).transpose()?;
            self.tree.insert(
                Self::key(branch, name),
                bytes.as_deref().unwrap_or_default(),
                seq,
            );
        }
        let bound = seq + 1;
        self.visible.fetch_max(bound);
        if self.tree.active_memtable().size() >= 8 << 20 {
            self.flush()?;
        }
        Ok(bound)
    }

    fn flush(&self) -> io::Result<()> {
        // Every revision is pinned, including during recovery.
        if self.tree.active_memtable().size() != 0 {
            self.tree
                .flush_active_memtable(0)
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    pub(super) fn compact(&self) -> io::Result<()> {
        self.flush()?;
        self.tree
            .major_compact(16 << 20, 0)
            .map_err(io::Error::other)
    }
}
