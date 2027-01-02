//! A deliberately bounded Compose profile, without a Docker daemon.
use super::*;
use std::collections::BTreeSet;

mod building;
mod environment;
mod merge;
pub(super) mod networks;
mod operations;
mod readiness;
mod watch;
pub(super) use readiness::milliseconds;
mod reconcile;
pub(super) mod secrets;
mod values;
use super::volumes::MountSource as Source;
use environment::Files;
use pvisor_core::guest_kernel::VmShape;
use values::{Parsed, Volume};
#[cfg(test)]
mod tests_p0;
pub(super) mod volumes;

pub use building::BuildSettings;

/// Serialization of a resolved, reloadable pVisor Compose project.
#[derive(Clone, Copy)]
pub enum ConfigFormat {
    /// Compose YAML.
    Yaml,
    /// JSON with the same fields and interpolation escaping as YAML.
    Json,
}

/// Whether to resolve service environment files or use persisted containers.
#[derive(Clone, Copy)]
pub enum LoadMode {
    /// Resolve configuration and local build inputs, including validated
    /// declarations that this VM runtime cannot execute. See [`Project::check_runtime`].
    Plan,
    /// Load all inputs for validation, building or new service admission.
    Admission,
    /// Use persisted service environments for existing containers only.
    Existing,
}

/// When `up` builds a service's local image.
#[derive(Clone, Copy, Debug, Default)]
pub enum BuildPolicy {
    /// Honor service pull policy; by default build missing local images.
    #[default]
    Missing,
    /// Build every selected service with a build section before convergence.
    Always,
    /// Never build; missing build-only images fail without pulling generated tags.
    Never,
}

/// How `up` reconciles existing service containers.
#[derive(Clone, Copy, Debug, Default)]
pub enum RecreatePolicy {
    /// Replace containers whose resolved configuration or local image changed.
    #[default]
    Changed,
    /// Replace all selected existing containers.
    Always,
    /// Keep existing containers even when their configuration or image changed.
    Never,
}

/// Controls detached convergence. Builds and validation precede replacement.
#[derive(Clone, Debug)]
pub struct UpOptions {
    /// Local image build policy; defaults to building missing images.
    pub build: BuildPolicy,
    /// Container replacement policy; defaults to replacing changed services.
    pub recreate: RecreatePolicy,
    /// Include dependencies in the selected services; defaults to true.
    pub dependencies: bool,
    /// Override replacement stop grace; None uses each old member's recorded
    /// stop_grace_period (10 s when omitted).
    pub timeout: Option<Duration>,
    /// Wait for all selected services to be running/healthy after startup.
    pub wait: bool,
    /// Shared bound for dependency/readiness waits; defaults to 60 seconds.
    /// Existing VM startup/transport operations retain their own bounded waits.
    pub wait_timeout: Duration,
}

impl Default for UpOptions {
    fn default() -> Self {
        Self {
            build: BuildPolicy::Missing,
            recreate: RecreatePolicy::Changed,
            dependencies: true,
            timeout: None,
            wait: false,
            wait_timeout: Duration::from_secs(60),
        }
    }
}

/// Durable ownership published atomically with a container record.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Membership {
    /// Validated Compose project name, scoped to this Docker store.
    pub project: String,
    /// Service key; this profile creates exactly one container per service.
    pub service: String,
    /// Hash of the resolved service configuration, excluding image tag contents.
    pub config_hash: String,
    /// Previous container ID while a validated replacement is pending.
    /// Pending containers are never started; retry/down may discard them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "version", skip_serializing)]
    _version: Option<String>,
    services: BTreeMap<String, Service>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    networks: BTreeMap<String, Option<networks::Bridge>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    volumes: BTreeMap<String, Option<volumes::Definition>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    secrets: BTreeMap<String, secrets::Definition>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Service {
    image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pull_policy: Option<building::PullPolicy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    profiles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    develop: Option<watch::Develop>,
    #[serde(
        deserialize_with = "building::definition",
        skip_serializing_if = "Option::is_none"
    )]
    build: Option<building::Definition>,
    #[serde(deserialize_with = "arguments")]
    command: Option<Vec<String>>,
    #[serde(deserialize_with = "arguments")]
    entrypoint: Option<Vec<String>>,
    #[serde(deserialize_with = "pairs")]
    environment: Environment,
    #[serde(rename = "x-pvisor-resolved-environment", skip_serializing)]
    resolved_environment: bool,
    #[serde(rename = "x-pvisor-unset-environment", skip_serializing)]
    unset_environment: BTreeSet<String>,
    #[serde(skip_serializing)]
    env_file: Option<Files>,
    #[serde(
        deserialize_with = "secrets::grants",
        skip_serializing_if = "Vec::is_empty"
    )]
    secrets: Vec<String>,
    volumes: Vec<Volume>,
    #[serde(deserialize_with = "values::ports")]
    ports: Vec<Parsed<Port>>,
    #[serde(
        default,
        deserialize_with = "networks::endpoints",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    networks: BTreeMap<String, Option<networks::Endpoint>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    network_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cap_add: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<String>,
    #[serde(deserialize_with = "pairs", skip_serializing_if = "BTreeMap::is_empty")]
    sysctls: Environment,
    #[serde(skip_serializing)]
    deploy: Option<values::Deploy>,
    #[serde(
        deserialize_with = "values::expose",
        skip_serializing_if = "Vec::is_empty"
    )]
    expose: Vec<String>,
    depends_on: readiness::Dependencies,
    #[serde(skip_serializing_if = "Option::is_none")]
    healthcheck: Option<readiness::Definition>,
    working_dir: Option<PathBuf>,
    user: Option<String>,
    container_name: Option<String>,
    #[serde(skip)]
    generated_container_name: bool,
    platform: Option<String>,
    #[serde(deserialize_with = "values::cpus")]
    cpus: Option<u8>,
    #[serde(deserialize_with = "values::memory")]
    mem_limit: Option<Parsed<u32>>,
    #[serde(deserialize_with = "values::boolean")]
    stdin_open: bool,
    #[serde(deserialize_with = "values::boolean")]
    tty: bool,
    restart: RestartPolicy,
    #[serde(
        deserialize_with = "values::signal",
        skip_serializing_if = "Option::is_none"
    )]
    stop_signal: Option<Parsed<i32>>,
    #[serde(deserialize_with = "values::grace")]
    stop_grace_period: Option<Parsed<u64>>,
    #[serde(deserialize_with = "labels")]
    labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum Words {
    List(Vec<String>),
    String(String),
}

// An untagged enum loses both the service path and the offending array index.
// Never echo the token: interpolation may have supplied sensitive values.
fn check_command_types(value: &serde_yaml::Value) -> anyhow::Result<()> {
    let Some(services) = value
        .get("services")
        .and_then(serde_yaml::Value::as_mapping)
    else {
        return Ok(());
    };
    for (name, service) in services {
        let Some(name) = name.as_str() else { continue };
        for (field, words) in [
            ("command", service.get("command")),
            ("entrypoint", service.get("entrypoint")),
            (
                "healthcheck.test",
                service.get("healthcheck").and_then(|h| h.get("test")),
            ),
        ] {
            let Some(words) = words.filter(|v| !v.is_null() && !v.is_string()) else {
                continue;
            };
            let list = words.as_sequence().with_context(|| {
                format!("services.{name}.{field} must be a string or a list of strings")
            })?;
            if let Some(i) = list.iter().position(|word| !word.is_string()) {
                bail!(
                    "services.{name}.{field}[{i}] must be a string; quote numbers and booleans in YAML"
                );
            }
        }
    }
    Ok(())
}

fn arguments<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    use serde::de::Error;
    let words = match Option::<Words>::deserialize(d)? {
        None => return Ok(None),
        Some(Words::List(words)) => words,
        Some(Words::String(text)) => {
            shlex::split(&text).ok_or_else(|| D::Error::custom("unbalanced command quotes"))?
        }
    };
    if words.iter().any(|word| word.contains('\0')) {
        return Err(D::Error::custom("command contains NUL"));
    }
    Ok(Some(words))
}

impl Service {
    fn argv(&self, image: &Image) -> anyhow::Result<Vec<String>> {
        let mut argv = self
            .entrypoint
            .as_ref()
            .unwrap_or(&image.entrypoint)
            .clone();
        match &self.command {
            Some(command) => argv.extend_from_slice(command),
            // Compose discards the image CMD for every non-null entrypoint,
            // including an explicitly empty entrypoint.
            None if self.entrypoint.is_none() => argv.extend_from_slice(&image.cmd),
            None => {}
        }
        ensure!(
            !argv.is_empty() && !argv[0].is_empty(),
            "No command specified"
        );
        Ok(argv)
    }
}

type Environment = BTreeMap<String, Option<String>>;

fn labels<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<String, String>, D::Error> {
    pairs(d)?
        .into_iter()
        .map(|(key, value)| {
            let value = value.unwrap_or_default();
            if key.is_empty() || key.contains('\0') || value.contains('\0') {
                return Err(serde::de::Error::custom("invalid label key/value"));
            }
            Ok((key, value))
        })
        .collect()
}

