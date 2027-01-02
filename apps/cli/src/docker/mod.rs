//! Docker command syntax; storage, image preparation and VM ownership live in pvisor.
use crate::container_args::{
    HOST_PROCESS_SELECTOR, HOST_ROOT_SELECTOR, PsRow, batch, batch_results, environment, memory,
    ps_header, ps_row,
};
use crate::terminal::unix::{Terminal, current_terminal_size, terminal_size};
use anyhow::{Context, bail, ensure};
use clap::{Args, Subcommand};
use pvisor::docker::{self, Store};
use pvisor_core::guest_kernel::VmShape;
use pvisor_init::api::{
    GuestFrameRead, GuestFrameWrite, Reply as GuestReply, Request as GuestRequest,
    StdinFrame as GuestStdin,
};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

mod build;
mod builder;
mod compose;
mod container;
mod detach;
mod format;
mod image;
mod log_time;
mod maintenance;
mod network;
mod port;
mod progress;
mod query;
mod run;
mod system;
mod transfer;
mod volume;

fn image_user(value: &str) -> Result<String, String> {
    if value == "@host" {
        // Resolve only an explicit CLI override, never an image's USER or a Compose file.
        // SAFETY: Both getters take no arguments and only read the process credentials.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        Ok(format!("{uid}:{gid}"))
    } else {
        Ok(value.to_owned())
    }
}

impl DockerCommand {
    pub(super) fn failure_exit_code(&self) -> i32 {
        match self {
            Self::Run(run) if !run.has_file_input() => 125,
            Self::Container {
                command: ContainerCommand::Run(_) | ContainerCommand::Exists { .. },
            }
            | Self::Image {
                command: ImageCommand::Exists { .. },
            } => 125,
            _ => 1,
        }
    }
}

#[derive(Debug, Subcommand)]
pub(super) enum DockerCommand {
    /// Show pVisor version information.
    Version(system::Output),
    /// Display local runtime and container information.
    Info(system::Output),
    /// Manage pVisor.
    #[command(subcommand)]
    System(system::SystemCommand),
    /// Export a stopped container as tar or selected project results.
    #[command(long_about = crate::session::export::EXPORT_LONG_ABOUT)]
    Export(crate::session::export::ExportArgs),
    Build(build::Build),
    /// Manage local build cache.
    Builder(builder::BuilderArgs),
    /// Run Compose projects in separate VMs without Docker.
    Compose(compose::ComposeArgs),
    #[command(
        disable_help_flag = true,
        override_usage = "pvisor run [OPTIONS] IMAGE [COMMAND] [ARG...]\n  pvisor run [OPTIONS] @host|@root [COMMAND] [ARG...]\n  pvisor run --config FILE [OPTIONS] [-- COMMAND [ARG...]]\n  pvisor run --spec FILE --result-file FILE [--stage PATH]"
    )]
    Run(Box<ContainerArgs>),
    /// Manage containers.
    Container {
        #[command(subcommand)]
        command: ContainerCommand,
    },
    /// Manage local and lazy images.
    #[command(
        after_help = "Examples:\n  pvisor image pull alpine:3.20\n  SOURCE=$(pvisor image publish alpine:3.20 --to file:///tmp/p | jq -r .source)\n  pvisor image pull alpine:lazy --from \"$SOURCE\""
    )]
    Image {
        #[command(subcommand)]
        command: ImageCommand,
    },
    /// Manage pVisor image networks (bridge, none, and user-defined bridges).
    Network(network::NetworkArgs),
    /// Manage local volumes.
    Volume(volume::VolumeArgs),
    Pull(transfer::Pull),
    Push(transfer::Publish),
    Images(ListImages),
    Rmi(RemoveImages),
    Tag(Tag),
    Untag(Untag),
    Attach(Attach),
    Exec(Exec),
    Ps(List),
    Port(port::PortArgs),
    Start(Start),
    Stop(Stop),
    Rm(Remove),
    Logs(Logs),
    Restart(Restart),
    /// Wait for containers to stop and print their exit codes.
    Wait(Select),
    Cp(Copy),
    /// Display container or image metadata; --files opens a read-only file view.
    Inspect(Inspect),
    Kill(Kill),
}

#[derive(Debug, Subcommand)]
#[command(
    next_display_order = None,
    subcommand_help_heading = "Available Commands",
    help_template = crate::cli::COMMAND_HELP
)]
pub(super) enum ContainerCommand {
    /// Check a container name or ID (0 present, 1 absent).
    Exists {
        container: String,
    },
    /// Fork an idle VM into containers sharing an immutable RAM image.
    Branch {
        source: String,
        /// Allow each child to offload private RAM to its own sparse backing.
        #[arg(long)]
        offload: bool,
        /// Delegated cgroup v2 path per child, in name order, for pressure-managed offload.
        #[arg(long, value_name = "PATH", conflicts_with = "offload")]
        pressure_cgroup: Vec<PathBuf>,
        /// Physical page-sharing pool for post-fork private guest pages.
        #[arg(long, requires = "pressure_cgroup")]
        memory_pool: Option<PathBuf>,
        /// Names for the new containers.
        #[arg(long, required=true, num_args=1..)]
        names: Vec<String>,
    },
    /// Reclaim a forked container's RAM until it resumes.
    Offload {
        child: String,
    },
    /// Resume an offloaded container.
    Resume {
        child: String,
    },
    #[command(
        disable_help_flag = true,
        override_usage = "pvisor container run [OPTIONS] IMAGE [COMMAND] [ARG...]\n  pvisor container run [OPTIONS] @host|@root [COMMAND] [ARG...]"
    )]
    Run(Box<ContainerArgs>),
    Attach(Attach),
    Exec(Exec),
    /// Export a stopped container's filesystem as a tar archive.
    Export {
        /// Write a new file instead of standard output.
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
        container: String,
    },
    #[command(visible_alias = "list", visible_alias = "ps")]
    Ls(List),
    Port(port::PortArgs),
    Start(Start),
    Stop(Stop),
    #[command(visible_alias = "remove")]
    Rm(Remove),
    Logs(Logs),
    /// Display container details.
    Inspect(Inspect),
    Restart(Restart),
    /// Wait for containers to stop and print their exit codes.
    Wait(Select),
    Cp(Copy),
    /// Send a signal to containers.
    Kill(Kill),
}

#[derive(Debug, Subcommand)]
#[command(
    next_display_order = None,
    subcommand_help_heading = "Available Commands",
    help_template = crate::cli::COMMAND_HELP
)]
pub(super) enum ImageCommand {
    /// Check a local image (0 present, 1 absent).
    Exists {
        image: String,
    },
    Build(Box<build::Build>),
    Pull(transfer::Pull),
    #[command(visible_alias = "publish")]
    Push(transfer::Publish),
    #[command(visible_alias = "list")]
    Ls(ListImages),
    Tag(Tag),
    Untag(Untag),
    #[command(visible_alias = "remove")]
    Rm(RemoveImages),
    /// Clean up interrupted imports.
    PruneStaging,
    /// Reclaim unreferenced image data.
    Prune(maintenance::PruneImages),
    /// List pool owners or preview ownership changes as JSON.
    Owners(maintenance::ImageOwners),
    /// Show image pool disk usage.
    Df(maintenance::DfImages),
    /// Verify image metadata and content.
    Verify(maintenance::VerifyImages),
    /// Show local or remote cache statistics.
    Stats(maintenance::StatsImages),
    /// Show image metadata and pinned sources.
    Inspect(Inspect),
}

