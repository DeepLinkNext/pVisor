//! Container discovery indexes identities, never execution state.
use super::*;
use crate::runtime::completion::Completion as Receipt;
use crate::session_service::{ServiceContext, SessionSelection, SessionService, StatusRequest};
use crate::{ExecutionRecord, StatusState};
use serde_json::{Value, json};

/// A selected container. Image operations require the image profile; staged
/// operations revalidate the Session and Execution before contacting its owner.
#[derive(Clone)]
pub enum Container {
    /// VM launched from an OCI image.
    Image(Box<Instance>),
    /// Registered foreground workload with a staged filesystem.
    Staged(StagedContainer),
}

/// A discovery binding, not a second copy of the Session lifecycle.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StagedContainer {
    pub(super) id: String,
    name: String,
    root: PathBuf,
}

fn directory(home: &Path) -> PathBuf {
    home.join(".pvisor/containers")
}

fn bindings(dir: &Path) -> anyhow::Result<Vec<StagedContainer>> {
    if !existing_private_directory(dir)? {
        return Ok(Vec::new());
    }
    let mut entries = vec![];
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        ensure!(entry.file_type()?.is_file(), "invalid container index");
        let binding: StagedContainer = serde_json::from_slice(&fs::read(&path)?)?;
        ensure!(
            binding.root.is_absolute()
                && valid_name(&binding.name)
                && valid_run_id(&binding.id)
                && path.file_stem() == Some(binding.id.as_ref()),
            "invalid container identity"
        );
        if binding.root.try_exists()? {
            entries.push(binding);
        }
    }
    Ok(entries)
}

fn valid_run_id(id: &str) -> bool {
    id.strip_prefix("run-").is_some_and(|suffix| {
        uuid::Uuid::parse_str(suffix).is_ok_and(|id| id.to_string() == suffix)
    })
}

/// Exclusive staged-name admission. Dropping without publication releases the
/// reservation; no command is launched or cancelled by this guard.
pub struct ContainerAdmission {
    _lock: File,
    dir: PathBuf,
    id: String,
    name: String,
}

impl ContainerAdmission {
    /// Reserve a fresh `run-UUID` and optional container name before starting
    /// the workload. Uses the selected Run home without requiring an image store.
    pub fn reserve(id: &str, name: Option<&str>) -> anyhow::Result<Self> {
        Self::reserve_in(
            &crate::default_session_home(),
            &Store::default_root()?,
            id,
            name,
        )
    }

    fn reserve_in(
        home: &Path,
        docker_root: &Path,
        id: &str,
        name: Option<&str>,
    ) -> anyhow::Result<Self> {
        let name = name.unwrap_or(id);
        check_new_container_name(name)?;
        ensure!(
            valid_run_id(id) && !valid_container_id(name),
            "invalid container name or ID"
        );
        let dir = directory(home);
        private_directory(&dir)?;
        // Image publication holds catalog.lock before checking the staged directory.
        // A Docker store created after this point will already see the directory.
        let store = docker_root
            .join("instances")
            .try_exists()?
            .then(|| Store::open(docker_root.to_owned()))
            .transpose()?;
        let _catalog = store.as_ref().map(Store::lock).transpose()?;
        let lock = File::open(&dir)?;
        FileExt::lock_exclusive(&lock)?;
        let conflict = || {
            format!(
                "container name already in use: {name}. Choose a new --name or find the existing ID with pvisor ps -a --no-trunc. Check pvisor review ID --diff before cleanup."
            )
        };
        if let Some(store) = store {
            ensure!(
                !store
                    .all()?
                    .iter()
                    .any(|i| i.name == name || i.id == name || i.name == id),
                conflict()
            );
        }
        ensure!(
            !bindings(&dir)?
                .iter()
                .any(|b| b.name == name || b.id == name || b.name == id || b.id == id),
            conflict()
        );
        Ok(Self {
            _lock: lock,
            dir,
            id: id.into(),
            name: name.into(),
        })
    }