fn pairs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Environment, D::Error> {
    use serde::de::Error;
    use serde_yaml::Value;
    let mut result = Environment::new();
    match Value::deserialize(d)? {
        Value::Mapping(map) => {
            for (key, value) in map {
                let Value::String(key) = key else {
                    return Err(D::Error::custom("expected a string key"));
                };
                let value = match value {
                    Value::Null => None,
                    Value::String(text) => Some(text),
                    Value::Bool(flag) => Some(flag.to_string()),
                    Value::Number(number) if number.as_f64().is_some_and(f64::is_finite) => {
                        Some(number.to_string())
                    }
                    _ => {
                        return Err(D::Error::custom(format!(
                            "{key}: expected a string, number, boolean or null"
                        )));
                    }
                };
                result.insert(key, value);
            }
        }
        Value::Sequence(list) => {
            for entry in list {
                let Value::String(entry) = entry else {
                    return Err(D::Error::custom(
                        "expected a list of NAME or NAME=VALUE strings",
                    ));
                };
                match entry.split_once('=') {
                    Some((key, value)) => result.insert(key.to_owned(), Some(value.to_owned())),
                    None => result.insert(entry, None),
                };
            }
        }
        _ => {
            return Err(D::Error::custom(
                "expected a mapping or a list of NAME[=VALUE] strings",
            ));
        }
    }
    Ok(result)
}

/// An opaque, validated image-based Compose project.
///
/// Loading is read-only and never opens a Docker store. Unknown fields fail
/// closed, except `x-*` extension fields and the obsolete `version` key.
/// Operations are serialized per project; individual container/catalog locks
/// retain their existing contracts. Multi-service changes are not transactions:
/// failures retain already-created resources for inspection, retry or `down`.
pub struct Project {
    name: String,
    directory: PathBuf,
    profiles: BTreeSet<String>,
    inactive: BTreeSet<String>,
    quiet_build: bool,
    document: Document,
    publish_udp: bool,
    allowed_caps: BTreeSet<GuestCapability>,
    service_env_files_resolved: bool,
}

impl Project {
    /// Load one YAML/JSON file. Explicit paths override `COMPOSE_FILE`, then
    /// discovery searches the current directory and its ancestors for
    /// compose.yaml, compose.yml, docker-compose.yaml, then docker-compose.yml.
    /// Use [`Self::load_files`] for explicit overrides. Ambiguous discovery fails.
    /// Relative binds, file secrets and service env_file paths use the first
    /// file's directory. File secret contents are never read by the loader.
    ///
    /// Project naming precedence is explicit name, COMPOSE_PROJECT_NAME,
    /// top-level name, then normalized directory basename. Shell variables
    /// override the project's `.env`. Interpolation supports `$VAR`, `${VAR}`,
    /// `:-`, `-`, `:?`, `?`, and `$$`; other expressions are rejected.
    /// YAML mapping merges resolve before interpolation; explicit keys win and
    /// earlier mappings in merge sequences take precedence. Custom tags fail.
    /// Null command/entrypoint inherit; empty values clear the image defaults.
    /// Image-dependent executable validation occurs during admission, not load.
    /// No shell or host command is executed. Config output can contain secrets.
    pub fn load(file: Option<&Path>, name: Option<&str>) -> anyhow::Result<Self> {
        Self::load_with_env_files(file, name, &[], LoadMode::Admission)
    }

    /// Load a definition for operations on existing containers.
    /// Project identification and interpolation follow [Self::load].
    /// Existing containers use their persisted environment, so this path
    /// does not read service `env_file` files.
    pub fn load_for_existing(file: Option<&Path>, name: Option<&str>) -> anyhow::Result<Self> {
        Self::load_with_env_files(file, name, &[], LoadMode::Existing)
    }

    /// Load as in [`Self::load`] or [`Self::load_for_existing`] with explicit
    /// project variable files. Nonempty paths replace the optional project
    /// `.env`; paths are relative to the caller, and every file is required.
    /// Later entries win, then the shell. Without explicit files,
    /// `COMPOSE_ENV_FILES` overrides automatic `.env` loading, which can be
    /// disabled with `COMPOSE_DISABLE_ENV_FILE`. No process environment is changed.
    pub fn load_with_env_files(
        file: Option<&Path>,
        name: Option<&str>,
        env_files: &[PathBuf],
        mode: LoadMode,
    ) -> anyhow::Result<Self> {
        let file = file.map(Path::to_owned);
        Self::load_files(file.as_slice(), name, env_files, &[], &[], mode)
    }

    /// Load ordered files with paths resolved from the first file. An empty
    /// list uses discovery. Explicit profiles replace `COMPOSE_PROFILES`; `*`
    /// activates all. Named targets activate their profiles for this load only.
    /// No storage or VM access; invalid active dependencies fail before admission.
    pub fn load_files(
        files: &[PathBuf],
        name: Option<&str>,
        env_files: &[PathBuf],
        profiles: &[String],
        targets: &[String],
        mode: LoadMode,
    ) -> anyhow::Result<Self> {
        let for_admission = !matches!(mode, LoadMode::Existing);
        let (file, mut variables) =
            environment::project(files.first().map(PathBuf::as_path), env_files)?;
        let base = file.parent().context("Compose file has no parent")?;
        let mut documents = std::iter::once(&file)
            .chain(files.iter().skip(1))
            .map(|file| merge::read(file).with_context(|| format!("read Compose file {file:?}")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let declared = documents
            .iter()
            .rev()
            .find_map(|doc| doc.get("name"))
            .and_then(serde_yaml::Value::as_str)
            .map(|text| interpolate(text, &variables))
            .transpose()?;
        let explicit = name
            .map(str::to_owned)
            .or_else(|| variables.get("COMPOSE_PROJECT_NAME").cloned())
            .or(declared);
        let name = if let Some(name) = explicit {
            Self::validate_name(&name)?;
            name
        } else {
            let derived: String = base
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase()
                .chars()
                .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(*c))
                .collect();
            ensure!(
                project_name(&derived),
                "cannot derive a valid Compose project name from {base:?}; choose a unique name with pvisor compose -p my-project or set top-level name"
            );
            derived
        };
        variables.insert("COMPOSE_PROJECT_NAME".into(), name.clone());
        for doc in &mut documents {
            expand_value(doc, &variables)?;
            check_command_types(doc)?;
        }
        let mut documents = documents.into_iter();
        let mut value = documents.next().unwrap();
        for (path, next) in files.iter().skip(1).zip(documents) {
            merge::overlay(&mut value, next)
                .with_context(|| format!("merge Compose file {path:?}"))?;
        }
        let mut document: Document = serde_yaml::from_value(value)
            .context("unsupported or invalid Compose configuration")?;
        ensure!(
            !document.services.is_empty(),
            "Compose services must not be empty"
        );
        document.name = Some(name.clone());
        let mut enabled: BTreeSet<String> = if profiles.is_empty() {
            variables
                .get("COMPOSE_PROFILES")
                .into_iter()
                .flat_map(|s| s.split(','))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            profiles.iter().cloned().collect()
        };
        let mut declared_profiles = BTreeSet::new();
        for (key, service) in &document.services {
            for profile in &service.profiles {
                ensure!(
                    valid_profile(profile),
                    "service {key}: invalid profile {profile:?}"
                );
                declared_profiles.insert(profile.clone());
                if targets.contains(key) {
                    enabled.insert(profile.clone());
                }
            }
        }
        for profile in &enabled {
            ensure!(
                profile == "*" || valid_profile(profile),
                "invalid profile {profile:?}"
            );
        }
        let mut inactive = BTreeSet::new();
        document.services.retain(|key, service| {
            let active = service.profiles.is_empty()
                || enabled.contains("*")
                || service.profiles.iter().any(|p| enabled.contains(p));
            if !active {
                inactive.insert(key.clone());
            }
            active
        });
        document.resolve_networks(&name)?;
        for (key, definition) in &mut document.secrets {
            definition.resolve(&name, key, base)?;
        }
        let mut volume_names = BTreeSet::new();
        for (key, definition) in &mut document.volumes {
            let definition = definition.get_or_insert_with(Default::default);
            definition.resolve(&name, key)?;
            ensure!(
                volume_names.insert(definition.name.clone()),
                "duplicate volume name"
            );
        }
        let mut names = BTreeSet::new();
        for (key, service) in &mut document.services {
            ensure!(
                service_name(key),
                "service name must be a lowercase DNS label: {key}"
            );
            ensure!(
                service
                    .image
                    .as_ref()
                    .is_some_and(|image| !image.trim().is_empty())
                    || service.image.is_none() && service.build.is_some(),
                "service {key} needs an image or build"
            );
            if let Some(build) = &mut service.build {
                build
                    .resolve(base, &variables, &document.secrets)
                    .with_context(|| format!("service {key}"))?;
            }
            ensure!(
                service.pull_policy != Some(building::PullPolicy::Build) || service.build.is_some(),
                "service {key}: pull_policy: build requires a build definition"
            );
            service.generated_container_name = service.container_name.is_none();
            let container = service
                .container_name
                .get_or_insert_with(|| format!("{name}-{key}-1"));
            ensure!(
                dns_name(container),
                "container name must be a DNS label of at most 63 bytes"
            );
            if for_admission {
                check_new_container_name(container)?;
            }
            ensure!(
                names.insert(container.to_ascii_lowercase()),
                "duplicate container name"
            );
            if let Some(platform) = &service.platform
                && platform != "wasi/wasm"
            {
                canonical_platform(platform)?;
            }
            if let Some(deploy) = service.deploy.take() {
                let memory = deploy
                    .memory()
                    .with_context(|| format!("service {key}: deploy.resources.limits.memory"))?;
                ensure!(
                    service
                        .mem_limit
                        .as_ref()
                        .is_none_or(|limit| limit.value() == memory.value()),
                    "service {key}: conflicting mem_limit and deploy memory"
                );
                service.mem_limit.get_or_insert(memory);
            }
            if let Some(hostname) = &service.hostname {
                ensure!(
                    dns_name(hostname) && !hostname.contains('_'),
                    "invalid service hostname: {hostname}"
                );
            }
            if let Some(develop) = &mut service.develop {
                develop
                    .resolve(base, service.build.is_some())
                    .with_context(|| format!("service {key}: develop.watch"))?;
            }
            ensure!(
                service.network_mode.as_deref().is_none_or(|v| v == "host"),
                "unsupported network_mode"
            );
            ensure!(
                service.runtime.as_deref().is_none_or(valid_name),
                "invalid service runtime"
            );
            ensure!(
                service.cap_add.iter().all(|name| !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())),
                "invalid capability name"
            );
            ensure!(
                service
                    .sysctls
                    .iter()
                    .all(|(name, value)| name.split('.').all(variable_name)
                        && value.as_ref().is_some_and(|s| !s.contains('\0'))),
                "invalid sysctl name or value"
            );
            if let Some(healthcheck) = &service.healthcheck {
                healthcheck.validate()?;
            }
            ensure!(
                service
                    .labels
                    .keys()
                    .all(|key| !key.starts_with("com.docker.compose.")
                        && !key.starts_with("io.pvisor.compose.")),
                "com.docker.compose.* and io.pvisor.compose.* labels are reserved"
            );
            ensure!(
                service.cpus != Some(0),
                "cpus must be a positive whole vCPU count"
            );
            if let Some(cwd) = &service.working_dir {
                ensure!(cwd.is_absolute(), "working_dir must be absolute");
            }
            let mut values = BTreeMap::new();
            if let Some(files) = service.env_file.take()
                && for_admission
            {
                files
                    .resolve(base, &mut values, &variables)
                    .with_context(|| format!("service {key}: env_file"))?;
            }
            let mut environment: Environment = values
                .into_iter()
                .map(|(key, value)| (key, Some(value)))
                .collect();
            for variable in &service.unset_environment {
                ensure!(
                    environment_name(variable),
                    "invalid unset environment name: {variable}"
                );
            }
            for (key, value) in std::mem::take(&mut service.environment) {
                ensure!(environment_name(&key), "invalid environment name: {key}");
                let value =
                    if service.resolved_environment || service.unset_environment.contains(&key) {
                        value
                    } else {
                        value.or_else(|| variables.get(&key).cloned())
                    };
                environment.insert(key, value);
            }
            service.resolved_environment = false;
            service.unset_environment.clear();
            ensure!(
                environment
                    .values()
                    .flatten()
                    .all(|value| !value.contains('\0')),
                "environment contains NUL"
            );
            service.environment = environment;
            let mut targets = BTreeSet::new();
            for volume in &mut service.volumes {
                match &mut volume.source {
                    Source::Anonymous => {}
                    Source::Bind(path) => {
                        *path = base.join(&*path);
                        ensure!(path.to_str().is_some(), "non-UTF-8 bind source");
                    }
                    Source::Named(name) => ensure!(
                        document.volumes.contains_key(name),
                        "undefined volume: {name}"
                    ),
                }
                ensure!(targets.insert(&volume.target), "duplicate bind target");
            }
            secrets::validate(service, &document.secrets)
                .with_context(|| format!("service {key}"))?;
        }
        // Validate the entire active graph, not only the named service.
        let project = Self {
            name,
            directory: base.to_owned(),
            profiles: declared_profiles,
            inactive,
            quiet_build: false,
            document,
            publish_udp: false,
            allowed_caps: BTreeSet::new(),
            service_env_files_resolved: for_admission,
        };
        project.order(&[], true)?;
        if matches!(mode, LoadMode::Admission) {
            project.check_runtime()?;
        }
        Ok(project)
    }

