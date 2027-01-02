//! Sequential Dockerfile builds. Each RUN self-executes a fresh native VM;
//! only its private overlay and selected cache mounts are writable.
//! No Docker daemon or host shell is used.
#![deny(missing_docs)]
use super::*;
use pvisor_core::persistence::Persistence;
use pvisor_overlay_core::OverlayCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, os::unix::fs::PermissionsExt};
mod cache;
mod dockerfile;
pub(super) mod filesystem;
mod mounts;
pub(super) fn export_filesystem(core: &OverlayCore, output: &Path) -> anyhow::Result<()> {
    filesystem::export(core, output)
}
pub use cache::{PruneOptions, PruneReport, prune};
use dockerfile::{expand, expanded_words, words};

/// Inputs for a local Dockerfile build. Unsupported syntax fails explicitly.
#[derive(Clone, Debug)]
pub struct BuildOptions {
    /// Existing local context directory; captured privately without following links.
    pub context: PathBuf,
    /// Dockerfile path; relative paths are relative to the invoking directory.
    pub file: PathBuf,
    /// Local tags published after build steps complete; each Image Pack HEAD commits
    /// independently. The catalog changes only after all publications succeed.
    pub tags: Vec<String>,
    /// Explicit build arguments. Unspecified host environment is never forwarded.
    pub build_args: BTreeMap<String, String>,
    /// Optional completed stage name to publish instead of the final stage.
    pub target: Option<String>,
    /// Optional native platform assertion. Preflight also accepts `wasi/wasm`
    /// for a scratch output without RUN. No emulation or WASI publication.
    pub platform: Option<String>,
    /// Refresh registry bases even if a matching local reference exists.
    pub pull: bool,
    /// Execute RUN instructions without reading cached results; complete image
    /// checkpoints still refresh the local cache.
    pub no_cache: bool,
    /// Per-RUN VM vCPU count; must be nonzero.
    pub cpus: u8,
    /// Per-RUN total guest RAM in MiB; at least 16.
    pub memory_mib: u32,
    /// Enable the existing public IPv4 TCP/DNS profile; false omits the NIC.
    pub network: bool,
    /// Upper bound for each RUN, including VM startup and teardown.
    pub timeout: Duration,
    /// Suppress RUN output and build progress; callers can print only the image ID.
    pub quiet: bool,
    /// Optional new OCI image-layout tar file. Existing files are never overwritten.
    pub output: Option<PathBuf>,
}

/// Select the default definition without following a dangling Dockerfile link.
/// Only an absent Dockerfile permits falling back to Containerfile. Explicit
/// file paths must bypass this lookup.
pub fn default_file(context: &Path) -> PathBuf {
    let file = context.join("Dockerfile");
    match file.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => context.join("Containerfile"),
        _ => file,
    }
}

/// Validate an explicit build argument name, including bare names before
/// looking them up in the host environment.
pub fn validate_arg_name(key: &str) -> anyhow::Result<()> {
    ensure!(
        dockerfile::valid_variable(key),
        "invalid build argument name: {key}"
    );
    Ok(())
}

struct Inputs {
    context: PathBuf,
    recipe: dockerfile::Recipe,
    ignore: filesystem::Ignore,
}

/// Check local inputs, instruction syntax, stages and visible literal COPY sources.
/// Reads directory entries, not COPY payloads. Does not open storage, pull images,
/// run commands or write outputs. Store overlap, dynamic paths, named owner
/// lookup and the contents of previous stages require a real build.
pub fn check(options: &BuildOptions, ignore_file: Option<&Path>) -> anyhow::Result<()> {
    check_with_source(options, ignore_file, None, &BTreeMap::new())
}

/// Like [`check`], but an inline Dockerfile replaces the file on disk.
/// `options.file` then names the source in diagnostics only. Context ignore
/// rules still apply, without looking for a definition-specific ignore file.
/// Secret IDs map to regular, nonsymlink files. Check validates grants and
/// required RUN mounts without reading secret contents or creating links.
pub fn check_with_source(
    options: &BuildOptions,
    ignore_file: Option<&Path>,
    inline: Option<&str>,
    secrets: &BTreeMap<String, PathBuf>,
) -> anyhow::Result<()> {
    let Inputs {
        context,
        recipe,
        mut ignore,
    } = prepare(None, options, ignore_file, inline)?;
    mounts::validate(&recipe, secrets, &mut ignore)?;
    if recipe.local_sources.is_empty() {
        return Ok(());
    }
    let mut missing = BTreeMap::new();
    let mut patterns = vec![];
    for (line, source) in recipe.local_sources {
        // The base image may supply variables that are unknown until it is pulled.
        if source.contains('$') {
            continue;
        }
        let path = source.trim_matches('/');
        if let Some(pattern) = copy_pattern(path).with_context(|| {
            format!(
                "{:?} line {line}: invalid COPY pattern {source:?}",
                options.file
            )
        })? {
            patterns.push((line, source, pattern));
        } else {
            let relative: PathBuf = Path::new(path)
                .components()
                .filter(|c| !matches!(c, std::path::Component::CurDir))
                .collect();
            if !relative.as_os_str().is_empty() {
                missing.entry(relative).or_insert((line, source));
            }
        }
    }
    filesystem::inspect_context(&context, &ignore, &mut |path| {
        missing.remove(path);
        patterns.retain(|(_, _, pattern)| !pattern.is_match(path));
    })
    .with_context(|| format!("cannot inspect build context {context:?}"))?;
    if let Some((line, source)) = missing
        .into_values()
        .chain(patterns.into_iter().map(|(line, source, _)| (line, source)))
        .min_by_key(|(line, _)| *line)
    {
        bail!(
            "{:?} line {line} (COPY): source {source:?} is missing or excluded by ignore rules in {context:?}",
            options.file
        );
    }
    Ok(())
}

