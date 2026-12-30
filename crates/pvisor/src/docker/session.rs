//! Container Session transitions and one-way Docker compatibility views.
use super::*;
use crate::{Session, SessionKind, SessionState};

/// Admitted persistent container environment and resource references. Identity,
/// selected Execution and lifecycle phase live exclusively in the enclosing
/// Session. This profile cannot create an independent owner or lifecycle record.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerProfile<Backing = CachedImage> {
    pub(super) name: String,
    pub(super) image: Image<Backing>,
    pub(super) config: Create,
    pub(super) argv: Vec<String>,
    pub(super) env: BTreeMap<String, String>,
    pub(super) cwd: PathBuf,
    pub(super) user: String,
    pub(super) started_ms: u64,
    pub(super) exit_code: Option<i32>,
    pub(super) created_ms: u64,
    pub(super) compose: Option<compose::Membership>,
    pub(super) restart_count: u32,
}

pub(super) type ContainerSession<B = CachedImage> = Session<ContainerProfile<B>>;

impl Instance {
    pub(super) fn observed_exit(mut self, code: i32) -> Self {
        self.state = "exited".into();
        self.exit_code = Some(code);
        self
    }
}

pub(super) enum Admission<'a> {
    NewOwner(&'a File, StartupDeadline),
    AutomaticRetry,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Transition {
    Start,
    ReplaceAbandoned,
    Ready,
    Exit(i32),
    Backoff,
    Retry,
    CancelRetry,
}

impl<B> Session<ContainerProfile<B>> {
    pub(super) fn created(
        store: &Store,
        id: String,
        profile: ContainerProfile<B>,
    ) -> anyhow::Result<Self> {
        let root = store.directory(&id);
        Self::from_profile(
            id,
            root,
            String::new(),
            SessionState::Created,
            SessionKind::Container,
            String::new(),
            profile,
        )
    }

    pub(super) fn transition(self, change: Transition) -> anyhow::Result<Self> {
        use SessionState::*;
        use Transition::*;
        let mut generation = self.active_execution().to_owned();
        let mut epoch = self.owner_epoch().to_owned();
        let id = self.run_id().to_owned();
        let root = self.root().to_owned();
        let phase = self.state();
        let mut profile = self.into_profile();
        let next = match (phase, change) {
            (Created | Terminal, Start)
            | (Starting | Running | Restarting, ReplaceAbandoned)
            | (Restarting, Retry) => {
                generation = uuid();
                if matches!(change, Retry) {
                    profile.restart_count = profile.restart_count.saturating_add(1);
                } else {
                    epoch = generation.clone();
                    profile.restart_count = 0;
                }
                profile.started_ms = crate::unix_now_ms();
                profile.exit_code = None;
                Starting
            }
            (Starting, Ready) => Running,
            (Starting | Running, Exit(code)) => {
                profile.exit_code = Some(code);
                Terminal
            }
            (Terminal, Backoff) => Restarting,
            (Restarting, CancelRetry) => Terminal,
            _ => bail!("invalid container transition {change:?} from {phase}"),
        };
        Self::from_profile(
            id,
            root,
            generation,
            next,
            SessionKind::Container,
            epoch,
            profile,
        )
    }

    pub(super) fn into_instance(self) -> anyhow::Result<Instance<B>> {
        let state = match self.state() {
            SessionState::Created => "created",
            SessionState::Starting => "starting",
            SessionState::Running => "running",
            SessionState::Restarting => "restarting",
            SessionState::Terminal => "exited",
            other => bail!("unsupported container Session phase: {other}"),
        };
        let id = self.run_id().to_owned();
        let generation = self.active_execution().to_owned();
        let owner_epoch = self.owner_epoch().to_owned();
        let profile = self.into_profile();
        Ok(Instance {
            schema: 1,
            id,
            generation,
            owner_epoch,
            state: state.into(),
            name: profile.name,
            image: profile.image,
            config: profile.config,
            argv: profile.argv,
            env: profile.env,
            cwd: profile.cwd,
            user: profile.user,
            started_ms: profile.started_ms,
            exit_code: profile.exit_code,
            created_ms: profile.created_ms,
            compose: profile.compose,
            restart_count: profile.restart_count,
        })
    }
}

impl<B: Serialize> Session<ContainerProfile<B>> {
    pub(super) fn publish(self) -> anyhow::Result<Instance<B>> {
        self.write()?;
        self.into_instance()
    }
}

impl Store {
    /// Load the actual durable Session behind a container selector. No parallel
    /// container identity/state is persisted. The returned value is a snapshot;
    /// starting, signalling or deleting still requires the runtime's ownership
    /// fences. Task checkpoint/effects APIs do not apply to this profile.
    pub fn session(&self, selector: &str) -> anyhow::Result<Session<ContainerProfile>> {
        let instance = self.resolve(selector)?;
        self.read_session(&instance.id)?
            .context("Session disappeared")
    }

    pub(super) fn read_session<Backing: serde::de::DeserializeOwned>(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<Session<ContainerProfile<Backing>>>> {
        Self::read_session_at(&self.root, id)
    }

    fn read_session_at<Backing: serde::de::DeserializeOwned>(
        store: &Path,
        id: &str,
    ) -> anyhow::Result<Option<Session<ContainerProfile<Backing>>>> {
        let root = Self::directory_at(store, id);
        ensure!(
            !root.join("instance.json").try_exists()?,
            "legacy container record requires its owning binary; recreate it as a Session"
        );
        let session = Session::<ContainerProfile<Backing>>::read_profile(&root)?;
        if let Some(session) = &session {
            ensure!(
                session.kind() == SessionKind::Container && session.run_id() == id,
                "foreign container Session binding"
            );
        }
        Ok(session)
    }

    pub(super) fn load_instance<Backing: serde::de::DeserializeOwned>(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<Instance<Backing>>> {
        Self::load_instance_at(&self.root, id)
    }

    pub(super) fn load_instance_at<Backing: serde::de::DeserializeOwned>(
        store: &Path,
        id: &str,
    ) -> anyhow::Result<Option<Instance<Backing>>> {
        Self::read_session_at(store, id)?
            .map(Session::into_instance)
            .transpose()
    }

    // The caller holds the catalog or the exclusive one-shot owner lease.
    pub(super) fn selected_session<B: serde::de::DeserializeOwned>(
        &self,
        selected: &Instance<B>,
    ) -> anyhow::Result<ContainerSession<B>> {
        let session = self
            .read_session(&selected.id)?
            .context("container Session disappeared")?;
        ensure!(
            session.active_execution() == selected.generation
                && session.owner_epoch() == selected.owner_epoch,
            "stale container generation or owner epoch"
        );
        Ok(session)
    }

    pub(super) fn transition(
        &self,
        selected: &mut Instance,
        change: Transition,
    ) -> anyhow::Result<()> {
        *selected = self
            .selected_session(selected)?
            .transition(change)?
            .publish()?;
        Ok(())
    }

    // Fault fixtures deliberately publish otherwise unreachable states.
    #[cfg(test)]
    pub(super) fn save<Backing: Serialize + Clone>(
        &self,
        instance: &Instance<Backing>,
    ) -> anyhow::Result<()> {
        let root = self.directory(&instance.id);
        ensure!(
            !root.join("instance.json").try_exists()?,
            "legacy container record is not writable"
        );
        let state = match instance.state.as_str() {
            "created" => SessionState::Created,
            "starting" => SessionState::Starting,
            "running" => SessionState::Running,
            "restarting" => SessionState::Restarting,
            "exited" => SessionState::Terminal,
            _ => bail!("invalid container Session phase"),
        };
        let profile = ContainerProfile {
            name: instance.name.clone(),
            image: instance.image.clone(),
            config: instance.config.clone(),
            argv: instance.argv.clone(),
            env: instance.env.clone(),
            cwd: instance.cwd.clone(),
            user: instance.user.clone(),
            started_ms: instance.started_ms,
            exit_code: instance.exit_code,
            created_ms: instance.created_ms,
            compose: instance.compose.clone(),
            restart_count: instance.restart_count,
        };
        let owner_epoch = if instance.owner_epoch.is_empty() {
            instance.generation.clone()
        } else {
            instance.owner_epoch.clone()
        };
        Session::from_profile(
            instance.id.clone(),
            root,
            instance.generation.clone(),
            state,
            SessionKind::Container,
            owner_epoch,
            profile,
        )?
        .write()
    }
}

impl ContainerSession {
    // A newly admitted owner has a bounded interval to take over its lease.
    pub(super) fn requires_live_owner(&self) -> bool {
        matches!(
            self.state(),
            SessionState::Running | SessionState::Restarting
        ) || self.state() == SessionState::Starting && startup_expired(self.profile().started_ms)
    }

    // Called under the catalog lock. A new owner must hold the lease even
    // when replacing a generation whose previous owner died.
    pub(super) fn admit_generation(
        mut self,
        store: &Store,
        admission: Admission<'_>,
    ) -> anyhow::Result<Instance> {
        let root = store.directory(self.run_id());
        ensure!(self.root() == root, "foreign container store");
        let (change, deadline) = match admission {
            Admission::AutomaticRetry => (Transition::Retry, StartupDeadline::default()),
            Admission::NewOwner(lease, deadline) => {
                let change = match self.state() {
                    SessionState::Created | SessionState::Terminal => Transition::Start,
                    _ if self.requires_live_owner() => Transition::ReplaceAbandoned,
                    _ => bail!("owner admission still pending"),
                };
                validate_owner_lease(lease, &root.join("owner.lock"))?;
                (change, deadline)
            }
        };
        let profile = self.container_profile_mut()?;
        if profile.started_ms != 0 {
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            if let Some(cache) = early_image::published_cache(store, &profile.image)? {
                profile.image.cache = cache;
            }
        }
        deadline.check()?;
        self.transition(change)?.publish()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fixture, request};
    use super::*;

    #[rstest::rstest]
    #[case::fast_exit(false)]
    #[case::ready(true)]
    fn retries_retain_the_owner_but_explicit_start_rotates_it(
        #[case] ready: bool,
    ) -> anyhow::Result<()> {
        let (_dir, store, _) = fixture();
        let created = store.create(request())?;
        let _catalog = store.lock()?;
        let lease = acquire_lease(&store.directory(&created.id).join("owner.lock"))?;
        let mut first = store
            .selected_session(&created)?
            .admit_generation(&store, Admission::NewOwner(&lease, Default::default()))?;
        assert_eq!(first.owner_epoch, first.generation);
        if ready {
            store.transition(&mut first, Transition::Ready)?;
        }
        finish_instance(&store, &mut first, 7, None)?;
        let results = store.root.join("results");
        assert!(!results.join(format!("{}.json", first.id)).exists());
        store.transition(&mut first, Transition::Backoff)?;
        let mut next = store
            .selected_session(&first)?
            .admit_generation(&store, Admission::AutomaticRetry)?;
        assert_eq!(first.id, next.id);
        assert_ne!(first.generation, next.generation);
        assert_eq!(first.owner_epoch, next.owner_epoch);
        assert_eq!(next.restart_count, 1);
        assert_eq!(next.exit_code, None);
        assert_eq!(store.completion(&first)?.unwrap().code, 7);
        assert!(store.completion(&next)?.is_none());
        finish_instance(&store, &mut next, 3, None)?;
        store.transition(&mut next, Transition::Backoff)?;
        store.transition(&mut next, Transition::CancelRetry)?;
        assert_eq!(next.state, "exited");
        assert_eq!(next.exit_code, Some(3));
        drop(lease);
        let lease = acquire_lease(&store.directory(&next.id).join("owner.lock"))?;
        let last = store
            .selected_session(&next)?
            .admit_generation(&store, Admission::NewOwner(&lease, Default::default()))?;
        assert_eq!(last.owner_epoch, last.generation);
        assert_ne!(last.owner_epoch, next.owner_epoch);
        assert_eq!(last.restart_count, 0);
        assert_eq!(last.id, created.id);
        Ok(())
    }

    #[rstest::rstest]
    fn stale_or_edited_views_cannot_publish_lifecycle_state() -> anyhow::Result<()> {
        let (_dir, store, _) = fixture();
        let mut current = store.create(request())?;
        let _catalog = store.lock()?;
        let path = store
            .directory(&current.id)
            .join(crate::runtime::session_execution::STATE);
        let original = fs::read(&path)?;
        current.state = "starting".into();
        assert!(store.transition(&mut current, Transition::Ready).is_err());
        assert_eq!(fs::read(&path)?, original);
        current.name = "not-the-stored-name".into();
        store.transition(&mut current, Transition::Start)?;
        assert_eq!(current.name, "test");
        let mut stale = current.clone();
        finish_instance(&store, &mut current, 5, None)?;
        store.transition(&mut current, Transition::Start)?;
        let before = fs::read(&path)?;
        assert!(finish_instance(&store, &mut stale, 0, None).is_err());
        assert_eq!(store.completion(&stale)?.unwrap().code, 5);
        let mut foreign = current.clone();
        foreign.owner_epoch = uuid();
        assert!(finish_instance(&store, &mut foreign, 0, None).is_err());
        assert!(store.completion(&current)?.is_none());
        assert!(store.transition(&mut current, Transition::Retry).is_err());
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[rstest::rstest]
    fn replacing_an_abandoned_owner_does_not_invent_completion() -> anyhow::Result<()> {
        let (_dir, store, _) = fixture();
        let mut current = store.create(request())?;
        let _catalog = store.lock()?;
        store.transition(&mut current, Transition::Start)?;
        let lease = acquire_lease(&store.directory(&current.id).join("owner.lock"))?;
        assert!(
            store
                .selected_session(&current)?
                .admit_generation(&store, Admission::NewOwner(&lease, Default::default()))
                .is_err()
        );
        store.transition(&mut current, Transition::Ready)?;
        drop(lease);
        let observed = store.observe_instance_by_id(&current.id)?.unwrap();
        assert_eq!(observed.exit_code, Some(137));
        assert_eq!(
            store.selected_session(&observed)?.state(),
            SessionState::Running
        );
        let lease = acquire_lease(&store.directory(&current.id).join("owner.lock"))?;
        let replacement = store
            .selected_session(&observed)?
            .admit_generation(&store, Admission::NewOwner(&lease, Default::default()))?;
        assert_ne!(replacement.owner_epoch, current.owner_epoch);
        assert!(store.completion(&current)?.is_none());
        Ok(())
    }
}