impl DockerCommand {
    fn ungroup(self) -> Self {
        match self {
            Self::Container { command } => match command {
                command @ (ContainerCommand::Branch { .. }
                | ContainerCommand::Exists { .. }
                | ContainerCommand::Export { .. }
                | ContainerCommand::Offload { .. }
                | ContainerCommand::Inspect(_)
                | ContainerCommand::Resume { .. }) => Self::Container { command },
                ContainerCommand::Run(args) => Self::Run(args),
                ContainerCommand::Attach(args) => Self::Attach(args),
                ContainerCommand::Exec(args) => Self::Exec(args),
                ContainerCommand::Ls(args) => Self::Ps(args),
                ContainerCommand::Port(args) => Self::Port(args),
                ContainerCommand::Start(args) => Self::Start(args),
                ContainerCommand::Stop(args) => Self::Stop(args),
                ContainerCommand::Rm(args) => Self::Rm(args),
                ContainerCommand::Logs(args) => Self::Logs(args),
                ContainerCommand::Restart(args) => Self::Restart(args),
                ContainerCommand::Wait(args) => Self::Wait(args),
                ContainerCommand::Cp(args) => Self::Cp(args),
                ContainerCommand::Kill(args) => Self::Kill(args),
            },
            Self::Image { command } => match command {
                ImageCommand::Build(args) => Self::Build(*args),
                ImageCommand::Pull(args) => Self::Pull(args),
                ImageCommand::Push(args) => Self::Push(args),
                ImageCommand::Ls(args) => Self::Images(args),
                ImageCommand::Rm(args) => Self::Rmi(args),
                ImageCommand::Tag(args) => Self::Tag(args),
                ImageCommand::Untag(args) => Self::Untag(args),
                command @ (ImageCommand::Inspect(_)
                | ImageCommand::Exists { .. }
                | ImageCommand::PruneStaging
                | ImageCommand::Prune(_)
                | ImageCommand::Owners(_)
                | ImageCommand::Df(_)
                | ImageCommand::Verify(_)
                | ImageCommand::Stats(_)) => Self::Image { command },
            },
            command => command,
        }
    }
}

/// Run an image in a VM. Linux also supports @host and @root.
#[derive(Debug, Args)]
#[command(after_help = "Linux targets (use ps, inspect and wait by name or ID)
  @host runs a required command with staged writes on the host kernel.
  Use --name, -i, -t (existing terminal) and --network none (the only mode).
  No Agent network grants or Gateway routing.
  @root uses Linux x86_64/KVM with a live host root and staged writes.
  Readable files including HOME, .env and credentials remain visible.
  --network none is the default. --network bridge permits controlled IPv4
  TCP/DNS beyond model APIs. Check -e and --env-file before connecting.
  Guest limits do not cap API costs. Staging preserves approval settings
  and cannot undo external effects. Use -v PATH:/:stage for custom storage.
  Review by name or ID. A non-root export with --path includes artifacts
  and a deletion manifest. System apply requires a root-owned stage and
  effective root and is not an atomic upgrade.")]
pub(super) struct ContainerArgs {
    /// Require saved workspace versions for one OCI :stage bind; never fall back to native staging.
    #[arg(long, conflicts_with = "workspace_stage")]
    versioned: bool,
    #[command(flatten)]
    foreground: crate::session::args::ForegroundOptions,
    #[command(flatten)]
    file: crate::session::args::FileOptions,
    /// Run COMMAND in an offline image VM with the current project staged in DIR. Capture output for review.
    #[arg(long, value_name = "DIR")]
    workspace_stage: Option<PathBuf>,
    /// Seed a new offline VM from a stopped VM proposal for this project.
    #[arg(long, requires = "workspace_stage", value_name = "STAGE")]
    workspace_from: Option<PathBuf>,
    /// Print help; -h is reserved for Docker's currently unsupported hostname option.
    #[arg(long = "help", action = clap::ArgAction::Help)]
    help: Option<bool>,
    /// Select the image platform. Execution currently requires the native platform.
    #[arg(long, value_parser = ["linux/amd64", "linux/arm64", "linux/arm64/v8"])]
    platform: Option<String>,
    /// Assign a name to the container.
    #[arg(long)]
    name: Option<String>,
    /// Print the container ID without waiting for service readiness. Check ps -a and logs.
    #[arg(short, long)]
    detach: bool,
    #[command(flatten)]
    connection: Connection,
    /// Remove an image container and anonymous volumes on exit. Not for @host, @root or :stage; review changes before rm.
    #[arg(long)]
    rm: bool,
    /// Keep standard input open.
    #[arg(short, long)]
    interactive: bool,
    /// Allocate a pseudo-terminal.
    #[arg(short = 't', long)]
    tty: bool,
    /// Set an environment variable (KEY or KEY=VALUE).
    #[arg(short = 'e', long = "env", action = clap::ArgAction::Append)]
    env: Vec<String>,
    /// Read environment variables from a file.
    #[arg(long = "env-file")]
    env_files: Vec<PathBuf>,
    /// Set the working directory.
    #[arg(short = 'w', long = "workdir")]
    cwd: Option<PathBuf>,
    /// Run as USER or USER:GROUP. @host uses the caller's numeric UID:GID for writable binds.
    #[arg(short = 'u', long, value_parser = image_user)]
    user: Option<String>,
    /// Override the image entrypoint.
    #[arg(long)]
    entrypoint: Option<String>,
    /// Bind or volume: HOST:GUEST[:ro|rw|stage]. :stage requires Linux and no --rm. On Apple Silicon see --workspace-stage for VM workspaces.
    #[arg(short = 'v', long = "volume")]
    volumes: Vec<String>,
    /// Publish a TCP port ([[HOST_IP:]HOST_PORT:]PORT).
    #[arg(short = 'p', long = "publish")]
    ports: Vec<String>,
    /// Native vCPU count (default 2); fractional Docker CPU quotas are unsupported.
    #[arg(long, visible_alias = "cpu")]
    cpus: Option<u16>,
    /// Set total guest RAM in KiB, MiB or GiB (0 selects the 512MiB default).
    #[arg(short = 'm', long, alias = "mem")]
    memory: Option<String>,
    /// Experimental shared pool: auto finds/starts the same-user daemon; a socket requires an existing pool.
    #[arg(
        long,
        value_name = "auto|SOCKET",
        conflicts_with = "vm_shared_memory_pool"
    )]
    memory_pool: Option<PathBuf>,
    /// Enable cooperative daemon memory controls (Linux); does not enable automatic offload.
    #[arg(long, conflicts_with_all = ["memory_pool", "vm_shared_memory_pool", "shared_kernel_base", "branchable"])]
    managed_memory: bool,
    /// Share boot-kernel RAM through a private directory (Apple Silicon; experimental).
    #[arg(long, value_name = "DIR")]
    shared_kernel_base: Option<PathBuf>,
    /// pVisor network: bridge (image default), none (@root and @host default), or NAME (image only).
    #[arg(long, visible_alias = "net", value_name = "NETWORK")]
    network: Option<String>,
    /// Static IPv4 in a user-defined network's configured subnet.
    #[arg(long)]
    ip: Option<std::net::Ipv4Addr>,
    /// Metadata label KEY[=VALUE]; repeated keys use the last value.
    #[arg(short = 'l', long = "label")]
    labels: Vec<String>,
    /// no, always, unless-stopped, or on-failure[:MAX_RETRIES].
    #[arg(long, default_value = "no")]
    restart: docker::RestartPolicy,
    /// Override the image's Linux stop signal.
    #[arg(long)]
    stop_signal: Option<String>,
    /// Default stop grace in nonnegative seconds.
    #[arg(long)]
    stop_timeout: Option<u64>,
    /// Disable the image's default health check.
    #[arg(long)]
    no_healthcheck: bool,
    /// Permit a detached guest to fork into independent children.
    #[arg(long)]
    branchable: bool,
    /// Image, @root or @host, followed by the literal workload arguments.
    #[arg(required_unless_present_any = ["config", "spec"], num_args = 1.., trailing_var_arg = true, value_names = ["TARGET", "COMMAND"])]
    invocation: Vec<String>,
}