fn prepare(
    store: Option<&Store>,
    options: &BuildOptions,
    ignore_file: Option<&Path>,
    inline: Option<&str>,
) -> anyhow::Result<Inputs> {
    ensure!(options.cpus > 0, "build requires at least one vCPU");
    ensure!(
        options.memory_mib >= 16,
        "build requires at least 16 MiB of memory"
    );
    ensure!(!options.timeout.is_zero(), "build timeout must be positive");
    let wasi_check = store.is_none() && options.platform.as_deref() == Some("wasi/wasm");
    if !wasi_check && let Some(platform) = &options.platform {
        require_native_platform(platform)?;
    }
    for tag in &options.tags {
        validate_tag(tag)?;
    }
    for key in options.build_args.keys() {
        validate_arg_name(key)?;
    }
    ensure!(
        options.build_args.values().all(|v| !v.contains('\0')),
        "build argument contains NUL"
    );
    let context = options
        .context
        .canonicalize()
        .with_context(|| format!("cannot open local build context {:?}", options.context))?;
    ensure!(
        context.is_dir(),
        "build context is not a directory: {context:?}"
    );
    if let Some(store) = store {
        for authority in [
            &store.root,
            &store.images.root,
            &crate::host_transport::host_authority_root()?,
            &socket_directory()?,
        ] {
            ensure!(
                !context.starts_with(authority) && !authority.starts_with(&context),
                "build context overlaps private storage/control authority"
            );
        }
    }
    let file_text;
    let text = if let Some(text) = inline {
        ensure!(
            text.len() as u64 <= DEFINITION_LIMIT,
            "Dockerfile exceeds 16 MiB"
        );
        text
    } else {
        file_text = read_text(&options.file).with_context(|| {
            if options.file == options.context.join("Containerfile") {
                format!(
                    "cannot read Dockerfile or Containerfile at {:?}",
                    options.file
                )
            } else {
                format!("cannot read Dockerfile at {:?}", options.file)
            }
        })?;
        &file_text
    };
    let recipe = dockerfile::parse(text, &options.build_args, options.target.as_deref())
        .map_err(|error| anyhow::anyhow!("{:?}: {error:#}", options.file))?;
    if wasi_check {
        let target = recipe.stages.last().context("missing WASI output stage")?;
        ensure!(
            target.base == "scratch" && !target.steps.iter().any(|s| s.name == "RUN"),
            "wasi/wasm preflight requires a scratch output stage without RUN"
        );
    }
    let ignore = ignore_rules(
        &context,
        inline.is_none().then_some(&options.file),
        ignore_file,
    )?;
    Ok(Inputs {
        context,
        recipe,
        ignore,
    })
}

/// Build and register a native image using private overlays and fresh RUN VMs.
///
/// All writers exit and the VMM is reaped before COPY, export or publication.
/// Failure keeps prior tags unchanged; successful registry pulls may be retained.
/// Scratch and multi-stage builds, common configuration instructions and local
/// COPY are supported. RUN results containing sockets or FIFOs stay private
/// and uncached; COPY from that stage must not select those entries. Builds
/// export one flattened filesystem layer. Anonymous RUN cache mounts are
/// build-local; explicit IDs and locked/shared caches persist per context.
/// Non-local contexts, ADD, ONBUILD, bind mounts, implicit heredoc interpreters
/// and foreign execution are rejected.
/// `RUN <<END sh` and `RUN <<END bash` pass the script to the guest shell.
/// A linked COPY must have one source and a fresh destination. The calling binary
/// must dispatch [`super::internal_if_requested`] before ordinary startup.
pub fn build(store: &Store, options: &BuildOptions) -> anyhow::Result<Image> {
    build_with_format(store, options, ImageFormat::Oci, None)
}

/// Manifest and descriptor media types for the published image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    /// OCI image manifest, config and uncompressed layer.
    Oci,
    /// Docker schema 2 manifest, config and uncompressed layer.
    Docker,
}

/// Like [`build()`], with explicit publication format and optional ignore file.
/// An explicit ignore file replaces all defaults and must be readable, even
/// when outside the context. Errors before publication leave tags unchanged.
pub fn build_with_format(
    store: &Store,
    options: &BuildOptions,
    format: ImageFormat,
    ignore_file: Option<&Path>,
) -> anyhow::Result<Image> {
    build_with_source(
        store,
        options,
        format,
        ignore_file,
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
}

/// Build with the publication semantics of [`build_with_format`] and the
/// Dockerfile selection and ignore rules of [`check_with_source`].
/// Labels override the selected stage's image labels, not those of its bases.
/// Keys must be nonempty. Keys and values must not contain NUL.
/// Explicit secret files require hard-link access on the store filesystem.
/// Granted builds suppress RUN streams and bypass persistent caches. Only
/// trusted instructions should receive a grant: a RUN can copy or transmit data.
pub fn build_with_source(
    store: &Store,
    options: &BuildOptions,
    format: ImageFormat,
    ignore_file: Option<&Path>,
    inline: Option<&str>,
    labels: &BTreeMap<String, String>,
    secrets: &BTreeMap<String, PathBuf>,
) -> anyhow::Result<Image> {
    ensure!(
        labels
            .iter()
            .all(|(key, value)| !key.is_empty() && !key.contains('\0') && !value.contains('\0')),
        "invalid image label"
    );
    let Inputs {
        context,
        recipe,
        mut ignore,
    } = prepare(Some(store), options, ignore_file, inline)?;
    let identities = mounts::validate(&recipe, secrets, &mut ignore)?;
    let builds = store.root.join("builds");
    private_directory(&builds)?;
    let work = tempfile::Builder::new()
        .prefix("build-")
        .tempdir_in(&builds)?;
    let snapshot = work.path().join("context");
    let grants = mounts::pin(work.path(), secrets, &identities)?;
    // COPY --from only reads completed stages, not the local context.
    if !recipe.local_sources.is_empty() {
        filesystem::snapshot(&context, &snapshot, &ignore)?;
    }
    // Hold a shared lease until publication: prune cannot remove a live build's
    // checkpoints. Per-key locks serialize identical RUNs across builders.
    let builder = Builder {
        store,
        private: Store::open(work.path().join("store"))?,
        cache: cache::Cache::open(store)?,
        work: work.path(),
        snapshot,
        context,
        grants,
        options,
        globals: recipe.globals,
    };
    let _lease = builder.cache.lease(false)?;
    let mut stages = Vec::new();
    let target = recipe.stages.len();
    for (index, input) in recipe.stages.into_iter().enumerate() {
        if !input.needed {
            stages.push((input.name, None));
            continue;
        }
        let output_labels = (index + 1 == target).then_some(labels);
        let (name, built) = build_stage(&builder, input, &stages, output_labels)?;
        stages.push((name, Some(built)));
    }
    let mut result = stages
        .pop()
        .and_then(|(_, built)| built)
        .context("missing target stage")?
        .image()?;
    if format == ImageFormat::Docker {
        result.docker_manifest()?;
    }
    if let Some(output) = &options.output {
        export_layout(&result.layout, output)?;
    }
    publish(store, &result, &options.tags)
}

struct Builder<'a> {
    store: &'a Store,
    private: Store,
    cache: cache::Cache,
    work: &'a Path,
    snapshot: PathBuf,
    context: PathBuf,
    grants: BTreeMap<String, file_bind::Share>,
    options: &'a BuildOptions,
    globals: BTreeMap<String, String>,
}

