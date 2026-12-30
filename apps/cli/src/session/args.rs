//! Spawn arguments and conversions from command-line values.
use clap::{Args, ValueEnum};
use pvisor::session_service::StageLaunch;
use pvisor::{
    ContainerMount, ContainerNetwork, ContainerPlatform, FilesystemMode, GatewayMode,
    OverlayNetMode, OverlayNetPolicy, TaskExecutorKind, TaskStdio,
};
use pvisor_core::gateway::{CaptureLevel, ModelRoute};
use pvisor_core::network::{NetworkAccessRule, NetworkBandwidthLimit};
use serde::Deserialize;
use std::{path::PathBuf, str::FromStr};

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct ByteSize(pub(super) u64);

impl FromStr for ByteSize {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        parse_scaled(
            value,
            &[
                ("kib", 1 << 10),
                ("kb", 1_000),
                ("mib", 1 << 20),
                ("mb", 1_000_000),
                ("gib", 1 << 30),
                ("gb", 1_000_000_000),
                ("b", 1),
            ],
        )
        .map(ByteSize)
    }
}

fn parse_scaled(value: &str, units: &[(&str, u64)]) -> Result<u64, String> {
    let normalized = value.trim().to_ascii_lowercase();
    let (number, multiplier) = units
        .iter()
        .find_map(|(suffix, multiplier)| {
            normalized
                .strip_suffix(suffix)
                .map(|number| (number, *multiplier))
        })
        .unwrap_or((normalized.as_str(), 1));
    let number = number
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("invalid size/duration: {value:?}"))?;
    number
        .checked_mul(multiplier)
        .ok_or_else(|| format!("size/duration overflows u64: {value:?}"))
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct DurationMs(pub(super) u64);

impl FromStr for DurationMs {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        parse_scaled(
            value,
            &[("ms", 1), ("s", 1_000), ("m", 60_000), ("h", 3_600_000)],
        )
        .map(DurationMs)
    }
}
#[cfg(target_os = "linux")]
pub(crate) const RUN_COMMAND_LONG_ABOUT: &str = "Start a task with explicit execution settings. Host tasks keep the host filesystem view by default and write directly to the workspace. Use pvisor run @host for staged local tools, or configure --filesystem sandbox for access restrictions, --stage for staging and --overlaynet for network policy.";

#[cfg(target_os = "macos")]
pub(crate) const RUN_COMMAND_LONG_ABOUT: &str = MACOS_RUN_COMMAND_LONG_ABOUT;

#[cfg(any(target_os = "macos", test))]
const MACOS_RUN_COMMAND_LONG_ABOUT: &str = "Start a task with explicit execution settings. Host writes are direct. Host staging is unsupported on macOS: use a VM with an image or prepared Linux rootfs for --safe or --stage.\n\nUse --filesystem sandbox for Seatbelt filesystem restrictions. Full-disk reads remain ambient unless filesystem sandboxing is requested; selective network policies remain cooperative. With --overlaynet-deny-all, Seatbelt blocks non-loopback IP traffic and ambient host Unix sockets while permitting loopback proxy access and task-scoped Unix IPC.\n\nUnavailable isolation capabilities are reported as warnings in best-effort mode. With --strict, insufficient isolation guarantees cause the task to fail before Agent execution.";

pub(crate) const RUN_COMMAND_ABOUT: &str =
    "Legacy task launcher (planned for retirement); prefer run for new workloads";
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) const RUN_COMMAND_LONG_ABOUT: &str = RUN_COMMAND_ABOUT;

#[cfg(target_os = "linux")]
const EXECUTOR_HELP: &str = "Execution provider: host, container, or vm. `vm` uses the linked pvisor-vm runtime with KVM on Linux; host supports optional filesystem and network isolation";
#[cfg(target_os = "macos")]
const EXECUTOR_HELP: &str = "Execution provider: host, container, or vm. `vm` uses the linked pvisor-vm runtime with HVF on macOS; host supports optional filesystem and network isolation";
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const EXECUTOR_HELP: &str = "Execution provider for the Agent command";

#[cfg(target_os = "linux")]
const DENY_ALL_HELP: &str = "Deny all OverlayNet egress. VM `auto` enforces this on guest TCP; host execution uses a private network namespace when supported";
#[cfg(target_os = "macos")]
const DENY_ALL_HELP: &str = "Deny all OverlayNet egress. VM `auto` enforces this on guest TCP; host execution uses Seatbelt when supported";
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const DENY_ALL_HELP: &str = "Deny all OverlayNet egress; direct sockets remain outside the cooperative host/container proxy rule";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContainerLaunch {
    pub name: Option<String>,
    pub logs: bool,
}

#[derive(Debug, Args)]
pub(crate) struct ForegroundOptions {
    /// Workload deadline for --workspace-stage, @host or @root (e.g. 500ms, 30s, 5m; bare numbers are ms).
    #[arg(long, value_name = "DURATION")]
    timeout: Option<DurationMs>,
    /// Write ExecutionResult JSON directly to a new host file outside task storage; not staged, never overwritten (--workspace-stage, @host or @root).
    #[arg(long, value_name = "FILE")]
    result_file: Option<PathBuf>,
    /// Skip personal Agent files and presets on @host. Already the default on @root.
    #[arg(long)]
    no_agent_defaults: bool,
}

impl ForegroundOptions {
    pub(crate) fn apply(self, mut run: TaskArgs) -> TaskArgs {
        run.run.timeout = self.timeout;
        run.result_file = self.result_file;
        run.no_agent_defaults |= self.no_agent_defaults;
        run
    }