impl ContainerArgs {
    fn has_file_input(&self) -> bool {
        self.file.config.is_some() || self.file.spec.is_some()
    }

    pub(super) fn resolve_input(
        self: Box<Self>,
        command: &clap::Command,
        matches: &clap::ArgMatches,
        argv: &[std::ffi::OsString],
        grouped: bool,
    ) -> anyhow::Result<crate::cli::Command> {
        use crate::cli::Command;
        use crate::session::args::{FileOptions, TaskArgs};
        ensure!(
            !grouped || !self.has_file_input(),
            "use top-level run for --config or --spec"
        );
        TaskArgs::validate_spec_options(command, matches)?;
        let file_input = self.has_file_input();
        let overrides = FileOptions::override_ids(command).collect::<Vec<_>>();
        for arg in command.get_arguments() {
            let id = arg.get_id().as_str();
            if matches.value_source(id) != Some(clap::parser::ValueSource::CommandLine)
                || matches!(
                    id,
                    "invocation"
                        | "timeout"
                        | "name"
                        | "cpus"
                        | "memory"
                        | "result_file"
                        | "no_agent_defaults"
                        | "vm_shared_memory_pool"
                )
            {
                continue;
            }
            if matches!(id, "config" | "spec" | "stage") || overrides.contains(&arg.get_id()) {
                ensure!(file_input, "unexpected argument {arg} without --config");
            } else {
                ensure!(!file_input, "{arg} cannot be combined with --config");
            }
        }
        if !file_input {
            return Ok(Command::Container(DockerCommand::Run(self)));
        }
        if !self.invocation.is_empty() {
            ensure!(
                argv.iter()
                    .rev()
                    .nth(self.invocation.len())
                    .is_some_and(|arg| arg == "--"),
                "--config cannot be combined with a target; use -- COMMAND to replace run.command"
            );
        }
        let task = self
            .file
            .into_task(self.invocation, self.name, self.cpus, self.memory)?;
        Ok(Command::Task(Box::new(self.foreground.apply(task))))
    }

    fn vm_resources(&self) -> anyhow::Result<VmShape> {
        let defaults = VmShape::default();
        Ok(VmShape {
            cpus: self
                .cpus
                .map(u8::try_from)
                .transpose()?
                .unwrap_or(defaults.cpus),
            memory_mib: self
                .memory
                .as_deref()
                .map(memory)
                .transpose()?
                .unwrap_or(defaults.memory_mib),
        })
    }

    fn validate_session_options(&self) -> anyhow::Result<()> {
        ensure!(
            !self.rm,
            "--rm is unsupported with {}; staged changes are retained for review. Use an unused --name, then pvisor review NAME --diff. Apply or discard reviewed changes before pvisor rm NAME.",
            self.invocation[0]
        );
        for (flag, given) in [
            ("--platform", self.platform.is_some()),
            ("--detach", self.detach),
            ("--detach-keys", self.connection.detach_keys.is_some()),
            ("--sig-proxy", !self.connection.sig_proxy),
            ("--user", self.user.is_some()),
            ("--entrypoint", self.entrypoint.is_some()),
            ("--publish", !self.ports.is_empty()),
            (
                "--memory-pool/-M",
                self.memory_pool.is_some() || self.file.shared_memory_pool(),
            ),
            ("--managed-memory", self.managed_memory),
            ("--shared-kernel-base", self.shared_kernel_base.is_some()),
            ("--ip", self.ip.is_some()),
            ("--label", !self.labels.is_empty()),
            ("--restart", self.restart != docker::RestartPolicy::No),
            ("--stop-signal", self.stop_signal.is_some()),
            ("--stop-timeout", self.stop_timeout.is_some()),
            ("--no-healthcheck", self.no_healthcheck),
            ("--branchable", self.branchable),
        ] {
            ensure!(!given, "{flag} is unsupported with {}", self.invocation[0]);
        }
        Ok(())
    }

    fn into_host_run(mut self) -> anyhow::Result<crate::session::args::TaskArgs> {
        if !cfg!(target_os = "linux") {
            let hint = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                crate::doctor::MAC_WORKSPACE
            } else {
                "Use a Linux host."
            };
            bail!("@host requires Linux Host staging (no fallback). {hint}");
        }
        self.validate_session_options()?;
        for (flag, given) in [
            ("--cpus", self.cpus.is_some()),
            ("--memory", self.memory.is_some()),
            ("--env", !self.env.is_empty()),
            ("--env-file", !self.env_files.is_empty()),
            ("--workdir", self.cwd.is_some()),
            ("--volume", !self.volumes.is_empty()),
        ] {
            ensure!(!given, "{flag} is unsupported with @host");
        }
        ensure!(
            self.invocation
                .get(1)
                .is_some_and(|program| !program.is_empty()),
            "@host requires a command"
        );
        ensure!(
            matches!(self.network.as_deref(), None | Some("none")),
            "@host only supports --network none; use an image or @root for --network bridge"
        );
        ensure!(
            !self.tty || crate::terminal::unix::available(),
            "@host -t requires an interactive terminal"
        );
        let run = crate::session::args::TaskArgs::safe_host(
            self.invocation.split_off(1),
            self.name,
            self.interactive || self.tty,
        );
        Ok(self.foreground.apply(run))
    }

    fn into_root_run(mut self) -> anyhow::Result<crate::session::args::TaskArgs> {
        ensure!(
            cfg!(all(target_os = "linux", target_arch = "x86_64")),
            "@root requires Linux x86_64/KVM (no fallback); use pvisor run IMAGE COMMAND on other platforms"
        );
        self.validate_session_options()?;
        let VmShape { cpus, memory_mib } = self.vm_resources()?;
        ensure!((1..=8).contains(&cpus), "@root --cpus must be 1 through 8");
        let network = match self.network.as_deref() {
            None | Some("none") => pvisor::OverlayNetMode::Off,
            Some("bridge") => pvisor::OverlayNetMode::Auto,
            _ => bail!("@root --network must be bridge or none"),
        };
        let stage = match self.volumes.as_slice() {
            [] => None,
            [value] => {
                let path = value
                    .strip_suffix(":/:stage")
                    .filter(|path| !path.is_empty() && !path.contains(':'))
                    .context("@root only supports --volume PATH:/:stage for changeset storage")?;
                Some(PathBuf::from(path))
            }
            _ => bail!("@root accepts at most one --volume PATH:/:stage"),
        };
        let terminal = crate::terminal::unix::available();
        ensure!(
            !self.tty || terminal,
            "@root -t requires an interactive terminal"
        );
        let cwd = self.cwd.map_or_else(std::env::current_dir, Ok)?;
        ensure!(cwd.is_absolute(), "--workdir must be an absolute path");
        let (env, unset_env) = environment(&self.env, &self.env_files)?;
        let shell = self.invocation.len() == 1;
        let tty = (self.tty || (shell && terminal)).then(|| {
            crate::terminal::unix::winsize(libc::STDOUT_FILENO)
                .map(|size| [size.ws_row.max(1), size.ws_col.max(1)])
                .unwrap_or([24, 80])
        });
        let command = if shell {
            vec![std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())]
        } else {
            self.invocation.split_off(1)
        };
        let run = crate::session::args::TaskArgs::host_root(
            pvisor::session_service::StageLaunch {
                cwd,
                interactive: self.interactive || shell,
                tty,
                env,
                unset_env,
            },
            command,
            stage,
            self.name,
            cpus,
            memory_mib,
            network,
        );
        Ok(self.foreground.apply(run))
    }
}

