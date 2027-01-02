//! Compose syntax and rendering; project ownership belongs to the runtime.
use super::*;
use crate::host::frontend::Frontend;
use pvisor::docker::compose::{
    BuildPolicy, BuildSettings, ConfigFormat, LoadMode, Project, RecreatePolicy, UpOptions,
};
use std::io::IsTerminal;

#[derive(Debug, Args)]
pub(crate) struct ComposeArgs {
    /// Compose files in merge order; relative paths use the first file's directory.
    #[arg(short, long)]
    file: Vec<PathBuf>,
    /// Enable a profile (repeatable); use '*' for all profiles.
    #[arg(long, value_name = "NAME")]
    profile: Vec<String>,
    /// Build progress style. Auto uses plain output.
    #[arg(long, default_value = "auto", value_parser = ["auto", "plain", "quiet"])]
    progress: String,
    /// Read project variables instead of .env; repeatable, later files win.
    #[arg(long = "env-file", value_name = "PATH")]
    env_files: Vec<PathBuf>,
    /// Override the project name.
    #[arg(short = 'p', long)]
    project_name: Option<String>,
    /// Guest RAM for services without a memory limit (config, up and run only).
    #[arg(long, value_name = "SIZE")]
    default_memory: Option<String>,
    /// Allow explicitly declared IPv4 UDP publications (not UDP egress).
    #[arg(long)]
    publish_udp: bool,
    /// Permit requested Linux guest capabilities (NET_ADMIN, SYS_NICE, SYS_TIME). Repeatable.
    #[arg(long, value_name = "NAME")]
    allow_guest_cap: Vec<docker::GuestCapability>,
    #[command(subcommand)]
    command: ComposeCommand,
}