fn build_stage(
    builder: &Builder<'_>,
    input: dockerfile::Stage,
    stages: &[(String, Option<Completed>)],
    output_labels: Option<&BTreeMap<String, String>>,
) -> anyhow::Result<(String, Completed)> {
    let options = builder.options;
    let cache = &builder.cache;
    let private = &builder.private;
    if !options.quiet {
        eprintln!(
            "[{} 1/{}] FROM {}",
            input.name,
            input.steps.len() + 1,
            input.from.value
        );
    }
    let from_line = || {
        format!(
            "{:?} line {} (FROM) in stage {}",
            options.file, input.from.line, input.name
        )
    };
    let base = if let Some(index) = stage_index(stages, &input.base) {
        stages[index]
            .1
            .as_ref()
            .context("missing base stage")?
            .image()
            .with_context(from_line)?
    } else if input.base == "scratch" {
        scratch(builder.work).with_context(from_line)?
    } else {
        base(builder.store, &input.base, options.pull).with_context(from_line)?
    };
    let mut chain = digest(&serde_json::to_vec(&json!([
        "pvisor-build-run-v2",
        base.image.digest,
        base.config,
        native_platform(),
        options.cpus,
        options.memory_mib,
        options.network,
        options.timeout
    ]))?);
    let mut args = base.args.clone();
    let mut stage =
        Stage::new(private.clone(), base, input.name.clone(), options).with_context(from_line)?;
    let total = input.steps.len() + 1;
    let mut cacheable = true;
    let mut last_output = None;
    for (index, instruction) in input.steps.into_iter().enumerate() {
        if !options.quiet {
            eprintln!(
                "[{} {}/{total}] {} {}",
                input.name,
                index + 2,
                instruction.name,
                instruction.value.lines().next().unwrap_or_default()
            );
        }
        let mut execute = |mut stage: Stage| -> anyhow::Result<Stage> {
            if instruction.name == "ARG" {
                instruction.apply_arg(&mut args, &options.build_args, &builder.globals)?;
                return Ok(stage);
            }
            let mut env = args.clone();
            env.extend(stage.image.env.clone());
            let copy = (instruction.name == "COPY")
                .then(|| copy_sources(&instruction.value, &env, &builder.snapshot, stages))
                .transpose()?;
            let inputs = copy
                .as_ref()
                .map(|copy| cache::fingerprint(&copy.root, &copy.selected))
                .transpose()?;
            chain = digest(&serde_json::to_vec(&json!([
                chain,
                instruction.name,
                instruction.value,
                args,
                inputs
            ]))?);
            match instruction.name.as_str() {
                "RUN" => {
                    let (command, targets) = dockerfile::run_arguments(&instruction.value)?;
                    if targets.iter().any(|m| {
                        matches!(
                            m.source,
                            dockerfile::RunSource::Cache {
                                persistent_id: Some(_)
                            }
                        )
                    }) {
                        chain = digest(&serde_json::to_vec(&(&chain, &builder.context))?);
                    }
                    let persist = cacheable && builder.grants.is_empty();
                    let _key = persist.then(|| cache.key_lock(&chain)).transpose()?;
                    if persist
                        && !options.no_cache
                        && let Some(built) = cache.load(&chain, builder.work)?
                    {
                        if !options.quiet {
                            eprintln!("Using cache");
                        }
                        let name = stage.name.clone();
                        let cmd_set = stage.cmd_set;
                        chain = digest(&serde_json::to_vec(&json!([chain, built.image.digest]))?);
                        stage = Stage::new(private.clone(), built, name, options)?;
                        stage.cmd_set = cmd_set;
                        return Ok(stage);
                    }
                    let argv = if command.starts_with('[') {
                        words(command)?
                    } else {
                        let mut a = stage.shell()?;
                        a.push(command.to_owned());
                        a
                    };
                    stage.run(argv, &env, builder, targets)?;
                    if !cacheable {
                        return Ok(stage);
                    }
                    let name = stage.name.clone();
                    let cmd_set = stage.cmd_set;
                    let output = stage.finish(builder.work, args.clone())?;
                    let Completed::Image(built) = output else {
                        // No complete digest for the next cache key. Subsequent
                        // RUNs must see the original overlay, including IPC nodes.
                        cacheable = false;
                        if index + 2 == total {
                            last_output = Some(output);
                        }
                        return Ok(stage);
                    };
                    if persist {
                        cache.save(&chain, &built)?;
                    }
                    chain = digest(&serde_json::to_vec(&json!([chain, built.image.digest]))?);
                    let mut resumed = Stage::new(private.clone(), *built, name, options)?;
                    resumed.cmd_set = cmd_set;
                    stage = resumed;
                }
                "COPY" => stage.copy(copy.context("missing COPY inputs")?)?,
                "ENV" => {
                    for (k, v) in dockerfile::assignments(&instruction.value, &env)? {
                        stage.image.env.insert(k, v);
                    }
                    stage.update_env();
                }
                "LABEL" => {
                    for word in expanded_words(&instruction.value, &env)? {
                        let (k, v) = word.split_once('=').context("LABEL requires key=value")?;
                        stage.config["Labels"][k] = v.into();
                    }
                }
                "WORKDIR" => {
                    stage.checkpoint = None;
                    let value = expanded_words(&instruction.value, &env)?.join(" ");
                    let path = filesystem::path(&value, &stage.image.cwd)?;
                    filesystem::mkdir(&stage.core()?, &path)?;
                    stage.image.cwd = Path::new("/").join(path);
                    stage.config["WorkingDir"] =
                        stage.image.cwd.to_string_lossy().into_owned().into();
                }
                "USER" => {
                    stage.image.user = expanded_words(&instruction.value, &env)?.join(" ");
                    stage.config["User"] = stage.image.user.clone().into();
                }
                "CMD" | "ENTRYPOINT" | "SHELL" => {
                    let json_form = instruction.value.starts_with('[');
                    let argv = if json_form {
                        words(&instruction.value)?
                    } else {
                        let mut a = stage.shell()?;
                        a.push(instruction.value.clone());
                        a
                    };
                    if instruction.name == "CMD" {
                        stage.cmd_set = true;
                        stage.image.cmd = argv.clone();
                        stage.config["Cmd"] = json!(argv);
                    } else if instruction.name == "ENTRYPOINT" {
                        stage.image.entrypoint = argv.clone();
                        stage.config["Entrypoint"] = json!(argv);
                        if !stage.cmd_set {
                            stage.image.cmd.clear();
                            stage.config["Cmd"] = json!([]);
                        }
                    } else {
                        stage.config["Shell"] = json!(argv);
                    }
                }
                "EXPOSE" => {
                    for port in dockerfile::exposed_ports(&instruction.value, &env)? {
                        stage.config["ExposedPorts"][&port] = json!({});
                    }
                }
                "VOLUME" => {
                    for path in expanded_words(&instruction.value, &env)? {
                        ensure!(
                            Path::new(&path).is_absolute(),
                            "VOLUME requires absolute paths"
                        );
                        stage.config["Volumes"][&path] = json!({});
                        stage.image.volumes.push(path.into());
                    }
                }
                "STOPSIGNAL" => {
                    let value = expand(&instruction.value, &env)?;
                    stage.image.stop_signal = value.parse_signal()?;
                    stage.config["StopSignal"] = value.into();
                }
                "HEALTHCHECK" => {
                    stage.config["Healthcheck"] = health_declaration(&instruction.value)?;
                    health::resolve(
                        &json!({"config":stage.config}),
                        health::Overrides::default(),
                    )?;
                }
                _ => unreachable!(),
            }
            Ok(stage)
        };
        stage = execute(stage).with_context(|| {
            format!(
                "{:?} line {} ({}) in stage {}",
                options.file, instruction.line, instruction.name, input.name
            )
        })?;
    }
    // Publication labels must not change the cache keys of preceding RUN steps.
    if let Some(labels) = output_labels {
        for (key, value) in labels {
            stage.config["Labels"][key] = value.as_str().into();
        }
    }
    let output = match last_output {
        Some(output) => output,
        None => stage.finish(builder.work, args)?,
    };
    Ok((input.name, output))
}

