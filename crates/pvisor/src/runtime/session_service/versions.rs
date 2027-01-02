//! Workspace publications are private to one stopped execution, not Apply batches.
use crate::{ExecutionRecord, execution_inputs::ImageStorage};
use pvisor_core::overlay::OverlayState;
use serde::{Deserialize, Serialize};

const KEY: &str = "pvisor.workspace_storage";

/// Bounded source scan, not a launch guarantee. Counts are lower bounds
/// when traversal stopped at an unsupported entry or the entry limit.
#[derive(Default, Serialize)]
pub struct WorkspaceScan {
    /// Regular files seen, excluding symlinks.
    pub files: u64,
    /// Sum of logical regular file lengths.
    pub bytes: u64,
    /// Entries inspected, including the root.
    pub entries: u64,
    /// Up to five largest top-level paths and their logical bytes.
    pub largest: Vec<(String, u64)>,
    /// True when the scanner visited every entry.
    pub complete: bool,
    /// First admission issue, if any.
    pub blocker: Option<String>,
}

/// Storage selected at launch. This is evidence, not permission to open a store.
#[derive(Debug, Serialize, Deserialize)]
pub struct WorkspaceStorage {
    /// `native` or `wal_lsm`.
    pub backend: String,
    /// Why automatic WAL admission declined this workspace.
    pub reason: Option<String>,
    /// Digest of the ordered, confirmed publication list, when versioned.
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog_sha256: Option<String>,
    /// Whether a stopped retained stage can still serve this catalog.
    pub available: bool,
    /// Current cleanup boundary, not a durable backup guarantee.
    pub retention: String,
}

impl WorkspaceStorage {
    /// Names are local to one execution and cannot shadow built-in selectors.
    pub fn valid_name(name: &str) -> bool {
        name.len() <= 64
            && name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            && !matches!(name, "initial" | "latest")
            && !name
                .strip_prefix('v')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }

    /// Check source-tree eligibility without importing files or booting a VM.
    /// Image, device, mount and final capture checks still run at launch.
    pub fn check_source(path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(reason) = Self::scan(path)?.blocker {
            anyhow::bail!("{reason}");
        }
        Ok(())
    }

    /// Inspect the same admission limits as launch without importing contents.
    pub fn scan(path: &std::path::Path) -> anyhow::Result<WorkspaceScan> {
        #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
        return crate::executor::vm::workspace_wal::check_source(path);
        #[cfg(not(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64")))]
        anyhow::bail!(
            "versioned workspace {:?} requires Linux x86-64 with lsm-stage",
            path
        )
    }

    fn record(self, record: &mut ExecutionRecord) {
        record
            .orchestration
            .insert(KEY.into(), serde_json::json!(self));
    }

    pub(super) fn for_record(record: &ExecutionRecord) -> Option<Self> {
        let mut info: Self = serde_json::from_value(record.orchestration.get(KEY)?.clone()).ok()?;
        if info.catalog_sha256.is_some() {
            let pins = record.stage_dir().join("pins.json").is_file();
            if record.overlay.as_ref()?.state != OverlayState::Staged {
                info.available = pins;
                info.retention = if pins {
                    "pinned versions and comparison baseline only"
                } else {
                    "unavailable after stage cleanup"
                }
                .into();
            } else if pins {
                info.retention =
                    "host pins survive full apply and drop; other versions are temporary".into();
            }
        }
        Some(info)
    }
}

/// Separate ledgers keep accepting a saved proposal from pruning the writer's upper.
pub(crate) fn writebacks(
    record: &ExecutionRecord,
) -> anyhow::Result<Vec<pvisor_core::overlay::ApplyRecord>> {
    Ok(version_batches(record)?
        .into_iter()
        .map(|(_, batch)| batch)
        .collect())
}