    pub(crate) fn reject_for_image(&self) -> anyhow::Result<()> {
        for (flag, given) in [
            ("--timeout", self.timeout.is_some()),
            ("--result-file", self.result_file.is_some()),
            ("--no-agent-defaults", self.no_agent_defaults),
        ] {
            anyhow::ensure!(!given, "{flag} requires @host or @root");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskArgs {
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) container_launch: Option<ContainerLaunch>,
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) stage_launch: Option<StageLaunch>,
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) workspace_from: Option<PathBuf>,
    /// Prepared JSON task specification for delegated execution. Requires --result-file and the host executor.
    #[arg(long, value_name = "FILE")]
    pub(super) spec: Option<PathBuf>,
    /// TOML task configuration. Explicit CLI values take precedence over the file, which replaces personal Agent defaults.
    #[arg(long, value_name = "FILE")]
    pub(super) config: Option<PathBuf>,

    /// Skip personal Agent files and command-specific presets.
    #[arg(long)]
    pub(super) no_agent_defaults: bool,

    /// Write ExecutionResult JSON directly to a new host file outside task storage; not staged, never overwritten. Required with --spec.
    #[arg(long, value_name = "FILE")]
    pub(super) result_file: Option<PathBuf>,

    /// Changeset directory; requests a private filesystem view unless --filesystem host is set.
    #[arg(long, value_name = "PATH")]
    pub(super) stage: Option<PathBuf>,

    #[command(flatten, next_help_heading = "Task options")]
    pub(super) run: TaskOverrides,
    #[command(flatten, next_help_heading = "Container executor options")]
    pub(super) container: ContainerOverrides,
    #[command(flatten, next_help_heading = "VM executor options")]
    pub(super) vm: VmOverrides,
    #[command(flatten, next_help_heading = "OverlayFS options")]
    pub(super) overlayfs: OverlayFsOverrides,
    #[command(flatten, next_help_heading = "OverlayNet options")]
    pub(super) overlaynet: OverlayNetOverrides,
    #[command(flatten, next_help_heading = "Gateway options")]
    pub(super) gateway: GatewayOverrides,
    #[command(flatten, next_help_heading = "Recording options")]
    pub(super) record: RecordOverrides,

    /// Agent command; replaces `run.command` from the TOML spec.
    #[arg(trailing_var_arg = true)]
    pub(super) command: Vec<String>,
}

impl TaskArgs {
    pub(crate) fn host_root(
        launch: StageLaunch,
        command: Vec<String>,
        stage: Option<PathBuf>,
        name: Option<String>,
        cpus: u8,
        memory_mib: u32,
        network: OverlayNetMode,
    ) -> Self {
        Self {
            stage_launch: Some(launch),
            no_agent_defaults: true,
            stage,
            run: TaskOverrides {
                name,
                executor: Some(TaskExecutorKind::Vm),
                memory: Some(ByteSize(u64::from(memory_mib) * 1024 * 1024)),
                cpu: Some(u16::from(cpus)),
                ..Default::default()
            },
            vm: VmOverrides {
                rootfs: Some("host".into()),
                ..Default::default()
            },
            overlaynet: OverlayNetOverrides {
                overlaynet: Some(network),
                ..Default::default()
            },
            command,
            ..Default::default()
        }
    }

    pub(crate) fn image_workspace(image: String, command: Vec<String>, stage: PathBuf) -> Self {
        let mut args = Self::safe_host(command, None, false);
        args.run.executor = Some(TaskExecutorKind::Vm);
        args.run.stdio = Some(TaskStdio::Capture);
        args.no_agent_defaults = true;
        args.stage = Some(stage);
        args.vm.rootfs = Some(format!("image={image}"));
        args
    }

