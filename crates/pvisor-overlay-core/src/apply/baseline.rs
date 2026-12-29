//! Resolve baseline state for classification, conflict checks and durable evidence.
use super::{ApplyLedger, ChangeSet, OverlayError, OverlayRecord};
use crate::{
    OverlayLayout, PathFingerprint, PathPreimage,
    content_index::ContentIndex,
    metadata_index::{MetadataIndex, Reference},
    stage,
};
use pvisor_journal::api::{DurableFiles, Persistence};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use std::{ffi::OsStr, sync::Arc};

/// Only a distinct, pinned target baseline can replace first-touch recording.
#[derive(Serialize, Deserialize)]
struct Snapshot {
    root: PathBuf,
    identity: (u64, u64),
    target: PathBuf,
    index: Index,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    active: Vec<(Vec<u8>, bool)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    directories: Vec<PathPreimage>,
    #[serde(skip)]
    journal: PathBuf,
    #[serde(skip)]
    loaded: Option<Arc<MetadataIndex>>,
}

pub(crate) const LOCAL: &str = "baseline-v1";

#[derive(Serialize, Deserialize)]
enum Index {
    Pending(Option<(PathBuf, String)>),
    Shared(PathBuf, String),
    Local {
        digest: String,
        receipt: Option<String>,
    },
}

impl Snapshot {
    fn digest(&self) -> io::Result<&str> {
        match &self.index {
            Index::Shared(_, digest) | Index::Local { digest, .. } => Ok(digest),
            Index::Pending(_) => Err(io::Error::other("unresolved workspace index")),
        }
    }

    fn load(&self) -> io::Result<Arc<MetadataIndex>> {
        let (file, digest) = match &self.index {
            Index::Shared(file, digest) => (file.clone(), digest),
            Index::Local { digest, .. } => (self.journal.join(LOCAL), digest),
            Index::Pending(_) => return Err(io::Error::other("missing workspace index")),
        };
        ContentIndex::new(file, digest)?
            .metadata(&self.root)?
            .ok_or_else(|| io::Error::other("incomplete workspace index"))
    }