#[derive(Debug, Subcommand)]
#[command(
    next_display_order = None,
    subcommand_help_heading = "Available Commands",
    help_template = crate::cli::COMMAND_HELP
)]
enum ComposeCommand {
    /// Validate and print resolved configuration (may contain secrets).
    Config {
        /// Validate without printing the configuration.
        #[arg(short, long)]
        quiet: bool,
        /// Also require VM support for the requested runtime, network and privilege settings.
        #[arg(long)]
        check_runtime: bool,
        /// Check local binds, file secrets and build inputs without pulling or starting services.
        #[arg(long)]
        check_local: bool,
        /// Print only service names.
        #[arg(long, group = "config_list")]
        services: bool,
        /// List all declared profiles, including inactive profiles.
        #[arg(long, group = "config_list")]
        profiles: bool,
        /// Print one image reference per service, including generated build tags.
        #[arg(long, group = "config_list", conflicts_with = "quiet")]
        images: bool,
        /// Print declared volume keys.
        #[arg(long, group = "config_list")]
        volumes: bool,
        /// Print logical network keys.
        #[arg(long, group = "config_list")]
        networks: bool,
        /// Serialize the resolved project as YAML or JSON.
        #[arg(long, default_value = "yaml", value_parser = ["yaml", "json"])]
        format: String,
        /// Select services and their dependencies for export (default: all).
        #[arg(value_name = "SERVICE")]
        selected: Vec<String>,
    },
    /// Pull service images without creating containers.
    Pull(Services),
    /// Build local service images.
    Build {
        /// Suppress build progress and successful output.
        #[arg(short, long)]
        quiet: bool,
        /// Override a build argument for each selected build; NAME reads the host.
        #[arg(long = "build-arg", value_name = "NAME[=VALUE]")]
        build_args: Vec<String>,
        /// Check local build inputs without pulling, running or publishing.
        #[arg(long, conflicts_with_all = ["pull", "no_cache"])]
        check: bool,
        /// Skip cached build steps.
        #[arg(long)]
        no_cache: bool,
        /// Pull base images before building.
        #[arg(long)]
        pull: bool,
        /// Maximum seconds per RUN including VM startup (default: 300).
        #[arg(long, conflicts_with = "check", value_parser = clap::value_parser!(u64).range(1..))]
        timeout: Option<u64>,
        /// Also build services required by depends_on, transitively.
        #[arg(long)]
        with_dependencies: bool,
        /// Select services (default: all). Image-only services are skipped.
        #[arg(value_name = "SERVICE")]
        services: Vec<String>,
    },
    /// Watch develop.watch rules; stopping the watcher leaves services running.
    Watch {
        /// Attach to matching running services without building or starting them.
        #[arg(long)]
        no_up: bool,
        /// Watch only these services (default: all configured rules).
        services: Vec<String>,
    },
    /// Start services; follow logs in a terminal unless detached.
    Up {
        /// Apply develop.watch changes instead of attaching to logs.
        #[arg(short = 'w', long, conflicts_with_all = ["detach", "wait", "foreground", "no_build", "no_recreate", "timestamps", "no_log_prefix"])]
        watch: bool,
        /// Run in the background.
        #[arg(short, long)]
        detach: bool,
        /// Follow service logs even when redirected. Ctrl+C stops attached services.
        #[arg(long, conflicts_with_all = ["detach", "wait"])]
        foreground: bool,
        /// Omit the service name when streaming foreground logs.
        #[arg(long, conflicts_with_all = ["detach", "wait"])]
        no_log_prefix: bool,
        /// Show UTC host observation times in foreground logs.
        #[arg(long, conflicts_with_all = ["detach", "wait"])]
        timestamps: bool,
        /// Wait for health checks, or just process startup if none is defined.
        #[arg(long)]
        wait: bool,
        /// Bound dependency/readiness waits in seconds (VM startup has its own bound).
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
        wait_timeout: u64,
        /// Build images before starting containers.
        #[arg(long, conflicts_with = "no_build")]
        build: bool,
        /// Skip image builds.
        #[arg(long)]
        no_build: bool,
        /// Override image pull policy for this invocation.
        #[arg(long, value_parser = ["always", "missing", "never"])]
        pull: Option<String>,
        /// Suppress build progress and RUN output.
        #[arg(long)]
        quiet_build: bool,
        /// Replace containers even if unchanged.
        #[arg(long, conflicts_with = "no_recreate")]
        force_recreate: bool,
        /// Keep existing containers even if configuration changes.
        #[arg(long)]
        no_recreate: bool,
        /// Skip dependencies of the selected services.
        #[arg(long)]
        no_deps: bool,
        /// Wait this many seconds before forcing a stop.
        #[arg(short = 't', long)]
        timeout: Option<u64>,
        /// Select services (default: all). Dependencies start first unless --no-deps.
        #[arg(value_name = "SERVICE")]
        services: Vec<String>,
    },
    /// Print the active host endpoint for a service's private TCP or UDP port.
    Port {
        service: String,
        #[arg(value_parser = super::port::guest_port, value_name = "PRIVATE_PORT[/tcp|/udp]")]
        port: super::port::GuestPort,
    },
    /// List project containers.
    Ps {
        /// Include stopped containers.
        #[arg(short, long)]
        all: bool,
        /// Print only container IDs.
        #[arg(short, long)]
        quiet: bool,
        services: Vec<String>,
    },
    /// Show logs prefixed by service name.
    Logs {
        /// Follow log output.
        #[arg(short, long)]
        follow: bool,
        /// Show the last N lines per container, or all available lines.
        #[arg(short = 'n', long, value_name = "N|all", value_parser = tail, default_value = "all")]
        tail: docker::LogStart,
        /// Omit the service name prefix.
        #[arg(long)]
        no_log_prefix: bool,
        /// Show UTC host observation times; older unindexed lines show [unknown].
        #[arg(short = 't', long)]
        timestamps: bool,
        services: Vec<String>,
    },
    /// Run a disposable service command without publishing its ports.
    Run {
        /// Remove the one-off container on exit (required).
        #[arg(long, required = true)]
        rm: bool,
        /// Do not start dependencies.
        #[arg(long)]
        no_deps: bool,
        /// Service name followed by an optional replacement command and arguments.
        #[arg(required = true, num_args = 1.., trailing_var_arg = true, value_name = "SERVICE [COMMAND...]")]
        invocation: Vec<String>,
    },
    /// Run a command in a service container (interactive TTY by default).
    Exec {
        /// Disable pseudo-TTY allocation, e.g. in scripts.
        #[arg(short = 'T', long)]
        no_tty: bool,
        /// Keep standard input open.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        interactive: bool,
        /// Set an environment variable (KEY or KEY=VALUE).
        #[arg(short = 'e', long = "env")]
        env: Vec<String>,
        /// Set the working directory.
        #[arg(short = 'w', long = "workdir")]
        cwd: Option<PathBuf>,
        /// Run as USER or USER:GROUP. @host uses the caller's numeric UID:GID.
        #[arg(short = 'u', long, value_parser = image_user)]
        user: Option<String>,
        #[arg(required = true, num_args = 2.., trailing_var_arg = true, value_names = ["SERVICE", "COMMAND"])]
        invocation: Vec<String>,
    },
    /// Start existing service containers.
    Start(Services),
    /// Restart existing services without applying configuration changes.
    Restart {
        /// Wait this many seconds before forcing each stop.
        #[arg(short = 't', long)]
        timeout: Option<u64>,
        services: Vec<String>,
    },
    /// Stop services and retain their writable files.
    Stop {
        /// Wait this many seconds before forcing a stop.
        #[arg(short = 't', long)]
        timeout: Option<u64>,
        services: Vec<String>,
    },
    /// Remove project containers and the project network.
    Down {
        /// Remove recorded project containers and the owned default network by explicit project name.
        #[arg(long)]
        project_only: bool,
        /// Wait this many seconds before forcing a stop.
        #[arg(short = 't', long)]
        timeout: Option<u64>,
        /// Remove containers for services absent from the file.
        #[arg(long)]
        remove_orphans: bool,
        /// Remove owned named and anonymous volumes. Same-named projects share resources across directories.
        #[arg(short, long)]
        volumes: bool,
    },
}