    pub(crate) fn safe_host(command: Vec<String>, name: Option<String>, interactive: bool) -> Self {
        Self {
            command,
            run: TaskOverrides {
                executor: Some(TaskExecutorKind::Host),
                safe: true,
                stdio: interactive.then_some(TaskStdio::Inherit),
                name,
                ..Default::default()
            },
            overlaynet: OverlayNetOverrides {
                overlaynet_deny_all: true,
                ..Default::default()
            },
            gateway: GatewayOverrides {
                gateway_mode: Some(GatewayMode::Off),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    pub(crate) fn check_result_file(&self) -> anyhow::Result<()> {
        if let Some(path) = &self.result_file {
            super::layout::check_new_result_file(path)?;
        }
        Ok(())
    }

    pub(crate) fn noninteractive_host(&self) -> bool {
        self.stage_launch.is_none()
            && self.container_launch.is_some()
            && self.run.stdio != Some(TaskStdio::Inherit)
    }

    pub(crate) fn inherits_terminal_input(&self) -> anyhow::Result<bool> {
        let Some(path) = &self.spec else {
            return Ok(self.stage_launch.as_ref().is_none_or(|stage| {
                // The VMM also puts terminal outputs in raw mode. Transfer the
                // foreground group even when the workload's stdin is closed.
                stage.interactive || crate::terminal::unix::available()
            }));
        };
        let spec = super::config::load_spec(path)?;
        let pvisor_core::Invocation::Process(process) = &spec.invocation;
        Ok(process.stdin == pvisor_core::StdioMode::Inherit)
    }

    pub(crate) fn validate_spec_options(
        &self,
        root: &clap::Command,
        parsed: &clap::ArgMatches,
    ) -> anyhow::Result<()> {
        if self.spec.is_none() {
            return Ok(());
        }
        let (name, matches) = parsed
            .subcommand()
            .ok_or_else(|| anyhow::anyhow!("missing spawn arguments"))?;
        let command = root
            .find_subcommand(name)
            .ok_or_else(|| anyhow::anyhow!("missing spawn command"))?;
        // Check the parser's explicit inputs, including aliases and explicit false values.
        // New execution options must not silently become valid for a prepared SessionSpec.
        for arg in command.get_arguments() {
            let id = arg.get_id().as_str();
            if matches.value_source(id) != Some(clap::parser::ValueSource::CommandLine) {
                continue;
            }
            match id {
                "spec" | "result_file" | "stage" => {}
                "executor" if self.run.executor == Some(TaskExecutorKind::Host) => {}
                "config" => anyhow::bail!("--spec and --config are mutually exclusive"),
                "command" => anyhow::bail!("a command cannot be combined with a JSON --spec"),
                _ => anyhow::bail!(
                    "JSON --spec supports only host execution with --result-file, optional --stage and --executor host; cannot override {arg}"
                ),
            }
        }
        anyhow::ensure!(
            self.result_file.is_some(),
            "JSON --spec requires --result-file"
        );
        Ok(())
    }

    pub(super) fn has_explicit_grants(&self) -> bool {
        !self.overlaynet.overlaynet_allow.is_empty()
            || !self.overlaynet.overlaynet_rule.is_empty()
            || self.overlaynet.overlaynet_policy.is_some()
            || !self.run.pass_env.is_empty()
            || !self.container.container_mount.is_empty()
            || !self.overlayfs.mounts.is_empty()
    }
}

#[derive(Debug, Clone, Default, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskOverrides {
    /// Require sandbox isolation and apply Agent-aware network/file presets; explicit CLI overrides win. Does not select an executor.
    #[arg(long)]
    pub(super) safe: bool,
    /// Human-readable task label, not a unique container name.
    #[arg(long)]
    pub(super) name: Option<String>,
    #[arg(long, value_parser = super::values::run_executor_kind(), help = EXECUTOR_HELP)]
    pub(super) executor: Option<TaskExecutorKind>,
    /// Filesystem access policy; independent from OverlayNet and OverlayFS staging.
    #[arg(long, value_parser = super::values::filesystem_mode())]
    pub(super) filesystem: Option<FilesystemMode>,
    /// Fail the task when it runs longer than DURATION (for example `30s` or `5m`).
    #[arg(long, value_name = "DURATION")]
    pub(super) timeout: Option<DurationMs>,
    /// Agent stdio: `inherit` keeps the terminal, `capture` saves output in the task record.
    #[arg(long, value_parser = super::values::run_stdio())]
    pub(super) stdio: Option<TaskStdio>,
    /// Fail before execution unless every requested capability has a non-bypassable boundary.
    #[arg(long)]
    pub(super) strict: bool,
    /// Maximum memory for the Agent execution (for example `256MiB` or `4GB`).
    #[arg(long, visible_alias = "mem", value_name = "SIZE")]
    pub(super) memory: Option<ByteSize>,
    /// VM vCPU count; requires --vm or --executor vm.
    #[arg(long, value_name = "COUNT")]
    pub(super) cpu: Option<u16>,
    /// Project one host environment variable by name; repeat as needed.
    #[arg(long, value_name = "NAME")]
    pub(super) pass_env: Vec<String>,
    /// Clear environment names inherited from the TOML pass_env list before applying --pass-env.
    /// The --safe preset clears this list internally; this flag also works on its own.
    #[arg(long, hide = true)]
    pub(super) clear_pass_env: bool,
    /// Maximum processes/threads admitted for the task.
    #[arg(long, value_name = "COUNT")]
    pub(super) max_processes: Option<u64>,
    /// CPU-time budget (for example `500ms`, `5s`, or `1m`).
    #[arg(long, value_name = "DURATION")]
    pub(super) max_cpu_time: Option<DurationMs>,
    /// Maximum open file descriptors.
    #[arg(long, value_name = "COUNT")]
    pub(super) max_open_files: Option<u64>,
    /// Maximum size of a file created by the Agent (for example `8MiB`).
    #[arg(long = "max-file-size", value_name = "SIZE")]
    pub(super) max_file_size: Option<ByteSize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ContainerOverrides {
    /// Native OCI runtime executable (defaults to `runc`).
    #[arg(long, value_name = "PATH")]
    pub(super) container_runtime: Option<PathBuf>,
    /// OCI image containing the Agent command; requires the container executor.
    #[arg(long, value_name = "IMAGE")]
    pub(super) container_image: Option<String>,
    /// Existing OCI rootfs directory (otherwise container image is prepared).
    #[arg(long, value_name = "PATH")]
    pub(super) container_rootfs: Option<PathBuf>,
    /// Assert the native OCI platform (`linux/amd64` or `linux/arm64`).
    /// Must match the host architecture; cross-platform selection is unsupported.
    #[arg(long, value_name = "PLATFORM")]
    pub(super) container_platform: Option<ContainerPlatform>,
    /// Container network mode; host keeps the in-process Gateway reachable.
    #[arg(long, value_parser = super::values::container_network())]
    pub(super) container_network: Option<ContainerNetwork>,
    /// Container-native workdir used when pVisor does not inject an OverlayFS cwd.
    #[arg(long, value_name = "PATH")]
    pub(super) container_workdir: Option<PathBuf>,
    /// Container user (`uid`, `uid:gid`, or name).
    #[arg(long, value_name = "USER")]
    pub(super) container_user: Option<String>,
    /// Mount the image root filesystem read-only.
    #[arg(long, value_name = "BOOL", num_args = 0..=1, default_missing_value = "true")]
    pub(super) container_read_only_rootfs: Option<bool>,
    /// TOML inline-table bind mount; repeat to replace configured mounts.
    #[arg(long, value_name = "MOUNT")]
    pub(super) container_mount: Vec<ContainerMountArg>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VmOverrides {
    /// Host-only VM control socket; requires an existing private (0700) parent and a new path.
    #[arg(long = "vm-control-socket", value_name = "PATH")]
    pub(super) vm_control_socket: Option<PathBuf>,
    /// Create a private file backing the VM's live RAM (must not already exist).
    #[arg(long = "vm-ram-backing", value_name = "FILE")]
    pub(super) vm_ram_backing: Option<PathBuf>,
    /// Commit RAM as Seekable base/delta generations (requires Linux FUSE).
    #[arg(long = "vm-ram-compression", value_name = "BOOL", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub(super) vm_ram_compression: Option<bool>,
    /// Linux x86_64 live cold RAM compression in an instance-local store (requires kernel-fault userfaultfd access; no FUSE).
    #[arg(long = "vm-cold-ram-compression", value_name = "BOOL", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub(super) vm_cold_ram_compression: Option<bool>,
    /// Opt in to host RAM dedup and cross-workload sharing risks; shared live RAM is skipped, private restored COW is eligible. Advice is not merged bytes.
    #[arg(long = "vm-ram-dedup", value_name = "BOOL", num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub(super) vm_ram_dedup: Option<bool>,
    /// Experimental shared pool: auto finds/starts the same-user daemon; a socket requires an existing pool.
    #[arg(long = "vm-memory-pool", value_name = "auto|SOCKET")]
    pub(super) vm_memory_pool: Option<PathBuf>,
    /// Use the same-user shared memory pool, starting its daemon if needed (--vm-memory-pool auto).
    #[arg(short = 'M', conflicts_with = "vm_memory_pool")]
    #[serde(default)]
    pub(super) vm_shared_memory_pool: bool,
    /// Caller-provided same-host resource service for restored RAM; no bundled node server.
    #[arg(long = "vm-node-socket", value_name = "SOCKET")]
    pub(super) vm_node_socket: Option<PathBuf>,
    /// Immutable filesystem pool for Linux x86_64 no-network native checkpoints.
    /// Must be independent of VM-writable roots and on the task's volume.
    #[arg(long = "vm-snapshot-filesystem-pool", value_name = "DIR")]
    pub(super) vm_snapshot_filesystem_pool: Option<PathBuf>,
    /// Shorthand for `--executor vm`.
    #[arg(long)]
    pub(super) vm: bool,
    /// Rootfs for the selected VM or container: host (Linux), <PATH>, or image=<IMAGE>.
    #[arg(long)]
    pub(super) rootfs: Option<String>,
    /// Private SnapshotStore containing a durably prepared rootfs.
    #[arg(long, requires = "rootfs_base", conflicts_with = "rootfs")]
    pub(super) rootfs_base_store: Option<PathBuf>,
    /// Prepared base id; requires --rootfs-base-store, not an immutability promise.
    #[arg(long, requires = "rootfs_base_store", conflicts_with = "rootfs")]
    pub(super) rootfs_base: Option<String>,
    /// Content-addressed OCI image cache directory.
    #[arg(long = "image-store", value_name = "DIR")]
    pub(super) vm_image_store: Option<PathBuf>,
    /// Directory containing libkrunfw; packaged builds discover it automatically.
    #[arg(long = "vm-library-dir", value_name = "PATH")]
    pub(super) vm_library_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct ContainerMountArg(pub(super) ContainerMount);

impl FromStr for ContainerMountArg {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        #[derive(Deserialize)]
        struct Wrapper {
            mount: ContainerMount,
        }
        let source = format!("mount = {{ {value} }}");
        toml::from_str::<Wrapper>(&source)
            .map(|wrapper| Self(wrapper.mount))
            .map_err(|error| format!("invalid container mount: {error}"))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FilesystemMountArg {
    pub(super) source: PathBuf,
    pub(super) target: PathBuf,
    pub(super) access: FilesystemLevel,
}

impl FromStr for FilesystemMountArg {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut parts = value.rsplitn(2, ':');
        let access = parts.next().unwrap_or("read");
        let rest = parts.next().unwrap_or(value);
        let access = match access {
            "read" => FilesystemLevel::Read,
            "stage" => FilesystemLevel::Stage,
            "write" => FilesystemLevel::Write,
            "deny" => {
                return Err("--mount does not support deny; use --access PATH-GLOB:deny".into());
            }
            _ => {
                return Err(format!(
                    "invalid mount access `{access}`; use read, stage, or write"
                ));
            }
        };
        let mut paths = rest.splitn(2, ':');
        let source = PathBuf::from(paths.next().unwrap_or_default());
        if source.as_os_str().is_empty() {
            return Err("mount source is empty".into());
        }
        let target = paths
            .next()
            .map(PathBuf::from)
            .unwrap_or_else(|| source.clone());
        Ok(Self {
            source,
            target,
            access,
        })
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FilesystemAccessArg {
    pub(super) path: String,
    pub(super) level: FilesystemLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum FilesystemLevel {
    Deny,
    Read,
    Warn,
    Stage,
    Write,
}

impl From<FilesystemLevel> for pvisor::FilesystemAccessLevel {
    fn from(level: FilesystemLevel) -> Self {
        match level {
            FilesystemLevel::Deny => Self::Deny,
            FilesystemLevel::Read => Self::Read,
            FilesystemLevel::Warn => Self::Warn,
            FilesystemLevel::Stage => Self::Stage,
            FilesystemLevel::Write => Self::Write,
        }
    }
}

impl FromStr for FilesystemAccessArg {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (path, level) = value
            .rsplit_once(':')
            .ok_or_else(|| "access must use PATH-GLOB:LEVEL".to_string())?;
        let level = match level {
            "deny" => FilesystemLevel::Deny,
            "ask" => {
                return Err(
                    "ask file rules are no longer supported; choose deny or warn explicitly".into(),
                );
            }
            "warn" => FilesystemLevel::Warn,
            _ => {
                return Err(format!(
                    "invalid access level `{level}`; use deny or warn; read-only sharing uses --mount PATH:read"
                ));
            }
        };
        if path.is_empty() {
            return Err("access path is empty".into());
        }
        Ok(Self {
            path: path.into(),
            level,
        })
    }
}

#[derive(Debug, Clone, Default, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OverlayFsOverrides {
    /// Private SnapshotStore containing a durably prepared workspace generation.
    #[arg(long, requires = "workspace_base", value_name = "STORE")]
    pub(super) workspace_base_store: Option<PathBuf>,
    /// Fixed read generation; the live workspace remains the apply target.
    #[arg(long, requires = "workspace_base_store", value_name = "ID")]
    pub(super) workspace_base: Option<String>,
    /// Stage persistence: checkpoint (default), strict, or ephemeral (no durable completion/apply).
    #[arg(long = "stage-durability", value_name = "checkpoint|strict|ephemeral")]
    pub(super) durability: Option<pvisor_core::overlay::StageDurability>,
    /// Per-file observation recording; off requires ephemeral stage durability.
    #[arg(long = "stage-recording", value_name = "on|off")]
    pub(super) recording: Option<pvisor_core::overlay::StageRecording>,
    /// Host path mount: SOURCE[:TARGET]:ACCESS. ACCESS is read, stage, or write.
    #[arg(long = "mount", value_name = "SOURCE[:TARGET]:ACCESS")]
    pub(super) mounts: Vec<FilesystemMountArg>,
    /// Append an overlay-relative rule: PATH-GLOB:deny|warn.
    /// Use `--mount` when a path must be staged or writable.
    #[arg(long = "access", value_name = "PATH-GLOB:LEVEL")]
    pub(super) access: Vec<FilesystemAccessArg>,
    /// Explicitly remove default/config file rules before adding --access rules.
    #[arg(long)]
    pub(super) clear_access: bool,
    /// Fail completion if staged regular files exceed SIZE in total. Not a live disk quota.
    #[arg(long = "overlayfs-max-size", value_name = "SIZE")]
    pub(super) max_size: Option<ByteSize>,
}

#[derive(Debug, Clone, Default, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OverlayNetOverrides {
    /// Network driver: auto selects VM smoltcp, proxy is host/container only, off disables it.
    #[arg(
        long,
        value_parser = super::values::overlay_net_mode(),
        value_name = "MODE",
        num_args = 0..=1,
        default_missing_value = "proxy"
    )]
    pub(super) overlaynet: Option<OverlayNetMode>,
    /// Proxy listen address (default 127.0.0.1:0; port 0 lets the OS choose). Enables OverlayNet.
    #[arg(long, value_name = "ADDR")]
    pub(super) overlaynet_listen: Option<String>,
    #[arg(long, value_parser = super::values::overlay_net_policy(), hide = true)]
    pub(super) overlaynet_policy: Option<OverlayNetPolicy>,
    /// Allowed HOST[:PORT] or CIDR[:PORT]; enables the executor's OverlayNet driver.
    #[arg(long, value_name = "TARGET")]
    pub(super) overlaynet_allow: Vec<OverlayNetTargetArg>,
    /// Denied HOST[:PORT] or CIDR[:PORT]; enables the executor's OverlayNet driver.
    #[arg(long, value_name = "TARGET")]
    pub(super) overlaynet_deny: Vec<OverlayNetTargetArg>,
    /// Aggregate bandwidth limit; enables the executor's OverlayNet driver.
    #[arg(long, value_name = "[TARGET=]RATE")]
    pub(super) overlaynet_limit: Vec<OverlayNetLimitArg>,
    #[arg(
        long,
        help = DENY_ALL_HELP,
        conflicts_with_all = [
            "overlaynet_allow",
            "overlaynet_deny",
            "overlaynet_limit",
            "overlaynet_rule",
            "overlaynet_policy"
        ]
    )]
    pub(super) overlaynet_deny_all: bool,
    /// TOML inline-table fields for one structured rule; repeat to replace configured rules.
    #[arg(long, value_name = "RULE", hide = true)]
    pub(super) overlaynet_rule: Vec<OverlayNetRuleArg>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct OverlayNetTargetArg(pub(super) NetworkAccessRule);

impl FromStr for OverlayNetTargetArg {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        parse_overlaynet_target(value).map(Self)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct OverlayNetLimitArg(pub(super) NetworkBandwidthLimit);

impl FromStr for OverlayNetLimitArg {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (target, rate) = value
            .rsplit_once('=')
            .map_or((None, value), |(target, rate)| (Some(target), rate));
        let bytes_per_second = parse_bandwidth(rate)?;
        let target = target.map(parse_overlaynet_target).transpose()?;
        Ok(Self(NetworkBandwidthLimit {
            host: target.as_ref().map(|target| target.host.clone()),
            port: target.and_then(|target| target.ports.first().copied()),
            bytes_per_second,
        }))
    }
}

fn parse_overlaynet_target(value: &str) -> Result<NetworkAccessRule, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("OverlayNet target cannot be empty".into());
    }
    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| format!("invalid bracketed OverlayNet target `{value}`"))?;
        let host = &rest[..end];
        let suffix = &rest[end + 1..];
        let port = if suffix.is_empty() {
            None
        } else {
            Some(
                suffix
                    .strip_prefix(':')
                    .ok_or_else(|| format!("invalid OverlayNet target `{value}`"))?
                    .parse::<u16>()
                    .map_err(|_| format!("invalid port in OverlayNet target `{value}`"))?,
            )
        };
        (host, port)
    } else if value.matches(':').count() <= 1 {
        match value.rsplit_once(':') {
            Some((host, port))
                if !host.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                (
                    host,
                    Some(
                        port.parse::<u16>()
                            .map_err(|_| format!("invalid port in OverlayNet target `{value}`"))?,
                    ),
                )
            }
            _ => (value, None),
        }
    } else {
        (value, None)
    };
    if port == Some(0) {
        return Err("OverlayNet target port must not be zero".into());
    }
    pvisor_core::parse_network_rule(host).map_err(|error| error.to_string())?;
    Ok(NetworkAccessRule {
        host: host.to_string(),
        ports: port.into_iter().collect(),
        transports: Vec::new(),
        allow_private_ips: false,
    })
}