    /// All declared profile names, including inactive profiles, in lexical order.
    pub fn profiles(&self) -> impl Iterator<Item = &str> {
        self.profiles.iter().map(String::as_str)
    }

    /// Suppress VM build progress and RUN stdout/stderr, not failures.
    pub fn quiet_build(&mut self) {
        self.quiet_build = true;
    }

    /// Return other recorded working directories for this project. Labels
    /// are advisory; only recorded Compose membership identifies an owner.
    pub fn other_directories(&self, store: &Store) -> anyhow::Result<BTreeSet<PathBuf>> {
        Ok(store
            .instances(true)?
            .into_iter()
            .filter(|i| i.compose.as_ref().is_some_and(|m| m.project == self.name))
            .filter_map(|i| {
                i.config
                    .labels
                    .get("com.docker.compose.project.working_dir")
                    .map(PathBuf::from)
            })
            .filter(|path| *path != self.directory)
            .collect())
    }

    /// Fill absent service memory limits using the same units and validation as
    /// `mem_limit`. Explicit service and deploy limits win. The resolved values
    /// appear in config output and service identities, not build RUN budgets.
    /// Invalid input leaves the project unchanged.
    pub fn set_default_memory(&mut self, size: &str) -> anyhow::Result<()> {
        let limit = Parsed::parse(size.to_owned(), parse_memory_limit)?;
        for service in self.document.services.values_mut() {
            service.mem_limit.get_or_insert_with(|| limit.clone());
        }
        Ok(())
    }

    /// Allow explicit IPv4 UDP mappings in this project. Load using
    /// [`LoadMode::Plan`] and validate with [`Self::check_runtime`] before
    /// admission. This does not open a socket or enable guest UDP egress.
    pub fn enable_udp_publication(&mut self) {
        self.publish_udp = true;
    }

    /// Permit services that explicitly request this Linux guest capability.
    /// Load with [`LoadMode::Plan`] before opting in. Does not grant it to
    /// other services, change an existing VM, or grant host privileges.
    pub fn allow_guest_capability(&mut self, capability: GuestCapability) {
        self.allowed_caps.insert(capability);
    }

    fn linux_options(&self, service: &Service) -> anyhow::Result<LinuxGuestOptions> {
        let mut linux = LinuxGuestOptions::default();
        for name in &service.cap_add {
            let cap = name.parse()?;
            ensure!(
                self.allowed_caps.contains(&cap),
                "cap_add requires compose --allow-guest-cap {name}"
            );
            linux.cap_add.insert(cap);
        }
        ensure!(
            service.pid.as_deref().is_none_or(|pid| pid == "private"),
            "only pid: private is supported"
        );
        linux.private_pid = service.pid.is_some();
        for (key, value) in &service.sysctls {
            ensure!(
                key == "net.ipv4.conf.all.src_valid_mark",
                "unsupported guest sysctl: {key}"
            );
            linux.ipv4_src_valid_mark = Some(match value.as_deref() {
                Some("1") => true,
                Some("0") => false,
                _ => bail!("{key} requires 0 or 1"),
            });
        }
        linux.validate(true, crate::env::os(GuestKernel::SELECTOR).as_deref())?;
        Ok(linux)
    }

    /// Check whether the resolved service declarations have VM launch semantics.
    /// Performs no I/O or image lookup. Fails before admission for host networking,
    /// non-native runtimes, unapproved privileges, unsupported IPAM or unapproved UDP publishing.
    pub fn check_runtime(&self) -> anyhow::Result<()> {
        self.check_networks()?;
        for (name, service) in &self.document.services {
            ensure!(
                service.network_mode.is_none(),
                "service {name}: network_mode: host is not available in an isolated VM"
            );
            self.linux_options(service)
                .with_context(|| format!("service {name}"))?;
            if let Some(runtime) = &service.runtime {
                bail!("service {name}: unsupported runtime {runtime:?}");
            }
            if let Some(platform) = &service.platform {
                require_native_platform(platform).with_context(|| format!("service {name}"))?;
            }
            for port in &service.ports {
                port.publication(self.publish_udp)
                    .with_context(|| format!("service {name}"))?;
            }
        }
        Ok(())
    }

    /// Check local bind sources, file secrets and build inputs for selected services
    /// and their dependencies. Empty selection checks all services. Does not open
    /// the store, fetch images, run build steps or check VM availability.
    pub fn check_local(&self, services: &[String]) -> anyhow::Result<()> {
        let selected = self.order(services, true)?;
        for name in &selected {
            self.check_mount_sources(name)?;
        }
        self.check_build(&selected, &BTreeMap::new())?;
        Ok(())
    }

    fn check_mount_sources(&self, name: &str) -> anyhow::Result<()> {
        let service = &self.document.services[name];
        for volume in &service.volumes {
            if let Source::Bind(path) = &volume.source {
                bind_source(name, path)?;
            }
        }
        for key in &service.secrets {
            secrets::check_file(key, &self.document.secrets[key])
                .with_context(|| format!("service {name}"))?;
        }
        Ok(())
    }