#[derive(Debug, Args)]
struct Services {
    services: Vec<String>,
}

impl ComposeCommand {
    fn selection(&self) -> &[String] {
        match self {
            Self::Config { selected, .. } => selected,
            Self::Port { service, .. } => std::slice::from_ref(service),
            Self::Pull(args) | Self::Start(args) => &args.services,
            Self::Build { services, .. }
            | Self::Watch { services, .. }
            | Self::Up { services, .. }
            | Self::Ps { services, .. }
            | Self::Logs { services, .. }
            | Self::Restart { services, .. }
            | Self::Stop { services, .. } => services,
            Self::Exec { invocation, .. } | Self::Run { invocation, .. } => &invocation[..1],
            Self::Down { .. } => &[],
        }
    }
}

fn project_store(project: &Project) -> anyhow::Result<Store> {
    let store = Store::discover()?;
    for directory in project.other_directories(&store)? {
        eprintln!(
            "Warning: project {:?} already has containers from {directory:?}. This command shares their lifecycle. Use a distinct -p NAME for each checkout.",
            project.name()
        );
    }
    Ok(store)
}

fn watch(
    project: &Project,
    store: &Store,
    services: &[String],
    startup: Option<&UpOptions>,
) -> anyhow::Result<i32> {
    let frontend = Frontend::new()?;
    project.watch(
        store,
        services,
        startup,
        &|| frontend.interruption().is_some(),
        &mut |event| eprintln!("{event}"),
    )?;
    Ok(frontend.interruption().unwrap_or(0))
}

fn tail(value: &str) -> Result<docker::LogStart, String> {
    if value == "all" {
        return Ok(docker::LogStart::All);
    }
    value
        .parse()
        .map(docker::LogStart::Tail)
        .map_err(|_| "expected a nonnegative line count or 'all'".into())
}

