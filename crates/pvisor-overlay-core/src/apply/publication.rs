//! Publication of host entries under a durable Prepared intent.
use super::{
    ChangeEntry, ChangeEntryType, ChangeKind, OverlayError, OverlayRecord, PathFingerprint,
    PathPreimage, ProjectTarget, apply_parent, fingerprint_at, open_nofollow_directory,
    path_digest, published_fingerprint, read_owned_directory, recovery_fingerprint_matches,
};
use crate::sys::{exchange_leaf, move_leaf};
use pvisor_journal::api::{DurableFiles, Persistence};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fs::{self, File},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_TREE_EXCHANGE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    static BEFORE_RESTORE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    pub(super) static AFTER_EXCHANGE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

fn conflict(path: &Path) -> OverlayError {
    OverlayError::Apply(format!(
        "target changed after staging at {}; refusing to overwrite concurrent changes",
        path.display()
    ))
}

pub(super) fn claim_path(destination: &Path, id: &str) -> Result<PathBuf, OverlayError> {
    let name = destination
        .file_name()
        .ok_or_else(|| conflict(destination))?;
    let key = Path::new(id).join(name);
    Ok(apply_parent(destination)?.join(format!(".pvisor-claim-{}", path_digest(&key))))
}

fn retire(directory: &Path, parent: &File, discard_candidate: bool) -> Result<(), OverlayError> {
    // Never leave a receipt-less directory under the recoverable name.
    let trash = directory.with_file_name(format!(".pvisor-retired-{}", uuid::Uuid::new_v4()));
    move_leaf(parent, directory, parent, &trash)?;
    parent.sync_all()?;
    if discard_candidate {
        fs::remove_file(trash.join("original"))?;
    }
    fs::remove_file(trash.join(".pvisor-owner"))?;
    fs::remove_dir(trash)?;
    Ok(())
}

fn install(
    source: Option<(&File, &Path)>,
    parent: &File,
    destination: &Path,
) -> Result<(), OverlayError> {
    if let Some((from, source)) = source {
        move_leaf(from, source, parent, destination).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                conflict(destination)
            } else {
                e.into()
            }
        })?;
    } else if !matches!(
        fingerprint_at(destination, Path::new(""))?,
        PathFingerprint::Absent
    ) {
        return Err(conflict(destination));
    }
    Ok(())
}