    /// Validated project name; projects with this name share lifecycle in one store.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Render YAML with resolved environment, retaining implicit container and
    /// volume naming so a new project name generates independent resources.
    /// `x-pvisor-unset-environment` freezes only the exported null entries.
    /// Literal dollars in string values are escaped as `$$`, so loading this
    /// output does not interpret already-resolved values as new substitutions.
    /// No Docker storage or VM is touched; callers must protect secret output.
    pub fn config(&self) -> anyhow::Result<String> {
        self.config_for(&[], ConfigFormat::Yaml)
    }

    /// Render the selected services, their transitive dependencies and their
    /// referenced volumes and file secret definitions. An empty selection retains the whole project.
    /// Unknown services fail. The same disclosure and reload rules as
    /// [`Self::config`] apply in either format.
    pub fn config_for(&self, services: &[String], format: ConfigFormat) -> anyhow::Result<String> {
        ensure!(
            self.service_env_files_resolved,
            "Compose config requires resolved service env files"
        );
        let selected: BTreeSet<_> = self.order(services, true)?.into_iter().collect();
        let mut used = BTreeSet::new();
        let mut granted = BTreeSet::new();
        let mut networks = BTreeSet::new();
        let mut value = serde_yaml::to_value(&self.document)?;
        for (name, service) in &self.document.services {
            if !selected.contains(name) {
                value["services"]
                    .as_mapping_mut()
                    .context("invalid services")?
                    .remove(name.as_str());
                continue;
            }
            used.extend(service.volumes.iter().filter_map(Volume::named));
            granted.extend(service.secrets.iter().map(String::as_str));
            if let Some(build) = &service.build {
                granted.extend(build.secrets.iter().map(building::Grant::source));
            }
            networks.extend(service.networks.keys().map(String::as_str));
            let output = &mut value["services"][name.as_str()];
            // Drop absent schema properties on the wire, not in config_hash.
            // Environment nulls are meaningful and must not be pruned recursively.
            for key in ["build", "healthcheck"] {
                if let Some(map) = output
                    .get_mut(key)
                    .and_then(serde_yaml::Value::as_mapping_mut)
                {
                    map.retain(|_, value| !value.is_null());
                }
            }
            output
                .as_mapping_mut()
                .context("invalid service")?
                .retain(|_, value| !value.is_null());
            if service.generated_container_name {
                output
                    .as_mapping_mut()
                    .context("invalid service")?
                    .remove("container_name");
            }
            let unset: Vec<_> = service
                .environment
                .iter()
                .filter_map(|(key, value)| value.is_none().then_some(key))
                .collect();
            if !unset.is_empty() {
                output["x-pvisor-unset-environment"] = serde_yaml::to_value(unset)?;
            }
        }
        if !services.is_empty() {
            for (section, keys) in [("secrets", granted), ("networks", networks)] {
                if let Some(map) = value
                    .get_mut(section)
                    .and_then(serde_yaml::Value::as_mapping_mut)
                {
                    map.retain(|key, _| key.as_str().is_some_and(|key| keys.contains(key)));
                    if map.is_empty() {
                        value
                            .as_mapping_mut()
                            .context("invalid project")?
                            .remove(section);
                    }
                }
            }
        }
        for (name, volume) in &self.document.volumes {
            if !services.is_empty() && !used.contains(name.as_str()) {
                value["volumes"]
                    .as_mapping_mut()
                    .context("invalid volumes")?
                    .remove(name.as_str());
                continue;
            }
            let definition = value["volumes"][name.as_str()]
                .as_mapping_mut()
                .context("invalid volume")?;
            definition.retain(|_, value| !value.is_null());
            if volume.as_ref().is_some_and(|v| v.generated_name) {
                definition.remove("name");
            }
        }
        if value
            .get("volumes")
            .and_then(serde_yaml::Value::as_mapping)
            .is_some_and(|map| map.is_empty())
        {
            value
                .as_mapping_mut()
                .context("invalid project")?
                .remove("volumes");
        }
        escape_config_dollars(&mut value);
        Ok(match format {
            ConfigFormat::Yaml => serde_yaml::to_string(&value)?,
            ConfigFormat::Json => format!("{}\n", serde_json::to_string_pretty(&value)?),
        })
    }

    /// Declared Compose volume keys in lexical order, independent of generated
    /// names and without creating or inspecting volume storage.
    pub fn volume_keys(&self) -> impl Iterator<Item = &str> {
        self.document.volumes.keys().map(String::as_str)
    }

    /// Select services in dependency order, optionally including dependencies.
    /// Empty selection means all services. Unknown services and cycles fail.
    pub fn order(&self, services: &[String], dependencies: bool) -> anyhow::Result<Vec<String>> {
        fn visit(
            project: &Project,
            name: &str,
            active: &mut BTreeSet<String>,
            done: &mut BTreeSet<String>,
            ordered: &mut Vec<String>,
        ) -> anyhow::Result<()> {
            if done.contains(name) {
                return Ok(());
            }
            ensure!(
                !project.inactive.contains(name),
                "service {name} is disabled by profiles; enable its profile with --profile"
            );
            let service = project
                .document
                .services
                .get(name)
                .with_context(|| format!("no such service: {name}"))?;
            ensure!(
                active.insert(name.into()),
                "dependency cycle at service {name}"
            );
            for (dependency, _) in service.depends_on.entries() {
                visit(project, &dependency, active, done, ordered)?;
            }
            active.remove(name);
            done.insert(name.into());
            ordered.push(name.into());
            Ok(())
        }
        let selected: BTreeSet<_> = if services.is_empty() {
            self.document.services.keys().cloned().collect()
        } else {
            services.iter().cloned().collect()
        };
        let mut ordered = vec![];
        let mut done = BTreeSet::new();
        for name in &selected {
            visit(self, name, &mut BTreeSet::new(), &mut done, &mut ordered)?;
        }
        if !dependencies {
            ordered.retain(|name| selected.contains(name));
        }
        Ok(ordered)
    }

    /// Validate an explicit Compose project name.
    pub fn validate_name(name: &str) -> anyhow::Result<()> {
        ensure!(project_name(name), "invalid Compose project name: {name}");
        Ok(())
    }

    fn lease(&self, store: &Store) -> anyhow::Result<File> {
        Self::lease_named(store, &self.name)
    }

    fn lease_named(store: &Store, name: &str) -> anyhow::Result<File> {
        Self::validate_name(name)?;
        let directory = store.root.join("compose");
        private_directory(&directory)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(directory.join(format!("{name}.lock")))?;
        file.lock_exclusive()?;
        Ok(file)
    }

    /// List only recorded members of the selected services, including stopped
    /// containers. A same-named ordinary container is never a member.
    pub fn instances(&self, store: &Store, services: &[String]) -> anyhow::Result<Vec<Instance>> {
        let order = self.order(services, false)?;
        let instances = store.instances(true)?;
        let mut selected = vec![];
        for name in order {
            let mut found = false;
            for instance in &instances {
                if instance.compose.as_ref().is_some_and(|member| {
                    member.project == self.name
                        && member.service == name
                        && member.replaces.is_none()
                }) {
                    ensure!(!found, "multiple containers recorded for service {name}");
                    found = true;
                    selected.push(instance.clone());
                }
            }
        }
        Ok(selected)
    }

    /// Pull selected images and their explicit platforms, without creating VMs.
    /// Dependencies are not implicitly selected. Earlier successful pulls survive
    /// later failure; progress callbacks follow Store's pull contract.
    pub fn pull(
        &self,
        store: &Store,
        services: &[String],
        progress: &mut dyn FnMut(PullProgress),
    ) -> anyhow::Result<()> {
        self.check_runtime()?;
        for name in self.order(services, false)? {
            let service = &self.document.services[&name];
            let Some(image) = &service.image else {
                continue;
            };
            if let Some(policy) = service.pull_policy
                && !policy.should_pull(image, store.local_image(image)?.is_some())
            {
                continue;
            }
            if let Some(platform) = &service.platform {
                store.pull_for_platform_with_progress(image, platform, progress)?;
            } else {
                store.pull_with_progress(image, progress)?;
            }
        }
        Ok(())
    }

    /// Create/start one detached VM per selected service and its dependencies.
    /// Existing unchanged members are reused; changed configurations/images are
    /// replaced according to options. Builds and replacement admission complete
    /// before any old container is stopped. Mounted volumes survive replacement;
    /// old container writable uppers do not. There is no rollback after removal.
    /// Dependency order means process startup, not application readiness.
    /// Failure retains earlier effects and the private project network.
    pub fn up(
        &self,
        store: &Store,
        services: &[String],
        options: &UpOptions,
        progress: &mut dyn FnMut(PullProgress),
    ) -> anyhow::Result<Vec<Instance>> {
        self.up_until(store, services, options, progress, &|| false)
    }