fn health_declaration(text: &str) -> anyhow::Result<Value> {
    let mut rest = text.trim();
    let mut declaration = serde_json::Map::new();
    while rest.starts_with("--") {
        let (option, next) = rest
            .split_once(char::is_whitespace)
            .context("HEALTHCHECK needs CMD or NONE")?;
        let (key, value) = option
            .split_once('=')
            .context("HEALTHCHECK options require --key=value")?;
        let (field, number) = match key {
            "--retries" => {
                let retries: u32 = value.parse().context("invalid HEALTHCHECK retries")?;
                ensure!(retries > 0, "HEALTHCHECK retries must be positive");
                ("Retries", u64::from(retries))
            }
            "--interval" | "--timeout" | "--start-period" | "--start-interval" => {
                let ms = compose::milliseconds(value)?;
                ensure!(
                    key == "--start-period" || ms > 0,
                    "HEALTHCHECK timing must be positive"
                );
                let field = match key {
                    "--interval" => "Interval",
                    "--timeout" => "Timeout",
                    "--start-period" => "StartPeriod",
                    _ => "StartInterval",
                };
                (
                    field,
                    ms.checked_mul(1_000_000)
                        .context("HEALTHCHECK timing overflow")?,
                )
            }
            _ => bail!("unsupported HEALTHCHECK option: {key}"),
        };
        declaration.insert(field.into(), json!(number));
        rest = next.trim_start();
    }
    if rest == "NONE" {
        ensure!(
            declaration.is_empty(),
            "HEALTHCHECK NONE cannot have timing options"
        );
        declaration.insert("Test".into(), json!(["NONE"]));
    } else {
        let body = rest
            .strip_prefix("CMD")
            .filter(|body| body.starts_with(char::is_whitespace))
            .context("HEALTHCHECK requires CMD or NONE")?
            .trim_start();
        ensure!(!body.is_empty(), "HEALTHCHECK CMD needs a command");
        let test = if body.starts_with('[') {
            let mut args = vec!["CMD".to_owned()];
            args.extend(serde_json::from_str::<Vec<String>>(body)?);
            args
        } else {
            vec!["CMD-SHELL".into(), body.into()]
        };
        declaration.insert("Test".into(), json!(test));
    }
    Ok(Value::Object(declaration))
}

fn ignore_rules(
    context: &Path,
    file: Option<&Path>,
    explicit: Option<&Path>,
) -> anyhow::Result<filesystem::Ignore> {
    let read = |path: &Path| {
        let rules = read_text(path)
            .with_context(|| format!("cannot read ignore file {}", path.display()))?;
        filesystem::Ignore::new(&rules)
            .with_context(|| format!("invalid ignore file {}", path.display()))
    };
    if let Some(path) = explicit {
        return read(path);
    }
    let specific = file.map(|file| {
        let mut path = file.as_os_str().to_owned();
        path.push(".dockerignore");
        PathBuf::from(path)
    });
    let mut defaults = [
        context.join(".dockerignore"),
        context.join(".containerignore"),
    ];
    if file.is_some_and(|file| file.ends_with("Containerfile")) {
        defaults.reverse();
    }
    for path in specific.into_iter().chain(defaults) {
        match path.symlink_metadata() {
            Ok(_) => return read(&path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
    }
    filesystem::Ignore::new("")
}

const DEFINITION_LIMIT: u64 = 16 * 1024 * 1024;

fn read_text(path: &Path) -> io::Result<String> {
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let metadata = input.metadata()?;
    if !metadata.is_file() || metadata.len() > DEFINITION_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "build definition must be a regular file of at most 16 MiB",
        ));
    }
    read_definition(input)
}