pub(super) fn version_batches(
    record: &ExecutionRecord,
) -> anyhow::Result<Vec<(String, pvisor_core::overlay::ApplyRecord)>> {
    let mut records = Vec::new();
    let Some(overlay) = &record.overlay else {
        return Ok(records);
    };
    let root = record.stage_dir().join("version-writes");
    if !root.try_exists()? {
        return Ok(records);
    }
    anyhow::ensure!(
        root.canonicalize()? == root,
        "invalid version writeback directory"
    );
    let mut dirs = std::fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>()?;
    dirs.sort_by_key(|e| e.file_name());
    for entry in dirs {
        anyhow::ensure!(entry.file_type()?.is_dir(), "invalid version writeback");
        let filename = entry.file_name();
        let version = filename
            .to_str()
            .and_then(|s| s.split('-').nth(1))
            .filter(|v| {
                v.strip_prefix('v')
                    .is_some_and(|n| n.parse::<usize>().is_ok())
            })
            .ok_or_else(|| anyhow::anyhow!("invalid version writeback identity"))?;
        for batch in crate::runtime::load_apply_records(&entry.path())? {
            anyhow::ensure!(
                batch.overlay_id == overlay.id && batch.target == overlay.target,
                "historical writeback identity mismatch"
            );
            records.push((version.to_owned(), batch));
        }
    }
    Ok(records)
}

pub(crate) fn check_writebacks(record: &ExecutionRecord) -> anyhow::Result<()> {
    anyhow::ensure!(
        writebacks(record)?
            .iter()
            .all(|r| r.state == pvisor_core::overlay::ApplyRecordState::Committed),
        "pending historical apply; preserve the stage and inspect history --applied"
    );
    Ok(())
}

/// Never subtract ledger paths from the sealed inventory. A later proposal or
/// a host edit can differ even when the same path was previously accepted.
pub(super) fn satisfied(
    record: &ExecutionRecord,
    changes: &[pvisor_core::overlay::ChangeEntry],
    batches: &[pvisor_core::overlay::ApplyRecord],
) -> std::collections::BTreeSet<std::path::PathBuf> {
    use pvisor_core::overlay::ApplyRecordState;
    let mut result = std::collections::BTreeSet::new();
    let Some(overlay) = &record.overlay else {
        return result;
    };
    if batches.is_empty()
        || overlay.state != OverlayState::Staged
        || record.workspace.as_ref() != Some(&overlay.target)
        || super::apply_command::check_comparison_roots(record, overlay).is_err()
        || batches
            .iter()
            .any(|b| b.state != ApplyRecordState::Committed)
    {
        return result;
    }
    let accepted: std::collections::HashSet<_> = batches
        .iter()
        .flat_map(|b| b.changes.iter().map(|c| c.relative_path()))
        .collect();
    for change in changes {
        let path = change.relative_path();
        if accepted.contains(&path)
            && pvisor_overlay_core::apply::proposal_satisfied(overlay, change).unwrap_or(false)
        {
            result.insert(path);
        }
    }
    result
}

pub(super) fn pin_names(record: &ExecutionRecord) -> anyhow::Result<Vec<String>> {
    #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
    return wal::pin_names(record);
    #[cfg(not(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = record;
        Ok(Vec::new())
    }
}

pub(crate) fn native(record: &mut ExecutionRecord, storage: &ImageStorage) {
    let reason = match storage {
        ImageStorage::NativeReason(reason) => reason.clone(),
        _ => "workspace WAL requires a compatible fresh RNGK VM and retained project stage".into(),
    };
    WorkspaceStorage {
        backend: "native".into(),
        reason: Some(reason),
        catalog_sha256: None,
        available: false,
        retention: "no workspace versions".into(),
    }
    .record(record);
}

#[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
pub use wal::{WorkspaceVersion, WorkspaceVersions};
#[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
pub(crate) use wal::{name_revision, seal};

#[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
mod wal {
    use super::*;
    use crate::runtime::completion::read_file;
    use crate::session_service::{
        ServiceContext, SessionSelection, SessionService, check_selected_record,
    };
    use crate::{StageRevision, runtime::StageLease};
    use anyhow::{Context, Result, ensure};
    use pvisor_core::overlay::{ChangeEntry, ChangeEntryType, ChangeKind};
    use pvisor_overlay_core::stage::lsm::{LsmStage, PublishedStage};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    fn names(dir: &Path) -> Result<BTreeMap<String, StageRevision>> {
        let path = dir.join("names");
        if !path.try_exists()? {
            return Ok(BTreeMap::new());
        }
        let entries: BTreeMap<String, StageRevision> = serde_json::from_slice(&read_file(&path)?)?;
        ensure!(
            entries.keys().all(|n| WorkspaceStorage::valid_name(n)),
            "invalid workspace version name"
        );
        Ok(entries)
    }