fn parse_bandwidth(value: &str) -> Result<u64, String> {
    let normalized = value.trim().to_ascii_lowercase();
    let units = [
        ("gbps", 1_000_000_000_u64, true),
        ("mbps", 1_000_000, true),
        ("kbps", 1_000, true),
        ("bps", 1, true),
        ("gb/s", 1_000_000_000, false),
        ("mb/s", 1_000_000, false),
        ("kb/s", 1_000, false),
        ("b/s", 1, false),
    ];
    for (suffix, multiplier, bits) in units {
        if let Some(amount) = normalized.strip_suffix(suffix) {
            let amount = amount
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("invalid OverlayNet bandwidth `{value}`"))?;
            let scaled = amount
                .checked_mul(multiplier)
                .ok_or_else(|| format!("OverlayNet bandwidth `{value}` is too large"))?;
            let bytes = if bits { scaled.div_ceil(8) } else { scaled };
            return (bytes > 0)
                .then_some(bytes)
                .ok_or_else(|| "OverlayNet bandwidth must be greater than zero".into());
        }
    }
    Err(format!(
        "invalid OverlayNet bandwidth `{value}`; use e.g. `10mbps` or `2mb/s`"
    ))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct OverlayNetRuleArg(pub(super) NetworkAccessRule);

