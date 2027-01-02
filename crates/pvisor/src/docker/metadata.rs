//! Docker-shaped, read-only metadata. Never export private pool/control paths.
use super::*;
use serde_json::{Value, json};

fn port_map(ports: &[Port]) -> BTreeMap<String, Vec<Value>> {
    let mut bindings = BTreeMap::<String, Vec<Value>>::new();
    for port in ports {
        let host = if port.host == 0 {
            String::new()
        } else {
            port.host.to_string()
        };
        bindings
            .entry(format!("{}/{}", port.guest, port.protocol))
            .or_default()
            .push(json!({
                "HostIp": port.address.to_string(), "HostPort": host
            }));
    }
    bindings
}

pub(super) fn timestamp(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms.min(i64::MAX as u64) as i64)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

impl Store {
    /// Resolve a local image selector to its immutable configuration ID. Canonical
    /// repository/tag aliases and unambiguous ID prefixes use the same resolver
    /// as creation. Missing images return None; ambiguity/corruption are errors.
    /// This never pulls and never matches a tag's previous revision.
    pub fn image_id(&self, selector: &str) -> anyhow::Result<Option<String>> {
        Ok(self.local_image(selector)?.map(|image| image.id))
    }

    fn image_configuration(&self, image: &Image) -> anyhow::Result<Value> {
        Ok(serde_json::from_reader(File::open(
            self.image_config_path(image)?,
        )?)?)
    }

    pub(super) fn image_labels(&self, image: &Image) -> anyhow::Result<BTreeMap<String, String>> {
        let config = self.image_configuration(image)?;
        match config.pointer("/config/Labels") {
            None | Some(Value::Null) => Ok(BTreeMap::new()),
            Some(value) => Ok(serde_json::from_value(value.clone())?),
        }
    }

    /// Read Docker-shaped image metadata by local tag, digest or unambiguous ID.
    /// Never pulls. Config contains original OCI defaults (including labels);
    /// private pool paths are not exposed. Remote bindings include a `Pvisor`
    /// extension with publication source, handle, manifest digest and platform.
    /// Output can contain secrets
    /// embedded in image environment or labels.
    pub fn inspect_image(&self, selector: &str) -> anyhow::Result<Value> {
        self.find_image_metadata(selector)?.context("No such image")
    }

    /// Same local lookup and disclosure rules as `inspect_image`, but only
    /// an absent image returns `None`. Invalid and ambiguous selectors fail.
    pub fn find_image_metadata(&self, selector: &str) -> anyhow::Result<Option<Value>> {
        let Some(image) = self.local_image(selector)? else {
            return Ok(None);
        };
        let tags: Vec<_> = self
            .images()?
            .into_iter()
            .filter(|i| i.id == image.id && i.reference != i.id)
            .map(|i| i.reference)
            .collect();
        let mut metadata = image.inspect()?;
        metadata["RepoTags"] = json!(tags);
        Ok(Some(metadata))
    }

    /// Read container identity, effective configuration, mounts, ports and current
    /// health in Docker-shaped JSON. This is an observation, not an atomic
    /// snapshot of guest processes. Pid/cgroup quotas are intentionally omitted:
    /// a guest workload is not a host container process. No VM/control/pool
    /// authority is disclosed. Environment and health output can contain secrets.
    pub fn inspect_container(&self, selector: &str) -> anyhow::Result<Value> {
        self.container_metadata(&self.resolve_container(selector)?)
    }

