//! Generation-scoped bind stages. Catalog admission never waits for a Session lock.
use super::*;
use crate::runtime::{self, RunRecord, SessionDirectoryLock, StagedRunLease};
use pvisor_core::overlay::{ApplyRecordState, OverlayState};

const BINDING: &str = "pvisor.docker_staged_bind";

/// An image selector needs an explicit, exact guest mount before stage lookup.
#[derive(Debug, thiserror::Error)]
#[error("{reason}; available guest targets: {targets:?}")]
pub struct MountSelectionError {
    reason: &'static str,
    /// Resolved container ID for an unambiguous follow-up command.
    pub id: String,
    /// Staged guest destinations only, in configuration order.
    pub targets: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ChangeState {
    NotStaged,
    Unknown,
    Staged,
    Partial,
    Applied,
    Dropped,
    Mixed,
    RecoveryRequired,
}

impl ChangeState {
    fn combine(self, other: Self) -> Self {
        use ChangeState::*;
        match (self, other) {
            (RecoveryRequired, _) | (_, RecoveryRequired) => RecoveryRequired,
            (Unknown, _) | (_, Unknown) => Unknown,
            (a, b) if a == b => a,
            _ => Mixed,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Changes<'a> {
    state: ChangeState,
    stage_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mounts: Vec<MountChanges<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct MountChanges<'a> {
    destination: &'a Path,
    state: ChangeState,
}

impl<'a> Changes<'a> {
    pub(super) fn foreground(selected: &RunRecord) -> Self {
        let state = if selected.state.is_stopped() {
            observe_changes(selected, None).unwrap_or(ChangeState::Unknown)
        } else {
            ChangeState::Unknown
        };
        Self {
            state,
            stage_count: 1,
            mounts: Vec::new(),
        }
    }

    pub(super) fn image(store: &Store, instance: &'a Instance) -> Self {
        let confirmed = instance.generation.len() == 32
            && instance.generation.bytes().all(|c| c.is_ascii_hexdigit())
            && instance.config.mounts.iter().any(|mount| mount.staged)
            && stopped(store, instance).is_ok();
        Self::from_mounts(&instance.config.mounts, |index, mount| {
            if !confirmed {
                return ChangeState::Unknown;
            }
            let stage = path(store, &instance.id, &instance.generation, index);
            RunRecord::read(&stage)
                .and_then(|record| {
                    observe_changes(&record, Some(&binding(store, instance, index, mount)))
                })
                .unwrap_or(ChangeState::Unknown)
        })
    }

    fn from_mounts(
        config: &'a [Mount],
        mut observe: impl FnMut(usize, &Mount) -> ChangeState,
    ) -> Self {
        let mounts: Vec<_> = config
            .iter()
            .enumerate()
            .filter(|(_, mount)| mount.staged)
            .map(|(index, mount)| MountChanges {
                destination: &mount.target,
                state: observe(index, mount),
            })
            .collect();
        let state = mounts
            .iter()
            .map(|mount| mount.state)
            .reduce(ChangeState::combine)
            .unwrap_or(ChangeState::NotStaged);
        Self {
            state,
            stage_count: mounts.len(),
            mounts,
        }
    }
}

fn observe_changes(selected: &RunRecord, bound: Option<&Binding>) -> anyhow::Result<ChangeState> {
    let stage = Stage::observe(selected, bound)?;
    let overlay = stage
        .record
        .overlay
        .as_ref()
        .context("missing stage overlay")?;
    let ledger = runtime::load_apply_records(&overlay.stage_dir)?;
    if ledger
        .iter()
        .any(|entry| entry.state != ApplyRecordState::Committed)
    {
        return Ok(ChangeState::RecoveryRequired);
    }
    Ok(match overlay.state {
        OverlayState::Active => ChangeState::Unknown,
        OverlayState::Applied => ChangeState::Applied,
        OverlayState::Discarded => ChangeState::Dropped,
        OverlayState::Staged => match ledger.last() {
            None => ChangeState::Staged,
            // A commit may precede publication of the next Run generation.
            Some(entry)
                if entry.overlay_id == overlay.id
                    && entry.target == overlay.target
                    && matches!(
                        overlay.generation.checked_sub(entry.overlay_generation),
                        Some(0 | 1)
                    )
                    && !entry.changes.is_empty()
                    && entry.remaining_changes > 0 =>
            {
                ChangeState::Partial
            }
            Some(_) => ChangeState::Unknown,
        },
    })
}

/// One explicit bind mount in the current container generation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedMount {
    /// Exact absolute guest mount selector; not a host path or prefix.
    pub target: PathBuf,
    /// Canonical host directory whose changes may be accepted.
    pub source: PathBuf,
    /// Independent Session stage directory; absent before the first start.
    pub stage: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Binding {
    version: u32,
    store: PathBuf,
    instance_id: String,
    generation: String,
    mount_index: usize,
    guest_target: PathBuf,
    source: PathBuf,
}

pub(super) fn validate_mounts(config: &mut Create) -> anyhow::Result<()> {
    let staged = config.mounts.iter().any(|m| m.staged);
    if !staged {
        return Ok(());
    }
    if !cfg!(target_os = "linux") {
        let hint = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            "Use a VM workspace for staged edits on Apple Silicon. See pvisor help spawn."
        } else {
            "Use a Linux host."
        };
        anyhow::bail!("staged bind mounts require Linux. {hint}");
    }
    ensure!(
        !config.auto_remove,
        "--rm conflicts with staged bind mounts; omit --rm and use --name NAME. After exit: pvisor review NAME --files. Apply or discard remaining changes before pvisor rm NAME."
    );
    for mount in &mut config.mounts {
        validate_target(&mount.target)?;
        ensure!(
            mount.source.is_absolute() && mount.source.is_dir(),
            "mount source must be an existing absolute directory"
        );
        mount.source = mount.source.canonicalize()?;
        if mount.staged {
            ensure!(
                !mount.read_only && mount.volume.is_none(),
                "stage requires a writable explicit bind, not ro or a named/anonymous volume"
            );
            ensure!(
                !is_root_identity(&fs::metadata(&mount.source)?)?,
                "staged bind source cannot be '/'"
            );
        }
    }
    for (index, a) in config.mounts.iter().enumerate() {
        for b in &config.mounts[index + 1..] {
            if a.staged || b.staged {
                ensure!(
                    !overlap(&a.source, &b.source) && !overlap(&a.target, &b.target),
                    "mounts involving stage must not overlap host sources or guest targets"
                );
            }
        }
    }
    // Distinct paths (even distinct directory inodes) do not prove independence:
    // bind mounts and cross-tree hardlinks can expose the same writable lower.
    ensure!(
        config.mounts.iter().all(|m| m.staged || m.read_only),
        "staged mounts cannot be mixed with direct-writable mounts; source independence cannot be assured"
    );
    Ok(())
}
fn is_root_identity(metadata: &fs::Metadata) -> anyhow::Result<bool> {
    let root = fs::metadata("/")?;
    Ok(metadata.dev() == root.dev() && metadata.ino() == root.ino())
}
fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}
fn path(store: &Store, id: &str, generation: &str, index: usize) -> PathBuf {
    store
        .directory(id)
        .join("stages")
        .join(generation)
        .join(index.to_string())
}
fn binding(store: &Store, instance: &Instance, index: usize, mount: &Mount) -> Binding {
    Binding {
        version: 1,
        store: store.root.clone(),
        instance_id: instance.id.clone(),
        generation: instance.generation.clone(),
        mount_index: index,
        guest_target: mount.target.clone(),
        source: mount.source.clone(),
    }
}
impl Store {
    /// Describe explicit staged binds. This is metadata, not operation admission;
    /// use `staged_mount_stage` and shared Session service checks for review/apply/drop.
    pub fn staged_mounts(&self, selector: &str) -> anyhow::Result<Vec<StagedMount>> {
        let _catalog = self.lock()?;
        let instance = self.resolve(selector)?;
        Ok(instance
            .config
            .mounts
            .iter()
            .enumerate()
            .filter(|(_, m)| m.staged)
            .map(|(index, m)| StagedMount {
                target: m.target.clone(),
                source: m.source.clone(),
                stage: (!instance.generation.is_empty())
                    .then(|| path(self, &instance.id, &instance.generation, index)),
            })
            .collect())
    }
    /// Resolve a stopped, receipt-confirmed staged bind under the catalog lock.
    /// Omission is valid only for exactly one staged bind; otherwise `mount` must
    /// equal its complete guest target. Ordinary binds/volumes never select a Session.
    /// Resolution observes existing locks without creating them or changing their
    /// diagnostic records. Missing locks fail closed for every caller.
    /// Returned paths confer no durable admission: the Session service rechecks the
    /// container binding under its operation lease, so restart/removal fail closed.
    pub fn staged_mount_stage(
        &self,
        selector: &str,
        mount: Option<&Path>,
    ) -> anyhow::Result<PathBuf> {
        let _catalog = self.lock()?;
        let container = self.resolve_container(selector)?;
        let instance = match container {
            Container::Image(instance) => *instance,
            Container::Staged(staged) => {
                ensure!(mount.is_none(), "--mount selects an image container bind");
                return Ok(staged.record()?.stage_dir());
            }
        };
        let staged: Vec<_> = instance
            .config
            .mounts
            .iter()
            .enumerate()
            .filter(|(_, m)| m.staged)
            .collect();
        let selection_error = |reason| {
            if staged.is_empty() {
                return anyhow::anyhow!(
                    "no staged binds configured; only :stage binds support review/apply/drop"
                );
            }
            MountSelectionError {
                reason,
                id: instance.id.clone(),
                targets: staged.iter().map(|(_, m)| m.target.clone()).collect(),
            }
            .into()
        };
        let (index, selected) = match mount {
            Some(target) => staged
                .iter()
                .copied()
                .find(|(_, m)| m.target == target)
                .ok_or_else(|| {
                    selection_error("--mount must exactly name a staged bind guest target")
                })?,
            None if staged.len() == 1 => staged[0],
            None => {
                return Err(selection_error(
                    "container requires exactly one staged bind",
                ));
            }
        };
        ensure!(
            !instance.generation.is_empty(),
            "container has no staged generation; start it first"
        );
        stopped(self, &instance)?;
        let stage = path(self, &instance.id, &instance.generation, index);
        let selected_record = RunRecord::read(&stage)?;
        Stage::observe(
            &selected_record,
            Some(&binding(self, &instance, index, selected)),
        )?;
        Ok(stage)
    }
    /// Recheck a container Session's owner/generation binding. Shared Session operations
    /// invoke this automatically, including when given a stage path directly.
    /// Native Sessions without a Docker binding are unaffected. Never hold this lock
    /// over frontend interaction; start/remove take nonblocking Session locks.
    pub fn check_bound_staged_record(record: &RunRecord) -> anyhow::Result<()> {
        let Some(value) = record.orchestration.get(BINDING) else {
            return Ok(());
        };
        let bound: Binding = serde_json::from_value(value.clone())?;
        ensure!(
            bound.store.is_absolute() && bound.store.is_dir(),
            "container store no longer exists"
        );
        let store = Store::open(bound.store.clone())?;
        let _catalog = store.lock()?;
        let instance = store.resolve(&bound.instance_id)?;
        stopped(&store, &instance)?;
        ensure!(
            instance.generation == bound.generation,
            "stale container generation stage"
        );
        let mount = instance
            .config
            .mounts
            .get(bound.mount_index)
            .context("staged mount no longer exists")?;
        ensure!(
            mount.staged && binding(&store, &instance, bound.mount_index, mount) == bound,
            "container staged mount binding changed"
        );
        validate_record(record, &bound)
    }
}
fn stopped(store: &Store, instance: &Instance) -> anyhow::Result<()> {
    ensure!(
        !store.active(instance)? && instance.state == "exited",
        "container owner is active or generation has no confirmed exit"
    );
    store
        .completion(instance)?
        .context("container generation completion missing or stale")?;
    Ok(())
}
fn validate_record(record: &RunRecord, bound: &Binding) -> anyhow::Result<()> {
    ensure!(bound.version == 1, "unsupported staged bind contract");
    ensure!(
        record.stage_dir()
            == bound
                .store
                .join("instances")
                .join(&bound.instance_id)
                .join("stages")
                .join(&bound.generation)
                .join(bound.mount_index.to_string()),
        "container stage directory binding changed"
    );
    let actual: Binding = serde_json::from_value(
        record
            .orchestration
            .get(BINDING)
            .context("missing container binding")?
            .clone(),
    )?;
    ensure!(&actual == bound, "container stage orchestration mismatch");
    let scope = record
        .project_apply_scope
        .as_ref()
        .context("missing staged project scope")?;
    ensure!(scope.version == 1, "unsupported staged project scope");
    ensure!(
        scope.root == bound.source
            && record.workspace.as_ref() == Some(&bound.source)
            && record
                .overlay
                .as_ref()
                .is_some_and(|o| o.target == bound.source
                    && o.upper.upper_dir == record.stage_dir().join("upper")
                    && o.upper.work_dir == record.stage_dir().join("work")
                    && o.baseline_lower.is_none()
                    && !o.auto_apply)
            && record.overlay_lowers == [bound.source.clone()],
        "staged bind apply authority changed"
    );
    ensure!(
        record.completion_protocol == Some(crate::runtime::completion::VERSION),
        "container stage requires completion receipt"
    );
    if runtime::completion::Completion::load(record)?.is_some() {
        let bundle = runtime::bundle::RunBundle::read(&record.stage_dir())?;
        ensure!(
            bundle.orchestration == record.orchestration
                && bundle.project_apply_scope == record.project_apply_scope,
            "container binding contradicts committed Bundle"
        );
    }
    Ok(())
}

pub(super) struct Stage {
    record: RunRecord,
    _directory: SessionDirectoryLock,
    _lease: StagedRunLease,
}

impl Stage {
    fn observe(selected: &RunRecord, bound: Option<&Binding>) -> anyhow::Result<Self> {
        let directory = SessionDirectoryLock::observe_existing(selected)?;
        let (record, lease) = selected.observe_current()?;
        crate::session_service::check_selected_record(selected, &record)?;
        if let Some(bound) = bound {
            validate_record(&record, bound)?;
        }
        record.require_stopped()?;
        Ok(Self {
            record,
            _directory: directory,
            _lease: lease,
        })
    }
}

pub(super) fn prepare(store: &Store, instance: &Instance) -> anyhow::Result<Vec<Stage>> {
    let mut stages = Vec::new();
    for (index, mount) in instance
        .config
        .mounts
        .iter()
        .enumerate()
        .filter(|(_, m)| m.staged)
    {
        let stage = path(store, &instance.id, &instance.generation, index);
        private_directory(stage.parent().unwrap())?;
        private_directory(&stage)?;
        let lease = StagedRunLease::acquire_new(&stage)?;
        let id = uuid();
        let scope = crate::session_service::ProjectApplyScope::capture(&mount.source)?;
        let overlay = runtime::new_stage_record(&id, mount.source.clone(), stage.clone());
        let overlay = runtime::prepare_overlay_record_mountless(
            &overlay,
            std::slice::from_ref(&mount.source),
            Default::default(),
            &id,
            runtime::StageStart::Fresh,
            pvisor_core::overlay::StageDurability::Checkpoint,
            pvisor_core::overlay::StageRecording::On,
        )?;
        runtime::save_lower_mutability(
            &stage,
            std::slice::from_ref(&mount.source),
            &[pvisor_overlay_core::LayerMutability::Mutable],
        )?;
        let record: RunRecord = serde_json::from_value(serde_json::json!({
            "schema_version":3,"completion_protocol":crate::runtime::completion::VERSION,"run_id":id,"execution_id":uuid(),
            "session_id":instance.id,"agent":"docker-staged-bind-owner","pid":std::process::id(),
            "command":instance.argv,"state":"running","started_at_unix_ms":instance.started_ms,
            "finished_at_unix_ms":null,"storage":stage,"workspace":mount.source,
            "project_apply_scope":scope,"gateway_listen":null,"network":{},"overlay":overlay,
            "overlay_lowers":[mount.source],"orchestration":{BINDING:binding(store, instance, index, mount)}
        }))?;
        record.write()?;
        record.initialize_apply_observation_locks()?;
        let directory = SessionDirectoryLock::acquire(&record, "docker-generation-owner")?;
        stages.push(Stage {
            record,
            _directory: directory,
            _lease: lease,
        });
    }
    Ok(stages)
}

pub(super) fn complete(stages: &mut [Stage], code: i32) -> anyhow::Result<()> {
    for stage in stages {
        let record = &mut stage.record;
        runtime::stage_overlay_record(record.overlay.as_mut().context("missing stage overlay")?)?;
        let result: pvisor_core::RunResult = serde_json::from_value(serde_json::json!({
            "run_id":record.run_id,"execution_id":record.execution_id,"state":if code == 0 {"completed"} else {"failed"},
            "started_at_unix_ms":record.started_at_unix_ms,"finished_at_unix_ms":crate::unix_now_ms(),"exit_code":code,
            "warnings":["Container owner observed VMM exit and sealed this bind stage; no executor isolation attestation is claimed."]
        }))?;
        let snapshot = crate::AgentCtlSnapshot {
            run_id: record.run_id.clone(),
            execution_id: record.execution_id.clone().unwrap(),
            directive: pvisor_core::protocol::AgentDirective::Continue,
            clients: vec![],
        };
        runtime::bundle::RunBundle::capture(record, &result, snapshot, false)?
            .write(&record.stage_dir())?;
        runtime::completion::Completion::commit(record, &result)?;
        runtime::completion::Completion::observe_record(record)?
            .context("completion receipt missing")?;
        record.write()?;
    }
    Ok(())
}

// Written only on a path which never successfully spawned a VMM. It permits
// catalog cleanup, never Session review/apply/drop or completion synthesis.
pub(super) fn failed_admission(store: &Store, instance: &Instance) -> anyhow::Result<()> {
    crate::util::write_private_json(
        &store.directory(&instance.id).join("failed-admission.json"),
        &instance.generation,
    )
}

pub(super) struct PreviousStages {
    _stages: Vec<Stage>,
    _partial: Vec<StagedRunLease>,
}

/// A stopped container still owns changes. The identifiers describe the
/// blocked operation, not permission to discard or remove anything.
#[derive(Debug, thiserror::Error)]
#[error(
    "container has unaccepted staged changes. Review first: pvisor review {selector} --diff. Resolve all stages before start/remove; export alone does not clear them."
)]
pub struct PendingStage {
    /// Stable container identity at the failed operation.
    pub id: String,
    /// Catalog name at the failed operation.
    pub name: String,
    /// Exact guest destination for an image bind, absent for foreground tasks.
    pub mount: Option<PathBuf>,
    selector: String,
}

