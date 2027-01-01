//! Compose syntax and rendering; project ownership belongs to the runtime.
use super::*;
use pvisor::docker::compose::{BuildPolicy, BuildSettings, Project, RecreatePolicy, UpOptions};

#[derive(Debug, Args)]
pub(crate) struct ComposeArgs {
    /// Use a single Compose YAML or JSON file.
    #[arg(short, long)]
    file: Option<PathBuf>,
    /// Override the project name.
    #[arg(short = 'p', long)]
    project_name: Option<String>,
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
        /// Print only service names.
        #[arg(long)]
        services: bool,
        /// Check local bind sources and show direct host writes instead of YAML. Use -q for errors only.
        #[arg(long, conflicts_with = "services")]
        check_binds: bool,
    },
    /// Pull service images without creating containers.
    Pull(Services),
    /// Build local service images.
    Build {
        /// Skip cached build steps.
        #[arg(long)]
        no_cache: bool,
        /// Pull base images before building.
        #[arg(long)]
        pull: bool,
        services: Vec<String>,
    },
    /// Create and start services in the background.
    Up {
        /// Run in the background (required unless using --wait).
        #[arg(short, long, required_unless_present = "wait")]
        detach: bool,
        /// Wait for running or healthy services in the background.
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
        services: Vec<String>,
    },
    /// List project containers.
    Ps {
        /// Include stopped containers.
        #[arg(short, long)]
        all: bool,
        /// Print only container IDs.
        #[arg(short, long)]
        quiet: bool,
        /// Print a table or one JSON object per container.
        #[arg(long, value_enum, conflicts_with = "quiet")]
        format: Option<PsFormat>,
        services: Vec<String>,
    },
    /// Show host addresses for a running service's published TCP port.
    Port {
        service: String,
        #[arg(value_parser = port::guest_port, value_name = "PRIVATE_PORT")]
        port: std::num::NonZeroU16,
    },
    /// Show logs prefixed by service name.
    Logs {
        /// Follow log output.
        #[arg(short, long)]
        follow: bool,
        services: Vec<String>,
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
        /// Run as USER or USER:GROUP.
        #[arg(short = 'u', long)]
        user: Option<String>,
        #[arg(required = true, num_args = 2.., trailing_var_arg = true, value_names = ["SERVICE", "COMMAND"])]
        invocation: Vec<String>,
    },
    /// Start existing service containers.
    Start(Services),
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

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum PsFormat {
    Table,
    Json,
}

#[derive(Debug, Args)]
struct Services {
    services: Vec<String>,
}