    /// Project a selected catalog entry without reinterpreting its name.
    /// Image configuration may contain secrets; staged metadata excludes host environment.
    pub fn container_metadata(&self, container: &Container) -> anyhow::Result<Value> {
        let instance = match container {
            Container::Image(instance) => instance,
            Container::Staged(staged) => return Ok(staged.observe()?.inspect()),
        };
        let health = self.instance_health(instance)?;
        let requested =
            lifecycle::stop_requested(&self.directory(&instance.id), &instance.generation)?;
        let stopping = requested
            && matches!(
                instance.state.as_str(),
                "running" | "restarting" | "starting"
            );
        // Receipts can contain private host paths and guest stderr. Only expose
        // the failure category for the selected generation.
        let error = if instance.state == "exited"
            && self
                .completion(instance)?
                .is_some_and(|c| c.error.is_some())
        {
            if staging::failed_before_launch(self, instance)? {
                "Container admission failed before VM launch"
            } else {
                "Container runtime failure"
            }
        } else {
            ""
        };
        let mut state = json!({
            "Status": if stopping { "stopping" } else { &instance.state },
            "Error": error,
            "StoppedByUser": requested,
            "Running": matches!(instance.state.as_str(),"running"|"restarting"),
            "Restarting": instance.state == "restarting",
            "ExitCode": instance.exit_code.unwrap_or(0),
            "StartedAt": if instance.started_ms == 0 { String::new() } else { timestamp(instance.started_ms) }
        });
        if let Some(health) = health {
            state["Health"] = json!({
                "Status": health.state, "FailingStreak": health.failing_streak,
                "Log": [{"ExitCode": health.exit_code, "Output": health.output}]
            });
        }
        let mounts: Vec<_> = instance.config.mounts.iter().map(|mount| json!({
            "Type": if mount.volume.is_some() { "volume" } else { "bind" },
            "Name": mount.volume.as_deref().unwrap_or("").trim_start_matches("anonymous:"),
            // Do not expose private managed-volume backing to Docker clients.
            "Source": if mount.volume.is_some() { Value::Null } else { json!(mount.source) },
            "Destination": mount.target, "RW": !mount.read_only,
            "Mode": if mount.staged { "stage" } else if mount.read_only { "ro" } else { "rw" }
        })).collect();
        let ports = port_map(instance.published_ports());
        let mut networks = serde_json::Map::new();
        if let Some(name) = &instance.config.network_name {
            let endpoint = instance
                .config
                .peers
                .as_ref()
                .filter(|_| instance.has_active_endpoint());
            networks.insert(name.clone(), json!({
                "NetworkID": instance.network_id.as_deref().unwrap_or_default(),
                "IPAMConfig": instance.config.ipv4_address.map(|ip| json!({"IPv4Address": ip})),
                "IPAddress": endpoint.map(|p| p.address.to_string()).unwrap_or_default(),
                "Gateway": endpoint.map(|p| p.gateway.to_string()).unwrap_or_default(),
                "IPPrefixLen": if endpoint.is_some() {24} else {0},
                "Aliases": instance.config.peers.as_ref().map(|p| p.aliases.clone()).unwrap_or_default()
            }));
        }
        let (policy, retries) = match instance.config.restart {
            RestartPolicy::OnFailure { max_retries } => ("on-failure".to_owned(), max_retries),
            policy => (String::from(policy), 0),
        };
        let entrypoint = match &instance.config.entrypoint {
            None => instance.image.entrypoint.clone(),
            Some(value) if value.is_empty() => vec![],
            Some(value) => vec![value.clone()],
        };
        let command = if !instance.config.command.is_empty() {
            instance.config.command.clone()
        } else if instance.config.entrypoint.is_none() {
            instance.image.cmd.clone()
        } else {
            vec![]
        };
        let health_config = instance.config.healthcheck.as_ref().map(|check| json!({
            "Test":std::iter::once("CMD".to_owned()).chain(check.command.clone()).collect::<Vec<_>>(),
            "Interval":check.interval_ms * 1_000_000,"Timeout":check.timeout_ms * 1_000_000,
            "Retries":check.retries,"StartPeriod":check.start_period_ms * 1_000_000,
            "StartInterval":check.start_interval_ms * 1_000_000,
        }));
        Ok(json!({
            "Id": instance.id, "Name": format!("/{}", instance.name),
            "Created": timestamp(instance.created_ms), "Image": instance.image.id,
            "Path": instance.argv.first(), "Args": instance.argv.get(1..).unwrap_or_default(),
            "State": state, "RestartCount": instance.restart_count,
            "Config": {
                "Image": instance.config.image, "Labels": instance.config.labels,
                "Env": instance.env.iter().map(|(k,v)| format!("{k}={v}")).collect::<Vec<_>>(),
                "WorkingDir": instance.cwd, "User": instance.user,
                "Entrypoint": entrypoint, "Cmd": command,
                "StopSignal": instance.config.stop_signal.unwrap_or(instance.image.stop_signal).to_string(),
                "StopTimeout": instance.config.stop_timeout_ms.div_ceil(1000),
                "Tty": instance.config.tty.is_some(), "OpenStdin": instance.config.interactive
                ,"Healthcheck":health_config
            },
            "HostConfig": {
                "PortBindings": port_map(instance.port_bindings()),
                "CapAdd": instance.config.linux.cap_add,
                "PidMode": if instance.config.linux.private_pid { "private" } else { "" },
                "Sysctls": instance.config.linux.ipv4_src_valid_mark.map(|mark| json!({
                    "net.ipv4.conf.all.src_valid_mark": if mark { "1" } else { "0" }
                })),
                "Memory": u64::from(instance.config.memory_mib) * 1024 * 1024,
                "AutoRemove": instance.config.auto_remove,
                "RestartPolicy": {"Name": policy, "MaximumRetryCount": retries}
            },
            "Mounts": mounts, "NetworkSettings": {"Ports": ports, "Networks": networks},
            "Pvisor": {"Kind":"container","SessionId":instance.id,"ExecutionId":instance.generation,
                "Changes": staging::Changes::image(self, instance),
                "Executor":"vm", "Isolation":"virtual_machine",
                "OwnerEpoch":instance.owner_epoch,"Generation": instance.generation, "Vcpus": instance.config.cpus}
        }))
    }
}

