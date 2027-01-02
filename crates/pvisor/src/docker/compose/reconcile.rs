//! Admission-first replacement of project services; never infer ownership by name.
use super::*;

fn check_service_name(existing: &[Instance], name: &str, replacing: &[&str]) -> anyhow::Result<()> {
    ensure!(
        !existing
            .iter()
            .any(|i| i.id == name || (i.name == name && !replacing.contains(&i.id.as_str()))),
        "container name is already in use: {name}"
    );
    Ok(())
}

struct Plan {
    service: String,
    hash: String,
    previous: Option<Instance>,
    image: Image,
    replace: bool,
    healthcheck: Option<health::Healthcheck>,
}

impl Project {
    pub(super) fn config_hash(&self, service: &str) -> anyhow::Result<String> {
        let mut definition = self.document.services[service].clone();
        // Local development triggers are not part of the running container.
        definition.develop = None;
        // A build definition is an image producer, not a runtime configuration.
        definition.build = None;
        definition.profiles.clear();
        definition.pull_policy = None;
        // Keep the existing default-network identity across upgrades. Moving
        // to or from a segmented network changes the admitted packet policy.
        if self.segmented() {
            definition
                .labels
                .insert(networks::GROUPS.into(), "segmented".into());
        } else if definition.networks.len() == 1
            && matches!(definition.networks.get("default"), Some(None))
        {
            definition.networks.clear();
        }
        let volumes: BTreeMap<_, _> = definition
            .volumes
            .iter()
            .filter_map(Volume::named)
            .map(|key| (key, self.volume_name(key)))
            .collect();
        let bytes = if !definition.secrets.is_empty() {
            let files: Vec<_> = definition
                .secrets
                .iter()
                .map(|key| &self.document.secrets[key].file)
                .collect();
            serde_json::to_vec(&(&definition, volumes, files))?
        } else if volumes.is_empty() {
            serde_json::to_vec(&definition)?
        } else {
            serde_json::to_vec(&(&definition, volumes))?
        };
        Ok(blake3::hash(&bytes).to_hex().to_string())
    }

    pub(super) fn cleanup_pending(
        &self,
        store: &Store,
        remove_volumes: bool,
    ) -> anyhow::Result<()> {
        Self::cleanup_pending_named(store, &self.name, remove_volumes)
    }

    pub(super) fn cleanup_pending_named(
        store: &Store,
        name: &str,
        remove_volumes: bool,
    ) -> anyhow::Result<()> {
        for instance in store.instances(true)? {
            if instance
                .compose
                .as_ref()
                .is_some_and(|member| member.project == name && member.replaces.is_some())
            {
                // Anonymous volumes inherited from the old member remain referenced.
                store.remove_pending_recorded(&instance.id, remove_volumes)?;
            }
        }
        Ok(())
    }

