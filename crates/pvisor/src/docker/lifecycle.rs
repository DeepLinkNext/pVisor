//! Restart decisions, signals and exact-generation lifecycle observations.
use super::*;
use crate::ExecutionRecord;
use crate::runtime::completion::Completion as Receipt;

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const KILL_CONFIRMATION: Duration = Duration::from_secs(10);

/// Restart a workload after an observed process exit, while its owner is alive.
/// Admission/transport failures, manual stops and health failures never trigger
/// a retry. There is no boot service: owner/host death requires an explicit start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum RestartPolicy {
    /// Never automatically restart.
    #[default]
    No,
    /// Restart after any workload exit, unless manually stopped.
    Always,
    /// Like Always while the owner lives; manual stop remains stopped.
    UnlessStopped,
    /// Restart nonzero workload exits. Zero retries means unlimited; a workload
    /// running for ten seconds resets the consecutive retry budget and backoff.
    OnFailure {
        /// Maximum consecutive automatic retries, or zero for no limit.
        max_retries: u32,
    },
}

impl std::str::FromStr for RestartPolicy {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> anyhow::Result<Self> {
        Ok(match value {
            "no" => Self::No,
            "always" => Self::Always,
            "unless-stopped" => Self::UnlessStopped,
            "on-failure" => Self::OnFailure { max_retries: 0 },
            value if value.starts_with("on-failure:") => {
                let count = &value["on-failure:".len()..];
                ensure!(
                    !count.is_empty() && count.bytes().all(|c| c.is_ascii_digit()),
                    "invalid restart retry count"
                );
                Self::OnFailure {
                    max_retries: count.parse()?,
                }
            }
            _ => bail!("unsupported restart policy: {value}"),
        })
    }
}

impl TryFrom<String> for RestartPolicy {
    type Error = anyhow::Error;
    fn try_from(value: String) -> anyhow::Result<Self> {
        value.parse()
    }
}
impl From<RestartPolicy> for String {
    fn from(value: RestartPolicy) -> String {
        match value {
            RestartPolicy::No => "no".into(),
            RestartPolicy::Always => "always".into(),
            RestartPolicy::UnlessStopped => "unless-stopped".into(),
            RestartPolicy::OnFailure { max_retries: 0 } => "on-failure".into(),
            RestartPolicy::OnFailure { max_retries } => format!("on-failure:{max_retries}"),
        }
    }
}

pub(super) fn default_stop_timeout() -> u64 {
    10_000
}

pub(super) fn stop_deadline(grace: Duration) -> anyhow::Result<Option<Instant>> {
    if grace == Duration::MAX {
        return Ok(None);
    }
    Instant::now()
        .checked_add(grace)
        .map(Some)
        .context("stop timeout exceeds monotonic clock range")
}

pub(super) fn validate(config: &Create) -> anyhow::Result<()> {
    ensure!(
        !config.no_healthcheck || config.healthcheck.is_none(),
        "disabled healthcheck conflicts with an explicit check"
    );
    if let Some(check) = &config.healthcheck {
        check.validate()?;
    }
    ensure!(
        config
            .stop_signal
            .is_none_or(|signal| (1..=64).contains(&signal)),
        "stop signal must be a Linux signal in 1..=64"
    );
    ensure!(
        config.stop_timeout_ms <= 86_400_000,
        "stop grace exceeds one day"
    );
    ensure!(
        config.restart == RestartPolicy::No
            || !config.auto_remove && config.mounts.iter().all(|mount| !mount.staged),
        "restart policies conflict with auto-removal and staged binds"
    );
    ensure!(
        config
            .labels
            .iter()
            .all(|(key, value)| !key.is_empty() && !key.contains('\0') && !value.contains('\0')),
        "labels need a nonempty key and NUL-free key/value"
    );
    Ok(())
}

fn retry(policy: RestartPolicy, code: i32, attempts: u32) -> bool {
    match policy {
        RestartPolicy::No => false,
        RestartPolicy::Always | RestartPolicy::UnlessStopped => true,
        RestartPolicy::OnFailure { max_retries } => {
            code != 0 && (max_retries == 0 || attempts < max_retries)
        }
    }
}

fn stopped(session: &ContainerSession) -> anyhow::Result<bool> {
    stop_requested(session.root(), session.active_execution())
}