    /// Publish the accepted Session's canonical root atomically. An error after
    /// launch leaves cancellation and draining to the Session owner.
    pub fn publish(self, record: &ExecutionRecord) -> anyhow::Result<()> {
        ensure!(
            record.session_id == self.id,
            "container admission identity changed"
        );
        let binding = StagedContainer {
            id: self.id,
            name: self.name,
            root: record.stage_dir().canonicalize()?,
        };
        binding.record()?;
        crate::write_private_json(&self.dir.join(format!("{}.json", binding.id)), &binding)
    }
}

// Full IDs and names share the exact-match selector namespace.
pub(super) fn check_new_identities<'a>(
    existing: &'a [Instance],
    pending: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> anyhow::Result<()> {
    let mut used: std::collections::HashSet<_> = existing
        .iter()
        .flat_map(|i| [i.id.as_str(), i.name.as_str()])
        .collect();
    for (id, name) in pending {
        ensure!(used.insert(id), "container ID already in use: {id}");
        ensure!(used.insert(name), "container name already in use: {name}");
    }
    Ok(())
}

impl Store {
    pub(super) fn check_staged_names(
        &self,
        names: &[impl AsRef<str>],
        deadline: StartupDeadline,
    ) -> anyhow::Result<Option<File>> {
        let Some(home) = &self.run_home else {
            return Ok(None);
        };
        let dir = directory(home);
        if !dir.try_exists()? {
            return Ok(None);
        }
        let lock = File::open(&dir)?;
        deadline.lock_exclusive(&lock)?;
        let staged = bindings(&dir)?;
        for name in names {
            let name = name.as_ref();
            ensure!(
                !staged.iter().any(|b| b.name == name || b.id == name),
                "container name already in use: {name}"
            );
        }
        Ok(Some(lock))
    }

    /// Snapshot identities from the selected stores, including stopped containers.
    /// `Store::open` is isolated from environment-selected Run homes.
    pub fn containers(&self) -> anyhow::Result<Vec<Container>> {
        Self::container_entries(self.all()?, self.run_home.as_deref())
    }

    /// Observe default container identities and count distinct local image IDs
    /// without initializing either store. Missing catalogs are empty; unreadable
    /// or invalid catalogs fail. Concurrent publications may change between
    /// reads, so this snapshot is not admission or mutation authority.
    pub fn existing_inventory() -> anyhow::Result<(Vec<Container>, usize)> {
        let root = Self::default_root()?;
        let containers = Self::existing_containers(&root, Self::observe_instance_at)?;
        let images = if existing_private_directory(&root)? {
            Self::catalog_at(&root)?
                .into_values()
                .map(|image| image.id)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        } else {
            0
        };
        Ok((containers, images))
    }

    fn existing_containers(
        root: &Path,
        read: impl Fn(&Path, &str) -> anyhow::Result<Option<Instance>>,
    ) -> anyhow::Result<Vec<Container>> {
        let images = if existing_private_directory(root)?
            && existing_private_directory(&root.join("instances"))?
        {
            let root = root.canonicalize()?;
            Self::scan_instances(&root, |id| read(&root, id))?
        } else {
            Vec::new()
        };
        Self::container_entries(images, Some(&crate::default_session_home()))
    }

    fn container_entries(
        images: Vec<Instance>,
        home: Option<&Path>,
    ) -> anyhow::Result<Vec<Container>> {
        let mut entries: Vec<_> = images
            .into_iter()
            .map(|i| Container::Image(Box::new(i)))
            .collect();
        if let Some(home) = home {
            entries.extend(
                bindings(&directory(home))?
                    .into_iter()
                    .map(Container::Staged),
            );
        }
        Ok(entries)
    }

    /// Resolve across both profiles by full ID, then name, then ID prefix.
    /// Only absence returns `None`; ties at the winning priority are errors.
    pub fn find_container(&self, selector: &str) -> anyhow::Result<Option<Container>> {
        Ok(Container::select(&self.containers()?, selector)?.cloned())
    }

