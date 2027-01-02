//! Compose local build requests, translated into the existing isolated builder.
use super::*;

fn build_service(
    store: &Store,
    service: &str,
    options: &build::BuildOptions,
) -> anyhow::Result<Image> {
    eprintln!("Building service {service} ({})", options.file.display());
    build::build(store, options).with_context(|| format!("service {service}: build failed"))
}

/// Controls explicit `compose build`; defaults reuse RUN cache and local bases.
#[derive(Clone, Debug, Default)]
pub struct BuildSettings {
    /// Bypass RUN checkpoint reads; successful steps still refresh the cache.
    pub no_cache: bool,
    /// Refresh registry base images before building.
    pub pull: bool,
    /// Positive time budget per RUN VM, including startup. `None` uses 300 seconds.
    pub run_timeout: Option<Duration>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    #[serde(default = "default_context")]
    context: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dockerfile: Option<PathBuf>,
    #[serde(default, deserialize_with = "pairs")]
    args: Environment,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    network: Option<String>,
}

fn default_context() -> PathBuf {
    PathBuf::from(".")
}

// Dispatch the two spellings by shape so a typo in a mapping retains its field name.
pub(super) fn definition<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Definition>, D::Error> {
    use serde::de::Error;
    match Option::<serde_yaml::Value>::deserialize(d)? {
        None => Ok(None),
        Some(serde_yaml::Value::String(path)) => Ok(Some(Definition {
            context: path.into(),
            ..Definition::default()
        })),
        Some(value) => serde_yaml::from_value(value)
            .map(Some)
            .map_err(|error| D::Error::custom(format!("invalid build: {error}"))),
    }
}

impl Definition {
    pub(super) fn resolve(
        &mut self,
        base: &Path,
        variables: &BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let context = self.context.to_string_lossy();
        ensure!(
            !context.is_empty() && !context.contains("://") && !context.starts_with("git@"),
            "build.context must be a local directory"
        );
        self.context = base.join(&self.context);
        if let Some(file) = &mut self.dockerfile {
            ensure!(
                !file.as_os_str().is_empty(),
                "build.dockerfile cannot be empty"
            );
            *file = self.context.join(&*file);
        }
        ensure!(
            self.network
                .as_deref()
                .is_none_or(|network| ["default", "none"].contains(&network)),
            "unsupported build network; use default or none"
        );
        for (key, value) in std::mem::take(&mut self.args) {
            build::validate_arg_name(&key)?;
            if let Some(value) = value.or_else(|| variables.get(&key).cloned()) {
                ensure!(!value.contains('\0'), "build argument contains NUL");
                self.args.insert(key, Some(value));
            }
        }
        Ok(())
    }
}

impl Project {
    pub(super) fn image_name(&self, service: &str) -> String {
        self.document.services[service]
            .image
            .clone()
            .unwrap_or_else(|| format!("{}-{service}:latest", self.name))
    }

    /// Effective image references for the selected services and dependencies
    /// in dependency order. An empty list selects all services. Includes
    /// generated tags without reading the store or requiring a local context.
    pub fn image_names(&self, services: &[String]) -> anyhow::Result<Vec<String>> {
        Ok(self
            .order(services, true)?
            .iter()
            .map(|name| self.image_name(name))
            .collect())
    }

    /// Build selected local service images in dependency order, without creating
    /// service containers. Dependencies are only selected when explicitly named.
    /// Image-only services are skipped. Earlier published builds survive failure.
    /// Context paths are local; Dockerfiles are relative to their context.
    /// Build args are not secret storage and can enter the local build cache.
    pub fn build(
        &self,
        store: &Store,
        services: &[String],
        settings: &BuildSettings,
    ) -> anyhow::Result<Vec<Image>> {
        self.build_with_args(store, services, settings, &BTreeMap::new())
    }

    /// Like [`Self::build`], with invocation-only overrides for each selected
    /// build. Values replace `build.args`, including explicit empty strings.
    /// They do not change interpolation, exported config or later `up` calls.
    pub fn build_with_args(
        &self,
        store: &Store,
        services: &[String],
        settings: &BuildSettings,
        overrides: &BTreeMap<String, String>,
    ) -> anyhow::Result<Vec<Image>> {
        let requests = self.build_requests(services, settings, overrides)?;
        let _lease = self.lease(store)?;
        requests
            .into_iter()
            .map(|(service, options)| build_service(store, &service, &options))
            .collect()
    }

    /// Check the local build inputs of the named services (all if empty).
    /// Skips image-only services. Returns checked service names in build order.
    /// Has the same read-only scope and limits as [`build::check`].
    pub fn check_build(
        &self,
        services: &[String],
        overrides: &BTreeMap<String, String>,
    ) -> anyhow::Result<Vec<String>> {
        self.build_requests(services, &BuildSettings::default(), overrides)?
            .into_iter()
            .map(|(service, options)| {
                build::check(&options, None)
                    .with_context(|| format!("service {service}: build check failed"))?;
                Ok(service)
            })
            .collect()
    }

    fn build_requests(
        &self,
        services: &[String],
        settings: &BuildSettings,
        overrides: &BTreeMap<String, String>,
    ) -> anyhow::Result<Vec<(String, build::BuildOptions)>> {
        ensure!(
            self.service_env_files_resolved,
            "Compose build requires resolved service env files"
        );
        let mut requests = vec![];
        for service in self.order(services, false)? {
            if let Some(options) = self.build_options(&service, settings, overrides) {
                requests.push((service, options));
            }
        }
        Ok(requests)
    }

    fn build_options(
        &self,
        service: &str,
        settings: &BuildSettings,
        overrides: &BTreeMap<String, String>,
    ) -> Option<build::BuildOptions> {
        let definition = &self.document.services[service];
        let options = definition.build.as_ref()?;
        Some(build::BuildOptions {
            context: options.context.clone(),
            file: options
                .dockerfile
                .clone()
                .unwrap_or_else(|| build::default_file(&options.context)),
            tags: vec![self.image_name(service)],
            build_args: options
                .args
                .iter()
                .filter_map(|(key, value)| value.clone().map(|value| (key.clone(), value)))
                .chain(
                    overrides
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone())),
                )
                .collect(),
            target: options.target.clone(),
            platform: definition.platform.clone(),
            pull: settings.pull,
            no_cache: settings.no_cache,
            cpus: 2,
            memory_mib: 512,
            network: options.network.as_deref() != Some("none"),
            timeout: settings.run_timeout.unwrap_or(Duration::from_secs(300)),
            quiet: false,
            output: None,
        })
    }

    pub(super) fn prepare_image(
        &self,
        store: &Store,
        service: &str,
        policy: BuildPolicy,
        progress: &mut dyn FnMut(PullProgress),
    ) -> anyhow::Result<Image> {
        let definition = &self.document.services[service];
        let name = self.image_name(service);
        let local = store.local_image(&name)?;
        if (matches!(policy, BuildPolicy::Always)
            || local.is_none() && matches!(policy, BuildPolicy::Missing))
            && let Some(options) =
                self.build_options(service, &BuildSettings::default(), &BTreeMap::new())
        {
            return build_service(store, service, &options);
        }
        if let Some(image) = local {
            return Ok(image);
        }
        ensure!(
            definition.image.is_some(),
            "service {service} has no local image; run compose build or use up --build"
        );
        // A user-provided image can still be pulled with --no-build.
        match &definition.platform {
            Some(platform) => store.pull_for_platform_with_progress(&name, platform, progress),
            None => store.pull_with_progress(&name, progress),
        }
    }
}