    pub(super) fn reconcile(
        &self,
        store: &Store,
        services: &[String],
        options: &UpOptions,
        progress: &mut dyn FnMut(PullProgress),
    ) -> anyhow::Result<Vec<Instance>> {
        // Complete an interrupted promotion if its old record was already
        // removed. Do not discard its links to inherited anonymous volume data.
        let snapshot = store.instances(true)?;
        for candidate in &snapshot {
            if let Some(member) = &candidate.compose
                && member.project == self.name
                && let Some(previous) = &member.replaces
                && !snapshot.iter().any(|old| &old.id == previous)
            {
                ensure!(
                    self.document.services.contains_key(&member.service),
                    "interrupted replacement is now an orphan; inspect it or use compose down"
                );
                self.promote(store, &candidate.id, previous, &member.service)?;
            }
        }
        self.cleanup_pending(store, false)?;
        let order = self.order(services, options.dependencies)?;
        let existing = store.instances(true)?;
        let mut plans = vec![];
        // Reject invalid local inputs before builds or resource creation.
        for name in &order {
            let definition = &self.document.services[name];
            if let Some(platform) = &definition.platform {
                require_native_platform(platform)?;
            }
            let members: Vec<_> = existing
                .iter()
                .filter(|instance| {
                    instance.compose.as_ref().is_some_and(|member| {
                        member.project == self.name
                            && member.service == *name
                            && member.replaces.is_none()
                    })
                })
                .collect();
            ensure!(
                members.len() <= 1,
                "multiple containers recorded for service {name}"
            );
            let previous = members.first().map(|instance| (*instance).clone());
            if previous.is_none() || !matches!(options.recreate, RecreatePolicy::Never) {
                self.check_mount_sources(name)?;
            }
            if let Some(name) = &definition.container_name {
                let old = previous.as_ref().map(|i| i.id.as_str());
                check_service_name(&existing, name, old.as_slice())?;
            }
            plans.push((name.clone(), previous));
        }
        let mut resolved = vec![];
        for (service, previous) in plans {
            let image = if matches!(options.recreate, RecreatePolicy::Never)
                && !matches!(options.build, BuildPolicy::Always)
                && let Some(previous) = &previous
            {
                previous.image.clone()
            } else {
                self.prepare_image(store, &service, options.build, progress)?
            };
            require_native_platform(&image.platform)?;
            let hash = self.config_hash(&service)?;
            let replace = previous.as_ref().is_some_and(|old| match options.recreate {
                RecreatePolicy::Always => true,
                RecreatePolicy::Never => false,
                RecreatePolicy::Changed => {
                    old.compose.as_ref().unwrap().config_hash != hash
                        || old.image.id != image.id
                        || old.image.platform != image.platform
                }
            });
            let healthcheck = if !replace && let Some(previous) = &previous {
                previous.config.healthcheck.clone()
            } else {
                self.resolve_healthcheck(store, &service, &image)?
            };
            if previous.is_none() || replace {
                self.document.services[&service].argv(&image)?;
            }
            resolved.push(Plan {
                service,
                previous,
                hash,
                image,
                replace,
                healthcheck,
            });
        }
        self.validate_health_dependencies(
            &resolved
                .iter()
                .map(|plan| (plan.service.clone(), plan.healthcheck.is_some()))
                .collect(),
            options.dependencies,
        )?;
        self.ensure_network(store)?;
        let creating: Vec<_> = resolved
            .iter()
            .filter(|plan| plan.previous.is_none() || plan.replace)
            .map(|plan| plan.service.clone())
            .collect();
        self.ensure_volumes(store, &creating)?;
        let mut prepared = vec![];
        // Reserve fixed addresses before automatic allocation; restore the
        // dependency order before stopping or starting any container.
        let mut admissions = resolved.into_iter().enumerate().collect::<Vec<_>>();
        admissions
            .sort_by_key(|(_, plan)| self.document.services[&plan.service].static_ip().is_none());
        // Admit every candidate before stopping any previous service. Failure
        // retains pending members for retry/down; no old workload is removed.
        for (position, plan) in admissions {
            if !plan.replace
                && let Some(previous) = plan.previous.clone()
            {
                prepared.push((position, plan, previous));
                continue;
            }
            let mut config = self.create_request(&plan.service, store, &plan.image)?;
            config.healthcheck = plan.healthcheck.clone();
            if let Some(previous) = &plan.previous {
                config.name = Some(format!("compose-pending-{}", uuid()));
                for mount in &previous.config.mounts {
                    if !mount
                        .volume
                        .as_deref()
                        .is_some_and(|name| name.starts_with("anonymous:"))
                    {
                        continue;
                    }
                    match config
                        .mounts
                        .iter_mut()
                        .find(|new| new.target == mount.target)
                    {
                        Some(new) if new.volume.as_deref() == Some("anonymous:") => {
                            *new = mount.clone()
                        }
                        Some(_) => {}
                        None if plan.image.volumes.contains(&mount.target) => {
                            config.mounts.push(mount.clone())
                        }
                        None => {}
                    }
                }
            }
            let instance = store.create_pinned_member(
                config,
                progress,
                Some(Membership {
                    project: self.name.clone(),
                    service: plan.service.clone(),
                    config_hash: plan.hash.clone(),
                    replaces: plan.previous.as_ref().map(|old| old.id.clone()),
                }),
                Some(plan.image.clone()),
            )?;
            prepared.push((position, plan, instance));
        }
        prepared.sort_by_key(|(position, _, _)| *position);
        let mut ready = vec![];
        for (_, plan, instance) in prepared {
            if plan.replace {
                let previous = plan.previous.as_ref().unwrap();
                store.stop(
                    &previous.id,
                    options
                        .timeout
                        .unwrap_or(Duration::from_millis(previous.config.stop_timeout_ms)),
                    None,
                )?;
                ready.push(self.promote(store, &instance.id, &previous.id, &plan.service)?);
            } else {
                ready.push(instance);
            }
        }
        Ok(ready)
    }

    fn promote(
        &self,
        store: &Store,
        candidate: &str,
        previous_id: &str,
        service: &str,
    ) -> anyhow::Result<Instance> {
        let _guard = store.lock()?;
        let previous = store
            .all()?
            .into_iter()
            .find(|instance| instance.id == previous_id);
        let candidate = store.resolve(candidate)?;
        if let Some(previous) = &previous {
            ensure!(
                previous
                    .compose
                    .as_ref()
                    .is_some_and(|member| member.project == self.name
                        && member.service == service
                        && member.replaces.is_none()),
                "replacement source ownership changed"
            );
            ensure!(
                !store.active(previous)? && previous.state != "starting",
                "replacement source lifecycle changed"
            );
        }
        ensure!(
            candidate
                .compose
                .as_ref()
                .is_some_and(|member| member.project == self.name
                    && member.service == service
                    && member.replaces.as_deref() == Some(previous_id)),
            "replacement candidate ownership changed"
        );
        ensure!(
            candidate.state == "created" && !store.active(&candidate)?,
            "replacement lifecycle changed"
        );
        let _stages = previous
            .as_ref()
            .map(|previous| staging::lock_previous(store, previous))
            .transpose()?;
        let name = self.document.services[service]
            .container_name
            .as_ref()
            .unwrap();
        let _names = store.check_staged_names(&[name], Default::default())?;
        check_service_name(&store.all()?, name, &[previous_id, &candidate.id])?;
        if previous.is_none() {
            store.finish_replacement_retirement(&self.name, service, previous_id)?;
        }
        // Keep the admitted candidate's IP while assigning final DNS names.
        let mut config = candidate.config.clone();
        let reservation = config.peers.take().map(|peer| peer.address);
        config.name = Some(name.clone());
        store.assign_network_excluding(
            &mut config,
            name,
            Some(service),
            &[previous_id, &candidate.id],
            reservation,
        )?;
        let mut session = store.selected_session(&candidate)?;
        ensure!(
            session.state() == crate::SessionState::Created,
            "replacement lifecycle changed"
        );
        session.container_profile_mut()?.config = config;
        // Persist the validated pending state first. A crash leaves either the
        // old member intact or a disposable unstarted candidate, never an
        // unvalidated workload. Retry/down cleans it without deleting named data.
        session.write()?;
        if let Some(previous) = previous {
            store.remove_instance_files(&previous, false)?;
        }
        let profile = session.container_profile_mut()?;
        profile.name = name.clone();
        profile
            .compose
            .as_mut()
            .context("missing replacement membership")?
            .replaces = None;
        session.publish()
    }
}