    /// Look up a full ID, name or unique ID prefix in existing default catalogs
    /// without creating stores or probing liveness. Only absence returns `None`;
    /// ambiguous or unreadable identities are errors. This unlocked snapshot
    /// does not reserve the name or authorize operations on its stage.
    pub fn find_existing_container(selector: &str) -> anyhow::Result<Option<Container>> {
        let entries = Self::existing_containers(&Self::default_root()?, |root, id| {
            ensure!(valid_container_id(id), "invalid container ID");
            Self::load_instance_at(root, id)
        })?;
        Ok(Container::select(&entries, selector)?.cloned())
    }

    /// Select exactly one container by name, ID or unique prefix. A miss is
    /// final; paths and workspace aliases are never interpreted here.
    pub fn resolve_container(&self, selector: &str) -> anyhow::Result<Container> {
        self.find_container(selector)?
            .with_context(|| format!("No such container: {selector}"))
    }
}

impl Container {
    /// Stable Session identity, unchanged across Executions.
    pub fn id(&self) -> &str {
        match self {
            Self::Image(i) => &i.id,
            Self::Staged(s) => &s.id,
        }
    }

    /// Catalog name, independent of the workload's Agent label.
    pub fn name(&self) -> &str {
        match self {
            Self::Image(i) => &i.name,
            Self::Staged(s) => &s.name,
        }
    }

    pub(super) fn select<'a>(
        entries: &'a [Self],
        selector: &str,
    ) -> anyhow::Result<Option<&'a Self>> {
        for key in [Self::id, Self::name] {
            let mut exact = entries.iter().filter(|entry| key(entry) == selector);
            if let Some(first) = exact.next() {
                ensure!(exact.next().is_none(), "ambiguous container: {selector}");
                return Ok(Some(first));
            }
        }
        let mut matches = entries
            .iter()
            .filter(|i| !selector.is_empty() && i.id().starts_with(selector));
        let first = matches.next();
        ensure!(matches.next().is_none(), "ambiguous container: {selector}");
        Ok(first)
    }

    pub(super) fn into_image(self) -> anyhow::Result<Instance> {
        match self {
            Self::Image(i) => Ok(*i),
            Self::Staged(s) => bail!(
                "container {} does not support this image-only operation",
                s.name
            ),
        }
    }
}

impl StagedContainer {
    pub(super) fn remove(
        &self,
        store: &Store,
        volumes: bool,
        selected: &ExecutionRecord,
    ) -> anyhow::Result<()> {
        ensure!(!volumes, "staged containers have no anonymous volumes");
        crate::session_service::check_selected_record(selected, &self.record()?)?;
        let _directory = crate::SessionDirectoryLock::acquire(selected, "container-remove")?;
        let _session =
            crate::session_service::lock_selected_session(&Default::default(), selected)?;
        let (current, _lease) = selected.lock_current()?;
        crate::session_service::check_selected_record(selected, &current)?;
        current.require_stopped()?;
        ensure!(
            current
                .overlay
                .as_ref()
                .is_some_and(|o| o.state != crate::runtime::OverlayState::Active),
            "container stage has not been sealed"
        );
        staging::require_resolved(&current, &self.id, &self.name, None)?;

        // Retire only the container identity. The stage can be a user-selected
        // directory and owns independent completion and checkpoint evidence.
        let dir = directory(store.run_home.as_deref().context("missing Run home")?);
        let lock = File::open(&dir)?;
        FileExt::lock_exclusive(&lock)?;
        let index = dir.join(format!("{}.json", self.id));
        let bound: Self = serde_json::from_slice(&fs::read(&index)?)?;
        ensure!(
            bound.id == self.id && bound.name == self.name && bound.root == self.root,
            "container identity changed during removal"
        );
        fs::remove_file(index)?;
        lock.sync_all()?;
        Ok(())
    }