pub(super) fn run(args: ComposeArgs) -> anyhow::Result<i32> {
    ensure!(
        args.default_memory.is_none()
            || matches!(
                args.command,
                ComposeCommand::Config { .. }
                    | ComposeCommand::Watch { .. }
                    | ComposeCommand::Up { .. }
                    | ComposeCommand::Run { .. }
            ),
        "--default-memory requires config, up, watch or run"
    );
    if let ComposeCommand::Down {
        project_only: true,
        timeout,
        volumes,
        ..
    } = &args.command
    {
        let name = args
            .project_name
            .as_deref()
            .context("--project-only requires an explicit --project-name")?;
        Project::validate_name(name)?;
        ensure!(
            args.file.is_empty() && args.env_files.is_empty() && args.profile.is_empty(),
            "--project-only cannot be combined with --file, --env-file or --profile"
        );
        ensure!(!volumes, "--project-only preserves volumes");
        Project::down_project_only(&Store::discover()?, name, timeout.map(Duration::from_secs))?;
        return Ok(0);
    }
    if let ComposeCommand::Up {
        detach: false,
        watch: false,
        wait: false,
        foreground: false,
        ..
    } = &args.command
    {
        ensure!(
            io::stdout().is_terminal(),
            "compose up without a terminal requires -d, --wait or --foreground"
        );
    }
    let mode = match args.command {
        ComposeCommand::Config { .. } | ComposeCommand::Build { check: true, .. } => LoadMode::Plan,
        ComposeCommand::Pull(_)
        | ComposeCommand::Watch { .. }
        | ComposeCommand::Build { .. }
        | ComposeCommand::Run { .. }
        | ComposeCommand::Up { .. } => LoadMode::Admission,
        ComposeCommand::Ps { .. }
        | ComposeCommand::Port { .. }
        | ComposeCommand::Logs { .. }
        | ComposeCommand::Exec { .. }
        | ComposeCommand::Start(_)
        | ComposeCommand::Restart { .. }
        | ComposeCommand::Stop { .. }
        | ComposeCommand::Down { .. } => LoadMode::Existing,
    };
    let explicit_admission = (args.publish_udp || !args.allow_guest_cap.is_empty())
        && matches!(mode, LoadMode::Admission);
    let mut project = Project::load_files(
        &args.file,
        args.project_name.as_deref(),
        &args.env_files,
        &args.profile,
        args.command.selection(),
        if explicit_admission {
            LoadMode::Plan
        } else {
            mode
        },
    )?;
    if args.publish_udp {
        project.enable_udp_publication();
    }
    if args.progress == "quiet"
        || matches!(
            args.command,
            ComposeCommand::Build { quiet: true, .. }
                | ComposeCommand::Up {
                    quiet_build: true,
                    ..
                }
        )
    {
        project.quiet_build();
    }
    if let ComposeCommand::Up {
        pull: Some(policy), ..
    } = &args.command
    {
        project.override_pull_policy(policy)?;
    }
    for cap in args.allow_guest_cap {
        project.allow_guest_capability(cap);
    }
    if explicit_admission {
        project.check_runtime()?;
    }
    if let Some(size) = args.default_memory {
        project
            .set_default_memory(&size)
            .context("--default-memory")?;
    }
    if let ComposeCommand::Config {
        quiet,
        check_runtime,
        check_local,
        services,
        profiles,
        images,
        volumes,
        networks,
        format,
        selected,
    } = args.command
    {
        let order = project.order(&selected, true)?;
        if check_runtime {
            project.check_runtime()?;
        } else if !quiet && let Err(error) = project.check_runtime() {
            eprintln!("Warning: configuration is valid but cannot be started by pVisor: {error:#}");
        }
        if check_local {
            project.check_local(&selected)?;
        }
        if !quiet {
            if profiles {
                for profile in project.profiles() {
                    println!("{profile}");
                }
            } else if services {
                for service in order {
                    println!("{service}");
                }
            } else if images {
                for image in project.image_names(&selected)? {
                    println!("{image}");
                }
            } else if volumes {
                for key in project.volume_keys() {
                    println!("{key}");
                }
            } else if networks {
                for key in project.network_keys() {
                    println!("{key}");
                }
            } else {
                let format = if format == "json" {
                    ConfigFormat::Json
                } else {
                    ConfigFormat::Yaml
                };
                print!("{}", project.config_for(&selected, format)?);
            }
        }
        return Ok(0);
    }
    if let ComposeCommand::Build {
        quiet,
        build_args,
        check,
        no_cache,
        pull,
        timeout,
        services,
        with_dependencies,
    } = args.command
    {
        let selected = project.order(&services, with_dependencies)?;
        let overrides = build::arguments(&build_args)?;
        if check {
            if let Err(error) = project.check_runtime() {
                eprintln!(
                    "Warning: checking build inputs only; cannot start this project: {error:#}"
                );
            }
            for service in project.check_build(&selected, &overrides)? {
                if !quiet {
                    println!("{service}: build check passed");
                }
            }
        } else {
            let settings = BuildSettings {
                no_cache,
                pull,
                run_timeout: timeout.map(Duration::from_secs),
            };
            for image in project.build_with_args(
                &project_store(&project)?,
                &selected,
                &settings,
                &overrides,
            )? {
                if !quiet {
                    println!("{}", image.reference);
                }
            }
        }
        return Ok(0);
    }
    // Configuration and selection failures must not initialize Docker storage.
    project.order(args.command.selection(), false)?;
    let store = project_store(&project)?;
    match args.command {
        ComposeCommand::Config { .. } | ComposeCommand::Build { .. } => unreachable!(),
        ComposeCommand::Watch { no_up, services } => {
            let options = UpOptions {
                build: BuildPolicy::Always,
                ..Default::default()
            };
            return watch(&project, &store, &services, (!no_up).then_some(&options));
        }
        ComposeCommand::Pull(args) => {
            let mut display = progress::PullDisplay::new(project.name());
            project.pull(&store, &args.services, &mut |event| display.update(event))?;
        }
        ComposeCommand::Up {
            services,
            watch: watching,
            detach,
            no_log_prefix,
            timestamps,
            build,
            no_build,
            force_recreate,
            no_recreate,
            no_deps,
            timeout,
            wait,
            wait_timeout,
            ..
        } => {
            let mut display = progress::PullDisplay::new(project.name());
            let options = UpOptions {
                build: if build {
                    BuildPolicy::Always
                } else if no_build {
                    BuildPolicy::Never
                } else {
                    BuildPolicy::Missing
                },
                recreate: if force_recreate {
                    RecreatePolicy::Always
                } else if no_recreate {
                    RecreatePolicy::Never
                } else {
                    RecreatePolicy::Changed
                },
                dependencies: !no_deps,
                timeout: timeout.map(Duration::from_secs),
                wait,
                wait_timeout: Duration::from_secs(wait_timeout),
            };
            if watching {
                return watch(&project, &store, &services, Some(&options));
            }
            let frontend = (!detach && !wait).then(Frontend::new).transpose()?;
            let instances = project.up_until(
                &store,
                &services,
                &options,
                &mut |event| display.update(event),
                &|| frontend.as_ref().and_then(Frontend::interruption).is_some(),
            )?;
            if let Some(frontend) = &frontend {
                let result = logs(
                    &store,
                    &instances,
                    docker::LogOptions {
                        follow: true,
                        start: docker::LogStart::Current,
                        timestamps,
                    },
                    no_log_prefix,
                    Some(frontend),
                );
                if frontend.interruption().is_some() || result.is_err() {
                    project.stop_attached(&store, &instances, options.timeout)?;
                }
                result?;
                return Ok(0);
            }
            for instance in instances {
                if wait {
                    let current = store.resolve(&instance.id)?;
                    let status = if current.state != "running" {
                        current.state
                    } else if current.config.healthcheck.is_none() {
                        "running (no healthcheck)".to_owned()
                    } else {
                        let health = store
                            .health(&current.id)?
                            .filter(|s| s.generation == current.generation)
                            .map_or_else(|| "starting".to_owned(), |s| s.state.to_string());
                        format!("running ({health})")
                    };
                    println!("{}\t{status}", current.name);
                } else {
                    println!("{}\t{}", instance.name, instance.state);
                }
            }
        }
        ComposeCommand::Restart { services, timeout } => {
            for instance in project.restart(&store, &services, timeout.map(Duration::from_secs))? {
                println!("{}\t{}", instance.name, instance.state);
            }
        }
        ComposeCommand::Run {
            invocation,
            no_deps,
            ..
        } => {
            let mut display = progress::PullDisplay::new(project.name());
            let (instance, output) = project.run_once(
                &store,
                &invocation[0],
                &invocation[1..],
                !no_deps,
                &mut |event| display.update(event),
            )?;
            let _signals = if instance.state == "exited" {
                None
            } else {
                Some(run::Signals::forward(store, instance.clone())?)
            };
            return output.follow(&instance.generation, &mut io::stdout(), &mut io::stderr());
        }
        ComposeCommand::Start(args) => {
            for instance in project.start(&store, &args.services)? {
                println!("{}\t{}", instance.name, instance.state);
            }
        }
        ComposeCommand::Stop { timeout, services } => {
            project.stop(&store, &services, timeout.map(Duration::from_secs))?;
        }
        ComposeCommand::Down {
            timeout,
            remove_orphans,
            volumes,
            ..
        } => {
            if volumes && args.project_name.is_none() {
                eprintln!(
                    "Warning: down -v targets project {:?} across directories in this store. Use a distinct -p NAME for each checkout.",
                    project.name()
                );
            }
            project.down(
                &store,
                timeout.map(Duration::from_secs),
                remove_orphans,
                volumes,
            )?;
        }
        ComposeCommand::Port { service, port } => {
            let members = project.instances(&store, std::slice::from_ref(&service))?;
            let instance = members
                .first()
                .with_context(|| format!("service {service} is not running"))?;
            super::port::write_ports(io::stdout().lock(), instance.published_ports(), Some(port))?;
        }
        ComposeCommand::Ps {
            all,
            quiet,
            services,
        } => {
            if !quiet {
                println!("NAME\tSERVICE\tSTATUS\tCONTAINER ID\tPORTS");
            }
            for instance in project.instances(&store, &services)? {
                if !all && instance.state != "running" {
                    continue;
                }
                if quiet {
                    println!("{}", instance.id);
                } else {
                    let health = store
                        .health(&instance.id)?
                        .map(|status| format!(" ({})", status.state))
                        .unwrap_or_default();
                    println!(
                        "{}\t{}\t{}{health}\t{}\t{}",
                        instance.name,
                        instance
                            .compose
                            .as_ref()
                            .context("container has no Compose metadata")?
                            .service,
                        instance.state,
                        instance.id,
                        super::port::display(instance.published_ports())
                    );
                }
            }
        }
        ComposeCommand::Logs {
            follow,
            services,
            tail,
            no_log_prefix,
            timestamps,
        } => {
            let instances = project.instances(&store, &services)?;
            logs(
                &store,
                &instances,
                docker::LogOptions {
                    follow,
                    start: tail,
                    timestamps,
                },
                no_log_prefix,
                None,
            )?;
        }
        ComposeCommand::Exec {
            no_tty,
            interactive,
            env,
            cwd,
            user,
            mut invocation,
        } => {
            let instances = project.instances(&store, &invocation[..1])?;
            ensure!(
                instances.len() == 1,
                "service has no unique container; use compose up -d"
            );
            invocation[0] = instances[0].id.clone();
            return super::container::exec(
                Exec {
                    name: None,
                    detach_keys: None,
                    interactive,
                    tty: !no_tty,
                    env,
                    env_files: vec![],
                    cwd,
                    user,
                    invocation,
                },
                true,
            );
        }
    }
    Ok(0)
}