fn identity(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

// Rename changes ctime, including through other hard links. Bind the two
// stable versions before the syscall so a crash needs no phase-bit update.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
struct Version {
    inode: (u64, u64),
    digest: [u8; 32],
}

fn observe(path: &Path) -> Result<(PathFingerprint, Option<Version>), OverlayError> {
    let before = stamp_at(path)?;
    let state = fingerprint_at(path, Path::new(""))?;
    let Some(stamp) = before else {
        if state != PathFingerprint::Absent {
            return Err(conflict(path));
        }
        return Ok((state, None));
    };
    let mut digest = Sha256::new();
    digest.update(serde_json::to_vec(&(stamp.modified, &state)).map_err(io::Error::other)?);
    if matches!(state, PathFingerprint::Directory { .. }) {
        let mut names = fs::read_dir(path)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        names.sort();
        for name in names {
            let child = version(&path.join(&name))?.ok_or_else(|| conflict(path))?;
            digest.update((name.len() as u64).to_le_bytes());
            digest.update(name.as_bytes());
            digest.update(child.inode.0.to_le_bytes());
            digest.update(child.inode.1.to_le_bytes());
            digest.update(child.digest);
        }
    }
    if state == PathFingerprint::Absent || stamp_at(path)?.as_ref() != Some(&stamp) {
        return Err(conflict(path));
    }
    Ok((
        state,
        Some(Version {
            inode: stamp.inode,
            digest: digest.finalize().into(),
        }),
    ))
}

fn version(path: &Path) -> Result<Option<Version>, OverlayError> {
    Ok(observe(path)?.1)
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Claim {
    name: String,
    original: Option<Version>,
    replacement: Option<Version>,
}

#[derive(PartialEq)]
enum Outcome {
    Published,
    Restored,
}

impl Claim {
    fn prepare(
        path: &Path,
        original: Option<Version>,
        build: impl FnOnce(&Path) -> Result<Option<Version>, OverlayError>,
    ) -> Result<(File, Self), OverlayError> {
        let mut proof = Self {
            name: path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| conflict(path))?
                .to_owned(),
            original,
            replacement: None,
        };
        super::publish_backup_dir(path, |temporary| {
            proof.replacement = build(temporary)?;
            if proof.original == proof.replacement {
                return Err(conflict(path));
            }
            super::write_owner(
                temporary,
                &serde_json::to_vec(&proof).map_err(io::Error::other)?,
            )
        })?;
        let (owner, saved) = Self::open(path)?;
        if saved != proof {
            return Err(conflict(path));
        }
        Ok((owner, proof))
    }

    fn open(path: &Path) -> Result<(File, Self), OverlayError> {
        let (directory, bytes) = read_owned_directory(path, 1024)?;
        let claim: Self = serde_json::from_slice(&bytes).map_err(|_| conflict(path))?;
        if path.file_name() != Some(claim.name.as_ref()) {
            return Err(conflict(path));
        }
        Ok((directory, claim))
    }

    fn publish(
        &self,
        owner: &File,
        slot: &Path,
        parent: &File,
        destination: &Path,
    ) -> Result<Outcome, OverlayError> {
        match (self.original, self.replacement) {
            (Some(_), Some(_)) => exchange_leaf(owner, slot, parent, destination)?,
            (Some(_), None) => move_leaf(parent, destination, owner, slot)?,
            (None, Some(_)) => move_leaf(owner, slot, parent, destination)?,
            (None, None) => return Err(conflict(destination)),
        }
        #[cfg(test)]
        {
            super::crash_process::interrupt("leaf-exchanged");
            super::crash_process::interrupt("tree-exchanged");
            if let Some(hook) = AFTER_EXCHANGE.take() {
                hook();
            }
        }
        owner.sync_all()?;
        parent.sync_all()?;
        #[cfg(test)]
        super::crash_process::interrupt("leaf-installed");
        if version(slot)? == self.original {
            return Ok(Outcome::Published);
        }
        // Compensation can itself race a second writer. Retain both names
        // until the caller can verify their identities again.
        if self.original.is_none() || version(destination)? != self.replacement {
            return Err(conflict(slot));
        }
        #[cfg(test)]
        if let Some(hook) = BEFORE_RESTORE.take() {
            hook();
        }
        if self.replacement.is_some() {
            exchange_leaf(owner, slot, parent, destination)?;
        } else {
            move_leaf(owner, slot, parent, destination)?;
        }
        parent.sync_all()?;
        owner.sync_all()?;
        if version(slot)? != self.replacement {
            return Err(conflict(slot));
        }
        Ok(Outcome::Restored)
    }

    fn orientation(
        &self,
        live: Option<Version>,
        held: Option<Version>,
        slot: &Path,
    ) -> Result<Orientation, OverlayError> {
        if self.original != self.replacement {
            if (live, held) == (self.original, self.replacement) {
                return Ok(Orientation::Ready);
            }
            if (live, held) == (self.replacement, self.original) {
                return Ok(Orientation::Installed);
            }
        }
        Err(conflict(slot))
    }
}

enum Orientation {
    Ready,
    Installed,
}

// A leaf slot may have to disappear before its parent receives final permissions.
#[derive(Serialize, Deserialize)]
enum Receipt {
    Leaf(Option<Version>),
    Directory((u64, u64)),
}

#[derive(Clone, Copy)]
pub(super) struct Batch<'a> {
    pub(super) record: &'a OverlayRecord,
    pub(super) id: &'a str,
}

