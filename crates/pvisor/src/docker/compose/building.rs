//! Compose local build requests, translated into the existing isolated builder.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PullPolicy {
    Always,
    Never,
    #[serde(alias = "if_not_present")]
    Missing,
    Build,
}

impl PullPolicy {
    pub(super) fn should_pull(self, image: &str, present: bool) -> bool {
        match self {
            Self::Always => true,
            Self::Missing => !present || normalize_reference(image).ends_with(":latest"),
            Self::Never | Self::Build => false,
        }
    }
}

struct Request<'a> {
    service: String,
    options: build::BuildOptions,
    inline: Option<&'a str>,
    labels: &'a BTreeMap<String, String>,
    secrets: BTreeMap<String, PathBuf>,
}

impl Request<'_> {
    fn build(&self, store: &Store) -> anyhow::Result<Image> {
        if !self.options.quiet {
            eprintln!(
                "Building service {} ({})",
                self.service,
                self.options.file.display()
            );
        }
        build::build_with_source(
            store,
            &self.options,
            build::ImageFormat::Oci,
            None,
            self.inline,
            self.labels,
            &self.secrets,
        )
        .with_context(|| format!("service {}: build failed", self.service))
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dockerfile_inline: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) secrets: Vec<Grant>,
    #[serde(
        default,
        deserialize_with = "labels",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    labels: BTreeMap<String, String>,
    #[serde(
        default,
        deserialize_with = "values::boolean",
        skip_serializing_if = "std::ops::Not::not"
    )]
    no_cache: bool,
    #[serde(
        default,
        deserialize_with = "values::boolean",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pull: bool,
    #[serde(default, deserialize_with = "pairs")]
    args: Environment,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    network: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Grant {
    Name(String),
    File(FileGrant),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileGrant {
    source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
}

impl Grant {
    pub(super) fn source(&self) -> &str {
        match self {
            Self::Name(name) => name,
            Self::File(file) => &file.source,
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Name(name) => name,
            Self::File(file) => file.target.as_deref().unwrap_or(&file.source),
        }
    }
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
    pub(super) fn context(&self) -> &Path {
        &self.context
    }

    pub(super) fn resolve(
        &mut self,
        base: &Path,
        variables: &BTreeMap<String, String>,
        secrets: &BTreeMap<String, secrets::Definition>,
    ) -> anyhow::Result<()> {
        let context = self.context.to_string_lossy();
        ensure!(
            !context.is_empty() && !context.contains("://") && !context.starts_with("git@"),
            "build.context must be a local directory"
        );
        self.context = base.join(&self.context);
        ensure!(
            self.dockerfile.is_none() || self.dockerfile_inline.is_none(),
            "build.dockerfile and build.dockerfile_inline are mutually exclusive"
        );
        for tag in &self.tags {
            build::validate_tag(tag).context("build.tags")?;
        }
        let mut ids = BTreeSet::new();
        for grant in &self.secrets {
            ensure!(
                secrets.contains_key(grant.source()),
                "undefined build secret: {}",
                grant.source()
            );
            ensure!(
                valid_name(grant.id()) && ids.insert(grant.id()),
                "invalid or duplicate build secret id: {}",
                grant.id()
            );
        }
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
    /// Override the service pull policy for this invocation. Accepts `always`,
    /// `missing` and `never`; base image pulls during builds are independent.
    pub fn override_pull_policy(&mut self, policy: &str) -> anyhow::Result<()> {
        let policy = match policy {
            "always" => PullPolicy::Always,
            "missing" => PullPolicy::Missing,
            "never" => PullPolicy::Never,
            _ => bail!("expected pull policy always, missing or never"),
        };
        for service in self.document.services.values_mut() {
            service.pull_policy = Some(policy);
        }
        Ok(())
    }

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
            .map(|request| request.build(store))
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
            .map(|request| {
                build::check_with_source(&request.options, None, request.inline, &request.secrets)
                    .with_context(|| format!("service {}: build check failed", request.service))?;
                Ok(request.service)
            })
            .collect()
    }

    fn build_requests(
        &self,
        services: &[String],
        settings: &BuildSettings,
        overrides: &BTreeMap<String, String>,
    ) -> anyhow::Result<Vec<Request<'_>>> {
        ensure!(
            self.service_env_files_resolved,
            "Compose build requires resolved service env files"
        );
        Ok(self
            .order(services, false)?
            .into_iter()
            .filter_map(|service| self.build_request(&service, settings, overrides))
            .collect())
    }

    fn build_request(
        &self,
        service: &str,
        settings: &BuildSettings,
        overrides: &BTreeMap<String, String>,
    ) -> Option<Request<'_>> {
        let definition = &self.document.services[service];
        let options = definition.build.as_ref()?;
        let file = match (&options.dockerfile, &options.dockerfile_inline) {
            (Some(path), _) => path.clone(),
            (_, Some(_)) => "build.dockerfile_inline".into(),
            _ => build::default_file(&options.context),
        };
        let mut tags = vec![self.image_name(service)];
        tags.extend_from_slice(&options.tags);
        let request = build::BuildOptions {
            context: options.context.clone(),
            file,
            tags,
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
            pull: options.pull || settings.pull,
            no_cache: options.no_cache || settings.no_cache,
            cpus: 2,
            memory_mib: 512,
            network: options.network.as_deref() != Some("none"),
            timeout: settings.run_timeout.unwrap_or(Duration::from_secs(300)),
            quiet: self.quiet_build,
            output: None,
        };
        Some(Request {
            service: service.to_owned(),
            options: request,
            inline: options.dockerfile_inline.as_deref(),
            labels: &options.labels,
            secrets: options
                .secrets
                .iter()
                .map(|grant| {
                    (
                        grant.id().to_owned(),
                        self.document.secrets[grant.source()].file.clone(),
                    )
                })
                .collect(),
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
        let pull = definition.pull_policy;
        let explicit_pull = definition.image.is_some()
            && pull.is_some_and(|p| p.should_pull(&name, local.is_some()));
        if (matches!(policy, BuildPolicy::Always)
            || matches!(policy, BuildPolicy::Missing)
                && (pull == Some(PullPolicy::Build) || local.is_none() && !explicit_pull))
            && let Some(request) =
                self.build_request(service, &BuildSettings::default(), &BTreeMap::new())
        {
            return request.build(store);
        }
        if let Some(image) = local
            && !explicit_pull
        {
            return Ok(image);
        }
        ensure!(
            !matches!(pull, Some(PullPolicy::Never | PullPolicy::Build)),
            "service {service}: image {name} is missing locally and pull_policy prevents pulling it"
        );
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

#[cfg(test)]
mod policy_tests {
    use super::PullPolicy::{self, *};

    #[rstest::rstest]
    #[case::forced(Always, "demo:1", true, true)]
    #[case::offline(Never, "demo:1", false, false)]
    #[case::build(Build, "demo:latest", false, false)]
    #[case::missing(Missing, "demo:1", false, true)]
    #[case::implicit_latest(Missing, "registry.example:5000/demo", true, true)]
    #[case::latest(Missing, "demo:latest", true, true)]
    #[case::versioned(Missing, "demo:1", true, false)]
    fn service_pull_decision(
        #[case] policy: PullPolicy,
        #[case] image: &str,
        #[case] present: bool,
        #[case] pull: bool,
    ) {
        assert_eq!(policy.should_pull(image, present), pull);
    }
}