    /// Like [`Self::up`], but check an interruption flag before starting each
    /// member and while waiting for dependencies. On interruption return the
    /// admitted prefix for [`Self::stop_attached`]. In-progress builds, starts
    /// and explicit `wait` readiness checks retain their own timeouts.
    pub fn up_until(
        &self,
        store: &Store,
        services: &[String],
        options: &UpOptions,
        progress: &mut dyn FnMut(PullProgress),
        cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<Vec<Instance>> {
        ensure!(
            self.service_env_files_resolved,
            "Compose up requires resolved service env files"
        );
        self.check_runtime()?;
        ensure!(
            !self.document.services.is_empty(),
            "no active services; select a service or use --profile"
        );
        let _lease = self.lease(store)?;
        self.up_locked(store, services, options, progress, cancelled)
    }

    fn up_locked(
        &self,
        store: &Store,
        services: &[String],
        options: &UpOptions,
        progress: &mut dyn FnMut(PullProgress),
        cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<Vec<Instance>> {
        ensure!(
            !options.wait_timeout.is_zero(),
            "readiness timeout must be positive"
        );
        ensure!(
            Instant::now().checked_add(options.wait_timeout).is_some(),
            "readiness timeout is too large"
        );
        let instances = self.reconcile(store, services, options, progress)?;
        let deadline = Instant::now()
            .checked_add(options.wait_timeout)
            .context("readiness timeout is too large")?;
        let mut started = vec![];
        for instance in instances {
            let service = instance.compose.as_ref().unwrap().service.clone();
            if options.dependencies {
                self.wait_dependencies_until(store, &service, deadline, cancelled)?;
            }
            if cancelled() {
                return Ok(started);
            }
            let completed_job = self.is_completion_job(&service)
                && instance.state == "exited"
                && instance.exit_code == Some(0);
            if instance.state == "running" || completed_job {
                started.push(instance);
            } else {
                started.push(self.start_member(store, &instance)?);
            }
        }
        if options.wait {
            for instance in &started {
                self.wait_ready(store, instance, deadline)?;
            }
        }
        Ok(started)
    }

    /// Start existing selected members in dependency order without creating
    /// containers or starting unselected dependencies. Missing services fail
    /// before the first start; failures retain earlier starts. A nonzero exit
    /// already observed during start is an error, not successful startup.
    /// Running services are not monitored for subsequent exits by this call.
    pub fn start(&self, store: &Store, services: &[String]) -> anyhow::Result<Vec<Instance>> {
        let _lease = self.lease(store)?;
        let members = self.existing_members(store, services)?;
        self.start_existing(store, members, false)
    }

    /// Stop selected recorded members in reverse dependency order, retaining
    /// containers, writable files and binds. Earlier stops survive later error.
    /// None uses each recorded member's grace; an explicit duration overrides it.
    pub fn stop(
        &self,
        store: &Store,
        services: &[String],
        timeout: impl Into<Option<Duration>>,
    ) -> anyhow::Result<()> {
        let timeout = timeout.into();
        let _lease = self.lease(store)?;
        for instance in self.instances(store, services)?.into_iter().rev() {
            store.stop_recorded(
                &instance.id,
                timeout.unwrap_or(Duration::from_millis(instance.config.stop_timeout_ms)),
                None,
            )?;
        }
        Ok(())
    }

    /// Stop and remove project members, then remove the project's owned networks.
    /// Orphans require remove_orphans=true. With inactive members left behind,
    /// retain the project network and named volumes rather than disrupting them.
    /// Images and host bind sources are never deleted. Named volumes survive
    /// unless remove_volumes is true and their name is declared in this file.
    /// Historical undeclared and external volumes are never removed, including
    /// with remove_orphans. Current declarations must also match recorded ownership.
    /// Volume removal refuses references from any remaining container.
    /// Previously retired members of this project are cleaned up even if they
    /// no longer appear in the file. Active orphans still require remove_orphans.
    /// Attached foreign/orphan containers block network deletion. Partial errors
    /// retain remaining resources; repeat down after reconciling the failure.
    /// None uses recorded stop grace, not the current desired service definition.
    pub fn down(
        &self,
        store: &Store,
        timeout: impl Into<Option<Duration>>,
        remove_orphans: bool,
        remove_volumes: bool,
    ) -> anyhow::Result<()> {
        let timeout = timeout.into();
        let _lease = self.lease(store)?;
        self.cleanup_pending(store, remove_volumes)?;
        let mut instances = self.instances(store, &[])?;
        if remove_orphans {
            let ids: BTreeSet<_> = instances
                .iter()
                .map(|instance| instance.id.clone())
                .collect();
            instances.extend(store.instances(true)?.into_iter().filter(|instance| {
                !ids.contains(&instance.id)
                    && instance.compose.as_ref().is_some_and(|member| {
                        member.project == self.name && !self.inactive.contains(&member.service)
                    })
            }));
        }
        Self::remove_members(store, instances.into_iter().rev(), timeout, remove_volumes)?;
        store.finish_project_retirements(&self.name)?;
        // A profile disabled by this invocation may still have live members.
        if !self.inactive.is_empty()
            && store.instances(true)?.iter().any(|i| {
                i.compose
                    .as_ref()
                    .is_some_and(|m| m.project == self.name && self.inactive.contains(&m.service))
            })
        {
            return Ok(());
        }
        if remove_volumes {
            self.remove_volumes(store)?;
        }
        store.remove_project_network(&self.name)
    }

    /// Tear down recorded containers and owned networks for an explicit project.
    /// The caller supplies the recorded project name. Interrupted cleanup of
    /// authoritatively recorded retirements is retried. Volumes are retained.
    pub fn down_project_only(
        store: &Store,
        name: &str,
        timeout: Option<Duration>,
    ) -> anyhow::Result<()> {
        let _lease = Self::lease_named(store, name)?;
        Self::cleanup_pending_named(store, name, false)?;
        let members = store.instances(true)?.into_iter().rev().filter(|instance| {
            instance
                .compose
                .as_ref()
                .is_some_and(|member| member.project == name)
        });
        Self::remove_members(store, members, timeout, false)?;
        store.finish_project_retirements(name)?;
        store.remove_project_network(name)
    }

    fn remove_members(
        store: &Store,
        members: impl IntoIterator<Item = Instance>,
        timeout: Option<Duration>,
        remove_volumes: bool,
    ) -> anyhow::Result<()> {
        for instance in members {
            store.stop_and_remove_recorded(
                &instance.id,
                timeout.unwrap_or(Duration::from_millis(instance.config.stop_timeout_ms)),
                remove_volumes,
            )?;
        }
        Ok(())
    }

    fn create_request(&self, name: &str, store: &Store, image: &Image) -> anyhow::Result<Create> {
        self.service_request(name, &self.document.services[name], store, image)
    }

    fn service_request(
        &self,
        name: &str,
        service: &Service,
        store: &Store,
        image: &Image,
    ) -> anyhow::Result<Create> {
        let environment = &service.environment;
        let linux = self.linux_options(service)?;
        let defaults = VmShape::default();
        let mut mounts = vec![];
        for volume in &service.volumes {
            let (source, named) = match &volume.source {
                Source::Anonymous => {
                    mounts.push(Mount::anonymous(volume.target.clone()));
                    continue;
                }
                Source::Bind(path) => (bind_source(name, path)?, None),
                Source::Named(key) => {
                    let name = self.volume_name(key);
                    (store.root.join("volumes").join(name), Some(name.to_owned()))
                }
            };
            ensure!(
                named.is_none() || source.is_dir(),
                "named volume must be a directory"
            );
            mounts.push(Mount {
                source,
                target: volume.target.clone(),
                read_only: volume.read_only,
                staged: false,
                volume: named,
            });
        }
        let mut config = Create {
            name: service.container_name.clone(),
            image: self.image_name(name),
            platform: service.platform.clone(),
            // Resolve against the same pinned image used for admission, then
            // use Create's existing explicit-argv path. Its empty command
            // sentinel cannot represent Compose's explicit empty CMD by itself.
            command: service.argv(image)?,
            entrypoint: Some(String::new()),
            env: environment
                .iter()
                .filter_map(|(key, value)| value.as_ref().map(|value| (key.clone(), value.clone())))
                .collect(),
            unset_env: environment
                .iter()
                .filter(|(_, value)| value.is_none())
                .map(|(key, _)| key.clone())
                .collect(),
            cwd: service.working_dir.clone(),
            user: service.user.clone(),
            mounts,
            ports: service
                .ports
                .iter()
                .map(|port| port.publication(self.publish_udp))
                .collect::<anyhow::Result<_>>()?,
            cpus: service.cpus.unwrap_or(defaults.cpus),
            memory_mib: service
                .mem_limit
                .as_ref()
                .map_or(defaults.memory_mib, Parsed::value),
            memory_pool: None,
            managed_memory: false,
            shared_kernel_base: None,
            auto_remove: false,
            interactive: service.stdin_open,
            tty: service.tty.then_some([24, 80]),
            network: true,
            linux,
            network_name: None,
            ipv4_address: None,
            peers: None,
            labels: service
                .labels
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .chain([
                    ("com.docker.compose.project".into(), self.name.clone()),
                    (
                        "com.docker.compose.project.working_dir".into(),
                        self.directory.to_string_lossy().into_owned(),
                    ),
                    ("com.docker.compose.service".into(), name.into()),
                    ("com.docker.compose.container-number".into(), "1".into()),
                ])
                .collect(),
            restart: service.restart,
            stop_signal: service.stop_signal.as_ref().map(Parsed::value),
            stop_timeout_ms: service
                .stop_grace_period
                .as_ref()
                .map_or(10_000, Parsed::value),
            healthcheck: None,
            no_healthcheck: false,
            branchable: false,
            versioned: false,
        };
        self.apply_network(service, &mut config);
        for key in &service.secrets {
            secrets::attach(&mut config, key, &self.document.secrets[key])?;
        }
        staging::validate_mounts(&mut config)?;
        Ok(config)
    }
}

fn discover_file() -> anyhow::Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    for directory in cwd.ancestors() {
        for name in [
            "compose.yaml",
            "compose.yml",
            "docker-compose.yaml",
            "docker-compose.yml",
        ] {
            let file = directory.join(name);
            match file.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            for override_name in [
                "compose.override.yaml",
                "compose.override.yml",
                "docker-compose.override.yaml",
                "docker-compose.override.yml",
            ] {
                let overlay = directory.join(override_name);
                match overlay.symlink_metadata() {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e.into()),
                    Ok(_) => {
                        bail!("found {overlay:?}; explicitly select -f FILE or -f FILE -f OVERRIDE")
                    }
                }
            }
            return file
                .canonicalize()
                .with_context(|| format!("read Compose file {file:?}"));
        }
    }
    bail!("no Compose file found; use -f FILE")
}