impl Batch<'_> {
    fn key(self, path: &Path) -> PathBuf {
        self.record.stage_dir.join(format!(
            "publication-{}-{}",
            path_digest(Path::new(self.id)),
            path_digest(path)
        ))
    }

    fn save(self, path: &Path, receipt: Receipt) -> Result<(), OverlayError> {
        let key = self.key(path);
        let bytes = serde_json::to_vec(&(key.file_name(), receipt)).map_err(io::Error::other)?;
        Persistence::atomic_write(&key, &bytes, 0o600)
            .map_err(|e| OverlayError::Persist(e.to_string()))
    }

    fn read(self, path: &Path) -> Result<Option<Receipt>, OverlayError> {
        let key = self.key(path);
        let bytes = match super::read_receipt(&key, 4096) {
            Ok(bytes) => bytes,
            Err(OverlayError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let (name, receipt): (std::ffi::OsString, Receipt) =
            serde_json::from_slice(&bytes).map_err(|_| conflict(&key))?;
        if Some(name.as_os_str()) != key.file_name() {
            return Err(conflict(&key));
        }
        Ok(Some(receipt))
    }

    pub(super) fn remember_directory(self, path: &Path, dir: &File) -> Result<(), OverlayError> {
        self.save(path, Receipt::Directory(identity(&dir.metadata()?)))
    }

    pub(super) fn check_directory(self, path: &Path, dir: &File) -> Result<(), OverlayError> {
        let current = identity(&dir.metadata()?);
        if !matches!(self.read(path)?, Some(Receipt::Directory(expected)) if expected==current) {
            return Err(conflict(path));
        }
        Ok(())
    }

    pub(super) fn cleanup(self, paths: &[PathBuf]) -> Result<(), OverlayError> {
        for path in paths {
            match fs::remove_file(self.key(path)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

/// Keep the exchanged tree until the ledger commits. A recursive cleanup
/// must never leave a half-deleted slot that Prepared recovery would replay.
pub(super) struct Tree {
    pub(super) path: PathBuf,
    destination: PathBuf,
    claim: PathBuf,
    proof: Claim,
}

pub(super) fn tree_claim(backup: &Path, path: &Path) -> PathBuf {
    backup.join(format!("tree-{}", path_digest(&backup.join(path))))
}

impl Tree {
    pub(super) fn install(
        path: &Path,
        root: &Path,
        backup: &Path,
        parents: &mut super::ReplacementParents,
        delete: bool,
        build: impl FnOnce(&Path) -> Result<(), OverlayError>,
        verify: impl FnOnce() -> Result<(), OverlayError>,
    ) -> Result<Self, OverlayError> {
        let destination = root.join(path);
        let claim = tree_claim(backup, path);
        let parent = apply_parent(&destination)?;
        let parent_identity = identity(&fs::metadata(parent)?);
        let (owner, proof) = if stamp_at(&claim)?.is_some() {
            Claim::open(&claim)?
        } else {
            let original = version(&destination)?;
            Claim::prepare(&claim, original, |temp| {
                let staged = if delete {
                    None
                } else {
                    let candidate = temp.join("original");
                    build(&candidate)?;
                    Some(version(&candidate)?.ok_or_else(|| conflict(&candidate))?)
                };
                #[cfg(test)]
                super::crash_process::interrupt("tree-built");
                verify()?;
                Ok(staged)
            })?
        };
        let slot = claim.join("original");
        let live = version(&destination)?;
        let held = version(&slot)?;
        if proof.replacement.is_none() != delete {
            return Err(conflict(&claim));
        }
        match proof.orientation(live, held, &claim)? {
            Orientation::Ready => {
                #[cfg(test)]
                {
                    super::crash_process::interrupt("tree-ready");
                    if let Some(hook) = BEFORE_TREE_EXCHANGE.take() {
                        hook();
                    }
                }
                parents.rename(parent, |dir| {
                    if identity(&dir.metadata()?) != parent_identity {
                        return Err(conflict(parent));
                    }
                    match proof.publish(&owner, &slot, dir, &destination)? {
                        Outcome::Published => Ok(()),
                        Outcome::Restored => Err(conflict(&destination)),
                    }
                })?;
                #[cfg(test)]
                super::crash_process::interrupt("tree-synced");
            }
            Orientation::Installed => {
                owner.sync_all()?;
                open_nofollow_directory(parent)?.sync_all()?;
            }
        }
        Ok(Self {
            path: path.to_owned(),
            destination,
            claim,
            proof,
        })
    }

    pub(super) fn restore_deleted(
        root: &Path,
        backup: &Path,
        path: &Path,
    ) -> Result<(), OverlayError> {
        let claim = tree_claim(backup, path);
        if !claim.try_exists()? {
            return Ok(());
        }
        let destination = root.join(path);
        let (owner, proof) = Claim::open(&claim)?;
        let slot = claim.join("original");
        if proof.replacement.is_some() {
            return Err(conflict(&claim));
        }
        if matches!(
            proof.orientation(version(&destination)?, version(&slot)?, &slot)?,
            Orientation::Installed
        ) {
            let parent = open_nofollow_directory(apply_parent(&destination)?)?;
            move_leaf(&owner, &slot, &parent, &destination)?;
            parent.sync_all()?;
            owner.sync_all()?;
        }
        Ok(())
    }

    fn confirm(&self) -> Result<(), OverlayError> {
        if Claim::open(&self.claim)?.1 != self.proof
            || version(&self.destination)? != self.proof.replacement
            || version(&self.claim.join("original"))? != self.proof.original
        {
            return Err(conflict(&self.claim));
        }
        Ok(())
    }
}

pub(super) fn retire_trees(directory: &File, backup: &Path) -> Result<(), OverlayError> {
    let entries = fs::read_dir(backup)?.collect::<io::Result<Vec<_>>>()?;
    for entry in entries {
        if !entry.file_name().as_bytes().starts_with(b"tree-") {
            continue;
        }
        let claim = entry.path();
        let (_, proof) = Claim::open(&claim)?;
        if version(&claim.join("original"))? != proof.original {
            return Err(conflict(&claim));
        }
        let retired = backup.join(format!(".retired-{}", uuid::Uuid::new_v4()));
        move_leaf(directory, &claim, directory, &retired)?;
        directory.sync_all()?;
        #[cfg(test)]
        super::crash_process::interrupt("tree-retired");
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum Publication<'a> {
    Batch(Batch<'a>),
    Inline(Batch<'a>, &'a Path),
    Immediate(&'a str),
}

impl<'a> Publication<'a> {
    pub(super) fn child(self, path: &'a Path, finalize: bool) -> Self {
        match self {
            Self::Batch(batch) if finalize => Self::Inline(batch, path),
            other => other,
        }
    }

    pub(super) fn id(self) -> &'a str {
        match self {
            Self::Batch(batch) | Self::Inline(batch, _) => batch.id,
            Self::Immediate(id) => id,
        }
    }

    pub(super) fn leaf(
        self,
        parent: &File,
        destination: &Path,
        source: Option<(&File, &Path)>,
        verify: impl FnOnce() -> Result<(), OverlayError>,
    ) -> Result<(), OverlayError> {
        let parent_path = apply_parent(destination)?;
        let (before, original) = observe(destination)?;
        if matches!(before, PathFingerprint::Directory { .. }) {
            return Err(conflict(destination));
        }
        let replacement = match source {
            Some((_, path)) => Some(version(path)?.ok_or_else(|| conflict(path))?),
            _ => None,
        };
        verify()?;
        if identity(&parent.metadata()?) != identity(&fs::metadata(parent_path)?) {
            return Err(conflict(destination));
        }
        if original.is_none() && (replacement.is_none() || matches!(self, Self::Immediate(_))) {
            return install(source, parent, destination);
        }
        let claim = claim_path(destination, self.id())?;
        let (owner, proof) = Claim::prepare(&claim, original, |temporary| {
            if let Some((from, prepared)) = source {
                let owner = open_nofollow_directory(temporary)?;
                move_leaf(from, prepared, &owner, &temporary.join("original"))?;
                from.sync_all()?;
            }
            Ok(replacement)
        })?;
        #[cfg(test)]
        super::crash_process::interrupt("leaf-receipt");
        let slot = claim.join("original");
        #[cfg(test)]
        super::crash_process::interrupt("leaf-claimed");
        if proof.publish(&owner, &slot, parent, destination)? == Outcome::Restored {
            retire(&claim, parent, replacement.is_some())?;
            return Err(conflict(destination));
        }
        if !matches!(self, Self::Batch(_)) {
            if version(destination)? != replacement {
                return Err(conflict(destination));
            }
            if let Self::Inline(batch, path) = self {
                batch.save(path, Receipt::Leaf(replacement))?;
            }
            if original.is_some() {
                fs::remove_file(slot)?;
            }
            retire(&claim, parent, false)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Phase {
    Recover,
    Finish,
}

pub(super) fn reconcile(
    record: &OverlayRecord,
    id: &str,
    preimages: &[PathPreimage],
    changes: &[ChangeEntry],
    project: Option<&ProjectTarget>,
    phase: Phase,
) -> Result<BTreeSet<PathBuf>, OverlayError> {
    let batch = Batch { record, id };
    let trees = super::replacement_paths(changes)?;
    let originals: HashMap<_, _> = preimages
        .iter()
        .map(|p| (p.relative_path(), &p.state))
        .collect();
    let mut installed = BTreeSet::new();
    for change in changes {
        let path = change.relative_path();
        if trees.iter().any(|root| path.starts_with(root)) {
            continue;
        }
        if change.new_type == Some(ChangeEntryType::Directory) {
            if change.kind == ChangeKind::Added {
                let current = match project {
                    Some(target) => target.fingerprint(&path)?,
                    None => fingerprint_at(&record.target, &path)?,
                };
                if current != PathFingerprint::Absent {
                    let dir = match project {
                        Some(target) => target.directory(target.relative(&path)?)?,
                        None => open_nofollow_directory(&record.target.join(&path))?,
                    };
                    batch.check_directory(&path, &dir)?;
                }
            }
            continue;
        }
        let baseline = originals.get(&path).ok_or_else(|| conflict(&path))?;
        let (anchor, dest) = if let Some(target) = project {
            match target.parent(&path) {
                Ok((fd, leaf)) => (Some(fd), leaf),
                Err(OverlayError::Io(e))
                    if e.kind() == io::ErrorKind::NotFound
                        && phase == Phase::Recover
                        && **baseline == PathFingerprint::Absent
                        && batch.read(&path)?.is_none() =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        } else {
            (None, record.target.join(&path))
        };
        let claim = claim_path(&dest, id)?;
        let exists = if project.is_some() {
            claim.try_exists()?
        } else {
            let rel = claim
                .strip_prefix(&record.target)
                .map_err(|_| conflict(&dest))?;
            crate::core::layer_path(&record.target, rel)?.is_some()
        };
        let saved = batch.read(&path)?;
        if !exists && saved.is_none() {
            let current = match project {
                Some(target) => target.fingerprint(&path)?,
                None => fingerprint_at(&record.target, &path)?,
            };
            if !baseline.matches(&current)
                || (phase == Phase::Finish
                    && !(change.kind == ChangeKind::Deleted && current == PathFingerprint::Absent))
            {
                return Err(conflict(&dest));
            }
            continue;
        }
        let (current, live) = observe(&dest)?;
        let recovering = phase == Phase::Recover;
        let reset = |expected: Option<Version>| {
            recovering
                && baseline.matches(&current)
                && live.zip(expected).is_some_and(|(a, b)| a.inode == b.inode)
        };
        let mut done = false;
        if let Some(saved) = saved {
            let Receipt::Leaf(expected) = saved else {
                return Err(conflict(&dest));
            };
            if live == expected {
                done = true;
            } else if reset(expected) {
                fs::remove_file(batch.key(&path))?;
            } else {
                return Err(conflict(&dest));
            }
        }
        if exists {
            let parent = match anchor {
                Some(fd) => fd,
                None => open_nofollow_directory(apply_parent(&dest)?)?,
            };
            let (owner, proof) = Claim::open(&claim)?;
            if proof.replacement.is_none() != (change.kind == ChangeKind::Deleted) {
                return Err(conflict(&claim));
            }
            let slot = claim.join("original");
            let (displaced, held) = observe(&slot)?;
            if recovering {
                owner.sync_all()?;
                parent.sync_all()?;
            }
            let mut discard_candidate = false;
            if done && held.is_none() && live == proof.replacement {
                // Retirement crossed a process boundary.
            } else if reset(proof.replacement) && held == proof.original && displaced == current {
                fs::remove_file(&slot)?;
            } else {
                match proof.orientation(live, held, &slot)? {
                    Orientation::Ready if recovering && baseline.matches(&current) && !done => {
                        discard_candidate = held.is_some();
                    }
                    Orientation::Installed if baseline.matches(&displaced) => {
                        if live.is_some()
                            && current != published_fingerprint(record.upper.path(), &path)?
                        {
                            return Err(conflict(&dest));
                        }
                        batch.save(&path, Receipt::Leaf(live))?;
                        done = true;
                        if held.is_some() {
                            fs::remove_file(&slot)?;
                        }
                        #[cfg(test)]
                        super::crash_process::interrupt("leaf-retiring");
                    }
                    _ => return Err(conflict(&claim)),
                }
            }
            retire(&claim, &parent, discard_candidate)?;
        }
        if done {
            installed.insert(path);
        }
    }
    Ok(installed)
}

#[derive(PartialEq)]
struct Stamp {
    inode: (u64, u64),
    changed: (i64, i64),
    modified: (i64, i64),
    size: u64,
}

fn stamp(
    record: &OverlayRecord,
    project: Option<&ProjectTarget>,
    path: &Path,
) -> Result<Option<Stamp>, OverlayError> {
    if let Some(target) = project {
        if target.relative(path)?.as_os_str().is_empty() {
            return stamp_at(&super::fd_directory(&target.root));
        }
        let (_anchor, leaf) = target.parent(path)?;
        stamp_at(&leaf)
    } else {
        stamp_at(&record.target.join(path))
    }
}

fn stamp_at(path: &Path) -> Result<Option<Stamp>, OverlayError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(Stamp {
            inode: identity(&meta),
            changed: (meta.ctime(), meta.ctime_nsec()),
            modified: (meta.mtime(), meta.mtime_nsec()),
            size: meta.len(),
        })),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn verify_batch(
    record: &OverlayRecord,
    id: &str,
    preimages: &[PathPreimage],
    changes: &[ChangeEntry],
    project: Option<&ProjectTarget>,
    trees: &[Tree],
) -> Result<Vec<PathPreimage>, OverlayError> {
    #[cfg(test)]
    if let Some(hook) = super::BEFORE_BATCH_CHECK.take() {
        hook();
    }
    reconcile(record, id, preimages, changes, project, Phase::Finish)?;
    let mut by_source = HashMap::new();
    let mut by_destination = HashMap::new();
    let mut observed = Vec::with_capacity(changes.len());
    let mut directories = Vec::new();
    let mut ancestors = BTreeSet::new();
    for change in changes {
        let path = change.relative_path();
        ancestors.extend(path.ancestors().skip(1).map(Path::to_owned));
        let destination = record.target.join(&path);
        let published = stamp(record, project, &path)?;
        if let Some(receipt) = (Batch { record, id }).read(&path)? {
            let expected = match receipt {
                Receipt::Leaf(version) => version.map(|v| v.inode),
                Receipt::Directory(inode) => Some(inode),
            };
            if published.as_ref().map(|s| s.inode) != expected {
                return Err(conflict(&destination));
            }
        }
        if change.kind == ChangeKind::Deleted {
            if published.is_some() {
                return Err(conflict(&destination));
            }
        } else {
            let state = published.as_ref().ok_or_else(|| conflict(&destination))?;
            let current = match project {
                Some(target) => target.fingerprint(&path)?,
                None => fingerprint_at(&record.target, &path)?,
            };
            let desired = published_fingerprint(record.upper.path(), &path)?;
            if desired == PathFingerprint::Absent
                || !recovery_fingerprint_matches(&current, &desired)
            {
                return Err(conflict(&destination));
            }
            if matches!(current, PathFingerprint::Directory { .. }) {
                directories.push(PathPreimage {
                    path: path.as_os_str().as_bytes().to_vec(),
                    state: current,
                });
            }
            let source = fs::symlink_metadata(record.upper.path().join(&path))?;
            if source.is_file() {
                let origin = identity(&source);
                if by_source
                    .insert(origin, state.inode)
                    .is_some_and(|prev| prev != state.inode)
                    || by_destination
                        .insert(state.inode, origin)
                        .is_some_and(|prev| prev != origin)
                {
                    return Err(conflict(&destination));
                }
            }
        }
        observed.push((path, published));
    }
    for (path, _) in &observed {
        ancestors.remove(path);
    }
    for original in preimages {
        let path = original.relative_path();
        if !ancestors.contains(&path)
            || !matches!(original.state, PathFingerprint::Directory { .. })
        {
            continue;
        }
        let before = stamp(record, project, &path)?;
        let current = match project {
            Some(target) => target.fingerprint(&path)?,
            None => fingerprint_at(&record.target, &path)?,
        };
        if !recovery_fingerprint_matches(&current, &original.state) {
            return Err(conflict(&record.target.join(&path)));
        }
        observed.push((path, before));
        directories.push(PathPreimage {
            path: original.path.clone(),
            state: current,
        });
    }
    #[cfg(test)]
    if let Some(hook) = super::AFTER_BATCH_SCAN.take() {
        hook();
    }
    for tree in trees {
        tree.confirm()?;
    }
    // Earlier names must remain stable while later payloads are hashed.
    for (path, expected) in observed {
        if stamp(record, project, &path)? != expected {
            return Err(conflict(&record.target.join(path)));
        }
    }
    if let Some(target) = project {
        target.check_binding()?;
    }
    Ok(directories)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::after_exchange(false)]
    #[case::during_compensation(true)]
    fn exchange_keeps_both_concurrent_edits(#[case] late: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = File::open(tmp.path()).unwrap();
        let live = tmp.path().join("file");
        let staged = tmp.path().join("new");
        fs::write(&live, b"original").unwrap();
        fs::write(&staged, b"staged").unwrap();
        let edit = live.clone();
        let timing = if late {
            &BEFORE_RESTORE
        } else {
            &AFTER_EXCHANGE
        };
        timing.set(Some(Box::new(move || {
            assert_eq!(fs::read(&edit).unwrap(), b"staged");
            fs::write(edit, b"second").unwrap();
        })));
        let result =
            Publication::Immediate("race").leaf(&dir, &live, Some((&dir, &staged)), || {
                fs::write(&live, b"first")?;
                Ok(())
            });
        assert!(result.is_err());
        let private = claim_path(&live, "race").unwrap().join("original");
        let (first, second) = if late {
            (live, private)
        } else {
            (private, live)
        };
        assert_eq!(fs::read(first).unwrap(), b"first");
        assert_eq!(fs::read(second).unwrap(), b"second");
    }
}