/// Read one UTF-8 Dockerfile, rejecting invalid text or more than 16 MiB.
/// Stops at EOF or after reading one byte beyond the limit.
pub fn read_definition(input: impl Read) -> io::Result<String> {
    let mut bytes = Vec::new();
    input.take(DEFINITION_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > DEFINITION_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "build definition exceeds 16 MiB",
        ));
    }
    String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn stage_index(stages: &[(String, Option<Completed>)], name: &str) -> Option<usize> {
    dockerfile::stage_index(stages.iter().map(|(n, _)| n.as_str()), name)
}
pub(super) fn validate_tag(tag: &str) -> anyhow::Result<()> {
    let (name, suffix) = tag
        .rsplit_once(':')
        .filter(|(_, t)| !t.contains('/'))
        .map_or((tag, None), |(n, t)| (n, Some(t)));
    ensure!(
        !name.is_empty() && name.len() <= 255 && !name.contains('@'),
        "invalid build tag {tag}"
    );
    if let Some(suffix) = suffix {
        ensure!(
            !suffix.is_empty()
                && suffix.len() <= 128
                && !suffix.starts_with(['.', '-'])
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
            "invalid build tag {tag}"
        );
    }
    for (index, part) in name.split('/').enumerate() {
        ensure!(
            !part.is_empty()
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && part.as_bytes().last().unwrap().is_ascii_alphanumeric()
                && part.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || b"._-".contains(&b)
                    || index == 0 && b == b':'),
            "invalid build tag {tag}"
        );
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum BuildSource {
    Temporary { root: PathBuf },
    Pooled { cache: CachedImage },
}
impl BuildSource {
    fn temporary_root(&self) -> anyhow::Result<&Path> {
        match self {
            Self::Temporary { root } => Ok(root),
            Self::Pooled { .. } => bail!("build output is not a temporary working tree"),
        }
    }
}

type BuildImage = Image<BuildSource>;

fn open_build_image(store: &Store, image: &BuildImage) -> anyhow::Result<ImageRoot> {
    match &image.cache {
        BuildSource::Pooled { cache } => store.open_cached(cache, &image.digest, &image.platform),
        BuildSource::Temporary { root } => {
            let root = root.canonicalize()?;
            let work = store
                .root
                .parent()
                .context("build store has no workspace")?;
            ensure!(
                root.starts_with(work) && root != work,
                "build lower escapes its workspace"
            );
            ensure!(
                fs::symlink_metadata(&root)?.is_dir(),
                "build lower is not a directory"
            );
            Ok(ImageRoot {
                root,
                _owner: None,
                _import_lease: None,
                native_lower_immutable: false,
            })
        }
    }
}

pub(super) fn run_internal(store: &Store, id: &str, generation: &str) -> anyhow::Result<()> {
    ensure!(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid build instance ID"
    );
    let instance: Instance<BuildSource> = store
        .load_instance(id)?
        .context("build Session disappeared")?;
    ensure!(
        instance.schema == 1 && instance.id == id && instance.generation == generation,
        "stale build instance"
    );
    #[cfg(target_os = "linux")]
    let lower = match ImageRoot::inherited()? {
        Some(image) => image,
        None => open_build_image(store, &instance.image)?,
    };
    #[cfg(not(target_os = "linux"))]
    let lower = open_build_image(store, &instance.image)?;
    super::run_vm(store, instance, lower, GuestKernel::selected()?)
}

#[derive(Clone)]
struct Built {
    image: BuildImage,
    config: Value,
    layout: PathBuf,
    args: BTreeMap<String, String>,
}

enum Completed {
    Image(Box<Built>),
    CopyOnly { root: PathBuf, ipc: Vec<PathBuf> },
}

impl Completed {
    fn image(&self) -> anyhow::Result<Built> {
        match self {
            Self::Image(built) => Ok((**built).clone()),
            Self::CopyOnly { ipc, .. } => {
                bail!("unsupported image special file: {}", ipc[0].display())
            }
        }
    }

    fn copy_tree(&self) -> anyhow::Result<(&Path, &[PathBuf])> {
        match self {
            Self::Image(built) => Ok((built.image.cache.temporary_root()?, &[])),
            Self::CopyOnly { root, ipc } => Ok((root, ipc)),
        }
    }
}

fn scratch(work: &Path) -> anyhow::Result<Built> {
    let root = work.join(format!("scratch-{}", uuid()));
    fs::create_dir(&root)?;
    filesystem::set_identity(&root, 0, 0, 0o755)?;
    Ok(Built {
        image: Image {
            reference: "scratch".into(),
            id: String::new(),
            digest: String::new(),
            platform: native_platform(),
            cache: BuildSource::Temporary { root },
            env: BTreeMap::new(),
            entrypoint: vec![],
            cmd: vec![],
            cwd: "/".into(),
            user: String::new(),
            stop_signal: 15,
            volumes: vec![],
            created_ms: 0,
        },
        config: json!({}),
        layout: PathBuf::new(),
        args: BTreeMap::new(),
    })
}
fn base(store: &Store, reference: &str, pull: bool) -> anyhow::Result<Built> {
    let image = if !pull && let Some(image) = store.local_image(reference)? {
        image
    } else {
        store.pull(reference)?
    };
    require_native_platform(&image.platform)?;
    let config_path = store.image_config_path(&image)?;
    let bytes = fs::read(config_path)?;
    ensure!(
        digest(&bytes) == image.id,
        "pooled image config digest mismatch"
    );
    let document = serde_json::from_slice::<Value>(&bytes)?;
    let mut config = document["config"].clone();
    if !config.is_object() {
        config = json!({});
    }
    ensure!(
        config["OnBuild"].as_array().is_none_or(Vec::is_empty),
        "base image ONBUILD triggers are not supported"
    );
    Ok(Built {
        image: image.map_cache(|cache| BuildSource::Pooled { cache }),
        config,
        layout: PathBuf::new(),
        args: BTreeMap::new(),
    })
}

struct Stage {
    store: Store,
    instance: Instance<BuildSource>,
    image: BuildImage,
    config: Value,
    name: String,
    cmd_set: bool,
    lower: ImageRoot,
    // A sealed filesystem can be reused for metadata-only changes and final
    // publication; do not flatten/reimport it a second time after a RUN.
    checkpoint: Option<Built>,
}
fn run_output(command: &mut Command, quiet: bool) -> io::Result<Option<io::PipeReader>> {
    if quiet {
        command.stdout(Stdio::null()).stderr(Stdio::null());
        return Ok(None);
    }
    // The guest requires both named ports. A TTY would select the unnamed console.
    let (reader, writer) = io::pipe()?;
    command.stdout(writer.try_clone()?).stderr(writer);
    Ok(Some(reader))
}

impl Stage {
    fn new(
        store: Store,
        base: Built,
        name: String,
        options: &BuildOptions,
    ) -> anyhow::Result<Self> {
        let image_root = open_build_image(&store, &base.image)?;
        let id = format!("{}{}", uuid(), uuid());
        let directory = store.directory(&id);
        private_directory(&directory)?;
        for name in ["upper", "work"] {
            private_directory(&directory.join(name))?;
        }
        let config = Create {
            name: None,
            image: base.image.reference.clone(),
            platform: None,
            command: vec![],
            entrypoint: Some(String::new()),
            env: BTreeMap::new(),
            unset_env: vec![],
            cwd: None,
            user: None,
            mounts: vec![],
            ports: vec![],
            cpus: options.cpus,
            memory_mib: options.memory_mib,
            memory_pool: None,
            managed_memory: false,
            shared_kernel_base: None,
            auto_remove: false,
            interactive: false,
            tty: None,
            network: options.network,
            linux: LinuxGuestOptions::default(),
            peers: None,
            network_name: None,
            ipv4_address: None,
            labels: BTreeMap::new(),
            restart: RestartPolicy::No,
            stop_signal: None,
            stop_timeout_ms: 10_000,
            healthcheck: None,
            no_healthcheck: false,
            branchable: false,
            versioned: false,
        };
        let profile = ContainerProfile {
            workspace_seed: None,
            name: format!("build_{}", uuid()),
            image: base.image.clone(),
            config,
            network_id: None,
            published_ports: Vec::new(),
            argv: vec![],
            env: BTreeMap::new(),
            cwd: base.image.cwd.clone(),
            user: base.image.user.clone(),
            started_ms: 0,
            exit_code: None,
            created_ms: crate::unix_now_ms(),
            compose: None,
            restart_count: 0,
        };
        let instance = ContainerSession::created(&store, id, profile)?.publish()?;
        let stage = Self {
            store,
            instance,
            checkpoint: (!base.layout.as_os_str().is_empty()).then(|| base.clone()),
            image: base.image,
            config: base.config,
            name,
            cmd_set: false,
            lower: image_root,
        };
        stage.core()?;
        let upper = stage.store.directory(&stage.instance.id).join("upper");
        fs::set_permissions(&upper, fs::Permissions::from_mode(0o700))?;
        // Enable virtual COPY ownership in RUN even when no resolver layer is attached.
        let root = stage.lower.rootfs();
        let (uid, gid, mode) = filesystem::identity(root, &fs::symlink_metadata(root)?)?;
        pvisor_overlay_core::sys::set_xattr(
            &upper,
            std::ffi::OsStr::new("user.containers.override_stat"),
            format!("{uid}:{gid}:0{mode:o}").as_bytes(),
            0,
        )?;
        Ok(stage)
    }
    fn core(&self) -> anyhow::Result<OverlayCore> {
        let d = self.store.directory(&self.instance.id);
        Ok(OverlayCore::new(
            vec![self.lower.rootfs().to_owned()],
            d.join("upper"),
            Some(d.join("work")),
        )?)
    }
    fn shell(&self) -> anyhow::Result<Vec<String>> {
        if self.config["Shell"].is_array() {
            let shell: Vec<String> = serde_json::from_value(self.config["Shell"].clone())?;
            ensure!(!shell.is_empty(), "invalid base image shell");
            Ok(shell)
        } else {
            Ok(vec!["/bin/sh".into(), "-c".into()])
        }
    }
    fn update_env(&mut self) {
        self.config["Env"] = json!(
            self.image
                .env
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
        );
    }
    fn run(
        &mut self,
        argv: Vec<String>,
        env: &BTreeMap<String, String>,
        builder: &Builder<'_>,
        targets: Vec<dockerfile::RunMount<'_>>,
    ) -> anyhow::Result<()> {
        let options = builder.options;
        self.checkpoint = None;
        ensure!(!argv.is_empty(), "RUN has no command");
        let mut session = self.store.selected_session(&self.instance)?;
        let profile = session.container_profile_mut()?;
        profile.argv = argv;
        profile.env.clone_from(env);
        profile
            .env
            .entry("PATH".into())
            .or_insert_with(|| DEFAULT_GUEST_PATH.into());
        profile.cwd.clone_from(&self.image.cwd);
        profile.user.clone_from(&self.image.user);
        let (mounts, _locks) = mounts::resolve(builder, targets)?;
        let placeholders = if builder.grants.is_empty() {
            Vec::new()
        } else {
            mounts::placeholders(&self.core()?, &mounts)?
        };
        profile.config.mounts = mounts;
        self.instance = session.transition(Transition::Start)?.publish()?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("--pvisor-internal-docker-build-vm")
            .arg(&self.store.root)
            .arg(&self.instance.id)
            .arg(&self.instance.generation)
            .stdin(Stdio::piped());
        let output = run_output(&mut command, options.quiet || !builder.grants.is_empty())?;
        // No detached owner: closing this frontend's pipe also kills the VMM on SIGKILL.
        let (_network, mut child) = spawn_vm(
            command,
            &self.instance,
            Default::default(),
            #[cfg(target_os = "linux")]
            Some(&mut self.lower),
        )?;
        let relay = output
            .map(|mut reader| {
                std::thread::Builder::new().spawn(move || io::copy(&mut reader, &mut io::stderr()))
            })
            .transpose()?;
        let deadline = Instant::now()
            .checked_add(options.timeout)
            .context("RUN timeout is too large")?;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            ensure!(Instant::now() < deadline, "RUN exceeded its time budget");
            std::thread::sleep(Duration::from_millis(10));
        };
        if let Some(relay) = relay {
            relay
                .join()
                .map_err(|_| anyhow::anyhow!("RUN output relay panicked"))??;
        }
        let code = status.code().unwrap_or(128 + status.signal().unwrap_or(9));
        self.instance = self
            .store
            .selected_session(&self.instance)?
            .transition(Transition::Exit(code))?
            .publish()?;
        ensure!(status.success(), "RUN exited with status {}", code);
        if !placeholders.is_empty() {
            mounts::cleanup(&self.core()?, &placeholders)?;
        }
        Ok(())
    }
    fn copy(&mut self, inputs: CopySources) -> anyhow::Result<()> {
        self.checkpoint = None;
        let CopySources {
            root,
            selected,
            destination,
            owner,
            mode,
            link,
        } = inputs;
        let core = self.core()?;
        let owner = owner.resolve(&core)?;
        let target = filesystem::path(&destination, &self.image.cwd)?;
        let target = if link {
            // A flattened image can represent a linked copy into a fresh tree,
            // but cannot merge it by traversing the previous layer's symlinks.
            ensure!(
                selected.len() == 1 && !target.as_os_str().is_empty(),
                "COPY --link requires one source and a fresh destination"
            );
            let mut prefix = PathBuf::new();
            for part in target.components() {
                prefix.push(part);
                if let Some(entry) = core.resolve_checked(&prefix)? {
                    ensure!(
                        prefix != target && fs::symlink_metadata(entry.path)?.is_dir(),
                        "COPY --link requires a fresh destination without symlinks"
                    );
                }
            }
            target
        } else {
            filesystem::resolve(&core, &target, true)?
        };
        let is_dir = destination.ends_with('/')
            || core
                .resolve_checked(&target)?
                .is_some_and(|e| fs::symlink_metadata(e.path).is_ok_and(|m| m.is_dir()));
        ensure!(
            selected.len() == 1 || is_dir,
            "multiple COPY sources require directory destination ending in /"
        );
        let mut links = BTreeMap::new();
        for source in selected {
            let full = root.join(&source);
            let metadata = fs::symlink_metadata(&full)
                .context("COPY source is missing or excluded by .dockerignore")?;
            let dest = if metadata.is_dir() {
                target.clone()
            } else if is_dir {
                target.join(source.file_name().context("invalid COPY source")?)
            } else {
                target.clone()
            };
            filesystem::copy(&core, &full, &dest, owner, mode, &mut links)?;
        }
        Ok(())
    }
    fn finish(&self, work: &Path, args: BTreeMap<String, String>) -> anyhow::Result<Completed> {
        if let Some(mut built) = self.checkpoint.clone()
            && self.config == built.config
        {
            built.args = args;
            return Ok(Completed::Image(Box::new(built)));
        }
        let directory = work.join(format!("image-{}", uuid()));
        fs::create_dir(&directory)?;
        fs::create_dir_all(directory.join("blobs/sha256"))?;
        let layer = directory.join("layer.tar");
        if let Some(built) = &self.checkpoint {
            let config: Value = serde_json::from_reader(File::open(
                built.layout.join("blobs/sha256").join(&built.image.id[7..]),
            )?)?;
            let digest = config["rootfs"]["diff_ids"][0]
                .as_str()
                .context("missing sealed layer")?;
            fs::hard_link(built.layout.join("blobs/sha256").join(&digest[7..]), &layer)?;
        } else {
            let ipc = filesystem::export_stage(&self.core()?, &layer)?;
            if !ipc.is_empty() {
                let root = directory.join("rootfs");
                fs::create_dir(&root)?;
                import_layer(&layer, &root)?;
                return Ok(Completed::CopyOnly { root, ipc });
            }
        }
        let layer_digest = file_digest(&layer)?;
        let size = fs::metadata(&layer)?.len();
        fs::rename(
            &layer,
            directory.join("blobs/sha256").join(&layer_digest[7..]),
        )?;
        let arch = native_platform();
        let arch = arch.strip_prefix("linux/").unwrap();
        let config = json!({"architecture":arch,"os":"linux","config":self.config,"rootfs":{"type":"layers","diff_ids":[layer_digest]},"history":[{"created_by":"pvisor build (flattened VM overlay)"}]});
        let config_desc = blob(
            &directory,
            &config,
            "application/vnd.oci.image.config.v1+json",
        )?;
        let manifest = json!({"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":config_desc,"layers":[{"mediaType":"application/vnd.oci.image.layer.v1.tar","digest":layer_digest,"size":size}]});
        let manifest_desc = blob(
            &directory,
            &manifest,
            "application/vnd.oci.image.manifest.v1+json",
        )?;
        fs::write(
            directory.join("oci-layout"),
            b"{\"imageLayoutVersion\":\"1.0.0\"}",
        )?;
        fs::write(
            directory.join("index.json"),
            serde_json::to_vec(&json!({"schemaVersion":2,"manifests":[manifest_desc]}))?,
        )?;
        let rootfs = if let Some(built) = &self.checkpoint {
            built.image.cache.temporary_root()?.to_owned()
        } else {
            let rootfs = directory.join("rootfs");
            fs::create_dir(&rootfs)?;
            import_layer(
                &directory.join("blobs/sha256").join(&layer_digest[7..]),
                &rootfs,
            )?;
            rootfs
        };
        let mut image = self.image.clone();
        image.id = config_desc["digest"].as_str().unwrap().into();
        image.digest = manifest_desc["digest"].as_str().unwrap().into();
        image.cache = BuildSource::Temporary { root: rootfs };
        image.created_ms = crate::unix_now_ms();
        Ok(Completed::Image(Box::new(Built {
            image,
            config: self.config.clone(),
            layout: directory,
            args,
        })))
    }
}