impl Image {
    pub(super) fn verified_config(&self) -> anyhow::Result<Value> {
        let path = super::images::image_config_path(self)?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open OCI config {path:?}"))?;
        ensure!(
            file.metadata()?.is_file(),
            "invalid OCI config file {path:?}"
        );
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        crate::image::oci::verify_digest(&self.id, &bytes)?;
        let config: Value = serde_json::from_slice(&bytes).context("invalid OCI config JSON")?;
        ensure!(config.is_object(), "OCI config must be a JSON object");
        Ok(config)
    }

    /// Read this pinned image's original OCI metadata from its local config.
    /// Does not resolve names, access a network, create directories or open image
    /// data. Remote bindings expose `Pvisor` source/handle/digest/platform; private
    /// pool paths are omitted. Image environment and labels may contain secrets.
    /// Older publications without an OCI config return an error.
    pub fn inspect(&self) -> anyhow::Result<Value> {
        let original = self.verified_config()?;
        let (os, arch) = self
            .platform
            .split_once('/')
            .context("invalid image platform")?;
        let (tags, digests) = if self.reference == self.id {
            (json!([]), json!([]))
        } else {
            let canonical = image_reference_key(&self.reference)?;
            let repository = canonical
                .split_once('@')
                .context("invalid canonical image reference")?
                .0;
            (
                json!([self.reference]),
                json!([format!("{repository}@{}", self.digest)]),
            )
        };
        let mut metadata = json!({
            "Id": self.id, "RepoTags": tags, "RepoDigests": digests,
            "Created": original.get("created").cloned().unwrap_or(json!(timestamp(self.created_ms))),
            "Architecture": arch, "Os": os, "Config": original["config"], "RootFS": original["rootfs"]
        });
        if let Some(source) = &self.cache.repository {
            metadata["Pvisor"] = json!({
                "Source": source, "ImageHandle": self.cache.handle,
                "Digest": self.digest, "Platform": self.platform,
            });
        }
        Ok(metadata)
    }
}