#[derive(Debug, Args)]
pub(super) struct Select {
    #[arg(required = true, num_args = 1..)]
    containers: Vec<String>,
}

/// Start one or more stopped containers.
#[derive(Debug, Args)]
pub(super) struct Start {
    /// Stream the new execution's output and return its exit status (one container).
    #[arg(short, long)]
    attach: bool,
    #[command(flatten)]
    select: Select,
}

/// Stop one or more running containers.
#[derive(Debug, Args)]
pub(super) struct Stop {
    /// Seconds before force-stop; -1 waits indefinitely for graceful exit.
    #[arg(short = 't', long, visible_alias = "time", allow_hyphen_values = true, value_parser = clap::value_parser!(i64).range(-1..))]
    timeout: Option<i64>,
    /// Override the stop signal.
    #[arg(short = 's', long)]
    signal: Option<String>,
    #[arg(required = true, num_args = 1..)]
    containers: Vec<String>,
}

/// Remove one or more containers.
#[derive(Debug, Args)]
pub(super) struct Remove {
    /// Confirm discarding remaining changes and releasing one stopped @host or @root name.
    #[arg(short, long, conflicts_with_all = ["retired", "force", "volumes"])]
    interactive: bool,
    /// Finish an interrupted directory cleanup by full container ID.
    #[arg(long, conflicts_with_all = ["force", "volumes"])]
    retired: bool,
    /// Force removal of a running container.
    #[arg(short, long)]
    force: bool,
    /// With --force, allow this many seconds for graceful shutdown (default: kill immediately).
    #[arg(short = 't', long, visible_alias = "time", requires = "force", value_parser = clap::value_parser!(u64).range(..=86400))]
    timeout: Option<u64>,
    /// Remove associated anonymous volumes.
    #[arg(short, long)]
    volumes: bool,
    #[arg(required = true, num_args = 1..)]
    containers: Vec<String>,
}

/// Add names to a local image without pulling or copying it.
#[derive(Debug, Args)]
pub(super) struct Tag {
    image: String,
    #[arg(required = true, num_args = 1..)]
    tags: Vec<String>,
}

/// Drop names but keep the local image by ID.
#[derive(Debug, Args)]
pub(super) struct Untag {
    image: String,
    tags: Vec<String>,
}

/// Remove image references.
#[derive(Debug, Args)]
pub(super) struct RemoveImages {
    /// Remove references even when containers use the image.
    #[arg(short, long)]
    force: bool,
    #[arg(required = true, num_args = 1..)]
    images: Vec<String>,
}

/// List containers.
#[derive(Debug, Args)]
pub(super) struct List {
    /// Include stopped containers. The terminal CHANGES column shows stage state, not file counts.
    #[arg(short, long)]
    all: bool,
    /// Print only container IDs.
    #[arg(short, long)]
    quiet: bool,
    /// Print full container IDs.
    #[arg(long)]
    no_trunc: bool,
    /// Omit column names from table output.
    #[arg(long)]
    noheading: bool,
    /// Filter by KEY=VALUE, e.g. publish=8080/tcp or network=dev.
    #[arg(short = 'f', long = "filter")]
    filters: Vec<String>,
    /// Format each row as json or with a template.
    #[arg(long)]
    format: Option<String>,
}

/// List local images.
#[derive(Debug, Args)]
pub(super) struct ListImages {
    /// Print only image IDs.
    #[arg(short, long)]
    quiet: bool,
    /// Print full image IDs.
    #[arg(long)]
    no_trunc: bool,
    /// Sort by repository, then tag.
    #[arg(long, value_parser = ["repository"])]
    sort: Option<String>,
    /// Filter results by KEY=VALUE.
    #[arg(short = 'f', long = "filter")]
    filters: Vec<String>,
    /// Format each row as json or with a template.
    #[arg(long)]
    format: Option<String>,
    repository: Option<String>,
}

/// Fetch the logs of a container.
#[derive(Debug, Args)]
pub(super) struct Logs {
    /// Include the Docker log details field (empty without logging attributes).
    #[arg(long)]
    details: bool,
    /// Follow log output.
    #[arg(short, long)]
    follow: bool,
    /// Replay the last N lines or all. With -f, 0 shows only new output.
    #[arg(
        short = 'n',
        long,
        value_name = "N",
        default_value = "all",
        allow_negative_numbers = true
    )]
    tail: String,
    /// Prefix each line with its UTC capture timestamp.
    #[arg(short = 't', long)]
    timestamps: bool,
    /// Include lines since an RFC3339 timestamp, Unix seconds or duration ago (e.g. 10m).
    #[arg(long, value_parser = log_time::parse, value_name = "TIME", allow_hyphen_values = true)]
    since: Option<chrono::DateTime<chrono::Utc>>,
    /// Include lines through TIME and stop following at that deadline.
    #[arg(long, value_parser = log_time::parse, value_name = "TIME", allow_hyphen_values = true)]
    until: Option<chrono::DateTime<chrono::Utc>>,
    /// Show only the execution selected when this command starts.
    #[arg(long)]
    latest_run: bool,
    container: String,
}

#[derive(Debug, Args)]
pub(super) struct Inspect {
    /// Format each result as json or with a template.
    #[arg(short = 'f', long)]
    format: Option<String>,
    #[arg(required_unless_present_any = ["files", "after_separator"], num_args = 1..)]
    selectors: Vec<String>,
    /// Restrict metadata lookup to a resource kind.
    #[arg(long = "type", value_parser = ["container", "image"])]
    kind: Option<String>,
    /// Open a read-only file view; only in this mode does -- introduce a command.
    #[arg(long, conflicts_with_all = ["format", "kind"])]
    files: bool,
    /// Open the filesystem at a task checkpoint.
    #[arg(long, requires = "files")]
    checkpoint: Option<String>,
    /// Inspect a saved workspace version from pvisor history.
    #[arg(long, requires = "files", conflicts_with = "checkpoint")]
    at: Option<String>,
    /// Look up tasks in this directory.
    #[arg(
        long = "store",
        short = 'o',
        value_name = "DIR",
        requires = "files",
        default_value_os_t = pvisor::default_session_home(),
        hide_default_value = true
    )]
    output_dir: PathBuf,
    /// Additional resource names, or the command for --files.
    #[arg(last = true, allow_hyphen_values = true, value_name = "ARG")]
    after_separator: Vec<String>,
}