fn bind_source(service: &str, path: &Path) -> anyhow::Result<PathBuf> {
    let message = || {
        format!(
            "service {service}: bind source must be an existing directory or ordinary file: {path:?}"
        )
    };
    let source = path.canonicalize().with_context(message)?;
    let metadata = source.metadata().with_context(message)?;
    ensure!(metadata.is_dir() || metadata.is_file(), "{}", message());
    Ok(source)
}

fn valid_profile(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

fn project_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name
            .bytes()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_".contains(&c))
}

pub(super) fn service_name(name: &str) -> bool {
    dns_name(name) && !name.bytes().any(|c| c.is_ascii_uppercase())
}

fn dns_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}

// Service variables go to execve, not through a shell. Keep interpolation
// identifiers strict while permitting keys such as discovery.type.
fn environment_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0'])
}

fn variable_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

// Only schema fields are extensions. Names in dictionaries (services, labels,
// dependencies, volumes, etc.) remain data even when they start with `x-`.
fn strip_extensions(document: &mut serde_yaml::Value) {
    use serde_yaml::Value;
    fn fields(value: &mut Value, service: bool) {
        if let Some(map) = value.as_mapping_mut() {
            map.retain(|key, _| {
                key.as_str().is_none_or(|key| {
                    !key.starts_with("x-")
                        || (service
                            && matches!(
                                key,
                                "x-pvisor-resolved-environment" | "x-pvisor-unset-environment"
                            ))
                })
            });
        }
    }

    fields(document, false);
    if let Some(volumes) = document.get_mut("volumes").and_then(Value::as_mapping_mut) {
        for volume in volumes.values_mut() {
            fields(volume, false);
        }
    }
    if let Some(services) = document.get_mut("services").and_then(Value::as_mapping_mut) {
        for service in services.values_mut() {
            fields(service, true);
            for name in ["build", "healthcheck"] {
                if let Some(definition) = service.get_mut(name) {
                    fields(definition, false);
                }
            }
            if let Some(dependencies) = service
                .get_mut("depends_on")
                .and_then(Value::as_mapping_mut)
            {
                for dependency in dependencies.values_mut() {
                    fields(dependency, false);
                }
            }
        }
    }
}

fn expand_value(
    value: &mut serde_yaml::Value,
    variables: &BTreeMap<String, String>,
) -> anyhow::Result<()> {
    match value {
        serde_yaml::Value::String(text) => *text = interpolate(text, variables)?,
        serde_yaml::Value::Sequence(values) => {
            for value in values {
                expand_value(value, variables)?;
            }
        }
        serde_yaml::Value::Mapping(map) => {
            for (_, value) in map {
                expand_value(value, variables)?;
            }
        }
        serde_yaml::Value::Tagged(_) => bail!("YAML tags are unsupported"),
        _ => {}
    }
    Ok(())
}

fn escape_config_dollars(value: &mut serde_yaml::Value) {
    match value {
        serde_yaml::Value::String(text) => *text = text.replace('$', "$$"),
        serde_yaml::Value::Sequence(values) => {
            for value in values {
                escape_config_dollars(value);
            }
        }
        serde_yaml::Value::Mapping(map) => {
            // Like interpolation on load, escaping applies to values, not keys.
            for (_, value) in map {
                escape_config_dollars(value);
            }
        }
        _ => {}
    }
}