    /// Read the active Execution from the registered root, never from a workspace,
    /// path-like selector or an Agent label. Reject replacement and legacy records.
    pub fn record(&self) -> anyhow::Result<ExecutionRecord> {
        let record = ExecutionRecord::read(&self.root)?;
        ensure!(
            record.session_id == self.id
                && record.owner_session_id == self.id
                && record.executor.is_some()
                && record.overlay.is_some(),
            "invalid staged container binding: {}",
            self.name
        );
        let stage = record.stage_dir();
        ensure!(
            stage.canonicalize()? == stage
                && (stage == self.root || stage.starts_with(self.root.join("executions"))),
            "foreign container stage"
        );
        Ok(record)
    }

    /// Observe one Execution for listing and inspection. Only the live owner
    /// confirms running state; an exit code requires a validated receipt.
    pub fn observe(&self) -> anyhow::Result<StagedStatus> {
        let record = self.record()?;
        let executor = record
            .executor
            .as_ref()
            .context("missing container executor")?;
        let (image, backend) = match executor.kind {
            pvisor_core::ExecutorKind::Process => ("@host", "host"),
            pvisor_core::ExecutorKind::VirtualMachine => ("@root", "vm"),
            _ => bail!("unexpected staged container executor"),
        };
        let (phase, exec_supported, signal_supported) = if record.live_control.is_some() {
            let check = |current: &ExecutionRecord| {
                crate::session_service::check_selected_record(&record, current)
            };
            let status = SessionService::lifecycle_status(
                &ServiceContext {
                    check_record: Some(&check),
                    ..Default::default()
                },
                StatusRequest {
                    session: SessionSelection {
                        selector: Some(self.root.clone()),
                        storage: self.root.clone(),
                    },
                },
            )?;
            ensure!(
                status.task.session_id == self.id
                    && status.task.execution_id == record.execution_id,
                "stale container lifecycle observation"
            );
            (status.state, status.exec_supported, status.signal_supported)
        } else {
            (StatusState::recorded(record.state), false, false)
        };
        let state = match phase {
            StatusState::Completed | StatusState::Failed | StatusState::Cancelled => "exited",
            StatusState::Checkpointing | StatusState::Cancelling => "running",
            phase => phase.as_str(),
        };
        let code = if state == "exited" {
            Receipt::load(&record)?.and_then(|c| c.result.exit_code)
        } else {
            None
        };
        Ok(StagedStatus {
            name: self.name.clone(),
            image,
            backend,
            state,
            phase,
            exec_supported,
            signal_supported,
            isolation: executor.isolation,
            exit_code: code,
            record: Box::new(record),
        })
    }
}

/// A single observation shared by `ps`, filters and `inspect`.
pub struct StagedStatus {
    record: Box<ExecutionRecord>,
    name: String,
    backend: &'static str,
    isolation: pvisor_core::IsolationKind,
    phase: StatusState,
    exec_supported: bool,
    signal_supported: bool,
    /// Explicit launch target, not an image reference.
    pub image: &'static str,
    /// Container state projected from the observed execution phase.
    pub state: &'static str,
    /// Confirmed process exit code, absent when unknown.
    pub exit_code: Option<i32>,
}

impl StagedStatus {
    /// Recorded workload arguments, including the executable.
    pub fn command(&self) -> &[String] {
        &self.record.command
    }

    /// Start time of this Execution in milliseconds since the Unix epoch.
    pub fn started_ms(&self) -> u64 {
        self.record.started_at_unix_ms
    }

    /// True only for active execution phases confirmed by the owner.
    pub fn running(&self) -> bool {
        matches!(self.state, "running" | "paused")
    }