struct CopySources {
    root: PathBuf,
    selected: Vec<PathBuf>,
    destination: String,
    owner: CopyOwner,
    mode: Option<u32>,
    link: bool,
}

#[derive(Default)]
struct CopyOwner {
    user: String,
    group: Option<String>,
}

impl CopyOwner {
    fn parse(value: &str) -> anyhow::Result<Self> {
        let (user, group) = value
            .split_once(':')
            .map_or((value, None), |(u, g)| (u, Some(g)));
        for part in std::iter::once(user).chain(group) {
            ensure!(
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)),
                "invalid COPY --chown user or group"
            );
            if part.bytes().all(|c| c.is_ascii_digit()) {
                part.parse::<u32>()
                    .context("invalid COPY --chown numeric ID")?;
            }
        }
        Ok(Self {
            user: user.into(),
            group: group.map(str::to_owned),
        })
    }

    fn resolve(self, core: &OverlayCore) -> anyhow::Result<(u32, u32)> {
        if self.user.is_empty() {
            return Ok((0, 0));
        }
        let uid = filesystem::account_id(core, "etc/passwd", &self.user)?;
        let gid = match self.group {
            Some(group) => filesystem::account_id(core, "etc/group", &group)?,
            None => uid,
        };
        Ok((uid, gid))
    }
}