pub(super) fn run(args: ComposeArgs) -> anyhow::Result<i32> {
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
            args.file.is_none(),
            "--project-only cannot be combined with --file"
        );
        ensure!(!volumes, "--project-only preserves volumes");
        Project::down_project_only(&Store::discover()?, name, timeout.map(Duration::from_secs))?;
        return Ok(0);
    }
    let load = match args.command {
        ComposeCommand::Config { .. }
        | ComposeCommand::Pull(_)
        | ComposeCommand::Build { .. }
        | ComposeCommand::Up { .. } => Project::load,
        ComposeCommand::Ps { .. }
        | ComposeCommand::Port { .. }
        | ComposeCommand::Logs { .. }
        | ComposeCommand::Exec { .. }
        | ComposeCommand::Start(_)
        | ComposeCommand::Stop { .. }
        | ComposeCommand::Down { .. } => Project::load_for_existing,
    };
    let project = load(args.file.as_deref(), args.project_name.as_deref())?;
    // Configuration and selection failures must not initialize Docker storage.
    let selection = match &args.command {
        ComposeCommand::Pull(args) | ComposeCommand::Start(args) => &args.services[..],
        ComposeCommand::Up { services, .. }
        | ComposeCommand::Build { services, .. }
        | ComposeCommand::Ps { services, .. }
        | ComposeCommand::Logs { services, .. }
        | ComposeCommand::Stop { services, .. } => services,
        ComposeCommand::Exec { invocation, .. } => &invocation[..1],
        ComposeCommand::Port { service, .. } => std::slice::from_ref(service),
        _ => &[],
    };
    project.order(selection, false)?;
    if let ComposeCommand::Config {
        quiet,
        services,
        check_binds,
    } = args.command
    {
        if check_binds {
            let binds = project.check_binds()?;
            if !quiet {
                let mut out = io::stdout().lock();
                writeln!(
                    out,
                    "Project: {} ({} host binds)",
                    project.name(),
                    binds.len()
                )?;
                for (service, mount) in binds {
                    let access = if mount.read_only {
                        "read-only"
                    } else {
                        "direct host writes"
                    };
                    writeln!(
                        out,
                        "  {service}: {:?} -> {:?} ({access})",
                        mount.source, mount.target
                    )?;
                }
                writeln!(
                    out,
                    "Configuration and bind sources only. Named volumes, images and VM startup not checked."
                )?;
            }
        } else if !quiet && services {
            for service in project.order(&[], false)? {
                println!("{service}");
            }
        } else if !quiet {
            print!("{}", project.config()?);
        }
        return Ok(0);
    }
    let store = Store::discover()?;
    match args.command {
        ComposeCommand::Config { .. } => unreachable!(),
        ComposeCommand::Pull(args) => {
            let mut display = progress::PullDisplay::new(project.name());
            project.pull(&store, &args.services, &mut |event| display.update(event))?;
        }
        ComposeCommand::Build {
            services,
            no_cache,
            pull,
        } => {
            for image in project.build(&store, &services, &BuildSettings { no_cache, pull })? {
                println!("{}", image.reference);
            }
        }
        ComposeCommand::Up {
            services,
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
            for instance in project.up(&store, &services, &options, &mut |event| {
                display.update(event)
            })? {
                println!("{}\t{}", instance.name, instance.state);
            }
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
            let instances = project.instances(&store, std::slice::from_ref(&service))?;
            let instance = instances.first().with_context(|| {
                format!("service {service} has no container; use compose up -d")
            })?;
            ensure!(
                instance.state == "running",
                "service {service} is not running"
            );
            port::write_ports(io::stdout().lock(), port::published(instance), Some(port))?;
        }
        ComposeCommand::Ps {
            all,
            quiet,
            format,
            services,
        } => {
            let json = matches!(format, Some(PsFormat::Json));
            let mut out = io::stdout().lock();
            if !quiet && !json {
                writeln!(out, "NAME\tSERVICE\tSTATUS\tCONTAINER ID\tPORTS")?;
            }
            for instance in project.instances(&store, &services)? {
                if !all && instance.state != "running" {
                    continue;
                }
                if quiet {
                    writeln!(out, "{}", instance.id)?;
                    continue;
                }
                let service = &instance
                    .compose
                    .as_ref()
                    .context("container has no Compose metadata")?
                    .service;
                let health = store
                    .health(&instance.id)?
                    .map(|status| status.state.to_string())
                    .unwrap_or_default();
                let ports = port::published(&instance);
                if json {
                    let publishers: Vec<_> = ports.iter().map(|p| serde_json::json!({
                        "URL": p.address, "TargetPort": p.guest, "PublishedPort": p.host, "Protocol": "tcp"
                    })).collect();
                    let row = serde_json::json!({
                        "ID": instance.id, "Name": instance.name, "Service": service,
                        "Project": project.name(), "Image": instance.image.reference,
                        "State": instance.state, "Health": health, "ExitCode": instance.exit_code,
                        "Ports": port::display(ports), "Publishers": publishers,
                    });
                    writeln!(out, "{row}")?;
                } else {
                    let status = if health.is_empty() {
                        instance.state.as_str().to_owned()
                    } else {
                        format!("{} ({health})", instance.state)
                    };
                    writeln!(
                        out,
                        "{}\t{service}\t{status}\t{}\t{}",
                        instance.name,
                        instance.id,
                        port::display(ports)
                    )?;
                }
            }
        }
        ComposeCommand::Logs { follow, services } => {
            let instances = project.instances(&store, &services)?;
            let cancelled = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|scope| -> anyhow::Result<()> {
                let mut jobs = vec![];
                for instance in instances {
                    let store = &store;
                    let cancelled = &cancelled;
                    jobs.push(scope.spawn(move || {
                        let service = &instance
                            .compose
                            .as_ref()
                            .context("container has no Compose metadata")?
                            .service;
                        let result = store.logs_until(
                            &instance.id,
                            follow,
                            &mut Prefix::new(service, io::stdout()),
                            &mut Prefix::new(service, io::stderr()),
                            &|| cancelled.load(std::sync::atomic::Ordering::Relaxed),
                        );
                        if result.is_err() {
                            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        result
                    }));
                }
                for job in jobs {
                    job.join()
                        .map_err(|_| anyhow::anyhow!("Compose log reader panicked"))??;
                }
                Ok(())
            })?;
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

struct Prefix<W> {
    prefix: Vec<u8>,
    line_start: bool,
    writer: W,
}
impl<W> Prefix<W> {
    fn new(service: &str, writer: W) -> Self {
        Self {
            prefix: format!("{service} | ").into_bytes(),
            line_start: true,
            writer,
        }
    }
}
impl<W: Write> Write for Prefix<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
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
        let mut output = Prefix::new("web", Vec::new());
        output.write_all(b"fir").unwrap();
        output.write_all(b"st\nsecond\n\xff").unwrap();
        output.write_all(b"\n").unwrap();
        assert_eq!(output.writer, b"web | first\nweb | second\nweb | \xff\n");
    }
}