/// Signal containers or cancel native tasks by stage path or ID.
#[derive(Debug, Args)]
pub(super) struct Kill {
    /// Signal to send to the container.
    #[arg(short = 's', long, default_value = "KILL")]
    signal: String,
    #[arg(required = true, num_args = 1..)]
    selectors: Vec<String>,
    /// Emit one JSON object per successful operation.
    #[arg(long)]
    json: bool,
    /// Look up a native task using this store (KILL or TERM only).
    #[arg(short = 'o', long = "store", value_name = "DIR")]
    output_dir: Option<PathBuf>,
}

/// Restart one or more containers.
#[derive(Debug, Args)]
pub(super) struct Restart {
    /// Seconds before force-stop, or -1 to wait indefinitely.
    #[arg(short = 't', long, allow_hyphen_values = true, value_parser = clap::value_parser!(i64).range(-1..))]
    timeout: Option<i64>,
    #[arg(required = true, num_args = 1..)]
    containers: Vec<String>,
}

/// Copy files or directories between a container and the host.
///
/// For staged results, review NAME --files after exit, then use
/// pvisor export NAME --path PROJECT_RELATIVE_PATH -o NEW_DIRECTORY.
#[derive(Debug, Args)]
pub(super) struct Copy {
    /// Host path or CONTAINER:PATH.
    source: String,
    /// Destination path, or - to write a container file or directory as tar to stdout.
    destination: String,
}

#[derive(Debug, Args)]
struct Connection {
    /// Override the terminal escape sequence (default: ctrl-p,ctrl-q).
    #[arg(long)]
    detach_keys: Option<detach::Keys>,
    /// Forward host signals to the container.
    #[arg(long, default_value_t=true, action=clap::ArgAction::Set, num_args=0..=1, require_equals=true, default_missing_value="true")]
    sig_proxy: bool,
}

/// Connect to the running container's main process without replaying logs.
#[derive(Debug, Args)]
pub(super) struct Attach {
    #[command(flatten)]
    connection: Connection,
    /// Do not attach standard input.
    #[arg(long)]
    no_stdin: bool,
    container: String,
}

/// Run a command in a live container or sandbox, or start a fresh offline VM from NAME@VERSION.
#[derive(Debug, Args)]
pub(super) struct Exec {
    /// Name the independent child created by NAME@VERSION.
    #[arg(long)]
    name: Option<String>,
    /// Override the terminal escape sequence (default: ctrl-p,ctrl-q).
    #[arg(long)]
    detach_keys: Option<detach::Keys>,
    /// Keep standard input open.
    #[arg(short, long)]
    interactive: bool,
    /// Allocate a pseudo-terminal.
    #[arg(short = 't', long)]
    tty: bool,
    /// Set an environment variable (KEY or KEY=VALUE).
    #[arg(short = 'e', long = "env")]
    env: Vec<String>,
    /// Read environment variables from a file.
    #[arg(long = "env-file")]
    env_files: Vec<PathBuf>,
    /// Set the working directory.
    #[arg(short = 'w', long = "workdir")]
    cwd: Option<PathBuf>,
    /// Run as USER or USER:GROUP. @host uses the caller's numeric UID:GID.
    #[arg(short = 'u', long, value_parser = image_user)]
    user: Option<String>,
    /// Target, executable and literal arguments.
    #[arg(required = true, num_args = 2.., trailing_var_arg = true, value_names = ["TARGET", "COMMAND"])]
    invocation: Vec<String>,
}