pub(super) fn require_resolved(
    record: &RunRecord,
    id: &str,
    name: &str,
    mount: Option<&Path>,
) -> anyhow::Result<()> {
    let overlay = record.overlay.as_ref().context("missing stage overlay")?;
    let selector = match mount.and_then(Path::to_str) {
        Some(target) if !target.chars().any(char::is_control) => {
            format!("{id} --mount '{}'", target.replace('\'', "'\\''"))
        }
        _ => id.to_owned(),
    };
    ensure!(
        !pvisor_overlay_core::apply::has_pending_applies(overlay)?,
        "container stage has pending apply ledger; do not retry or remove. Preserve the stage and target. Inspect: pvisor review {selector} --history"
    );
    if !matches!(
        overlay.state,
        OverlayState::Applied | OverlayState::Discarded
    ) {
        ensure!(
            runtime::overlay_changes(overlay, &record.overlay_lowers)?.is_empty(),
            PendingStage {
                id: id.into(),
                name: name.into(),
                mount: mount.map(Path::to_owned),
                selector
            }
        );
    }
    Ok(())
}

// Both catalog mutations hold these nonblocking leases through publication or
// deletion. Operations holding a stage may briefly acquire the catalog safely.
pub(super) fn lock_previous(store: &Store, instance: &Instance) -> anyhow::Result<PreviousStages> {
    let mut previous = PreviousStages {
        _stages: vec![],
        _partial: vec![],
    };
    if instance.generation.is_empty() {
        return Ok(previous);
    }
    let failed = match File::open(store.directory(&instance.id).join("failed-admission.json")) {
        Ok(file) => serde_json::from_reader::<_, String>(file)? == instance.generation,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    if failed {
        stopped(store, instance)?;
    }
    for (index, mount) in instance
        .config
        .mounts
        .iter()
        .enumerate()
        .filter(|(_, m)| m.staged)
    {
        let stage = path(store, &instance.id, &instance.generation, index);
        if failed {
            // Even a proven non-execution must not erase later recovery evidence.
            for name in ["apply-ledger.json", "completion.json", "run-bundle.json"] {
                ensure!(
                    !stage.join(name).try_exists()?,
                    "failed admission has recovery/completion evidence; reconcile before start/remove"
                );
            }
            if !stage.try_exists()? {
                continue;
            }
            if !stage.join("run.json").try_exists()? {
                let lease = StagedRunLease::acquire(&stage)?;
                for entry in fs::read_dir(&stage)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let kind = entry.file_type()?;
                    ensure!(
                        (name == "lease.lock" && kind.is_file())
                            || (["upper", "work", "merged", "preimages"]
                                .iter()
                                .any(|allowed| name == *allowed)
                                && kind.is_dir()),
                        "partial admission has unknown evidence; reconcile before start/remove"
                    );
                }
                for name in ["upper", "work", "merged", "preimages"] {
                    let directory = stage.join(name);
                    if directory.try_exists()? {
                        ensure!(
                            fs::read_dir(directory)?.next().is_none(),
                            "partial admission has unknown workload evidence; reconcile before start/remove"
                        );
                    }
                }
                previous._partial.push(lease);
                continue;
            }
        }
        let selected = RunRecord::read(&stage)?;
        let directory = SessionDirectoryLock::acquire(&selected, "docker-generation-transition")?;
        let (record, lease) = selected.lock_current()?;
        validate_record(&record, &binding(store, instance, index, mount))?;
        if !failed {
            record.require_stopped()?;
        }
        if failed {
            ensure!(
                record
                    .overlay
                    .as_ref()
                    .is_some_and(|o| o.state == OverlayState::Active),
                "failed admission has unexpected stage state; reconcile before start/remove"
            );
        }
        require_resolved(&record, &instance.id, &instance.name, Some(&mount.target))?;
        previous._stages.push(Stage {
            record,
            _directory: directory,
            _lease: lease,
        });
    }
    Ok(previous)
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub(super) fn overlay(
    store: &Store,
    id: &str,
    generation: &str,
    index: usize,
    mount: &Mount,
) -> anyhow::Result<pvisor_vm::api::OverlayConfig> {
    let record = RunRecord::read(&path(store, id, generation, index))?;
    validate_record(
        &record,
        &Binding {
            version: 1,
            store: store.root.clone(),
            instance_id: id.into(),
            generation: generation.into(),
            mount_index: index,
            guest_target: mount.target.clone(),
            source: mount.source.clone(),
        },
    )?;
    record
        .project_apply_scope
        .as_ref()
        .context("missing staged project scope")?
        .validate()?;
    let stage = crate::GuestOverlay::from_stage(
        record.overlay.as_ref().context("missing bind overlay")?,
        record.overlay_lowers,
        vec![pvisor_overlay_core::LayerMutability::Mutable],
    );
    Ok(stage.vm_config(None))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::docker::tests::{fixture, request};
    use crate::session_service::{
        ApplyCommandRequest, DropRequest, SessionSelection, SessionService,
    };
    use serde_json::json;

    #[rstest::rstest]
    #[case::same(ChangeState::Dropped, ChangeState::Dropped, "dropped")]
    #[case::different(ChangeState::Applied, ChangeState::Staged, "mixed")]
    #[case::uncertain(ChangeState::Mixed, ChangeState::Unknown, "unknown")]
    #[case::pending(
        ChangeState::Unknown,
        ChangeState::RecoveryRequired,
        "recovery_required"
    )]
    fn staged_bind_precedence_is_order_independent(
        #[case] left: ChangeState,
        #[case] right: ChangeState,
        #[case] state: &str,
    ) {
        assert_eq!(json!(left.combine(right)), state);
        assert_eq!(json!(right.combine(left)), state);
    }

    #[rstest::rstest]
    #[case::mixed(ChangeState::Partial, "partial", "mixed")]
    #[case::uncertain(ChangeState::Unknown, "unknown", "unknown")]
    #[case::intent(
        ChangeState::RecoveryRequired,
        "recovery_required",
        "recovery_required"
    )]
    fn inspect_projects_only_staged_destinations_once(
        #[case] second: ChangeState,
        #[case] expected: &str,
        #[case] aggregate: &str,
    ) {
        let mounts = ["/work", "/readonly", "/data"].map(|target| Mount {
            source: format!("/private{target}").into(),
            target: target.into(),
            staged: target != "/readonly",
            read_only: target == "/readonly",
            volume: None,
        });
        let mut observed = Vec::new();
        let changes = Changes::from_mounts(&mounts, |index, _| {
            observed.push(index);
            if index == 0 {
                ChangeState::Applied
            } else {
                second
            }
        });
        assert_eq!(observed, [0, 2]);
        assert_eq!(
            json!(changes),
            json!({"State":aggregate,"StageCount":2,"Mounts":[
                {"Destination":"/work","State":"applied"},
                {"Destination":"/data","State":expected}
            ]})
        );
        assert_eq!(
            json!(Changes::from_mounts(&mounts[1..2], |_, _| unreachable!())),
            json!({"State":"not_staged","StageCount":0})
        );
    }

    #[rstest::rstest]
    #[case::ordinary(0, "not_staged")]
    #[case::before_start(2, "unknown")]
    fn inspect_counts_only_configured_stages(#[case] count: usize, #[case] state: &str) {
        let (tmp, store, _) = fixture();
        let mut config = request();
        for index in 0..count {
            let source = tmp.path().join(format!("source-{index}"));
            fs::create_dir(&source).unwrap();
            config.mounts.push(Mount {
                source,
                target: format!("/work-{index}").into(),
                staged: true,
                read_only: false,
                volume: None,
            });
        }
        let mut instance = store.create(config).unwrap();
        let changes = || store.inspect_container("test").unwrap()["Pvisor"]["Changes"].clone();
        if count == 0 {
            assert_eq!(changes(), json!({"State":state,"StageCount":count}));
            return;
        }
        let check = |aggregate: &str, first: &str, second: &str| {
            assert_eq!(
                changes(),
                json!({"State":aggregate,"StageCount":count,"Mounts":[
                    {"Destination":"/work-0","State":first},
                    {"Destination":"/work-1","State":second}
                ]})
            );
        };
        check(state, "unknown", "unknown");
        store.transition(&mut instance, Transition::Start).unwrap();
        let mut stages = prepare(&store, &instance).unwrap();
        let stage = stages[0].record.stage_dir();
        complete(&mut stages, 0).unwrap();
        drop(stages);
        finish_instance(&store, &mut instance, 0, None).unwrap();
        check("staged", "staged", "staged");
        SessionService::drop(
            &Default::default(),
            DropRequest {
                session: SessionSelection {
                    selector: Some(stage.clone()),
                    storage: stage.clone(),
                },
            },
        )
        .unwrap();
        check("mixed", "dropped", "staged");
        fs::remove_file(stage.join("completion.json")).unwrap();
        check("unknown", "unknown", "staged");
    }

    #[test]
    fn inspect_tracks_apply_and_pending_intent_without_recovery() {
        let (_tmp, store, _) = fixture();
        let source = tempfile::tempdir().unwrap();
        let mut config = request();
        config.mounts.push(Mount {
            source: source.path().into(),
            target: "/workspace".into(),
            staged: true,
            read_only: false,
            volume: None,
        });
        let mut instance = store.create(config).unwrap();
        store.transition(&mut instance, Transition::Start).unwrap();
        let mut stages = prepare(&store, &instance).unwrap();
        let stage = stages[0].record.stage_dir();
        {
            let core = pvisor_overlay_core::OverlayCore::open_existing_for_layout(
                pvisor_overlay_core::OverlayLayout::with_baseline(
                    vec![source.path().into()],
                    source.path().into(),
                    None,
                )
                .unwrap(),
                stage.join("upper"),
                Some(stage.join("work")),
                vec![],
                Some(stage.join("preimages")),
            )
            .unwrap();
            for name in ["first", "second"] {
                core.create_file(Path::new(name), 0o644, libc::O_WRONLY)
                    .unwrap()
                    .write_all(b"private edit")
                    .unwrap();
            }
        }
        complete(&mut stages, 7).unwrap();
        drop(stages);
        finish_instance(&store, &mut instance, 7, None).unwrap();
        let legacy = store
            .root
            .join("results")
            .join(format!("{}.json", instance.id));
        crate::util::write_private_json(&legacy, &json!({"generation": "prior", "code": 0}))
            .unwrap();
        assert_eq!(store.staged_mount_stage(&instance.id, None).unwrap(), stage);
        assert_eq!(store.wait(&instance.id).unwrap(), 7);
        let check = |state: &str| {
            let row = store.inspect_container(&instance.id).unwrap();
            assert_eq!(row["State"]["Status"], "exited");
            assert_eq!(row["State"]["ExitCode"], 7);
            assert_eq!(
                row["Pvisor"]["Changes"],
                json!({"State": state, "StageCount":1,"Mounts":[
                    {"Destination":"/workspace","State":state}
                ]})
            );
        };
        check("staged");
        let path = stage.join("apply-ledger.json");
        let apply = |name: &str, state: &str| -> serde_json::Value {
            let response = SessionService::apply_command(
                &Default::default(),
                ApplyCommandRequest {
                    session: SessionSelection {
                        selector: Some(stage.clone()),
                        storage: stage.clone(),
                    },
                    selection: runtime::ApplySelection {
                        paths: vec![name.into()],
                        ..Default::default()
                    },
                    rootfs: false,
                    all: false,
                    dry_run: false,
                    expected_plan: None,
                },
            )
            .unwrap();
            assert_eq!(response.status, "applied", "{:?}", response.blockers);
            check(state);
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap()
        };
        let mut ledger = apply("first", "partial");
        let completed = apply("second", "applied");
        // A pending second batch still carries the first commit's projection.
        ledger["records"] = completed["records"].clone();
        for pending in ["prepared", "target_applied"] {
            ledger["records"][1]["state"] = json!(pending);
            let bytes = serde_json::to_vec(&ledger).unwrap();
            fs::write(&path, &bytes).unwrap();
            check("recovery_required");
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        fs::write(path, b"invalid").unwrap();
        check("unknown");
    }

    #[test]
    fn root_identity_is_inode_based() {
        assert!(is_root_identity(&fs::metadata("/").unwrap()).unwrap());
        let directory = tempfile::tempdir().unwrap();
        assert!(!is_root_identity(&fs::metadata(directory.path()).unwrap()).unwrap());
    }

    #[test]
    fn root_bind_alias_child() {
        let Some(alias) = std::env::var_os("PVISOR_TEST_ROOT_BIND_ALIAS") else {
            return;
        };
        let alias = PathBuf::from(alias);
        assert_ne!(alias, Path::new("/"));
        assert!(is_root_identity(&fs::metadata(&alias).unwrap()).unwrap());
        assert!(
            crate::session_service::ProjectApplyScope::capture(&alias)
                .unwrap_err()
                .to_string()
                .contains("identity")
        );
        let mut config: Create = serde_json::from_value(serde_json::json!({
            "image":"unused", "command":[], "env":{}, "ports":[], "cpus":1,
            "memory_mib":32, "auto_remove":false, "interactive":false, "network":false,
            "mounts":[{"source":alias,"target":"/workspace","read_only":false,"staged":true,"volume":null}]
        })).unwrap();
        assert!(
            validate_mounts(&mut config)
                .unwrap_err()
                .to_string()
                .contains("cannot be '/'")
        );
    }

    #[test]
    fn root_bind_alias_is_refused_in_private_mount_namespace_when_available() {
        let probe = Command::new("unshare")
            .args(["--user", "--map-root-user", "--mount", "true"])
            .output();
        if !probe.as_ref().is_ok_and(|output| output.status.success()) {
            eprintln!(
                "root bind-alias integration unavailable: user/mount namespaces or unshare unavailable"
            );
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let output = Command::new("unshare")
            .args(["--user", "--map-root-user", "--mount", "sh", "-c", "mount --bind / \"$1\" || exit 77; exec \"$2\" --exact docker::staging::tests::root_bind_alias_child --nocapture", "root-bind-test"])
            .arg(directory.path())
            .arg(std::env::current_exe().unwrap())
            .env("PVISOR_TEST_ROOT_BIND_ALIAS", directory.path())
            .output().unwrap();
        if output.status.code() == Some(77) {
            eprintln!(
                "root bind-alias integration unavailable: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