    fn prepare(&mut self) -> io::Result<Arc<MetadataIndex>> {
        use sha2::{Digest, Sha256};
        let Index::Pending(receipt) = &self.index else {
            return self.load();
        };
        let content = if let Some((file, digest)) = receipt {
            let index = ContentIndex::new(file.clone(), digest)?;
            if let Some(full) = index.metadata(&self.root)? {
                self.index = Index::Shared(file.clone(), digest.clone());
                return Ok(full);
            }
            Some(index)
        } else {
            None
        };
        let full = MetadataIndex::build(&self.root, |path, meta| {
            content
                .as_ref()
                .map(|index| index.lookup_with_metadata(&self.root, path, meta))
                .transpose()
        })?;
        let bytes = full.encode()?;
        Persistence::atomic_write(&self.journal.join(LOCAL), &bytes, 0o400)
            .map_err(io::Error::other)?;
        self.index = Index::Local {
            digest: crate::core::hex_digest(&Sha256::digest(&bytes)),
            receipt: receipt.as_ref().map(|(_, digest)| digest.clone()),
        };
        Ok(Arc::new(full))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Workspace {
    snapshot: Option<Snapshot>,
    #[serde(skip)]
    observations: Vec<PathPreimage>,
}

impl Workspace {
    pub(super) fn read(record: &OverlayRecord) -> io::Result<Self> {
        let dir = record.stage_dir.join("preimages");
        if let Some((mut workspace, set)) = stage::read_snapshot(&dir)? {
            workspace.restore(set.as_ref())?;
            workspace.check_record(record)?;
            return Ok(workspace);
        }
        Ok(Self::recorded(crate::core::read_journal(&dir)?))
    }

    pub(super) fn inspection_layers<'a>(&'a self, fallback: &'a [PathBuf]) -> &'a [PathBuf] {
        self.snapshot
            .as_ref()
            .map_or(fallback, |s| std::slice::from_ref(&s.root))
    }

    pub(super) fn fingerprint(&self, path: &Path) -> io::Result<Option<&PathFingerprint>> {
        let key = path.as_os_str().as_bytes();
        if let Some(source) = &self.snapshot
            && let Some(index) = &source.loaded
        {
            if let Ok(i) = source
                .directories
                .binary_search_by(|d| d.path.as_slice().cmp(key))
            {
                return Ok(Some(&source.directories[i].state));
            }
            return Ok(Some(
                index
                    .resolve(&source.root, path)?
                    .map_or(&PathFingerprint::Absent, |(_, state)| state),
            ));
        }
        Ok(self
            .observations
            .binary_search_by(|p| p.path.as_slice().cmp(key))
            .ok()
            .map(|i| &self.observations[i].state))
    }

    pub(super) fn select(
        self,
        paths: &BTreeSet<PathBuf>,
        changes: &[super::ChangeEntry],
    ) -> Result<Vec<PathPreimage>, OverlayError> {
        for path in paths {
            if self.fingerprint(path)?.is_some() {
                continue;
            }
            return Err(OverlayError::InvalidState(format!(
                "complete preimage journal is missing selected path {}; refusing an unverified apply",
                path.display()
            )));
        }
        let parents = paths
            .iter()
            .flat_map(|p| p.ancestors().skip(1))
            .collect::<BTreeSet<_>>();
        let trees = changes
            .iter()
            .filter(|c| super::replaces_directory(c))
            .map(|c| c.relative_path())
            .collect::<BTreeSet<_>>();
        Ok(self
            .observations
            .into_iter()
            .filter(|entry| {
                let path = entry.relative_path();
                paths.contains(&path)
                    || (parents.contains(path.as_path())
                        && matches!(entry.state, PathFingerprint::Directory { .. }))
                    || path.ancestors().any(|p| trees.contains(p))
            })
            .collect())
    }

    pub(crate) fn recorded(observations: Vec<PathPreimage>) -> Self {
        Self {
            snapshot: None,
            observations,
        }
    }

    pub(super) fn project(&mut self, ledger: &ApplyLedger, set: &ChangeSet) {
        ledger.project(set, &mut self.observations);
        if let Some(snapshot) = &mut self.snapshot
            && let Some(source) = &ledger.source
        {
            snapshot.directories = self
                .observations
                .iter()
                .filter(|item| {
                    matches!(item.state, PathFingerprint::Directory { .. })
                        && (source
                            .directories
                            .contains_key(&super::path_digest(&item.relative_path()))
                            || snapshot
                                .directories
                                .binary_search_by(|d| d.path.cmp(&item.path))
                                .is_ok())
                })
                .cloned()
                .collect();
        }
    }

    pub(crate) fn into_observations(self) -> Vec<PathPreimage> {
        self.observations
    }

    // The snapshot reference and ChangeSet share a checksummed manifest.
    pub(super) fn journal_digest(&self) -> io::Result<Option<[u8; 32]>> {
        use sha2::{Digest, Sha256};
        if self.is_snapshot() {
            return Ok(None);
        }
        let mut hash = Sha256::new();
        for item in &self.observations {
            hash.update(serde_json::to_vec(item).map_err(io::Error::other)?);
        }
        Ok(Some(hash.finalize().into()))
    }

    pub(crate) fn is_snapshot(&self) -> bool {
        self.snapshot.is_some()
    }

    pub(crate) fn open(
        dir: &Path,
        layout: &OverlayLayout,
        writable: bool,
        empty: bool,
    ) -> io::Result<Option<File>> {
        let pinned = layout.snapshot_baseline();
        let writer = (pinned && writable)
            .then(|| stage::lock_writer(dir))
            .transpose()?;
        if let Some((workspace, seal)) = stage::read_snapshot(dir)? {
            if !pinned {
                return Err(io::Error::other("immutable baseline lease required"));
            }
            if writable && seal.is_some() {
                return Err(io::Error::other("workspace sealed during open"));
            }
            workspace.check_binding(layout.baseline(), layout.target())?;
            if let Some((_, expected)) = &layout.workspace_index
                && workspace
                    .snapshot
                    .as_ref()
                    .map(Snapshot::digest)
                    .transpose()?
                    != Some(expected.as_str())
            {
                return Err(io::Error::other("workspace index changed"));
            }
            return Ok(writer);
        }
        if !pinned {
            return Ok(None);
        }
        if !empty || !writable {
            return Err(io::Error::other("missing immutable workspace manifest"));
        }
        stage::require_no_observations(dir)?;
        let root = fs::canonicalize(layout.baseline())?;
        let workspace = Self {
            snapshot: Some(Snapshot {
                identity: super::changeset::identity(&root)?,
                root,
                target: fs::canonicalize(layout.target())?,
                index: match &layout.workspace_index {
                    Some((file, digest)) => Index::Shared(file.clone(), digest.clone()),
                    None => Index::Pending(None),
                },
                active: vec![],
                directories: vec![],
                journal: dir.to_owned(),
                loaded: None,
            }),
            observations: vec![],
        };
        stage::write_snapshot(dir, &workspace, None)?;
        Ok(writer)
    }

    pub(crate) fn bind_index(dir: &Path, file: PathBuf, digest: &str) -> io::Result<()> {
        let Some((mut workspace, None)) = stage::read_snapshot(dir)? else {
            return Err(io::Error::other("expected writable immutable workspace"));
        };
        let source = workspace
            .snapshot
            .as_mut()
            .ok_or_else(|| io::Error::other("missing immutable source"))?;
        let file = std::path::absolute(file)?;
        match &source.index {
            Index::Pending(None) => (),
            Index::Pending(Some((path, known))) if known == digest && path != &file => (),
            Index::Pending(Some((_, known)))
            | Index::Shared(_, known)
            | Index::Local {
                receipt: Some(known),
                ..
            } if known == digest => return Ok(()),
            _ => return Err(io::Error::other("workspace content receipt changed")),
        }
        source.index = Index::Pending(Some((file, digest.to_owned())));
        stage::write_snapshot(dir, &workspace, None)
    }

    fn check_binding(&self, root: &Path, target: &Path) -> io::Result<()> {
        if let Some(source) = &self.snapshot
            && (source.root != fs::canonicalize(root)?
                || source.target != fs::canonicalize(target)?)
        {
            return Err(io::Error::other("workspace baseline changed"));
        }
        Ok(())
    }

    pub(crate) fn validate_source(&mut self, journal: &Path) -> io::Result<()> {
        let source = self
            .snapshot
            .as_mut()
            .ok_or_else(|| io::Error::other("missing immutable source"))?;
        source.journal = journal.to_owned();
        if matches!(source.index, Index::Shared(..)) && journal.join(LOCAL).try_exists()? {
            return Err(io::Error::other("ambiguous workspace index"));
        }
        if source.identity != super::changeset::identity(&source.root)?
            || source.root != fs::canonicalize(&source.root)?
            || source.target != fs::canonicalize(&source.target)?
        {
            return Err(io::Error::other("workspace baseline changed"));
        }
        Ok(())
    }

    pub(super) fn check_record(&self, record: &OverlayRecord) -> io::Result<()> {
        self.check_binding(
            record.baseline_lower.as_deref().unwrap_or(&record.target),
            &record.target,
        )
    }

    pub(crate) fn share_index(&self, dest: &Path) -> io::Result<()> {
        if let Some(snapshot) = &self.snapshot
            && matches!(snapshot.index, Index::Local { .. })
        {
            let source = snapshot.journal.join(LOCAL);
            let file = dest.join(LOCAL);
            match fs::hard_link(&source, &file) {
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    fs::copy(&source, &file)?;
                    File::open(file)?.sync_all()?;
                }
                result => result?,
            }
        }
        Ok(())
    }

    pub(super) fn save_active(&mut self, journal: &Path, set: &ChangeSet) -> io::Result<()> {
        if !self.is_snapshot() {
            return Ok(());
        }
        self.activate(set);
        stage::write_snapshot(journal, self, None)?;
        if let Some(source) = &mut self.snapshot {
            source.active.clear();
        }
        Ok(())
    }

    pub(crate) fn activate(&mut self, set: &ChangeSet) {
        if let Some(source) = &mut self.snapshot {
            source.active = set
                .changes
                .iter()
                .map(|change| {
                    (
                        change.relative_path().as_os_str().as_bytes().to_vec(),
                        super::replaces_directory(change),
                    )
                })
                .collect();
        }
    }

    pub(crate) fn restore(&mut self, set: Option<&ChangeSet>) -> io::Result<()> {
        let Some(source) = &self.snapshot else {
            return Ok(());
        };
        let mut paths = BTreeMap::new();
        let mut add = |path: PathBuf, tree: bool| {
            for parent in path
                .ancestors()
                .skip(1)
                .filter(|p| !p.as_os_str().is_empty())
            {
                paths.entry(parent.to_owned()).or_insert(false);
            }
            *paths.entry(path).or_default() |= tree;
        };
        if let Some(set) = set {
            for change in &set.changes {
                add(change.relative_path(), super::replaces_directory(change));
            }
        } else {
            if source.active.is_empty() {
                return Ok(());
            }
            for (path, tree) in &source.active {
                add(PathBuf::from(OsStr::from_bytes(path)), *tree);
            }
        }
        let index = source.load()?;
        self.observations = source.lookup(&index, paths)?;
        Ok(())
    }

    pub(super) fn prepare(&mut self) -> io::Result<()> {
        if let Some(source) = &mut self.snapshot {
            source.loaded = Some(source.prepare()?);
            source.active.clear();
        }
        Ok(())
    }
}

impl Snapshot {
    fn lookup(
        &self,
        index: &MetadataIndex,
        paths: BTreeMap<PathBuf, bool>,
    ) -> io::Result<Vec<PathPreimage>> {
        let mut rows = BTreeMap::new();
        for (path, recursive) in paths {
            crate::OverlayCore::validate_rel(&path)?;
            let key = path.as_os_str().as_bytes();
            let (physical, state) = index
                .resolve(&self.root, &path)?
                .unwrap_or((key, &PathFingerprint::Absent));
            if recursive && matches!(state, PathFingerprint::Directory { .. }) {
                for (child, value) in index.descendants(physical) {
                    let mut name = key.to_vec();
                    name.extend_from_slice(&child[physical.len()..]);
                    rows.insert(name, value.clone());
                }
            }
            rows.insert(key.to_vec(), state.clone());
        }
        for dir in &self.directories {
            if let Some(state) = rows.get_mut(&dir.path) {
                state.clone_from(&dir.state);
            }
        }
        Ok(rows
            .into_iter()
            .map(|(path, state)| PathPreimage { path, state })
            .collect())
    }
}

// Keep post-publication directory states and absences inline. All other
// transaction evidence can refer to sorted names in the pinned generation.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct References {
    digest: String,
    rows: BTreeMap<String, Vec<Reference>>,
}