    /// Docker metadata without control endpoints, stage paths or host environment.
    pub fn inspect(&self) -> Value {
        let started = super::metadata::timestamp(self.started_ms());
        let record = &self.record;
        json!({
            "Id": record.session_id, "Name": format!("/{}", self.name), "Created": started,
            "Path": record.command.first(), "Args": record.command.get(1..).unwrap_or_default(),
            "Config": {"Image": self.image, "Cmd": record.command, "Labels": {}},
            "State": {"Status": self.state, "Running": self.running(),
                "ExitCode": self.exit_code, "StartedAt": started},
            "Pvisor": {"Kind": "container", "SessionId": record.session_id, "ExecutionId": record.execution_id,
                "Changes": staging::Changes::foreground(record),
                "Executor": self.backend, "Isolation": self.isolation, "Phase": self.phase,
                "ExecSupported": self.exec_supported, "SignalSupported": self.signal_supported, "Filesystem": "staged"}
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> String {
        format!("run-{}", uuid::Uuid::new_v4())
    }

    fn completed(root: &Path, id: &str, kind: &str, isolation: &str) -> ExecutionRecord {
        let record: ExecutionRecord = serde_json::from_value(json!({
            "schema_version":3, "completion_protocol":2, "run_id":id, "session_id":id,
            "execution_id":"execution-test", "agent":"label", "command":["sh","-c","exit 7"],
            "executor":{"name":"test","kind":kind,"isolation":isolation},
            "pid":0, "state":"running", "started_at_unix_ms":1, "storage":root,
            "network":{}, "gateway_listen":null,
            "overlay":crate::runtime::new_stage_record(id,root.join("target"),root.to_owned())
        }))
        .unwrap();
        record.write().unwrap();
        let result = serde_json::from_value(json!({
            "run_id":id,"execution_id":record.execution_id,"state":"failed",
            "started_at_unix_ms":1,"finished_at_unix_ms":2,"exit_code":7
        }))
        .unwrap();
        fs::create_dir_all(record.overlay.as_ref().unwrap().upper.path()).unwrap();
        crate::ExecutionBundle::capture(&record, &result, false)
            .unwrap()
            .write(root)
            .unwrap();
        Receipt::commit(&record, &result).unwrap();
        record
    }

    #[rstest::rstest]
    #[case::host("process", "rootless_process", "@host")]
    #[case::vm("virtual_machine", "virtual_machine", "@root")]
    fn staged_identity_and_receipt_are_shared(
        #[case] kind: &str,
        #[case] isolation: &str,
        #[case] target: &str,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("runs");
        let docker = temp.path().join("docker");
        let stage = temp.path().join("custom");
        fs::create_dir(&stage).unwrap();
        let run = id();
        let admission =
            ContainerAdmission::reserve_in(&home, &docker, &run, Some("agent")).unwrap();
        let record = completed(&stage, &run, kind, isolation);
        record.register_discovery(&home).unwrap();
        admission.publish(&record).unwrap();
        assert!(!docker.exists());
        let mut store = Store::open(docker.clone()).unwrap();
        assert!(store.containers().unwrap().is_empty());
        store.run_home = Some(home.clone());
        assert_eq!(store.containers().unwrap().len(), 1);
        for selector in ["agent", &run, &run[..12]] {
            let row = store.inspect_container(selector).unwrap();
            assert_eq!(row["Id"], run);
            assert_eq!(row["Config"]["Image"], target);
            assert_eq!(row["State"]["Status"], "exited");
            assert_eq!(row["State"]["ExitCode"], 7);
            assert_eq!(
                row["Pvisor"]["Changes"],
                json!({"State":"unknown","StageCount":1})
            );
            assert_eq!(row["Pvisor"]["Isolation"], isolation);
            assert!(!row.to_string().contains(stage.to_str().unwrap()));
            assert_eq!(store.wait(selector).unwrap(), 7);
            assert_eq!(store.staged_mount_stage(selector, None).unwrap(), stage);
            assert!(store.signal(selector, "KILL").is_err());
            assert!(store.force_remove(selector, false).is_err());
        }
        assert!(store.find_container("label").unwrap().is_none());
        let selectors = [run.as_str(), "missing", "agent", &run[..12]].map(String::from);
        let mut results = store.wait_each(&selectors).unwrap();
        assert_eq!(results.next().unwrap().unwrap(), 7);
        assert!(results.next().unwrap().is_err());
        assert_eq!(results.collect::<anyhow::Result<Vec<_>>>().unwrap(), [7, 7]);
        assert!(store.find_container("last").unwrap().is_none());
        assert!(
            store
                .find_container(stage.to_str().unwrap())
                .unwrap()
                .is_none()
        );
        assert!(ContainerAdmission::reserve_in(&home, &docker, &id(), Some("agent")).is_err());
        assert!(
            store
                .check_staged_names(&["agent"], Default::default())
                .is_err()
        );
        fs::write(stage.join("completion.json"), b"invalid").unwrap();
        assert!(store.inspect_container("agent").is_err());
        assert!(store.wait("agent").is_err());
    }

    #[rstest::rstest]
    #[case::commit("committed", "partial")]
    #[case::intent("prepared", "recovery_required")]
    #[case::pruning("target_applied", "recovery_required")]
    fn staged_inspect_reads_only_matching_commits_and_never_recovers(
        #[case] intent: &str,
        #[case] expected: &str,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let container = StagedContainer {
            id: id(),
            name: "worker".into(),
            root: root.clone(),
        };
        let mut record = completed(&root, &container.id, "process", "rootless_process");
        let overlay = record.overlay.as_mut().unwrap();
        overlay.state = crate::runtime::OverlayState::Staged;
        overlay.generation = 1;
        let mut ledger = json!({"schema_version":2,"records":[{
            "schema_version":2,"apply_id":"private","created_at_unix_ms":1,
            "overlay_id":overlay.id,"overlay_generation":0,"target":overlay.target,
            "selection":{},"changes":[{"path":"private","kind":"added"}],
            "state":intent,"remaining_changes":1
        }]});
        record.write().unwrap();
        record.initialize_apply_observation_locks().unwrap();
        let lease = crate::runtime::StageLease::acquire(&root).unwrap();
        let path = root.join("apply-ledger.json");
        let bytes = serde_json::to_vec(&ledger).unwrap();
        fs::write(&path, &bytes).unwrap();
        let changes = || container.observe().unwrap().inspect()["Pvisor"]["Changes"].clone();
        assert_eq!(changes()["State"], "unknown");
        drop(lease);
        assert_eq!(changes(), json!({"State":expected,"StageCount":1}));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        if intent == "committed" {
            ledger["records"][0]["overlay_id"] = json!("foreign");
            fs::write(&path, ledger.to_string()).unwrap();
            assert_eq!(changes()["State"], "unknown");
        }
        fs::write(path, b"invalid").unwrap();
        assert_eq!(changes()["State"], "unknown");
    }

    #[rstest::rstest]
    #[case::pending(true)]
    #[case::empty(false)]
    fn staged_removal_protects_pending_changes_and_releases_only_resolved_names(
        #[case] pending: bool,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("runs");
        let docker = temp.path().join("docker");
        let stage = temp.path().join("custom");
        fs::create_dir_all(stage.join("upper")).unwrap();
        fs::create_dir(stage.join("target")).unwrap();
        let run = id();
        let admission =
            ContainerAdmission::reserve_in(&home, &docker, &run, Some("worker")).unwrap();
        let mut record = completed(&stage, &run, "process", "rootless_process");
        record.overlay.as_mut().unwrap().state = crate::runtime::OverlayState::Staged;
        record.write().unwrap();
        record.initialize_apply_observation_locks().unwrap();
        drop(crate::runtime::StageLease::acquire(&stage).unwrap());
        record.register_discovery(&home).unwrap();
        admission.publish(&record).unwrap();
        let mut store = Store::open(docker.clone()).unwrap();
        store.run_home = Some(home.clone());
        if pending {
            fs::write(stage.join("upper/pending"), b"keep").unwrap();
        }
        let row = store.inspect_container("worker").unwrap();
        assert_eq!(row["State"]["ExitCode"], 7);
        assert_eq!(
            row["Pvisor"]["Changes"],
            json!({"State":"staged","StageCount":1})
        );
        if pending {
            let error = store.remove("worker", false).unwrap_err();
            assert!(error.to_string().contains("unaccepted"), "{error:#}");
            let pending = error.downcast_ref::<staging::PendingStage>().unwrap();
            assert_eq!(pending.id, run);
            assert_eq!(pending.name, "worker");
            assert!(pending.mount.is_none());
            assert!(store.force_remove("worker", false).is_err());
            assert_eq!(fs::read(stage.join("upper/pending")).unwrap(), b"keep");
            assert_eq!(store.resolve_container("worker").unwrap().id(), run);
            return;
        }
        store.remove("worker", false).unwrap();
        assert!(store.find_container("worker").unwrap().is_none());
        assert!(stage.join("completion.json").exists());
        assert_eq!(ExecutionRecord::read(&stage).unwrap().session_id, run);
        ContainerAdmission::reserve_in(&home, &docker, &id(), Some("worker")).unwrap();
    }

    #[test]
    fn release_discarded_never_retargets_a_reused_name() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("runs");
        let docker = temp.path().join("docker");
        let mut store = Store::open(docker.clone()).unwrap();
        store.run_home = Some(home.clone());
        let create = || {
            let run = id();
            let stage = temp.path().join(&run);
            fs::create_dir(&stage).unwrap();
            let admission =
                ContainerAdmission::reserve_in(&home, &docker, &run, Some("build")).unwrap();
            let mut record = completed(&stage, &run, "process", "rootless_process");
            record.overlay.as_mut().unwrap().state = crate::runtime::OverlayState::Discarded;
            record.write().unwrap();
            admission.publish(&record).unwrap();
            record
        };
        let first = create();
        assert!(store.release_discarded(&first, "wrong").is_err());
        store.release_discarded(&first, "build").unwrap();
        let replacement = create();
        assert!(store.release_discarded(&first, "build").is_err());
        assert_eq!(
            store.resolve_container("build").unwrap().id(),
            replacement.session_id
        );
    }

    #[test]
    fn staged_logs_keep_streams_separate_and_reject_symlink_substitution() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().canonicalize().unwrap();
        let run = id();
        completed(&stage, &run, "process", "rootless_process");
        let binding = StagedContainer {
            id: run,
            name: "worker".into(),
            root: stage.clone(),
        };
        let [out, err] = crate::executor::logs::FILES;
        for (name, bytes) in [(out, b"out\0".as_slice()), (err, b"err")] {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(stage.join(name))
                .unwrap()
                .write_all(bytes)
                .unwrap();
        }
        let (mut stdout, mut stderr) = (vec![], vec![]);
        assert_eq!(
            binding
                .logs(true, None, &mut stdout, &mut stderr, &|| false)
                .unwrap(),
            7
        );
        assert_eq!(stdout, b"out\0");
        assert_eq!(stderr, b"err");
        fs::remove_file(stage.join(out)).unwrap();
        std::os::unix::fs::symlink(stage.join(err), stage.join(out)).unwrap();
        assert!(
            binding
                .logs(false, None, &mut stdout, &mut stderr, &|| false)
                .is_err()
        );
        assert_eq!(stdout, b"out\0");
    }

    #[test]
    fn ambiguous_prefix_and_exact_identity_conflicts_do_not_pick_a_backend() {
        let entry = |name: &str| {
            Container::Staged(StagedContainer {
                name: name.into(),
                id: id(),
                root: "/unused".into(),
            })
        };
        let entries = [entry("agent"), entry("agent"), entry("run-a")];
        assert!(Container::select(&entries, "run-").is_err());
        assert!(Container::select(&entries, "agent").is_err());
        assert_eq!(
            Container::select(&entries, "run-a").unwrap().unwrap().id(),
            entries[2].id()
        );
        assert!(Container::select(&entries, "").unwrap().is_none());
        let target = entry("target");
        let decoy = entry(target.id());
        let entries = [decoy, target.clone()];
        assert_eq!(
            Container::select(&entries, target.id())
                .unwrap()
                .unwrap()
                .name(),
            "target"
        );
        let duplicates = [target.clone(), target];
        assert!(Container::select(&duplicates, duplicates[0].id()).is_err());
    }
}