fn logs(
    store: &Store,
    instances: &[docker::Instance],
    options: docker::LogOptions,
    no_log_prefix: bool,
    frontend: Option<&Frontend>,
) -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let cancelled = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let mut jobs = vec![];
        for instance in instances {
            let cancelled = &cancelled;
            jobs.push(scope.spawn(move || {
                let service = &instance
                    .compose
                    .as_ref()
                    .context("container has no Compose metadata")?
                    .service;
                let prefix = (!no_log_prefix).then_some(service.as_str());
                let result = store.compose_logs(
                    instance,
                    options,
                    &mut Prefix::new(prefix, io::stdout()),
                    &mut Prefix::new(prefix, io::stderr()),
                    &|| {
                        cancelled.load(Ordering::Relaxed)
                            || frontend.and_then(Frontend::interruption).is_some()
                    },
                );
                if result.is_err() {
                    cancelled.store(true, Ordering::Relaxed);
                }
                result
            }));
        }
        for job in jobs {
            job.join()
                .map_err(|_| anyhow::anyhow!("Compose log reader panicked"))??;
        }
        Ok(())
    })
}

struct Prefix<W> {
    prefix: Vec<u8>,
    line_start: bool,
    writer: W,
}
impl<W> Prefix<W> {
    fn new(service: Option<&str>, writer: W) -> Self {
        Self {
            prefix: service
                .map(|name| format!("{name} | ").into_bytes())
                .unwrap_or_default(),
            line_start: true,
            writer,
        }
    }
}
impl<W: Write> Write for Prefix<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.prefix.is_empty() {
            return self.writer.write(bytes);
        }
        let mut output = Vec::new();
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.line_start {
                output.extend_from_slice(&self.prefix);
            }
            output.extend_from_slice(part);
            self.line_start = part.ends_with(b"\n");
        }
        self.writer.write_all(&output)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_log_prefix_preserves_binary_and_fragmented_lines() {
        let mut output = Prefix::new(Some("web"), Vec::new());
        output.write_all(b"fir").unwrap();
        output.write_all(b"st\nsecond\n\xff").unwrap();
        output.write_all(b"\n").unwrap();
        assert_eq!(output.writer, b"web | first\nweb | second\nweb | \xff\n");
    }
}