impl FromStr for OverlayNetRuleArg {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        #[derive(Deserialize)]
        struct Wrapper {
            rule: NetworkAccessRule,
        }
        let source = format!("rule = {{ {value} }}");
        toml::from_str::<Wrapper>(&source)
            .map(|wrapper| Self(wrapper.rule))
            .map_err(|error| format!("invalid OverlayNet rule: {error}"))
    }
}

#[derive(Debug, Clone, Default, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GatewayOverrides {
    /// Enable the in-process Gateway for LLM traffic capture, or disable it.
    #[arg(long, value_parser = super::values::gateway_mode())]
    pub(super) gateway_mode: Option<GatewayMode>,
    /// Gateway admin API listen address (default 127.0.0.1:0; port 0 lets the OS choose).
    #[arg(long, value_name = "ADDR")]
    pub(super) gateway_admin_listen: Option<String>,
    /// Gateway capture detail level.
    #[arg(long, value_enum)]
    pub(super) gateway_level: Option<GatewayLevel>,
    /// Header name used to group Gateway requests into sessions.
    #[arg(long, value_name = "HEADER")]
    pub(super) gateway_session_header: Option<String>,
    /// Enable or disable Gateway diagnostics.
    #[arg(long, value_name = "BOOL", num_args = 0..=1, default_missing_value = "true")]
    pub(super) gateway_debug: Option<bool>,
    /// TOML inline-table fields for one model route; repeat to replace configured routes.
    #[arg(long, value_name = "ROUTE")]
    pub(super) gateway_route: Vec<GatewayRouteArg>,
}