struct CopyArguments {
    from: Option<String>,
    paths: Vec<String>,
    destination: String,
    owner: CopyOwner,
    mode: Option<u32>,
    link: bool,
}

// Before the base image is available, check literal flags and operand syntax.
// The executor also checks values expanded from the stage environment.
fn copy_arguments(
    value: &str,
    env: Option<&BTreeMap<String, String>>,
) -> anyhow::Result<CopyArguments> {
    let mut rest = value;
    let mut from = None;
    let mut owner = CopyOwner::default();
    let mut mode = None;
    let mut link = false;
    while rest.starts_with("--") {
        let (flag, next) = rest
            .split_once(char::is_whitespace)
            .context("COPY has no source")?;
        let (key, val) = if flag == "--link" {
            (flag, "true")
        } else {
            flag.split_once('=').context("COPY flags require =value")?
        };
        let val = match env {
            Some(env) => expand(val, env)?,
            None => val.to_owned(),
        };
        match key {
            "--link" => link = val.parse().context("COPY --link expects true or false")?,
            "--from" => from = Some(val),
            "--chmod" | "--chown" if env.is_none() && val.contains('$') => {}
            "--chmod" => {
                let parsed =
                    u32::from_str_radix(&val, 8).context("COPY --chmod requires an octal mode")?;
                ensure!(parsed <= 0o7777, "invalid COPY mode");
                mode = Some(parsed);
            }
            "--chown" => owner = CopyOwner::parse(&val)?,
            _ => bail!("unsupported COPY flag {key}"),
        }
        rest = next.trim_start();
    }
    let mut paths = match env {
        Some(env) => expanded_words(rest, env)?,
        None => words(rest)?,
    };
    ensure!(paths.len() >= 2, "COPY requires sources and destination");
    let destination = paths.pop().unwrap();
    ensure!(!link || paths.len() == 1, "COPY --link requires one source");
    for source in &paths {
        ensure!(
            !Path::new(source)
                .components()
                .any(|c| c == std::path::Component::ParentDir),
            "COPY source escapes context"
        );
    }
    Ok(CopyArguments {
        from,
        paths,
        destination,
        owner,
        mode,
        link,
    })
}

fn copy_pattern(source: &str) -> anyhow::Result<Option<globset::GlobMatcher>> {
    if !source.contains(['*', '?', '[']) {
        return Ok(None);
    }
    let glob = globset::GlobBuilder::new(source.trim_start_matches("./"))
        .literal_separator(true)
        .build()?;
    Ok(Some(glob.compile_matcher()))
}

// Hashing must never traverse a source symlink that COPY itself would reject.
fn copy_sources(
    value: &str,
    env: &BTreeMap<String, String>,
    context: &Path,
    stages: &[(String, Option<Completed>)],
) -> anyhow::Result<CopySources> {
    let CopyArguments {
        from,
        paths,
        destination,
        owner,
        mode,
        link,
    } = copy_arguments(value, Some(env))?;
    let (root, ipc): (_, &[PathBuf]) = if let Some(from) = from {
        let index =
            stage_index(stages, &from).context("COPY --from must name a completed stage")?;
        stages[index]
            .1
            .as_ref()
            .context("missing COPY stage")?
            .copy_tree()?
    } else {
        (context, &[])
    };
    fn scan(
        root: &Path,
        rel: &Path,
        pattern: &globset::GlobMatcher,
        out: &mut Vec<PathBuf>,
    ) -> anyhow::Result<()> {
        let mut entries = fs::read_dir(root.join(rel))?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = rel.join(entry.file_name());
            if pattern.is_match(&p) {
                out.push(p);
            } else if entry.file_type()?.is_dir() {
                scan(root, &p, pattern, out)?;
            }
        }
        Ok(())
    }
    let mut selected = Vec::new();
    for source in paths {
        let source = source.trim_start_matches('/').trim_end_matches('/');
        if let Some(pattern) = copy_pattern(source)? {
            ensure!(
                !ipc.iter().any(|p| pattern.is_match(p)),
                "COPY special files unsupported"
            );
            let before = selected.len();
            scan(root, Path::new(""), &pattern, &mut selected)?;
            ensure!(
                selected.len() > before,
                "COPY source pattern {source:?} matched no files"
            );
        } else {
            selected.push(
                Path::new(source)
                    .components()
                    .filter(|c| !matches!(c, std::path::Component::CurDir))
                    .collect(),
            );
        }
    }
    for source in &selected {
        ensure!(
            !ipc.iter().any(|p| p.starts_with(source)),
            "COPY special files unsupported"
        );
        let mut prefix = root.to_owned();
        for component in source.components() {
            prefix.push(component.as_os_str());
            if prefix != root.join(source) {
                ensure!(
                    fs::symlink_metadata(&prefix)?.is_dir(),
                    "COPY source traverses a symlink or non-directory"
                );
            }
        }
        fs::symlink_metadata(root.join(source)).with_context(|| {
            format!("COPY source {source:?} is missing or excluded by ignore rules")
        })?;
    }
    Ok(CopySources {
        root: root.to_owned(),
        selected,
        destination,
        owner,
        mode,
        link,
    })
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(bytes)))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn file_digest(path: &Path) -> anyhow::Result<String> {
    let mut input = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("sha256:{}", hex(&hash.finalize())))
}
fn blob(root: &Path, value: &Value, media: &str) -> anyhow::Result<Value> {
    let bytes = serde_json::to_vec(value)?;
    let digest = digest(&bytes);
    fs::write(root.join("blobs/sha256").join(&digest[7..]), &bytes)?;
    Ok(json!({"mediaType":media,"digest":digest,"size":bytes.len()}))
}