pub(super) fn run(command: DockerCommand) -> anyhow::Result<i32> {
    let grouped = matches!(command, DockerCommand::Container { .. });
    let command = command.ungroup();
    match command {
        DockerCommand::Version(args) => system::version(args),
        DockerCommand::Info(args) | DockerCommand::System(system::SystemCommand::Info(args)) => {
            system::info(args)
        }
        DockerCommand::Build(args) => build::run(args),
        DockerCommand::Network(args) => network::run(args),
        DockerCommand::Builder(args) => builder::run(args),
        DockerCommand::Compose(args) => compose::run(args),
        DockerCommand::Volume(args) => volume::run(args),
        DockerCommand::Push(args) => transfer::publish(args),
        DockerCommand::Pull(args) => transfer::pull(args),
        DockerCommand::Images(args) => image::images(args),
        DockerCommand::Tag(args) => {
            Store::discover()?.tag(&args.image, &args.tags)?;
            Ok(0)
        }
        DockerCommand::Untag(args) => {
            let store = Store::discover()?;
            match store.untag(&args.image, &args.tags) {
                Ok(()) => Ok(0),
                Err(error) => {
                    eprintln!("Error: {error:#}");
                    Ok(125)
                }
            }
        }
        DockerCommand::Export(args) => crate::session::export::export(args).map(|()| 0),
        DockerCommand::Container {
            command: ContainerCommand::Export { container, output },
        } => crate::session::export::container(&container, output).map(|()| 0),
        DockerCommand::Container {
            command:
                ContainerCommand::Branch {
                    source,
                    names,
                    offload,
                    pressure_cgroup,
                    memory_pool,
                },
        } => container::branch(
            &source,
            &names,
            offload,
            &pressure_cgroup,
            memory_pool.as_deref(),
        ),
        DockerCommand::Container {
            command: ContainerCommand::Offload { child },
        } => Store::discover()?
            .set_branch_offloaded(&child, true)
            .map(|()| 0),
        DockerCommand::Container {
            command: ContainerCommand::Resume { child },
        } => Store::discover()?
            .set_branch_offloaded(&child, false)
            .map(|()| 0),
        DockerCommand::Image {
            command: ImageCommand::Prune(args),
        } => maintenance::prune(args),
        DockerCommand::Image {
            command: ImageCommand::Owners(args),
        } => maintenance::owners(args),
        DockerCommand::Image {
            command: ImageCommand::Df(args),
        } => maintenance::df(args),
        DockerCommand::Image {
            command: ImageCommand::Verify(args),
        } => maintenance::verify(args),
        DockerCommand::Image {
            command: ImageCommand::Stats(args),
        } => maintenance::stats(args),
        DockerCommand::Image {
            command: ImageCommand::PruneStaging,
        } => {
            let removed = Store::discover()?.prune_image_staging()?;
            println!("Removed {removed} interrupted image import directories.");
            Ok(0)
        }
        DockerCommand::Container {
            command: ContainerCommand::Exists { container },
        } => Ok(i32::from(
            Store::find_existing_container(&container)?.is_none(),
        )),
        DockerCommand::Image {
            command: ImageCommand::Exists { image },
        } => Ok(i32::from(!Store::image_exists(&image)?)),
        DockerCommand::Container {
            command: ContainerCommand::Inspect(args),
        } => query::inspect(args, Some("container")),
        DockerCommand::Image {
            command: ImageCommand::Inspect(args),
        } => query::inspect(args, Some("image")),
        DockerCommand::Inspect(args) => query::inspect(args, None),
        DockerCommand::Container { .. } | DockerCommand::Image { .. } => {
            unreachable!("ungrouped command")
        }
        DockerCommand::Kill(args) => container::kill(args, grouped),
        DockerCommand::Ps(args) => query::containers(args),
        DockerCommand::Port(args) => port::run(args),
        DockerCommand::Run(args) => run::start(*args),
        DockerCommand::Attach(args) => run::attach(args),
        DockerCommand::Exec(args) => container::exec(args, grouped),
        DockerCommand::Rmi(args) => image::rmi(Store::discover()?, args),
        DockerCommand::Start(args) => container::start(args),
        DockerCommand::Stop(args) => container::stop(Store::discover()?, args),
        DockerCommand::Restart(args) => container::restart(Store::discover()?, args),
        DockerCommand::Wait(args) => container::wait(Store::discover()?, args),
        DockerCommand::Cp(args) => container::cp(args),
        DockerCommand::Rm(args) => container::rm(Store::discover()?, args),
        DockerCommand::Logs(args) => container::logs(Store::discover()?, args),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: DockerCommand,
    }

    #[rstest::rstest]
    #[case::host("@host")]
    #[case::named("nobody")]
    #[case::numeric("65534:65534")]
    fn explicit_user_is_resolved_only_before_the_target(#[case] user: &str) {
        let expected = match user {
            "@host" => unsafe { format!("{}:{}", libc::geteuid(), libc::getegid()) },
            other => other.to_owned(),
        };
        for action in ["run", "exec"] {
            let command = Cli::try_parse_from([
                "pvisor", action, "-u", user, "target", "echo", "--user", "@host",
            ])
            .unwrap()
            .command;
            let (actual, invocation) = match command {
                DockerCommand::Run(args) => (args.user, args.invocation),
                DockerCommand::Exec(args) => (args.user, args.invocation),
                _ => panic!("expected run or exec"),
            };
            assert_eq!(actual.as_ref(), Some(&expected));
            assert_eq!(invocation, ["target", "echo", "--user", "@host"]);
        }
    }

    #[test]
    fn continuation_requires_a_new_workspace_stage() {
        use std::path::Path;
        let args = ["pvisor", "run", "--workspace-from", "parent"];
        assert!(Cli::try_parse_from(args.into_iter().chain(["alpine", "true"])).is_err());
        let DockerCommand::Run(run) = Cli::try_parse_from(args.into_iter().chain([
            "--workspace-stage",
            "child",
            "alpine",
            "true",
        ]))
        .unwrap()
        .command
        else {
            panic!("expected run");
        };
        assert_eq!(run.workspace_from.as_deref(), Some(Path::new("parent")));
        assert_eq!(run.workspace_stage.as_deref(), Some(Path::new("child")));
    }

    #[test]
    fn image_workspace_rejects_container_options_and_host_targets() {
        for invalid in [
            vec!["--rm", "alpine", "true"],
            vec!["--network", "bridge", "alpine", "true"],
            vec!["-v", ".:/work", "alpine", "true"],
            vec!["@host", "true"],
            vec!["@root", "true"],
            vec!["alpine"],
        ] {
            let args = ["pvisor", "run", "--workspace-stage", "../candidate"];
            let DockerCommand::Run(run) = Cli::try_parse_from(args.into_iter().chain(invalid))
                .unwrap()
                .command
            else {
                panic!("expected run");
            };
            assert!(run::start(*run).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn host_target_uses_safe_session_and_preserves_the_literal_command() {
        for (options, spawn_options) in [
            (vec![], vec![]),
            (
                vec![
                    "--timeout=30s",
                    "--result-file=out.json",
                    "--no-agent-defaults",
                ],
                vec![
                    "--timeout=30s",
                    "--result-file=out.json",
                    "--no-agent-defaults",
                ],
            ),
            (vec!["--net=none"], vec![]),
            (
                vec!["-i", "--name", "test"],
                vec!["--stdio", "inherit", "--name", "test"],
            ),
        ] {
            for prefix in [vec!["run"], vec!["container", "run"]] {
                let command = ["claude", "--help", "--network", "host", "@root", "a b"];
                let argv = ["pvisor"]
                    .into_iter()
                    .chain(prefix)
                    .chain(options.clone())
                    .chain(["@host"])
                    .chain(command);
                let DockerCommand::Run(run) = Cli::try_parse_from(argv).unwrap().command.ungroup()
                else {
                    panic!("missing run");
                };
                let expected = crate::session::args::TaskArgs::try_parse_from(
                    ["task", "--safe"]
                        .into_iter()
                        .chain(["--overlaynet-deny-all", "--gateway-mode", "off"])
                        .chain(spawn_options.clone())
                        .chain(["--"])
                        .chain(command),
                )
                .unwrap();
                let mut expected = serde_json::to_value(expected).unwrap();
                expected["run"]["executor"] = "host".into();
                assert_eq!(
                    serde_json::to_value(run.into_host_run().unwrap()).unwrap(),
                    expected
                );
            }
        }
    }

    #[test]
    fn implicit_vm_resources_apply_only_to_vm_targets() {
        let DockerCommand::Run(run) = Cli::try_parse_from(["pvisor", "run", "alpine", "@host"])
            .unwrap()
            .command
        else {
            panic!("missing run");
        };
        assert_eq!(
            run.vm_resources().unwrap(),
            VmShape {
                cpus: 2,
                memory_mib: 512
            }
        );
        assert_eq!(run.invocation, ["alpine", "@host"]);
    }

    #[test]
    fn image_run_accepts_experiment_resource_spelling_without_changing_the_target() {
        for size in ["1GiB", "1024mib", "1048576KiB", "1g", "1024MB"] {
            let DockerCommand::Run(args) = Cli::try_parse_from([
                "pvisor",
                "run",
                "--cpu",
                "3",
                "--memory",
                size,
                "alpine",
                "echo",
                "--timeout",
                "3s",
            ])
            .unwrap()
            .command
            else {
                panic!()
            };
            assert_eq!(
                args.vm_resources().unwrap(),
                VmShape {
                    cpus: 3,
                    memory_mib: 1024
                }
            );
            assert_eq!(args.invocation, ["alpine", "echo", "--timeout", "3s"]);
            args.foreground.reject_for_image().unwrap();
        }
        assert!(
            Cli::try_parse_from(["pvisor", "run", "--cpu", "2", "--cpus", "3", "alpine"]).is_err()
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn root_run_preserves_launch_options_and_literal_workload() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.env");
        let second = dir.path().join("second.env");
        std::fs::write(&first, "A=first\nB=first\n").unwrap();
        std::fs::write(&second, "A=second\nB=second\n").unwrap();
        for (network_option, network) in [
            (None, pvisor::OverlayNetMode::Off),
            (Some("--network=none"), pvisor::OverlayNetMode::Off),
            (Some("--net=bridge"), pvisor::OverlayNetMode::Auto),
        ] {
            let argv = ["pvisor", "container", "run"]
                .into_iter()
                .chain(network_option)
                .chain([
                    "-i",
                    "--name=trial",
                    "-e",
                    "A=earlier",
                    "--env",
                    "A=value",
                    "--env-file",
                    first.to_str().unwrap(),
                    "--env-file",
                    second.to_str().unwrap(),
                    "--workdir=/work",
                    "--cpus=8",
                    "--memory=1g",
                    "--timeout=2m",
                    "--result-file=out.json",
                    "--volume=../my changes:/:stage",
                    "@root",
                    "/bin/echo",
                    "--rm",
                    "--help",
                    "--network",
                    "host",
                    "--feature",
                    "guest-only",
                ]);
            let DockerCommand::Run(args) = Cli::try_parse_from(argv).unwrap().command.ungroup()
            else {
                panic!()
            };
            let run = args.into_root_run().unwrap();
            let value = serde_json::to_value(run).unwrap();
            let restored: crate::session::args::TaskArgs =
                serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(restored).unwrap(), value);
            assert_eq!(value["stage_launch"]["interactive"], true);
            assert!(value["stage_launch"]["tty"].is_null());
            assert_eq!(value["stage_launch"]["env"]["A"], "value");
            assert_eq!(value["stage_launch"]["env"]["B"], "second");
            assert_eq!(value["stage_launch"]["cwd"], "/work");
            assert_eq!(value["run"]["name"], "trial");
            assert_eq!(value["run"]["timeout"], 120_000);
            assert_eq!(value["result_file"], "out.json");
            assert_eq!(value["run"]["cpu"], 8);
            assert_eq!(value["run"]["memory"], 1 << 30);
            assert_eq!(value["run"]["executor"], "vm");
            assert_eq!(value["vm"]["rootfs"], "host");
            assert_eq!(value["no_agent_defaults"], true);
            assert_eq!(
                value["overlaynet"]["overlaynet"],
                serde_json::json!(network)
            );
            assert_eq!(value["stage"], "../my changes");
            assert_eq!(
                value["command"],
                serde_json::json!([
                    "/bin/echo",
                    "--rm",
                    "--help",
                    "--network",
                    "host",
                    "--feature",
                    "guest-only"
                ])
            );
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn root_defaults_to_attached_shell_without_an_image() {
        let DockerCommand::Run(args) = Cli::try_parse_from(["pvisor", "run", "@root"])
            .unwrap()
            .command
        else {
            panic!()
        };
        assert_eq!(
            args.vm_resources().unwrap(),
            VmShape {
                cpus: 2,
                memory_mib: 512
            }
        );
        let run = serde_json::to_value(args.into_root_run().unwrap()).unwrap();
        assert_eq!(run["stage_launch"]["interactive"], true);
        assert_eq!(
            run["command"],
            serde_json::json!([std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())])
        );
        assert!(run["stage"].is_null());
    }

    #[test]
    fn managed_memory_is_explicit_and_conflicts_with_pager() {
        use clap::Parser;
        let parsed = crate::cli::Cli::try_parse_from([
            "pvisor",
            "run",
            "--managed-memory",
            "alpine",
            "sleep",
            "1",
        ]);
        assert!(parsed.is_ok());
        assert!(
            Cli::try_parse_from([
                "pvisor",
                "run",
                "--branchable",
                "--managed-memory",
                "alpine"
            ])
            .is_err()
        );
        assert!(
            crate::cli::Cli::try_parse_from(["pvisor", "run", "--managed-memory", "-M", "alpine"])
                .is_err()
        );
    }

    #[test]
    fn grouped_workload_arguments_and_exec_env_files_use_existing_contracts() {
        let parsed = Cli::try_parse_from([
            "pvisor",
            "container",
            "run",
            "alpine",
            "echo",
            "-h",
            "--help",
        ])
        .unwrap();
        let DockerCommand::Run(args) = parsed.command.ungroup() else {
            panic!()
        };
        assert_eq!(args.invocation, ["alpine", "echo", "-h", "--help"]);

        let temporary = tempfile::tempdir().unwrap();
        let file = temporary.path().join("env");
        std::fs::write(&file, "FIRST=file\nSECOND=kept\n").unwrap();
        for prefix in [vec!["pvisor", "exec"], vec!["pvisor", "container", "exec"]] {
            let mut argv = prefix;
            argv.extend([
                "--env-file",
                file.to_str().unwrap(),
                "-e",
                "FIRST=explicit",
                "instance",
                "echo",
                "--env-file",
                "guest-only",
            ]);
            let parsed = Cli::try_parse_from(argv).unwrap();
            let DockerCommand::Exec(args) = parsed.command.ungroup() else {
                panic!()
            };
            let (env, unset) = environment(&args.env, &args.env_files).unwrap();
            assert_eq!(env["FIRST"], "explicit");
            assert_eq!(env["SECOND"], "kept");
            assert!(unset.is_empty());
            assert_eq!(
                args.invocation,
                ["instance", "echo", "--env-file", "guest-only"]
            );
        }
    }

    #[test]
    fn stop_timeout_accepts_docker_infinite_wait_and_rejects_other_negative_values() {
        for (value, expected) in [("-1", -1), ("0", 0), ("10", 10)] {
            let parsed =
                Cli::try_parse_from(["pvisor", "stop", "--timeout", value, "container"]).unwrap();
            let DockerCommand::Stop(args) = parsed.command else {
                panic!()
            };
            assert_eq!(args.timeout, Some(expected));
            assert_eq!(args.containers, ["container"]);
        }
        assert!(Cli::try_parse_from(["pvisor", "stop", "-t=-2", "container"]).is_err());
        assert!(Cli::try_parse_from(["pvisor", "stop", "--timeout=-2", "container"]).is_err());
    }
    #[test]
    fn shared_pool_shortcut_preserves_image_and_guest_arguments() {
        let parsed =
            Cli::try_parse_from(["pvisor", "run", "-M", "-m", "256m", "alpine", "echo", "-M"])
                .unwrap();
        let DockerCommand::Run(args) = parsed.command else {
            panic!()
        };
        assert!(args.file.shared_memory_pool());
        assert!(args.memory_pool.is_none());
        assert_eq!(args.vm_resources().unwrap().memory_mib, 256);
        assert_eq!(args.invocation, ["alpine", "echo", "-M"]);
        assert!(
            Cli::try_parse_from(["pvisor", "run", "-M", "--memory-pool", "auto", "alpine"])
                .is_err()
        );
    }
    #[test]
    fn docker_network_and_ip_options_replace_custom_peer_flags() {
        let parsed = Cli::try_parse_from([
            "pvisor",
            "run",
            "--network",
            "dev",
            "--ip",
            "172.18.0.11",
            "alpine",
        ])
        .unwrap();
        let DockerCommand::Run(args) = parsed.command else {
            panic!()
        };
        assert_eq!(args.network.as_deref(), Some("dev"));
        assert_eq!(args.ip, Some("172.18.0.11".parse().unwrap()));
        let parsed = Cli::try_parse_from(["pvisor", "run", "--net=dev", "alpine"]).unwrap();
        let DockerCommand::Run(args) = parsed.command else {
            panic!()
        };
        assert_eq!(args.network.as_deref(), Some("dev"));
        assert!(args.ip.is_none());
        assert!(Cli::try_parse_from(["pvisor", "run", "--peer-network", "dev", "alpine"]).is_err());
        assert!(
            Cli::try_parse_from(["pvisor", "run", "--peer-address", "192.0.2.11", "alpine"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "pvisor",
                "network",
                "create",
                "--subnet",
                "172.20.0.0/24",
                "dev"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["pvisor", "network", "connect", "dev", "container"]).is_err());
    }

    #[test]
    fn pull_credentials_require_a_password_source_bound_to_the_username() {
        let parsed = Cli::try_parse_from([
            "pvisor",
            "pull",
            "--username",
            "deploy",
            "--password-stdin",
            "harbor.internal/task:1",
        ])
        .unwrap();
        let DockerCommand::Pull(transfer::Pull {
            username,
            password_stdin,
            image,
            ..
        }) = parsed.command
        else {
            panic!()
        };
        assert_eq!(username.as_deref(), Some("deploy"));
        assert!(password_stdin);
        assert_eq!(image, "harbor.internal/task:1");
        // A password without its username, or both password sources at once.
        assert!(
            Cli::try_parse_from([
                "pvisor",
                "pull",
                "--password",
                "p",
                "harbor.internal/task:1"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "pvisor",
                "pull",
                "--username",
                "deploy",
                "--password",
                "p",
                "--password-stdin",
                "harbor.internal/task:1"
            ])
            .is_err()
        );
        for source in [
            ["--from", "https://mirror.example/image"],
            ["--images-dir", "catalog"],
        ] {
            assert!(
                Cli::try_parse_from([
                    "pvisor",
                    "image",
                    "pull",
                    "--username",
                    "deploy",
                    "--password-stdin",
                    source[0],
                    source[1],
                    "harbor.internal/task:1",
                ])
                .is_err()
            );
        }
        // Both grouped spellings route to the same command after ungrouping.
        let grouped = Cli::try_parse_from([
            "pvisor",
            "image",
            "pull",
            "--username",
            "deploy",
            "--password-stdin",
            "harbor.internal/task:1",
        ])
        .unwrap()
        .command
        .ungroup();
        let DockerCommand::Pull(transfer::Pull {
            username: grouped_user,
            image: grouped_image,
            ..
        }) = grouped
        else {
            panic!()
        };
        assert_eq!(grouped_user.as_deref(), Some("deploy"));
        assert_eq!(grouped_image, "harbor.internal/task:1");
    }

    #[test]
    fn docker_platform_options_precede_the_image_and_preserve_guest_flags() {
        let parsed =
            Cli::try_parse_from(["pvisor", "pull", "--platform=linux/amd64", "alpine"]).unwrap();
        let DockerCommand::Pull(transfer::Pull {
            platform,
            image,
            username,
            ..
        }) = parsed.command
        else {
            panic!()
        };
        assert_eq!(platform.as_deref(), Some("linux/amd64"));
        assert_eq!(image, "alpine");
        assert!(username.is_none());
        let parsed = Cli::try_parse_from([
            "pvisor",
            "run",
            "--platform",
            "linux/arm64/v8",
            "alpine",
            "echo",
            "--platform=guest",
        ])
        .unwrap();
        let DockerCommand::Run(args) = parsed.command else {
            panic!()
        };
        assert_eq!(args.platform.as_deref(), Some("linux/arm64/v8"));
        assert_eq!(args.invocation, ["alpine", "echo", "--platform=guest"]);
        for command in ["pull", "run"] {
            assert!(
                Cli::try_parse_from(["pvisor", command, "--platform=windows/amd64", "alpine",])
                    .is_err()
            );
        }
    }
    #[test]
    fn command_names_and_guest_arguments_have_separate_boundaries() {
        let parsed = Cli::try_parse_from([
            "pvisor",
            "run",
            "--name",
            "test",
            "alpine",
            "sh",
            "-c",
            "echo --privileged",
        ])
        .unwrap();
        let DockerCommand::Run(args) = parsed.command else {
            panic!()
        };
        assert_eq!(args.invocation, ["alpine", "sh", "-c", "echo --privileged"]);
        assert!(Cli::try_parse_from(["pvisor", "run", "--privileged", "alpine"]).is_err());
        let parsed = Cli::try_parse_from(["pvisor", "run", "alpine", "--help"]).unwrap();
        let DockerCommand::Run(args) = parsed.command else {
            panic!()
        };
        assert_eq!(args.invocation, ["alpine", "--help"]);
        assert!(matches!(
            Cli::try_parse_from(["pvisor", "build", "."])
                .unwrap()
                .command,
            DockerCommand::Build(_)
        ));
        assert!(Cli::try_parse_from(["pvisor", "build", "--privileged", "."]).is_err());
        for command in [
            "run", "build", "pull", "images", "rmi", "exec", "ps", "start", "stop", "rm", "logs",
        ] {
            let error = Cli::try_parse_from(["pvisor", command, "--help"]).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
        }
    }
    #[test]
    fn docker_environment_files_and_explicit_unsets_preserve_precedence() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("env");
        let missing = format!("PVISOR_DOCKER_UNSET_{}", uuid::Uuid::new_v4().simple());
        std::fs::write(
            &file,
            format!("# comment\nVALUE=file\n{missing}=from-file\n"),
        )
        .unwrap();
        let (env, unset) =
            environment(&["VALUE=cli value".into(), missing.clone()], &[file]).unwrap();
        assert_eq!(env.get("VALUE").unwrap(), "cli value");
        assert!(!env.contains_key(&missing));
        assert_eq!(unset, [missing]);
    }

    #[test]
    fn staged_volumes_are_explicit_binds_and_never_allocate_managed_volumes() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path().join("store")).unwrap();
        for dir in ["source", "source:with:colons"] {
            let source = root.path().join(dir);
            std::fs::create_dir(&source).unwrap();
            for mode in ["stage", "ro", "rw"] {
                let mount = store
                    .resolve_mount(&format!("{}:/workspace:{mode}", source.display()))
                    .unwrap();
                assert_eq!(mount.source, source.canonicalize().unwrap());
                assert_eq!(mount.target, PathBuf::from("/workspace"));
                assert_eq!(mount.read_only, mode == "ro");
                assert_eq!(mount.staged, mode == "stage");
                assert!(mount.volume.is_none());
            }
        }
        for value in [
            "named:/proc/secret",
            "named:relative",
            "named:/workspace:stage",
            ":/workspace:stage",
            "/workspace:stage",
            "named:/workspace:ro,stage",
            "named:/workspace:stage,rw",
        ] {
            assert!(store.resolve_mount(value).is_err(), "{value}");
        }
        assert_eq!(
            std::fs::read_dir(root.path().join("store/volumes"))
                .unwrap()
                .count(),
            0
        );
        let named = store.resolve_mount("named:/workspace:ro").unwrap();
        assert_eq!(named.volume.as_deref(), Some("named"));
        assert!(named.read_only && !named.staged);
        let anonymous = store.resolve_mount("/workspace").unwrap();
        assert!(anonymous.volume.unwrap().starts_with("anonymous:"));
        assert!(!anonymous.staged);
    }

    #[test]
    fn run_and_build_accept_the_same_binary_memory_units() {
        for size in ["524288KiB", "512MiB", "1GiB", "512m"] {
            for (command, target) in [("run", "alpine"), ("build", ".")] {
                Cli::try_parse_from(["pvisor", command, "--memory", size, target]).unwrap();
            }
        }
    }

    #[test]
    fn resource_and_port_values_are_validated_before_startup() {
        assert_eq!(memory("512m").unwrap(), 512);
        assert!(memory("0").is_err());
        assert!(memory("18446744073709551615g").is_err());
        let publish = docker::parse_port_mapping("127.0.0.1:8080:80/tcp").unwrap();
        assert_eq!((publish.host, publish.guest), (8080, 80));
        assert_eq!(docker::parse_port_mapping("80").unwrap().host, 0);
        assert!(docker::parse_port_mapping("53:53/udp").is_err());
        assert!(docker::parse_port_mapping("1:0").is_err());
    }
}