pub(super) fn stop_requested(root: &Path, generation: &str) -> anyhow::Result<bool> {
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("stop-request.json"))
    {
        Ok(file) => {
            ensure!(file.metadata()?.is_file(), "invalid stop request");
            Ok(serde_json::from_reader::<_, String>(file)? == generation)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn supervise(
    store: &Store,
    mut session: ContainerSession,
    owner: &File,
) -> anyhow::Result<()> {
    let mut attempts = 0u32;
    loop {
        let runtime = run_owner_generation(store, &mut session, owner)?;
        if session.profile().config.restart == RestartPolicy::No {
            return Ok(());
        }
        let result = store
            .completion_for(session.session_id(), session.active_execution())?
            .context("missing owner generation completion")?;
        if runtime >= Duration::from_secs(10) {
            attempts = 0;
        }
        {
            let _guard = store.lock()?;
            if result.error.is_some()
                || stopped(&session)?
                || !retry(session.profile().config.restart, result.code, attempts)
            {
                return Ok(());
            }
            store.advance_session(&mut session, Transition::Backoff)?;
        }
        // Keep the same owner lease throughout backoff and all successors.
        let delay = Duration::from_millis((100u64 << attempts.min(10)).min(60_000));
        let deadline = Instant::now() + delay;
        while Instant::now() < deadline {
            if stopped(&session)? {
                let _guard = store.lock()?;
                return store.advance_session(&mut session, Transition::CancelRetry);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _guard = store.lock()?;
        if stopped(&session)? {
            return store.advance_session(&mut session, Transition::CancelRetry);
        }
        session = store
            .refresh_session(&session)?
            .admit_generation(store, Admission::AutomaticRetry)?;
        attempts = attempts.saturating_add(1);
    }
}

impl Store {
    /// Whether a stop or terminating signal was requested for this generation.
    /// Intent alone does not prove delivery or successful exit.
    pub fn requested_stop(&self, instance: &Instance) -> anyhow::Result<bool> {
        stop_requested(&self.directory(&instance.id), &instance.generation)
    }

    pub(super) fn completion(&self, instance: &Instance) -> anyhow::Result<Option<Completion>> {
        self.completion_for(&instance.id, &instance.generation)
    }

    pub(super) fn completion_for(
        &self,
        id: &str,
        generation: &str,
    ) -> anyhow::Result<Option<Completion>> {
        Self::completion_at(&self.root, id, generation)
    }

    pub(super) fn completion_at(
        root: &Path,
        id: &str,
        generation: &str,
    ) -> anyhow::Result<Option<Completion>> {
        let path = root.join("results").join(format!("{id}-{generation}.json"));
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let completion: Completion = serde_json::from_reader(file)?;
        Ok((completion.generation == generation).then_some(completion))
    }

    pub(super) fn generation_active(&self, instance: &Instance) -> anyhow::Result<bool> {
        if !self.active(instance)? {
            return Ok(false);
        }
        // Inspect the record directly; resolve/all also reconcile liveness and
        // must not recurse through this generation fence.
        Ok(self
            .read_session::<CachedImage>(&instance.id)?
            .is_some_and(|session| session.active_execution() == instance.generation))
    }

    /// Stop then start this exact container ID, retaining image, writable upper
    /// and volumes. Missing timeout uses its recorded grace. Failed stop never
    /// starts a successor; failure after stop leaves the container stopped.
    pub fn restart(&self, selector: &str, timeout: Option<Duration>) -> anyhow::Result<Instance> {
        let instance = self.resolve(selector)?;
        self.stop(
            &instance.id,
            timeout.unwrap_or(Duration::from_millis(instance.config.stop_timeout_ms)),
            None,
        )?;
        self.start(&instance.id)
    }

    /// Wait for the generation selected at call admission, not a later restart.
    /// Returns the workload exit code as data, including after auto-removal.
    /// A created/unstarted Session is already not running and returns zero,
    /// matching Docker wait; this does not certify any workload execution.
    /// Missing completion after owner death reports an error, never a guessed
    /// success. Receipts remain private in the store until explicitly cleaned.
    pub fn wait(&self, selector: &str) -> anyhow::Result<i32> {
        let selected = {
            let _guard = self.lock()?;
            self.resolve_container(selector)?
        };
        WaitTarget::bind(selected)?.wait(self)
    }

    /// Select generations together and observe their exit codes in argument order.
    /// A selector or observation error occupies its position in the iterator.
    /// The selected receipts remain available after a restart or automatic removal.
    pub fn wait_each(
        &self,
        selectors: &[String],
    ) -> anyhow::Result<impl Iterator<Item = anyhow::Result<i32>>> {
        let snapshot = {
            let _guard = self.lock()?;
            self.containers()?
        };
        let selected: Vec<_> = selectors
            .iter()
            .map(|selector| {
                let container = Container::select(&snapshot, selector)?
                    .with_context(|| format!("No such container: {selector}"))?;
                WaitTarget::bind(container.clone())
            })
            .collect();
        Ok(selected.into_iter().map(|target| target?.wait(self)))
    }
}

// Bind every Execution before waiting for the first member of a batch.
enum WaitTarget {
    Image(Box<Instance>),
    Staged(Box<ExecutionRecord>),
}

impl WaitTarget {
    fn bind(container: Container) -> anyhow::Result<Self> {
        match container {
            Container::Image(instance) => Ok(Self::Image(instance)),
            Container::Staged(staged) => Ok(Self::Staged(Box::new(staged.record()?))),
        }
    }

    fn wait(self, store: &Store) -> anyhow::Result<i32> {
        loop {
            // The owner can publish and release its lease between these reads.
            let active = match &self {
                Self::Image(instance) => {
                    if instance.state == "created" && instance.generation.is_empty() {
                        return Ok(0);
                    }
                    let active = store.generation_active(instance)?;
                    if let Some(result) = store.completion(instance)? {
                        return Ok(result.code);
                    }
                    active
                }
                Self::Staged(record) => {
                    let active = crate::is_live(&record.stage_dir())?;
                    if let Some(receipt) = Receipt::load(record)? {
                        return receipt
                            .result
                            .exit_code
                            .context("container has no recorded exit code");
                    }
                    active
                }
            };
            if !active {
                bail!("container owner exited without a completion receipt");
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

fn send_signal(record: &ExecutionRecord, number: i32) -> anyhow::Result<()> {
    let endpoint = record
        .live_control
        .as_ref()
        .context("container has no live signal channel")?;
    let ack = endpoint.exchange(
        &record.session_id,
        record
            .execution_id
            .as_deref()
            .context("missing Execution identity")?,
        crate::host_transport::InstanceCommand::Signal { number },
    )?;
    ensure!(ack["signal"] == number, "unconfirmed workload signal");
    Ok(())
}

impl StagedContainer {
    pub(super) fn signal(&self, number: i32) -> anyhow::Result<()> {
        send_signal(&self.record()?, number)
    }

    pub(super) fn stop(
        &self,
        grace: Duration,
        requested: Option<&str>,
    ) -> anyhow::Result<ExecutionRecord> {
        let signal = GuestSignal::parse_signal(requested.unwrap_or("TERM"))?;
        let record = self.record()?;
        if record.state.is_stopped() {
            record.require_stopped()?;
            return Ok(record);
        }
        let deadline = stop_deadline(grace)?;
        let stage = record.stage_dir();
        send_signal(&record, signal)?;
        if signal != 9 {
            while crate::is_live(&stage)? {
                if deadline.is_some_and(|at| Instant::now() >= at) {
                    if Receipt::load(&record)?.is_none() {
                        send_signal(&record, 9)?;
                    }
                    break;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
        }
        // Unlike wait, stop must confirm teardown before a subsequent removal.
        let end = Instant::now() + KILL_CONFIRMATION;
        while crate::is_live(&stage)? {
            ensure!(
                Instant::now() < end,
                "container termination not confirmed after SIGKILL"
            );
            std::thread::sleep(POLL_INTERVAL);
        }
        Receipt::load(&record)?.context("owner exited without a completion receipt")?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policies_validate_and_bound_retries() {
        for value in [
            "no",
            "always",
            "unless-stopped",
            "on-failure",
            "on-failure:3",
        ] {
            let policy: RestartPolicy = value.parse().unwrap();
            let json = serde_json::to_string(&policy).unwrap();
            assert_eq!(
                serde_json::from_str::<RestartPolicy>(&json).unwrap(),
                policy
            );
        }
        for value in [
            "",
            "yes",
            "always:2",
            "on-failure:-1",
            "on-failure:",
            "on-failure:4294967296",
        ] {
            assert!(value.parse::<RestartPolicy>().is_err(), "{value}");
        }
        let policy = RestartPolicy::OnFailure { max_retries: 2 };
        assert!(!retry(policy, 0, 0));
        assert!(retry(policy, 7, 0));
        assert!(retry(policy, 7, 1));
        assert!(!retry(policy, 7, 2));
    }

    #[test]
    fn runner_signal_is_not_a_retryable_workload_exit() {
        let policy = RestartPolicy::OnFailure { max_retries: 1 };
        let signal = runner_exit(std::process::ExitStatus::from_raw(libc::SIGKILL));
        assert!(signal.is_err());
        let workload = runner_exit(std::process::ExitStatus::from_raw(137 << 8)).unwrap();
        assert_eq!(workload, 137);
        assert!(retry(policy, workload, 0));
        assert!(!retry(policy, workload, 1));
    }

    #[test]
    fn exact_receipts_survive_successors_and_old_stop_fences_do_not_target_them() {
        let (_directory, store, _image) = super::super::tests::fixture();
        let mut instance = store.create(super::super::tests::request()).unwrap();
        store.transition(&mut instance, Transition::Start).unwrap();
        store.transition(&mut instance, Transition::Ready).unwrap();
        let first = instance.clone();
        let output = store.output(&instance).unwrap();
        let directory = store.directory(&instance.id);
        crate::util::write_private_json(&directory.join("stop-request.json"), &first.generation)
            .unwrap();
        let state = &store
            .container_metadata(&Container::Image(Box::new(first.clone())))
            .unwrap()["State"];
        assert_eq!(state["Status"], "stopping");
        assert_eq!(state["StoppedByUser"], true);
        fs::write(directory.join("stdout.log"), b"first stdout").unwrap();
        fs::write(directory.join("stderr.log"), b"first stderr").unwrap();
        finish_instance(&store, &mut instance, 7, None).unwrap();
        store.transition(&mut instance, Transition::Start).unwrap();
        store.transition(&mut instance, Transition::Ready).unwrap();
        let lease = acquire_lease(&store.directory(&instance.id).join("owner.lock")).unwrap();
        assert!(!store.generation_active(&first).unwrap());
        assert!(store.generation_active(&instance).unwrap());
        let state = &store.inspect_container(&instance.id).unwrap()["State"];
        assert_eq!(state["Status"], "running");
        assert_eq!(state["StoppedByUser"], false);
        fs::write(
            directory.join("stdout.log"),
            b"first stdoutsucceeding stdout",
        )
        .unwrap();
        fs::write(
            directory.join("stderr.log"),
            b"first stderrsucceeding stderr",
        )
        .unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            output
                .follow(&first.generation, &mut stdout, &mut stderr)
                .unwrap(),
            7
        );
        assert_eq!(stdout, b"first stdout");
        assert_eq!(stderr, b"first stderr");
        finish_instance(&store, &mut instance, 0, None).unwrap();
        assert_eq!(store.completion(&first).unwrap().unwrap().code, 7);
        drop(lease);
        assert_eq!(store.wait(&instance.id).unwrap(), 0);
        // Reproduce a reader seeing the old running projection after an orderly
        // owner exit: the receipt wins over the historical 137 crash fallback.
        instance.state = "running".into();
        instance.exit_code = None;
        store.save(&instance).unwrap();
        assert_eq!(store.resolve(&instance.id).unwrap().exit_code, Some(0));
    }

    #[test]
    fn lifecycle_defaults_and_restart_conflicts_are_admitted_before_pulling() {
        let (_directory, store, _image) = super::super::tests::fixture();
        let mut request = super::super::tests::request();
        let mut encoded = serde_json::to_value(&request).unwrap();
        for key in ["labels", "restart", "stop_signal", "stop_timeout_ms"] {
            encoded.as_object_mut().unwrap().remove(key);
        }
        let legacy: Create = serde_json::from_value(encoded).unwrap();
        assert_eq!(legacy.stop_timeout_ms, 10_000);
        assert_eq!(legacy.restart, RestartPolicy::No);
        request.restart = RestartPolicy::Always;
        request.auto_remove = true;
        request.image = "unused-invalid-registry-image".into();
        assert!(
            store
                .create(request.clone())
                .unwrap_err()
                .to_string()
                .contains("auto-removal")
        );
        request.auto_remove = false;
        request.stop_signal = Some(65);
        assert!(
            store
                .create(request)
                .unwrap_err()
                .to_string()
                .contains("signal")
        );
        assert!(store.instances(true).unwrap().is_empty());
    }
}