fn import_layer(layer: &Path, root: &Path) -> anyhow::Result<()> {
    crate::image::oci::apply_layer(layer, "application/vnd.oci.image.layer.v1.tar", root)?;
    let mut directories = Vec::new();
    for entry in tar::Archive::new(File::open(layer)?).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let path = root.join(path);
        let metadata = fs::symlink_metadata(&path)?;
        filesystem::set_identity(
            &path,
            u32::try_from(entry.header().uid()?)?,
            u32::try_from(entry.header().gid()?)?,
            entry.header().mode()?,
        )?;
        if let Some(pax) = entry.pax_extensions()? {
            for attr in pax {
                let attr = attr?;
                if let Some(key) = attr.key()?.strip_prefix("SCHILY.xattr.") {
                    pvisor_overlay_core::sys::set_xattr(
                        &path,
                        std::ffi::OsStr::new(key),
                        attr.value_bytes(),
                        0,
                    )?;
                }
            }
        }
        if !metadata.file_type().is_symlink() {
            let time = fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(entry.header().mtime()?));
            if metadata.is_dir() {
                directories.push((path, time));
            } else {
                File::open(&path)?.set_times(time)?;
            }
        }
    }
    for (path, time) in directories.into_iter().rev() {
        File::open(path)?.set_times(time)?;
    }
    Ok(())
}
impl Built {
    // RUN checkpoints stay OCI. Only the selected stage gets a new manifest.
    fn docker_manifest(&mut self) -> anyhow::Result<()> {
        const MEDIA: &str = "application/vnd.docker.distribution.manifest.v2+json";
        let old = self
            .layout
            .join("blobs/sha256")
            .join(&self.image.digest[7..]);
        let mut manifest: Value = serde_json::from_reader(File::open(&old)?)?;
        manifest["mediaType"] = MEDIA.into();
        manifest["config"]["mediaType"] = "application/vnd.docker.container.image.v1+json".into();
        manifest["layers"][0]["mediaType"] = "application/vnd.docker.image.rootfs.diff.tar".into();
        let descriptor = blob(&self.layout, &manifest, MEDIA)?;
        self.image.digest = descriptor["digest"]
            .as_str()
            .context("missing manifest digest")?
            .into();
        fs::write(
            self.layout.join("index.json"),
            serde_json::to_vec(&json!({"schemaVersion":2,"manifests":[descriptor]}))?,
        )?;
        fs::remove_file(old)?;
        Ok(())
    }
}

fn export_layout(layout: &Path, output: &Path) -> anyhow::Result<()> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temporary = tempfile::NamedTempFile::new_in(parent)?;
    let mut tar = tar::Builder::new(temporary.reopen()?);
    tar.append_path_with_name(layout.join("oci-layout"), "oci-layout")?;
    tar.append_path_with_name(layout.join("index.json"), "index.json")?;
    tar.append_dir_all("blobs", layout.join("blobs"))?;
    tar.finish()?;
    drop(tar);
    temporary.as_file().sync_all()?;
    temporary.persist_noclobber(output)?;
    Persistence::sync_directory(parent)?;
    Ok(())
}
fn publish(store: &Store, built: &Built, tags: &[String]) -> anyhow::Result<Image> {
    // Move the finished tree into the existing publisher's confined OCI source
    // layout on the build's own filesystem. The image pool may be elsewhere;
    // publishing streams into it and must not require a cross-device rename.
    // Only metadata and pooled contents survive this temporary owner.
    let staging = tempfile::Builder::new().prefix("publish-").tempdir_in(
        built
            .layout
            .parent()
            .context("build layout has no workspace")?,
    )?;
    let source = crate::image::oci::ImageStore::new(Some(staging.path().into()))?;
    let image = built.image.clone();
    let rootfs = staging
        .path()
        .join("rootfs-v3/sha256")
        .join(&image.digest[7..]);
    fs::rename(built.image.cache.temporary_root()?, &rootfs)
        .context("move completed build rootfs into publication staging")?;
    let manifests = staging.path().join("metadata/manifests-v1");
    fs::create_dir_all(&manifests)?;
    fs::copy(
        built.layout.join("blobs/sha256").join(&image.digest[7..]),
        manifests.join(format!("{}.json", &image.digest[7..])),
    )?;
    let config = fs::read(built.layout.join("blobs/sha256").join(&image.id[7..]))?;
    let tags = if tags.is_empty() {
        vec![image.id.clone()]
    } else {
        tags.iter().map(|t| normalize_reference(t)).collect()
    };
    // Keep pool HEAD and catalog publication under the same locks as pull.
    // Canonical ordering also handles overlapping tag sets and alias spellings.
    let mut lock_tags = BTreeSet::new();
    let mut unique_tags = Vec::new();
    for tag in tags {
        if lock_tags.insert(image_reference_key(&tag)?) {
            unique_tags.push(tag);
        }
    }
    let architecture = canonical_platform(&image.platform)?
        .strip_prefix("linux/")
        .unwrap();
    let _pulls = lock_tags
        .iter()
        .map(|tag| store.image_pull_lock(tag, architecture))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut published = Vec::new();
    for tag in &unique_tags {
        let mut entry = image.clone();
        entry.reference = tag.clone();
        published.push(store.pool_image(entry, &rootfs, &source, &config)?);
    }
    let _guard = store.lock()?;
    let mut catalog = store.catalog()?;
    for entry in &published {
        catalog.insert(image_reference_key(&entry.reference)?, entry.clone());
    }
    store.save_catalog(&catalog)?;
    Ok(published.remove(0))
}

#[cfg(test)]
mod tests;
