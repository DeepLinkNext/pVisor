//! Existing-member operations and disposable service commands.
use super::*;

impl Project {
    /// Restart exactly the selected existing members, or all for an empty list.
    /// Stop in reverse dependency order, then start in dependency order under
    /// the project lease. Images, mounts and configuration stay pinned. Missing
    /// members fail before stopping any; later failures retain completed effects.
    /// `timeout` overrides each member's recorded stop grace.
    pub fn restart(
        &self,
        store: &Store,
        services: &[String],
        timeout: Option<Duration>,
    ) -> anyhow::Result<Vec<Instance>> {
        let _lease = self.lease(store)?;
        let members = self.existing_members(store, services)?;
        for member in members.iter().rev() {
            let grace = Duration::from_millis(member.config.stop_timeout_ms);
            store.stop_recorded(&member.id, timeout.unwrap_or(grace), None)?;
        }
        self.start_existing(store, members, true)
    }

    pub(super) fn existing_members(
        &self,
        store: &Store,
        services: &[String],
    ) -> anyhow::Result<Vec<Instance>> {
        let instances = self.instances(store, services)?;
        ensure!(
            instances.len() == self.order(services, false)?.len(),
            "service has no container; use compose up -d"
        );
        Ok(instances)
    }

    pub(super) fn start_member(
        &self,
        store: &Store,
        instance: &Instance,
    ) -> anyhow::Result<Instance> {
        self.repair_dynamic_request(store, instance)?;
        store.start(&instance.id)
    }

    pub(super) fn repair_dynamic_request(
        &self,
        store: &Store,
        instance: &Instance,
    ) -> anyhow::Result<()> {
        // Older promotions persisted an automatic address as a static request.
        // A changed file (including --no-recreate) cannot tell us the original intent.
        let Some(member) = &instance.compose else {
            return Ok(());
        };
        if member.project != self.name
            || member.replaces.is_some()
            || instance.config.ipv4_address.is_none()
            || self.document.services[&member.service]
                .static_ip()
                .is_some()
            || member.config_hash != self.config_hash(&member.service)?
        {
            return Ok(());
        }
        let _guard = store.lock()?;
        let mut session = store.selected_session(instance)?;
        if matches!(
            session.state(),
            crate::SessionState::Created | crate::SessionState::Terminal
        ) && !store.active(instance)?
        {
            session.container_profile_mut()?.config.ipv4_address = None;
            session.write()?;
        }
        Ok(())
    }

    pub(super) fn start_existing(
        &self,
        store: &Store,
        mut instances: Vec<Instance>,
        restart: bool,
    ) -> anyhow::Result<Vec<Instance>> {
        for member in &mut instances {
            if restart || member.state != "running" {
                *member = self.start_member(store, member)?;
            }
            ensure!(
                member.state != "exited" || member.exit_code == Some(0),
                "service {} exited during start with code {:?}; inspect compose logs",
                member.name,
                member.exit_code
            );
        }
        Ok(instances)
    }

    /// Stop the admissions returned by [`Self::up`] in reverse order on
    /// foreground interruption. A replacement, a manual restart, or a foreign
    /// container is never stopped. Automatic retries retain their owner epoch.
    /// Earlier stops survive failure. None uses the recorded grace.
    pub fn stop_attached(
        &self,
        store: &Store,
        attached: &[Instance],
        timeout: Option<Duration>,
    ) -> anyhow::Result<()> {
        let _lease = self.lease(store)?;
        for original in attached.iter().rev() {
            store.stop_selected(
                || {
                    Ok(store.find_id(&original.id)?.filter(|current| {
                        current.owner_epoch == original.owner_epoch
                            && current.compose.as_ref().is_some_and(|member| {
                                member.project == self.name && member.replaces.is_none()
                            })
                    }))
                },
                timeout.unwrap_or(Duration::from_millis(original.config.stop_timeout_ms)),
                StopIntent::Stop(None),
            )?;
        }
        Ok(())
    }

    /// Start an attached, noninteractive one-off command with the service image,
    /// entrypoint, environment, mounts and project network. A nonempty command
    /// replaces CMD. No service ports, DNS alias, restart policy or persistent
    /// membership are inherited. The owner removes the job on exit; follow the
    /// returned output with the returned generation to collect the exit status.
    /// Dependencies, when requested, and project resources survive failure/exit.
    pub fn run_once(
        &self,
        store: &Store,
        service: &str,
        command: &[String],
        dependencies: bool,
        progress: &mut dyn FnMut(PullProgress),
    ) -> anyhow::Result<(Instance, Output)> {
        ensure!(
            self.service_env_files_resolved,
            "Compose run requires resolved service env files"
        );
        self.check_runtime()?;
        let mut definition = self
            .document
            .services
            .get(service)
            .with_context(|| format!("no such service: {service}"))?
            .clone();
        if !command.is_empty() {
            definition.command = Some(command.to_vec());
        }
        let _lease = self.lease(store)?;
        let image = self.prepare_image(store, service, BuildPolicy::Missing, progress)?;
        require_native_platform(&image.platform)?;
        definition.argv(&image)?;
        if dependencies {
            let names: Vec<_> = definition
                .depends_on
                .entries()
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            if !names.is_empty() {
                let options = UpOptions {
                    recreate: RecreatePolicy::Never,
                    ..Default::default()
                };
                self.up_locked(store, &names, &options, progress, &|| false)?;
                self.wait_dependencies(store, service, Instant::now() + options.wait_timeout)?;
            }
        }
        self.ensure_network(store)?;
        self.ensure_volumes(store, &[service.to_owned()])?;
        let mut config = self.service_request(service, &definition, store, &image)?;
        config.name = Some(format!("compose-run-{}", uuid()));
        config.ipv4_address = None;
        config.ports.clear();
        config.interactive = false;
        config.tty = None;
        config.no_healthcheck = true;
        config.auto_remove = true;
        config.restart = RestartPolicy::No;
        config
            .labels
            .insert("com.docker.compose.oneoff".into(), "True".into());
        let job = store.create_pinned_member(config, progress, None, Some(image))?;
        match store.start_attached(&job.id) {
            Ok(started) => Ok(started),
            Err(error) => {
                store
                    .stop_and_remove_recorded(&job.id, Duration::ZERO, true)
                    .with_context(|| {
                        format!(
                            "one-off {} failed to start ({error:#}) and could not be removed",
                            job.id
                        )
                    })?;
                Err(error)
            }
        }
    }
}