#[derive(Debug, Clone, Default, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecordOverrides {
    /// Local directory or file for Trace Event journal.
    #[arg(long, value_name = "PATH")]
    pub(super) record_destination: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, ValueEnum, serde::Serialize, serde::Deserialize)]
pub(super) enum GatewayLevel {
    Summary,
    Dialogue,
    Full,
}

impl From<GatewayLevel> for CaptureLevel {
    fn from(level: GatewayLevel) -> Self {
        match level {
            GatewayLevel::Summary => Self::Summary,
            GatewayLevel::Dialogue => Self::Dialogue,
            GatewayLevel::Full => Self::Full,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct GatewayRouteArg(pub(super) ModelRoute);

impl FromStr for GatewayRouteArg {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        #[derive(Deserialize)]
        struct Wrapper {
            route: ModelRoute,
        }
        let source = format!("route = {{ {value} }}");
        toml::from_str::<Wrapper>(&source)
            .map(|wrapper| Self(wrapper.route))
            .map_err(|error| format!("invalid Gateway route: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;
    use proptest::prelude::*;

    #[test]
    fn removed_interactive_flags_are_rejected() {
        for flag in ["--tui", "--ask"] {
            assert!(Cli::try_parse_from(["pvisor", "spawn", flag, "--", "bash"]).is_err());
        }
        assert!(Cli::try_parse_from(["pvisor", "resume", "last", "--tui"]).is_err());
        assert!(
            Cli::try_parse_from(["pvisor", "spawn", "--access", ".env:ask", "--", "bash"]).is_err()
        );
    }

    #[test]
    fn spawn_options_are_consumed_before_the_workload() {
        let cases: &[&[&str]] = &[
            &["--config", "config.toml"],
            &["--spec", "run-spec.json"],
            &["--no-agent-defaults"],
            &["--result-file", "result.json"],
            &["--stage", "runs/task"],
            &["--stage", "drop"],
            &["--stage", "drop:/tmp/task"],
            &["--name", "smoke"],
            &["--executor", "host"],
            &["--executor", "container"],
            &["--executor", "vm"],
            &["--vm"],
            &["--rootfs", "host"],
            &["--rootfs", "/tmp/rootfs"],
            &["--rootfs", "image=/tmp/image"],
            &["--image-store", "/tmp/images"],
            &["--vm-library-dir", "/tmp/libkrunfw"],
            &["--memory", "256MiB"],
            &["--mem", "256MiB"],
            &["--cpu", "2"],
            &["--strict"],
            &["--safe"],
            &["--timeout", "1s"],
            &["--stdio", "capture"],
            &["--pass-env", "PATH"],
            &["--clear-pass-env"],
            &["--max-processes", "8"],
            &["--max-cpu-time", "5s"],
            &["--max-open-files", "32"],
            &["--max-file-size", "1MiB"],
            &["--overlayfs-max-size", "2GiB"],
            &["--container-runtime", "runc"],
            &["--container-image", "alpine:latest"],
            &["--container-rootfs", "/tmp/rootfs"],
            &["--container-platform", "linux/amd64"],
            &["--container-network", "none"],
            &["--container-workdir", "/workspace"],
            &["--container-user", "1000:1000"],
            &["--container-read-only-rootfs"],
            &["--container-mount", "source=\"/tmp\",target=\"/workspace\""],
            &["--mount", "/tmp/lower:read"],
            &["--access", "**/.ssh:deny"],
            &["--overlaynet", "proxy"],
            &["--overlaynet", "auto"],
            &["--overlaynet"],
            &["--overlaynet-listen", "127.0.0.1:18080"],
            &["--overlaynet-allow", "example.com:443"],
            &["--overlaynet-deny", "10.0.0.0/8"],
            &["--overlaynet-limit", "example.com=1mbps"],
            &["--overlaynet-deny-all"],
            &["--gateway-mode", "capture"],
            &["--gateway-admin-listen", "127.0.0.1:19090"],
            &["--gateway-level", "full"],
            &["--gateway-session-header", "X-Session-ID"],
            &["--gateway-debug"],
            &[
                "--gateway-route",
                "name=\"default\",upstream=\"https://example.com\"",
            ],
            &["--record-destination", "/tmp/events.jsonl"],
        ];
        for &options in cases {
            let args = ["pvisor", "spawn"]
                .into_iter()
                .chain(options.iter().copied());
            let help = Cli::try_parse_from(args.clone().chain(["--help"])).unwrap_err();
            assert_eq!(
                help.kind(),
                clap::error::ErrorKind::DisplayHelp,
                "{options:?}: {help}"
            );
            let parsed =
                Cli::try_parse_from(args).unwrap_or_else(|error| panic!("{options:?}: {error}"));
            let crate::cli::Command::Spawn(task) = parsed.command else {
                panic!("expected spawn for {options:?}");
            };
            assert!(
                task.command.is_empty(),
                "{options:?} became workload arguments"
            );
        }
    }

    #[test]
    fn prepared_spec_accepts_only_host_storage_and_result_options() {
        use clap::{CommandFactory, FromArgMatches};
        for options in [
            vec!["--result-file", "result.json"],
            vec![
                "--executor",
                "host",
                "--stage",
                "stage",
                "--result-file=result.json",
            ],
        ] {
            let mut command = Cli::command();
            let matches = command
                .try_get_matches_from_mut(
                    ["pvisor", "spawn", "--spec", "task.json"]
                        .into_iter()
                        .chain(options),
                )
                .unwrap();
            let crate::cli::Command::Spawn(run) = Cli::from_arg_matches(&matches).unwrap().command
            else {
                panic!("expected spawn");
            };
            run.validate_spec_options(&command, &matches).unwrap();
        }
    }

    #[test]
    fn spawn_help_describes_the_executor_and_platform_boundary() {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            assert!(EXECUTOR_HELP.contains("pvisor-vm"));
            assert!(!EXECUTOR_HELP.contains("libkrun"));
            assert!(EXECUTOR_HELP.contains(if cfg!(target_os = "linux") {
                "KVM on Linux"
            } else {
                "HVF on macOS"
            }));
        }
        let help = Cli::try_parse_from(["pvisor", "spawn", "--help"])
            .unwrap_err()
            .to_string();
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(help.contains("cross-platform selection is unsupported"));
        #[cfg(target_os = "linux")]
        {
            assert!(help.contains("host filesystem view by default"));
            assert!(help.contains("--filesystem sandbox"));
            assert!(help.contains("private network namespace"));
        }
        #[cfg(target_os = "macos")]
        for text in [
            "Host staging is unsupported on macOS",
            "Seatbelt",
            "Full-disk reads remain ambient",
            "fail before Agent execution",
            "ambient host Unix sockets",
        ] {
            assert!(help.contains(text), "missing {text}");
        }
    }

    #[test]
    fn spawn_help_exposes_filesystem_and_network_options() {
        let error = Cli::try_parse_from(["pvisor", "spawn", "--help"]).unwrap_err();
        let help = error.to_string();
        let words: Vec<_> = help.split_whitespace().collect();
        for option in [
            "--overlaynet-allow",
            "--overlaynet-deny",
            "--overlaynet-limit",
            "--overlaynet-deny-all",
            "--mount",
            "--access",
            "--stage",
            "--overlayfs-max-size",
            "--rootfs",
            "--workspace-base-store",
            "--workspace-base",
        ] {
            assert!(words.contains(&option), "missing {option}");
        }
        assert!(help.contains("--overlaynet [<MODE>]"));
        assert!(!help.contains("--overlaynet-policy"));
        assert!(!help.contains("--overlaynet-rule"));
    }

    #[test]
    fn macos_help_disclosures_are_rendered_on_every_platform() {
        use clap::CommandFactory;

        let mut command = Cli::command()
            .mut_subcommand("spawn", |run| run.long_about(MACOS_RUN_COMMAND_LONG_ABOUT));
        let help = command
            .find_subcommand_mut("spawn")
            .expect("run subcommand")
            .render_long_help()
            .to_string();
        // Terminal wrapping must not affect checks of the safety description.
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for disclosure in [
            "filesystem sandbox",
            "Host staging is unsupported on macOS",
            "Seatbelt",
            "Full-disk reads remain ambient",
            "selective network policies remain cooperative",
            "ambient host Unix sockets",
            "task-scoped Unix IPC",
            "reported as warnings in best-effort mode",
            "With --strict",
            "fail before Agent execution",
        ] {
            assert!(
                help.contains(disclosure),
                "missing disclosure: {disclosure}"
            );
        }
    }

    #[test]
    fn target_parser_handles_cidrs_portless_ipv6_and_malformed_inputs() {
        let cidr = parse_overlaynet_target("10.0.0.0/8:8080").unwrap();
        assert_eq!(cidr.host, "10.0.0.0/8");
        assert_eq!(cidr.ports, [8080]);

        assert!(
            parse_overlaynet_target("2001:db8::1")
                .unwrap()
                .ports
                .is_empty()
        );

        for invalid in ["", "api.example.com:", "https://api.example.com", "[::1"] {
            assert!(
                parse_overlaynet_target(invalid).is_err(),
                "accepted invalid target {invalid:?}"
            );
        }
    }

    proptest! {
        #[test]
        fn target_parser_preserves_valid_domain_ports(
            label in "[a-z][a-z0-9]{0,12}",
            port in 1u16..=u16::MAX,
        ) {
            let host = format!("api-{label}.example.com");
            let target = parse_overlaynet_target(&format!("{host}:{port}"))
                .expect("generated domain target should parse");
            prop_assert_eq!(target.host, host);
            prop_assert_eq!(target.ports, vec![port]);
            prop_assert!(target.transports.is_empty());
            prop_assert!(!target.allow_private_ips);
        }

        #[test]
        fn target_parser_preserves_valid_ipv6_ports(
            segment in 1u16..=u16::MAX,
            port in 1u16..=u16::MAX,
        ) {
            let input = format!("[2001:db8::{segment:x}]:{port}");
            let target = parse_overlaynet_target(&input)
                .expect("generated IPv6 target should parse");
            prop_assert_eq!(target.host, format!("2001:db8::{segment:x}"));
            prop_assert_eq!(target.ports, vec![port]);
        }

        #[test]
        fn bandwidth_parser_matches_bit_and_byte_units(
            amount in 1u64..=1_000_000u64,
            unit in prop_oneof![
                Just(("bps", 1u64, true)),
                Just(("kbps", 1_000u64, true)),
                Just(("mbps", 1_000_000u64, true)),
                Just(("b/s", 1u64, false)),
                Just(("kb/s", 1_000u64, false)),
                Just(("mb/s", 1_000_000u64, false)),
                Just(("GB/S", 1_000_000_000u64, false)),
            ],
        ) {
            let (suffix, multiplier, bits) = unit;
            let parsed = parse_bandwidth(&format!("{amount}{suffix}"))
                .expect("generated bandwidth should parse");
            let scaled = amount * multiplier;
            let expected = if bits { scaled.div_ceil(8) } else { scaled };
            prop_assert_eq!(parsed, expected);
        }

        #[test]
        fn bandwidth_parser_rejects_zero_unsupported_and_overflow(
            unit in prop_oneof![
                Just("bps"),
                Just("kbps"),
                Just("mbps"),
                Just("gbps"),
                Just("b/s"),
                Just("kb/s"),
                Just("mb/s"),
                Just("gb/s"),
            ],
            amount in 1u64..=1_000_000u64,
            unsupported_suffix in prop_oneof![Just(""), Just("fast"), Just("tbps")],
            overflow_amount in 18_446_744_074u64..=u64::MAX,
        ) {
            let zero_input = format!("0{unit}");
            let unsupported_input = format!("{amount}{unsupported_suffix}");
            let overflow_input = format!("{overflow_amount}gbps");
            prop_assert!(parse_bandwidth(&zero_input).is_err());
            prop_assert!(parse_bandwidth(&unsupported_input).is_err());
            prop_assert!(parse_bandwidth(&overflow_input).is_err());
            prop_assert!(parse_bandwidth("").is_err());
        }

        #[test]
        fn target_parser_rejects_zero_and_out_of_range_ports(
            port in prop_oneof![Just(0u32), 65_536u32..=u32::MAX]
        ) {
            let input = format!("api.example.com:{port}");
            prop_assert!(
                port == 0 || port > u32::from(u16::MAX),
                "this property only generates invalid ports"
            );
            prop_assert!(parse_overlaynet_target(&input).is_err());
        }
    }
}