impl References {
    fn index(&self, directory: &Path) -> io::Result<Arc<MetadataIndex>> {
        let source = stage::read_snapshot(&directory.join("preimages"))?
            .and_then(|(workspace, _)| workspace.snapshot)
            .ok_or_else(|| io::Error::other("missing transaction baseline"))?;
        if self.digest != source.digest()? {
            return Err(io::Error::other("transaction baseline changed"));
        }
        source.load()
    }

    pub(super) fn restore(&self, dir: &Path, records: &mut [super::ApplyRecord]) -> io::Result<()> {
        let index = self.index(dir)?;
        for record in records {
            let rows = self
                .rows
                .get(&record.apply_id)
                .ok_or_else(|| io::Error::other("missing baseline references"))?;
            for pos in rows {
                record.preimages.push(index.entry(pos)?);
            }
            record
                .preimages
                .sort_unstable_by(|a, b| a.path.cmp(&b.path));
        }
        Ok(())
    }
}

impl ApplyLedger {
    pub(super) fn reference_baseline(
        &mut self,
        record: &OverlayRecord,
        apply: &mut super::ApplyRecord,
    ) -> io::Result<()> {
        let Some((workspace, _)) = stage::read_snapshot(&record.stage_dir.join("preimages"))?
        else {
            if self.references.is_some() {
                return Err(io::Error::other("missing transaction baseline"));
            }
            return Ok(());
        };
        workspace.check_record(record)?;
        let source = workspace
            .snapshot
            .ok_or_else(|| io::Error::other("missing workspace"))?;
        let digest = source.digest()?;
        let references = self.references.get_or_insert_with(|| References {
            digest: digest.to_owned(),
            rows: BTreeMap::new(),
        });
        if references.digest != digest {
            return Err(io::Error::other("transaction baseline changed"));
        }
        let index = source.load()?;
        let rows = references.rows.entry(apply.apply_id.clone()).or_default();
        for entry in std::mem::take(&mut apply.preimages) {
            if let Some(reference) = index.reference(&source.root, &entry)? {
                rows.push(reference);
            } else {
                apply.preimages.push(entry);
            }
        }
        Ok(())
    }
}