    pub(crate) fn name_revision(dir: &Path, name: &str, revision: StageRevision) -> Result<()> {
        ensure!(
            WorkspaceStorage::valid_name(name),
            "invalid or reserved workspace version name"
        );
        let lock = std::fs::File::open(dir)?;
        fs2::FileExt::try_lock_exclusive(&lock)?;
        let mut entries = names(dir)?;
        if let Some(old) = entries.get(name) {
            ensure!(*old == revision, "version name {name} already assigned");
            return Ok(());
        }
        ensure!(entries.len() < 4096, "workspace version name limit reached");
        entries.insert(name.into(), revision);
        pvisor_core::persistence::Persistence::atomic_write(
            &dir.join("names"),
            &serde_json::to_vec(&entries)?,
            0o600,
        )?;
        Ok(())
    }

    fn directory(record: &ExecutionRecord) -> Result<PathBuf> {
        let overlay = record.overlay.as_ref().context("no workspace stage")?;
        let work = &overlay.upper.work_dir;
        let dir = work.join("workspace-wal");
        ensure!(
            work == &overlay.stage_dir.join("work") && dir.canonicalize()? == dir,
            "workspace version storage does not belong to this stage"
        );
        Ok(dir)
    }

    fn digest(record: &ExecutionRecord, bytes: &[u8]) -> Result<String> {
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(
            &record.session_id,
            &record.execution_id,
            &record.workspace,
        ))?);
        hash.update(bytes);
        Ok(crate::util::encode_hex(&hash.finalize()))
    }

    fn catalog(
        store: &LsmStage,
        bytes: &[u8],
        base: StageRevision,
        tip: StageRevision,
    ) -> Result<Vec<StageRevision>> {
        let items: Vec<StageRevision> = serde_json::from_slice(bytes)?;
        ensure!(
            items.first() == Some(&base)
                && items.last() == Some(&tip)
                && store.latest() == tip
                && store.revision(base.number())? == base,
            "workspace publication endpoints disagree with the receipt"
        );
        for pair in items.windows(2) {
            let r = pair[1];
            ensure!(
                r.number() > pair[0].number()
                    && store.revision(r.number())? == r
                    && store.parent(r)? == Some(base),
                "invalid workspace publication order or base"
            );
        }
        Ok(items)
    }

    pub(crate) fn seal(
        record: &mut ExecutionRecord,
        store: &LsmStage,
        base: StageRevision,
        tip: StageRevision,
    ) -> Result<()> {
        let bytes = read_file(&directory(record)?.join("reported"))?;
        catalog(store, &bytes, base, tip)?;
        WorkspaceStorage {
            backend: "wal_lsm".into(),
            reason: None,
            catalog_sha256: Some(digest(record, &bytes)?),
            available: true,
            retention: "until stage cleanup (full apply, drop or removal); export first".into(),
        }
        .record(record);
        Ok(())
    }

    /// A logical save point in publication order, not a raw WAL offset.
    #[derive(Serialize)]
    pub struct WorkspaceVersion {
        /// Stage-local selector, starting at `v1`.
        pub id: String,
        /// Host publication time in milliseconds, if recorded.
        pub committed_at_unix_ms: Option<u64>,
        /// Changed non-root entries since the preceding visible version.
        pub changed_paths: usize,
        /// Temporary names and host pins for this view.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub names: Vec<String>,
        /// Only host pins survive terminal cleanup.
        pub pins: Vec<String>,
        #[serde(skip)]
        revision: StageRevision,
    }

    #[derive(Serialize, Deserialize)]
    struct Retained {
        id: String,
        time: Option<u64>,
        changes: usize,
        original: StageRevision,
        copy: StageRevision,
        pins: Vec<String>,
    }

    #[derive(Serialize, Deserialize)]
    struct Archive {
        key: String,
        views: Vec<Retained>,
    }

    impl Archive {
        fn directory(&self, record: &ExecutionRecord) -> PathBuf {
            record.stage_dir().join(format!("pinned-{}", self.key))
        }

        fn read(record: &ExecutionRecord) -> Result<Option<Self>> {
            let path = record.stage_dir().join("pins.json");
            if !path.try_exists()? {
                return Ok(None);
            }
            let (archive, expected): (Self, String) = serde_json::from_slice(&read_file(&path)?)?;
            ensure!(
                digest(record, &serde_json::to_vec(&archive)?)? == expected
                    && archive.key.len() == 32
                    && archive.key.bytes().all(|b| b.is_ascii_hexdigit())
                    && archive.views.first().is_some_and(|v| v.id == "v1")
                    && archive.views.iter().any(|v| !v.pins.is_empty()),
                "invalid pin manifest for this execution"
            );
            Ok(Some(archive))
        }
    }

    pub(super) fn pin_names(record: &ExecutionRecord) -> Result<Vec<String>> {
        Ok(Archive::read(record)?
            .into_iter()
            .flat_map(|a| a.views)
            .flat_map(|v| v.pins)
            .collect())
    }

    /// One verified publication prefix. Only stopped histories own a completion
    /// bundle and stage lease. Live histories do not authorize mutations.
    pub struct WorkspaceVersions {
        record: ExecutionRecord,
        pub(crate) bundle: Option<crate::ExecutionBundle>,
        storage: WorkspaceStorage,
        store: Option<PublishedStage>,
        archive: Option<Archive>,
        entries: Vec<WorkspaceVersion>,
        _lease: Option<StageLease>,
    }

    impl SessionService {
        /// Open the confirmed catalog under the stopped stage lease. After
        /// cleanup only pins and their baseline remain. Invalid evidence fails closed.
        pub fn workspace_versions(
            context: &ServiceContext<'_>,
            session: &SessionSelection,
        ) -> Result<WorkspaceVersions> {
            let selected = Self::resolve_query(context, session)?;
            let (record, lease, observation) = selected.lock_with_evidence(false)?;
            check_selected_record(&selected, &record)?;
            context.check(&record)?;
            record.require_stopped()?;
            let (_, bundle) = observation
                .committed
                .context("workspace history requires confirmed execution completion; interrupted runs without final evidence cannot serve even named versions. Preserve the stage and inspect status --json")?;
            let storage = WorkspaceStorage::for_record(&record).context(
                "no workspace version catalog recorded; use a new eligible RNGK staged workspace",
            )?;
            ensure!(
                record.orchestration.get(KEY) == bundle.orchestration.get(KEY),
                "workspace storage differs from completion evidence"
            );
            let mut history = WorkspaceVersions {
                record,
                bundle: Some(bundle),
                storage,
                store: None,
                archive: None,
                entries: Vec::new(),
                _lease: Some(lease),
            };
            let record = &history.record;
            let storage = &history.storage;
            if let Some(expected) = &storage.catalog_sha256
                && let Some(overlay) = &record.overlay
                && overlay.state == OverlayState::Staged
            {
                ensure!(
                    record.workspace.as_ref() == Some(&overlay.target)
                        && overlay.target != Path::new("/")
                        && overlay.excluded_paths.is_empty()
                        && overlay.access_policy.same_rules(&Default::default()),
                    "history requires a single unrestricted project stage"
                );
                ensure!(
                    !crate::runtime::load_apply_records(&overlay.stage_dir)?
                        .iter()
                        .any(|r| r.state != pvisor_core::overlay::ApplyRecordState::Committed),
                    "pending apply blocks workspace versions; inspect review --history"
                );
                let dir = directory(record)?;
                let bytes = read_file(&dir.join("reported"))
                    .context("workspace version catalog missing or invalid")?;
                ensure!(
                    digest(record, &bytes)? == *expected,
                    "workspace version catalog mismatch"
                );
                let (base, tip) = serde_json::from_slice(&read_file(&dir.join("receipt"))?)?;
                let wal = LsmStage::open(&dir, tip)?;
                let items = catalog(&wal, &bytes, base, tip)?;
                history.load(wal.into(), items, names(&dir)?)?;
            }
            history.load_pins()?;
            Ok(history)
        }
    }

    impl WorkspaceVersions {
        pub(crate) fn live(record: ExecutionRecord, expected: StageRevision) -> Result<Self> {
            let dir = directory(&record)?;
            // Read names first so a concurrent save cannot point beyond this cut.
            let labels = names(&dir)?;
            let (base, tip): (StageRevision, StageRevision) =
                serde_json::from_slice(&read_file(&dir.join("receipt"))?)?;
            ensure!(
                base == expected,
                "workspace publication belongs to another launch"
            );
            let wal = LsmStage::published_view(&dir, tip)?;
            // The writer appends exactly one sibling delta per acknowledged barrier.
            let items: Vec<_> = wal
                .history()
                .filter(|r| r.number() >= base.number())
                .collect();
            ensure!(items.first() == Some(&base), "missing workspace baseline");
            for &r in items.iter().skip(1) {
                ensure!(
                    wal.parent(r)? == Some(base),
                    "invalid workspace publication parent"
                );
            }
            let mut history = Self {
                record,
                bundle: None,
                _lease: None,
                entries: Vec::new(),
                store: None,
                archive: None,
                storage: WorkspaceStorage {
                    backend: "wal_lsm".into(),
                    available: true,
                    catalog_sha256: None,
                    reason: None,
                    retention:
                        "running; unsaved writes excluded; retention requires confirmed exit".into(),
                },
            };
            history.load(wal, items, labels)?;
            history.load_pins()?;
            Ok(history)
        }

        fn load(
            &mut self,
            wal: PublishedStage,
            items: Vec<StageRevision>,
            labels: BTreeMap<String, StageRevision>,
        ) -> Result<()> {
            let entries = &mut self.entries;
            let base = *items.first().context("missing workspace baseline")?;
            let mut aliases = BTreeMap::<u64, Vec<_>>::new();
            for (name, revision) in labels {
                aliases
                    .entry(revision.number())
                    .or_default()
                    .push((name, revision));
            }
            let mut previous = base;
            for revision in items {
                let mut names = Vec::new();
                for (name, bound) in aliases.remove(&revision.number()).unwrap_or_default() {
                    ensure!(bound == revision, "workspace name revision mismatch");
                    names.push(name);
                }
                let changed_paths = if revision == base {
                    0
                } else {
                    let count = wal
                        .diff(previous, revision)?
                        .iter()
                        .filter(|p| !p.as_os_str().is_empty())
                        .count();
                    if count == 0 {
                        let last: &mut WorkspaceVersion =
                            entries.last_mut().context("missing initial version")?;
                        last.names.extend(names);
                        continue;
                    }
                    count
                };
                entries.push(WorkspaceVersion {
                    id: format!("v{}", entries.len() + 1),
                    committed_at_unix_ms: wal.committed_at(revision)?,
                    changed_paths,
                    names,
                    pins: Vec::new(),
                    revision,
                });
                previous = revision;
            }
            ensure!(
                aliases.is_empty(),
                "workspace name outside confirmed catalog"
            );
            self.store = Some(wal);
            Ok(())
        }

        fn load_pins(&mut self) -> Result<()> {
            let Some(archive) = Archive::read(&self.record)? else {
                return Ok(());
            };
            if self.store.is_some() {
                for retained in &archive.views {
                    let entry = self
                        .entries
                        .iter_mut()
                        .find(|e| e.id == retained.id)
                        .context("pin outside publication prefix; retry history")?;
                    ensure!(entry.revision == retained.original, "pin revision mismatch");
                    entry.pins.clone_from(&retained.pins);
                    entry.names.extend(retained.pins.iter().cloned());
                }
                self.storage.retention =
                    "host pins survive full apply and drop; other versions are temporary".into();
            } else {
                let dir = archive.directory(&self.record);
                ensure!(dir.canonicalize()? == dir, "invalid pin directory");
                let tip = archive.views.last().context("empty pin archive")?.copy;
                let store = LsmStage::published_view(&dir, tip)?;
                for view in &archive.views {
                    ensure!(
                        store.revision(view.copy.number())? == view.copy,
                        "invalid pin receipt"
                    );
                    self.entries.push(WorkspaceVersion {
                        id: view.id.clone(),
                        revision: view.copy,
                        names: view.pins.clone(),
                        pins: view.pins.clone(),
                        committed_at_unix_ms: view.time,
                        changed_paths: view.changes,
                    });
                }
                self.store = Some(store);
            }
            self.archive = Some(archive);
            Ok(())
        }

        /// The original proposal is gone. Only host pins and the baseline remain.
        pub fn retained_only(&self) -> bool {
            !self.is_live()
                && self
                    .record
                    .overlay
                    .as_ref()
                    .is_some_and(|o| o.state != OverlayState::Staged)
        }

        pub(crate) fn backing(&self) -> Result<PathBuf> {
            if self.retained_only() {
                Ok(self
                    .archive
                    .as_ref()
                    .context("missing retained workspace")?
                    .directory(&self.record))
            } else {
                directory(&self.record)
            }
        }

        /// Retain one published file view, or release a pin when `id` is None.
        /// Reopen history after a change. Live mutations use the container generation fence.
        pub fn change_pin(&self, id: Option<&str>, name: &str) -> Result<()> {
            ensure!(
                !self.is_live(),
                "live pin requires the container owner fence"
            );
            self.update_pins(id, name)
        }

        pub(crate) fn update_pins(&self, id: Option<&str>, name: &str) -> Result<()> {
            ensure!(
                WorkspaceStorage::valid_name(name) && !name.starts_with("guest-"),
                "invalid or reserved pin name"
            );
            let root = self.record.stage_dir();
            let lock = std::fs::File::open(&root)?;
            fs2::FileExt::try_lock_exclusive(&lock)?;
            let old = Archive::read(&self.record)?;
            ensure!(
                old.as_ref().map(|a| &a.key) == self.archive.as_ref().map(|a| &a.key),
                "pins changed; retry"
            );
            let target = id.map(|v| self.resolve(v)).transpose()?;
            let existing = self
                .entries
                .iter()
                .find(|e| e.pins.iter().any(|n| n == name));
            if let Some(entry) = target {
                if let Some(bound) = existing {
                    ensure!(entry.id == bound.id, "pin {name} already assigned");
                    return Ok(());
                }
                ensure!(
                    !self
                        .entries
                        .iter()
                        .any(|e| e.names.iter().any(|n| n == name)),
                    "name already in use"
                );
            } else {
                ensure!(existing.is_some(), "not a host pin: {name}");
            }
            let mut views = Vec::new();
            for entry in &self.entries {
                let mut pins = entry.pins.clone();
                pins.retain(|n| n != name);
                if target.is_some_and(|t| t.id == entry.id) {
                    pins.push(name.to_owned());
                }
                if pins.is_empty() && entry.id != "v1" {
                    continue;
                }
                views.push(Retained {
                    id: entry.id.clone(),
                    time: entry.committed_at_unix_ms,
                    changes: entry.changed_paths,
                    original: entry.revision,
                    copy: entry.revision,
                    pins,
                });
            }
            let manifest = root.join("pins.json");
            if views.iter().any(|v| !v.pins.is_empty()) {
                let archive = self.copy_pins(views)?;
                let hash = digest(&self.record, &serde_json::to_vec(&archive)?)?;
                crate::util::write_private_json(&manifest, &(archive, hash))?;
            } else {
                std::fs::remove_file(manifest)?;
                lock.sync_all()?;
            }
            if let Some(old) = old {
                std::fs::remove_dir_all(old.directory(&self.record))
                    .context("pin change committed; old archive cleanup failed")?;
                lock.sync_all()?;
            }
            Ok(())
        }

        fn copy_pins(&self, mut views: Vec<Retained>) -> Result<Archive> {
            let root = self.record.stage_dir();
            let temp = tempfile::tempdir_in(&root)?;
            let (store, _) = self.select("initial")?;
            let dir = self.backing()?;
            let origin = self.origin()?;
            let selected = views.iter().map(|v| v.original).collect::<Vec<_>>();
            let (_, copies) = store.export_workspace_views(origin, &selected, temp.path())?;
            for (view, revision) in views.iter_mut().zip(copies) {
                view.copy = revision;
            }
            let seed = temp.path().join("launch-observations");
            if dir.join("launch-observations").try_exists()? {
                std::fs::copy(dir.join("launch-observations"), &seed)?;
            } else {
                pvisor_overlay_core::stage::export_observations(&root.join("preimages"), &seed)?;
            }
            std::fs::File::open(seed)?.sync_all()?;
            std::fs::File::open(temp.path())?.sync_all()?;
            let archive = Archive {
                key: uuid::Uuid::new_v4().simple().to_string(),
                views,
            };
            std::fs::rename(temp.path(), archive.directory(&self.record))?;
            std::fs::File::open(root)?.sync_all()?;
            Ok(archive)
        }

        /// True when the writer is still active and no final exit is asserted.
        pub fn is_live(&self) -> bool {
            self.bundle.is_none()
        }

        pub(crate) fn project(
            &self,
            id: &str,
            root: &Path,
        ) -> Result<(pvisor_core::overlay::OverlayRecord, String)> {
            use crate::runtime;
            ensure!(
                !self.is_live(),
                "historical apply requires confirmed completion"
            );
            let source = &self.record;
            let original = source.overlay.as_ref().context("no workspace")?;
            ensure!(
                original.state == OverlayState::Staged,
                "the original proposal was already resolved; use exec to create a new proposal"
            );
            ensure!(
                runtime::load_apply_records(&original.stage_dir)?.is_empty(),
                "cannot project a version after applying the current proposal"
            );
            ensure!(
                source.overlay_lowers == [original.target.clone()]
                    && original.baseline_lower.is_none(),
                "historical apply requires one original project"
            );
            self.project_into(id, root, &original.target)
        }

        fn project_into(
            &self,
            id: &str,
            root: &Path,
            lower: &Path,
        ) -> Result<(pvisor_core::overlay::OverlayRecord, String)> {
            use crate::runtime;
            use pvisor_core::overlay::{StageDurability, StageRecording};
            use pvisor_overlay_core::{OverlayCore, stage};
            let source = &self.record;
            let original = source.overlay.as_ref().context("no workspace")?;
            let entry = self.resolve(id)?;
            let dir = self.backing()?;
            let origin = self.origin()?;
            let lowers = vec![lower.to_owned()];
            let mut overlay = runtime::prepare_overlay_record_mountless(
                &runtime::new_stage_record(&original.id, lower.to_owned(), root.to_owned()),
                &lowers,
                Default::default(),
                &source.session_id,
                runtime::StageStart::Fresh,
                StageDurability::Checkpoint,
                StageRecording::On,
            )?;
            let journal = root.join("preimages");
            if self.is_live() || self.retained_only() {
                stage::inherit_observations(&dir.join("launch-observations"), &journal)?;
            } else {
                let seed = root.join("observations");
                stage::export_observations(&original.stage_dir.join("preimages"), &seed)?;
                stage::inherit_observations(&seed, &journal)?;
                std::fs::remove_file(seed)?;
            }
            if entry.revision != origin {
                let core = OverlayCore::open_existing(
                    lowers,
                    overlay.upper.upper_dir.clone(),
                    None,
                    vec![],
                    Some(journal),
                )?;
                crate::StagePack::open(&dir, entry.revision)?.project_upper(origin, &core)?;
            }
            runtime::stage_overlay_record(&mut overlay)?;
            Ok((overlay, serde_json::to_string(&entry.revision)?))
        }

        /// Selected stage and execution. Not a writeback authorization.
        pub fn record(&self) -> &ExecutionRecord {
            &self.record
        }
        /// Backend and retention information.
        pub fn storage(&self) -> &WorkspaceStorage {
            &self.storage
        }
        /// Baseline first, omitting consecutive identical project views.
        pub fn entries(&self) -> &[WorkspaceVersion] {
            &self.entries
        }
        /// Assign an immutable name to a confirmed view. Reopen history to see it.
        pub fn name(&self, id: &str, name: &str) -> Result<()> {
            ensure!(
                !self.is_live() && !self.retained_only(),
                "temporary names require a stopped retained proposal"
            );
            ensure!(
                !name.starts_with("guest-"),
                "guest- is reserved for guest publications"
            );
            let selected = self.resolve(id)?;
            if selected.names.iter().any(|n| n == name) {
                return Ok(());
            }
            ensure!(
                !self
                    .entries
                    .iter()
                    .any(|entry| entry.pins.iter().any(|pin| pin == name)),
                "name is pinned to another version"
            );
            name_revision(&directory(&self.record)?, name, selected.revision)
        }

        /// Resolve a number, `vN`, name, `initial` or `latest` within the locked execution.
        pub fn resolve(&self, id: &str) -> Result<&WorkspaceVersion> {
            self.store.as_ref().with_context(|| {
                format!(
                    "workspace versions unavailable: {}",
                    self.storage
                        .reason
                        .as_ref()
                        .unwrap_or(&self.storage.retention)
                )
            })?;
            let index = match id {
                "initial" => Some(0),
                "latest" => self.entries.len().checked_sub(1),
                name if WorkspaceStorage::valid_name(name) => self
                    .entries
                    .iter()
                    .position(|entry| entry.names.iter().any(|n| n == name)),
                _ => {
                    let n = id.strip_prefix('v').unwrap_or(id);
                    self.entries
                        .iter()
                        .position(|e| e.id.strip_prefix('v') == Some(n))
                }
            };
            index.and_then(|i| self.entries.get(i)).with_context(|| {
                format!(
                    "unknown workspace version {id:?}; choose 1..{} from pvisor history",
                    self.entries.len()
                )
            })
        }

        pub(crate) fn select(&self, id: &str) -> Result<(&LsmStage, StageRevision)> {
            let entry = self.resolve(id)?;
            Ok((
                self.store.as_ref().context("missing workspace store")?,
                entry.revision,
            ))
        }

        // A branch starts with a packed delta. Its v1 is not the apply baseline.
        pub(crate) fn origin(&self) -> Result<StageRevision> {
            let (store, initial) = self.select("initial")?;
            Ok(store.project_origin(initial)?)
        }

        /// Compare a saved proposal with the original project, including inherited edits.
        /// Explicit ranges use `changes` instead, relative to their own first endpoint.
        pub fn proposal(&self, to: &str) -> Result<Vec<ChangeEntry>> {
            // Reuse Apply's sealed inventory rules (copy-up parents, opaque
            // directories and whiteouts) without consulting the live project.
            let temp = tempfile::tempdir()?;
            let lower = temp.path().join("lower");
            let root = temp.path().join("stage");
            std::fs::create_dir(&lower)?;
            std::fs::create_dir(&root)?;
            let (overlay, _) = self.project_into(to, &root, &lower)?;
            Ok(crate::runtime::overlay_changes(&overlay, &[lower])?)
        }

        /// Read the original project bytes used by `proposal`, never the live target.
        pub fn read_original(&self, path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
            let (store, _) = self.select("initial")?;
            Self::read_at(store, self.origin()?, path, limit)
        }

        /// Read a verified regular file, never the current host lower. Returns
        /// None for absence or a file exceeding the caller's byte limit.
        pub fn read(&self, id: &str, path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
            let (store, r) = self.select(id)?;
            Self::read_at(store, r, path, limit)
        }

        fn read_at(
            store: &LsmStage,
            r: StageRevision,
            path: &Path,
            limit: u64,
        ) -> Result<Option<Vec<u8>>> {
            if store.metadata(r, path)?.is_some_and(|m| m.size > limit) {
                return Ok(None);
            }
            Ok(store.read(r, path)?)
        }
        /// A private disposable checkout for read-only inspection. Refuses symlinks.
        pub fn checkout(&self, id: &str) -> Result<tempfile::TempDir> {
            let (store, r) = self.select(id)?;
            store.checkout(r, &self.record.stage_dir()).context(
                "cannot inspect this saved tree (symlinks and special files are not supported); export a regular file with --at instead")
        }
        /// Compare two saved views. With no source, inventory the full destination.
        pub fn changes(&self, from: Option<&str>, to: &str) -> Result<Vec<ChangeEntry>> {
            let start = from.map(|s| self.select(s).map(|(_, r)| r)).transpose()?;
            let (store, end) = self.select(to)?;
            let paths = match start {
                Some(r) => store.diff(r, end)?,
                None => store.paths(end)?,
            };
            let kind = |m: &crate::StageMetadata| match m.mode & libc::S_IFMT {
                libc::S_IFREG => ChangeEntryType::File,
                libc::S_IFDIR => ChangeEntryType::Directory,
                libc::S_IFLNK => ChangeEntryType::Symlink,
                _ => ChangeEntryType::Other,
            };
            paths
                .into_iter()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|path| {
                    let old_type = start
                        .map(|r| store.metadata(r, &path))
                        .transpose()?
                        .flatten()
                        .as_ref()
                        .map(kind);
                    let meta = store.metadata(end, &path)?;
                    let new_type = meta.as_ref().map(kind);
                    Ok(ChangeEntry {
                        path: path.to_str().context("non-UTF8 history path")?.into(),
                        path_bytes: None,
                        kind: match (old_type, new_type) {
                            (None, None) => anyhow::bail!("missing version metadata"),
                            (None, _) => ChangeKind::Added,
                            (_, None) => ChangeKind::Deleted,
                            (a, b) if a != b => ChangeKind::TypeChanged,
                            _ => ChangeKind::Modified,
                        },
                        old_type,
                        new_type,
                        size_bytes: meta.as_ref().filter(|m| !m.is_dir()).map(|m| m.size),
                        mode: meta.map(|m| m.mode & 0o7777),
                    })
                })
                .collect()
        }
    }
}