fn interpolate(text: &str, variables: &BTreeMap<String, String>) -> anyhow::Result<String> {
    let mut output = String::new();
    let mut rest = text;
    while let Some(index) = rest.find('$') {
        output.push_str(&rest[..index]);
        rest = &rest[index + 1..];
        if let Some(after) = rest.strip_prefix('$') {
            output.push('$');
            rest = after;
            continue;
        }
        if !rest.starts_with('{')
            && rest
                .as_bytes()
                .first()
                .is_none_or(|byte| !(byte.is_ascii_alphabetic() || *byte == b'_'))
        {
            // A dollar not beginning a variable (e.g. $5, $!, or a trailing $)
            // is literal Compose text, not an invalid variable expression.
            output.push('$');
            continue;
        }
        let (expression, after) = if let Some(braced) = rest.strip_prefix('{') {
            let end = braced
                .find('}')
                .context("unterminated Compose interpolation")?;
            (&braced[..end], &braced[end + 1..])
        } else {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        };
        let split = expression.find([':', '-', '?']).unwrap_or(expression.len());
        let key = &expression[..split];
        ensure!(variable_name(key), "invalid Compose variable expression");
        let operation = &expression[split..];
        ensure!(
            !operation.contains(['{', '$']),
            "nested Compose interpolation is unsupported"
        );
        let value = variables.get(key);
        match operation {
            "" => output.push_str(value.map(String::as_str).unwrap_or("")),
            op if op.starts_with(":-") => output.push_str(
                value
                    .filter(|value| !value.is_empty())
                    .map(String::as_str)
                    .unwrap_or(&op[2..]),
            ),
            op if op.starts_with('-') => {
                output.push_str(value.map(String::as_str).unwrap_or(&op[1..]))
            }
            op if op.starts_with(":?") || op.starts_with('?') => {
                ensure!(
                    value.is_some_and(|value| !op.starts_with(':') || !value.is_empty()),
                    "required Compose variable {key} is missing"
                );
                output.push_str(value.unwrap());
            }
            _ => bail!("unsupported Compose interpolation operator for {key}"),
        }
        rest = after;
    }
    output.push_str(rest);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn load(directory: &Path, text: &str) -> anyhow::Result<Project> {
        let file = directory.join("compose.yaml");
        fs::write(&file, text)?;
        Project::load(Some(&file), Some("test"))
    }

    #[rstest::rstest]
    fn interpolated_service_scalars_round_trip_as_typed_values() {
        let dir = tempfile::tempdir().unwrap();
        let project = load(
            dir.path(),
            r#"
services:
  fit:
    image: alpine
    cpus: ${PV_TEST_CORES:-2}
    tty: ${PV_TEST_TTY:-false}
    stdin_open: ${PV_TEST_INPUT:-true}
    environment: {SEED: "002", FLAG: "false"}
    healthcheck:
      test: ["CMD", "true"]
      disable: ${PV_TEST_DISABLE:-false}
      retries: ${PV_TEST_RETRIES:-3}
volumes:
  data:
    external: ${PV_TEST_EXTERNAL:-true}
"#,
        )
        .unwrap();
        let output = project.config().unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&output).unwrap();
        let fit = &parsed["services"]["fit"];
        assert_eq!(fit["cpus"].as_u64(), Some(2));
        assert_eq!(fit["tty"].as_bool(), Some(false));
        assert_eq!(fit["stdin_open"].as_bool(), Some(true));
        assert_eq!(fit["healthcheck"]["retries"].as_u64(), Some(3));
        assert_eq!(fit["healthcheck"]["disable"].as_bool(), Some(false));
        assert_eq!(parsed["volumes"]["data"]["external"].as_bool(), Some(true));
        assert_eq!(fit["environment"]["SEED"].as_str(), Some("002"));
        assert_eq!(fit["environment"]["FLAG"].as_str(), Some("false"));
        assert_eq!(load(dir.path(), &output).unwrap().config().unwrap(), output);
    }

    #[rstest::rstest]
    #[case::fraction("cpus: '0.5'")]
    #[case::negative("cpus: '-1'")]
    #[case::zero("cpus: '0'")]
    #[case::overflow("cpus: '256'")]
    #[case::boolean("tty: 'yes'")]
    #[case::numeric_bool("stdin_open: 1")]
    #[case::zero_retries("healthcheck: {retries: '0'}")]
    #[case::overflow_retries("healthcheck: {retries: '4294967296'}")]
    fn invalid_service_scalar_is_rejected(#[case] field: &str) {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("services: {{app: {{image: alpine, {field}}}}}");
        assert!(load(dir.path(), &text).is_err());
    }

    #[rstest::rstest]
    #[case::short("[x-worker]", "[x-team=eval]")]
    #[case::long(
        "{x-worker: {condition: service_completed_successfully, x-note: ignored}}",
        "{x-team: eval}"
    )]
    fn extensions_do_not_consume_user_names(#[case] dependencies: &str, #[case] labels: &str) {
        let dir = tempfile::tempdir().unwrap();
        let text = format!(
            r#"
x-base: &base
  image: alpine
  x-note: ${{IGNORED:?unused}}
services:
  x-worker:
    <<: *base
  web:
    <<: *base
    depends_on: {dependencies}
    labels: {labels}
    volumes: [x-data:/data]
    healthcheck: {{disable: true, x-note: ignored}}
    build: {{context: ., x-note: ignored}}
volumes:
  x-data: {{x-note: ignored}}
"#
        );
        let project = load(dir.path(), &text).unwrap();
        assert_eq!(
            project.order(&["web".into()], true).unwrap(),
            ["x-worker", "web"]
        );
        assert_eq!(project.document.services["web"].labels["x-team"], "eval");
        let rendered = project.config().unwrap();
        assert!(!rendered.contains("x-note"));
        assert!(rendered.contains("x-data:/data"));
        assert_eq!(
            load(dir.path(), &rendered).unwrap().config().unwrap(),
            rendered
        );
    }

    #[rstest::rstest]
    #[case::anonymous_reserved("/proc/data")]
    #[case::anonymous_traversal("/data/../secret")]
    #[case::reserved("cache:/proc/secret")]
    #[case::relative("cache:relative")]
    #[case::invalid_mode("cache:/data:bad")]
    fn reject_invalid_mount_at_load(#[case] mount: &str) {
        let dir = tempfile::tempdir().unwrap();
        let text = format!(
            "services: {{app: {{image: alpine, volumes: ['{mount}']}}}}\nvolumes: {{cache: {{}}}}"
        );
        assert!(load(dir.path(), &text).is_err());
    }

    #[test]
    fn existing_project_load_does_not_admit_with_unresolved_service_environment() {
        let temporary = tempfile::tempdir().unwrap();
        let file = temporary.path().join("compose.yaml");
        fs::write(
            &file,
            "services: {app: {image: alpine, env_file: missing.env}}",
        )
        .unwrap();
        assert!(Project::load(Some(&file), Some("fixture")).is_err());
        let existing = Project::load_for_existing(Some(&file), Some("fixture")).unwrap();
        assert!(existing.config().is_err());
        let store = Store::open(temporary.path().join("store")).unwrap();
        let build_error = existing
            .build(&store, &[], &BuildSettings::default())
            .unwrap_err();
        assert!(
            build_error
                .to_string()
                .contains("resolved service env files")
        );
        let error = existing.up(&store, &[], &UpOptions::default(), &mut |_| {});
        assert!(
            error
                .unwrap_err()
                .to_string()
                .contains("resolved service env files")
        );
        assert!(store.instances(true).unwrap().is_empty());
    }

    #[test]
    fn compose_interpolation_distinguishes_unset_empty_and_escaped_values() {
        let variables =
            BTreeMap::from([("EMPTY".into(), "".into()), ("VALUE".into(), "yes".into())]);
        for (input, expected) in [
            ("${MISSING:-fallback}", "fallback"),
            ("${EMPTY:-fallback}", "fallback"),
            ("${EMPTY-fallback}", ""),
            ("$VALUE/${VALUE?required}/$$VALUE", "yes/yes/$VALUE"),
            ("${EMPTY?required}", ""),
            ("price=$5", "price=$5"),
            ("trailing$", "trailing$"),
            ("$! $- $中文", "$! $- $中文"),
            ("$$5 $VALUE $$$VALUE", "$5 yes $yes"),
        ] {
            assert_eq!(interpolate(input, &variables).unwrap(), expected);
        }
        for input in [
            "${EMPTY:?required}",
            "${MISSING?required}",
            "${VALUE:+alt}",
            "${VALUE",
            "${VALUE:-${OTHER}}",
        ] {
            assert!(interpolate(input, &variables).is_err(), "{input}");
        }
    }

    #[rstest::rstest]
    fn split_env_files_share_prior_values_only_within_one_service() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("base.env"), "PV_DATA=/data\nPV_SEED=007\n").unwrap();
        fs::write(
            dir.path().join("next.env"),
            "FILE=${PV_DATA}/train\nS=${PV_SEED:-42}\nPV_SEED=009\n",
        )
        .unwrap();
        let project = load(
            dir.path(),
            r#"
services:
  train:
    image: alpine
    env_file: [base.env, next.env]
    environment: {PV_DATA: /override}
  other:
    image: alpine
    env_file: next.env
"#,
        )
        .unwrap();
        let train = &project.document.services["train"].environment;
        assert_eq!(train["FILE"].as_deref(), Some("/data/train"));
        assert_eq!(train["S"].as_deref(), Some("007"));
        assert_eq!(train["PV_SEED"].as_deref(), Some("009"));
        assert_eq!(train["PV_DATA"].as_deref(), Some("/override"));
        assert_eq!(
            project.document.services["other"].environment["S"].as_deref(),
            Some("42")
        );
    }

    #[rstest::rstest]
    fn exported_unsets_do_not_freeze_later_additions() {
        let dir = tempfile::tempdir().unwrap();
        let original = load(dir.path(), "services:\n  fit:\n    image: alpine\n    environment: {OLD: null, KEEP: null}\n    x-pvisor-resolved-environment: true\n").unwrap();
        let mut export: serde_yaml::Value =
            serde_yaml::from_str(&original.config().unwrap()).unwrap();
        let fit = &mut export["services"]["fit"];
        assert!(fit.get("x-pvisor-resolved-environment").is_none());
        fit["environment"]["NEW_SEED"] = serde_yaml::Value::Null;
        fit["environment"]["KEEP"] = "manual".into();
        fs::write(dir.path().join(".env"), "OLD=unexpected\nNEW_SEED=19\n").unwrap();
        let edited = load(dir.path(), &serde_yaml::to_string(&export).unwrap()).unwrap();
        let env = &edited.document.services["fit"].environment;
        assert_eq!(env["OLD"], None);
        assert_eq!(env["NEW_SEED"].as_deref(), Some("19"));
        assert_eq!(env["KEEP"].as_deref(), Some("manual"));
        let rendered = edited.config().unwrap();
        assert_eq!(
            load(dir.path(), &rendered).unwrap().config().unwrap(),
            rendered
        );
    }

    #[rstest::rstest]
    fn exported_config_rebinds_implicit_names_and_freezes_unset_variables() {
        let dir = tempfile::tempdir().unwrap();
        let project = load(
            dir.path(),
            r#"
services:
  fit:
    image: alpine
    environment: {PV_HANDOFF_MISSING: null, EMPTY: ""}
  db:
    image: alpine
    container_name: test-db-1
volumes:
  data: {}
  fixed: {name: test_fixed}
"#,
        )
        .unwrap();
        let file = dir.path().join("resolved.yaml");
        fs::write(&file, project.config().unwrap()).unwrap();
        fs::write(dir.path().join(".env"), "PV_HANDOFF_MISSING=other\n").unwrap();
        let other = Project::load(Some(&file), Some("other")).unwrap();
        let fit = &other.document.services["fit"];
        assert_eq!(fit.container_name.as_deref(), Some("other-fit-1"));
        assert_eq!(fit.environment["PV_HANDOFF_MISSING"], None);
        assert_eq!(fit.environment["EMPTY"].as_deref(), Some(""));
        assert_eq!(
            other.document.services["db"].container_name.as_deref(),
            Some("test-db-1")
        );
        assert_eq!(
            other.document.volumes["data"]
                .as_ref()
                .unwrap()
                .name
                .as_deref(),
            Some("other_data")
        );
        assert_eq!(
            other.document.volumes["fixed"]
                .as_ref()
                .unwrap()
                .name
                .as_deref(),
            Some("test_fixed")
        );
    }

    #[test]
    fn compose_config_roundtrip_preserves_resolved_dollars_in_all_values() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join(".env"), "PVISOR_ROUNDTRIP=first\n").unwrap();
        fs::write(
            directory.path().join("app.env"),
            "FROM_FILE='$PVISOR_ROUNDTRIP'\n",
        )
        .unwrap();
        let project = load(
            directory.path(),
            r#"
services:
  app:
    image: fixture:latest
    build:
      context: ./source-$$PVISOR_ROUNDTRIP
      args: {LITERAL: "$$PVISOR_ROUNDTRIP"}
    command: [sh, -c, "echo $$HOME $${LITERAL} price=$5 $$$$ trailing$"]
    env_file: app.env
    environment:
      LITERAL: "$$PVISOR_ROUNDTRIP"
      RESOLVED: "${PVISOR_ROUNDTRIP}"
      EMPTY: ""
    volumes: ["./data-$$PVISOR_ROUNDTRIP:/data:ro"]
"#,
        )
        .unwrap();
        let hash = project.config_hash("app").unwrap();
        let expected = serde_json::to_value(&project.document).unwrap();
        let output = project.config().unwrap();
        assert_eq!(project.config_hash("app").unwrap(), hash);
        fs::write(directory.path().join(".env"), "PVISOR_ROUNDTRIP=second\n").unwrap();
        fs::remove_file(directory.path().join("app.env")).unwrap();
        let reloaded = load(directory.path(), &output).unwrap();
        assert_eq!(serde_json::to_value(&reloaded.document).unwrap(), expected);
        assert_eq!(reloaded.config_hash("app").unwrap(), hash);
        assert_eq!(reloaded.config().unwrap(), output);
    }

    #[test]
    fn compose_load_resolves_paths_environment_and_dependency_order_without_storage() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join(".env"),
            "PVISOR_COMPOSE_TEST_TAG=3.20\nLITERAL='$NO_EXPANSION'\n",
        )
        .unwrap();
        fs::write(
            directory.path().join("app.env"),
            "KEY=file\nONLY_FILE=kept\n",
        )
        .unwrap();
        let project = load(
            directory.path(),
            r#"
version: "3.8"
x-note: ignored
services:
  app:
    image: alpine:${PVISOR_COMPOSE_TEST_TAG}
    command: echo "two words" '$$LITERAL'
    depends_on: [db]
    env_file: app.env
    environment:
      KEY: explicit
      EMPTY: ""
      PVISOR_COMPOSE_TEST_NOT_SET: null
    volumes: ["./data:/data:ro"]
    ports: ["127.0.0.1:8080:80/tcp"]
  db:
    image: redis:7
"#,
        )
        .unwrap();
        assert_eq!(project.order(&["app".into()], true).unwrap(), ["db", "app"]);
        assert_eq!(project.order(&["app".into()], false).unwrap(), ["app"]);
        let service = &project.document.services["app"];
        assert_eq!(service.image.as_deref(), Some("alpine:3.20"));
        assert_eq!(
            service.command.as_deref().unwrap(),
            ["echo", "two words", "$LITERAL"]
        );
        assert!(
            matches!(&service.volumes[0].source, Source::Bind(path) if path == &directory.path().join("./data"))
        );
        let environment = &service.environment;
        assert_eq!(environment["KEY"].as_deref(), Some("explicit"));
        assert_eq!(environment["ONLY_FILE"].as_deref(), Some("kept"));
        assert_eq!(environment["EMPTY"].as_deref(), Some(""));
        assert_eq!(environment["PVISOR_COMPOSE_TEST_NOT_SET"], None);
        assert!(!project.config().unwrap().contains("env_file"));
        assert!(!directory.path().join("store").exists());
    }

    #[test]
    fn compose_rejects_unknown_configuration_cycles_and_invalid_launch_values() {
        let directory = tempfile::tempdir().unwrap();
        for text in [
            "services: {}",
            "services: {app: {image: alpine, privileged: true}}",
            "services: {app: {build: {context: ., unsupported: true}}}",
            "services: {app: {image: alpine, depends_on: [missing]}}",
            "services: {a: {image: alpine, depends_on: [b]}, b: {image: alpine, depends_on: [a]}}",
            "services: {app: {image: alpine, command: [\"bad\\0arg\"]}}",
            "services: {app: {image: alpine, entrypoint: [\"bad\\0arg\"]}}",
            "services: {app: {image: alpine, ports: ['53:53/udp']}}",
            "services: {app: {image: alpine, volumes: ['named:/data']}}",
            "services: {app: {image: alpine, working_dir: relative}}",
            "services: {app: {image: alpine, cpus: 0}}",
            "services: {app: {image: alpine, mem_limit: 1m}}",
            "services: {app: {image: alpine, environment: {KEY: \"\\0\"}}}",
        ] {
            assert!(load(directory.path(), text).is_err(), "{text}");
        }
    }

    pub(super) fn store(directory: &Path) -> Store {
        let store = Store::open(directory.join("store")).unwrap();
        let context = directory.join("context");
        fs::create_dir(&context).unwrap();
        let file = context.join("Dockerfile");
        fs::write(&file, "FROM scratch\nCMD [\"/bin/true\"]\n").unwrap();
        build::build(
            &store,
            &build::BuildOptions {
                context,
                file,
                tags: vec!["fixture:latest".into()],
                build_args: BTreeMap::new(),
                target: None,
                platform: None,
                pull: false,
                no_cache: false,
                cpus: 1,
                memory_mib: 32,
                network: false,
                timeout: Duration::from_secs(10),
                quiet: true,
                output: None,
            },
        )
        .unwrap();
        store
    }

    fn member(project: &Project, store: &Store) -> Instance {
        store
            .create_project_network(
                NetworkCreate {
                    name: "test_default".into(),
                    subnet: None,
                    gateway: None,
                },
                Some("test"),
            )
            .unwrap();
        store
            .create_member(
                project
                    .create_request("app", store, &store.images().unwrap()[0])
                    .unwrap(),
                &mut |_| {},
                Some(Membership {
                    project: project.name.clone(),
                    service: "app".into(),
                    config_hash: project.config_hash("app").unwrap(),
                    replaces: None,
                }),
            )
            .unwrap()
    }

    #[test]
    fn compose_membership_and_service_dns_survive_reopen_and_down_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let project = load(
            directory.path(),
            "services: {app: {image: 'fixture:latest'}}",
        )
        .unwrap();
        let store = store(directory.path());
        let instance = member(&project, &store);
        assert_eq!(
            instance.config.peers.as_ref().unwrap().aliases,
            ["test-app-1", "app"]
        );
        let mut collision = project
            .create_request("app", &store, &instance.image)
            .unwrap();
        collision.name = Some("app".into());
        assert!(
            store
                .create(collision)
                .unwrap_err()
                .to_string()
                .contains("DNS name already allocated")
        );
        logs::Capture::open(&store.directory(&instance.id), &uuid())
            .unwrap()
            .append(0, b"ready\n", 1)
            .unwrap();
        let mut output = Vec::new();
        store
            .logs_until(&instance.id, true, &mut output, &mut Vec::new(), &|| true)
            .unwrap();
        assert!(
            output.is_empty(),
            "cancelled readers must not wait for output or owner exit"
        );
        store
            .logs(&instance.id, false, &mut output, &mut Vec::new())
            .unwrap();
        assert_eq!(output, b"ready\n");
        let reopened = Store::open(directory.path().join("store")).unwrap();
        assert_eq!(
            project.instances(&reopened, &[]).unwrap()[0].id,
            instance.id
        );
        // No-recreate keeps the existing container without attempting a VM launch.
        let changed = load(
            directory.path(),
            "services: {app: {image: 'fixture:latest', command: [changed]}}",
        )
        .unwrap();
        let kept = changed
            .reconcile(
                &reopened,
                &[],
                &UpOptions {
                    recreate: RecreatePolicy::Never,
                    ..Default::default()
                },
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(kept[0].id, instance.id);
        assert_eq!(reopened.resolve(&instance.id).unwrap().state, "created");
        project
            .down(&reopened, Duration::ZERO, false, false)
            .unwrap();
        project
            .down(&reopened, Duration::ZERO, false, false)
            .unwrap();
        assert!(reopened.instances(true).unwrap().is_empty());
        assert_eq!(reopened.networks().unwrap().len(), 2);
    }

    #[test]
    fn compose_does_not_adopt_or_remove_same_named_ordinary_containers_or_networks() {
        let directory = tempfile::tempdir().unwrap();
        let project = load(
            directory.path(),
            "services: {app: {image: 'fixture:latest'}}",
        )
        .unwrap();
        let store = store(directory.path());
        store
            .create_network(NetworkCreate {
                name: "test_default".into(),
                subnet: None,
                gateway: None,
            })
            .unwrap();
        let ordinary = store
            .create(
                project
                    .create_request("app", &store, &store.images().unwrap()[0])
                    .unwrap(),
            )
            .unwrap();
        assert!(project.instances(&store, &[]).unwrap().is_empty());
        assert!(
            project
                .up(&store, &[], &UpOptions::default(), &mut |_| {})
                .unwrap_err()
                .to_string()
                .contains("already in use")
        );
        project.down(&store, Duration::ZERO, true, false).unwrap();
        assert_eq!(store.resolve(&ordinary.id).unwrap().state, "created");
        store.remove(&ordinary.id, false).unwrap();
        assert!(
            project
                .up(&store, &[], &UpOptions::default(), &mut |_| {})
                .unwrap_err()
                .to_string()
                .contains("another owner")
        );
        assert_eq!(
            store
                .inspect_network("test_default")
                .unwrap()
                .compose_project,
            None
        );
    }

    #[test]
    fn compose_orphans_require_explicit_removal() {
        let directory = tempfile::tempdir().unwrap();
        let project = load(
            directory.path(),
            "services: {app: {image: 'fixture:latest'}}",
        )
        .unwrap();
        let store = store(directory.path());
        let instance = member(&project, &store);
        let changed = load(
            directory.path(),
            "services: {replacement: {image: 'fixture:latest'}}",
        )
        .unwrap();
        assert!(changed.down(&store, Duration::ZERO, false, false).is_err());
        assert!(store.resolve(&instance.id).is_ok());
        changed.down(&store, Duration::ZERO, true, false).unwrap();
        assert!(store.instances(true).unwrap().is_empty());
    }
}
