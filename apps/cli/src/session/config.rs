//! Load, merge and validate Session configuration before execution.
use super::{agent, args::*, safe};
use anyhow::{Context, bail};
pub(super) use pvisor::session_service::validate_prepared_workspace_request;
use pvisor::{
    FilesystemAccessLevel, FilesystemMode, GatewayMode, OverlayFsCommit, OverlayFsSettings,
    OverlayNetMode, OverlayNetPolicy, SessionConfig, TaskExecutorKind, TaskPolicy, VmExecutor,
};
use pvisor_core::{FilesystemAccess, FilesystemCapability, SessionSpec};
use std::path::{Path, PathBuf};

pub(super) fn personal_config_root() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
}

fn spec_is_json(bytes: &[u8]) -> bool {
    bytes.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'{')
}

pub(super) fn load_spec(path: &Path) -> anyhow::Result<SessionSpec> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("read delegated SessionSpec from {}", path.display()))?;
    anyhow::ensure!(
        spec_is_json(&bytes),
        "--spec requires a prepared JSON SessionSpec; use --config for TOML SessionConfig files"
    );
    let spec: SessionSpec =
        serde_json::from_slice(&bytes).context("decode delegated SessionSpec")?;
    reject_ask_policies(&spec.policies, &Default::default())?;
    Ok(spec)
}

pub(super) fn load_session_config(
    args: &TaskArgs,
    root: Option<&Path>,
) -> anyhow::Result<SessionConfig> {
    if let Some(path) = &args.config {
        let source = std::fs::read_to_string(path)
            .with_context(|| format!("read pVisor Run config {}", path.display()))?;
        anyhow::ensure!(
            !spec_is_json(source.as_bytes()),
            "--config requires a TOML SessionConfig; use --spec for prepared JSON SessionSpecs"
        );
        return toml::from_str(&source)
            .with_context(|| format!("load pVisor Run config {}", path.display()));
    }
    if args.no_agent_defaults {
        return Ok(SessionConfig::default());
    }
    let Some(name) = command_name(&args.command) else {
        return Ok(SessionConfig::default());
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Ok(SessionConfig::default());
    }
    let Some(root) = root else {
        return Ok(SessionConfig::default());
    };
    let path = root.join("pvisor/agents").join(format!("{name}.toml"));
    let source = match std::fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SessionConfig::default());
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read personal Agent config {}", path.display()));
        }
    };
    let config = toml::from_str(&source)
        .with_context(|| format!("parse personal Agent config {}", path.display()))?;
    run_log!("pVisor Agent defaults: {}", path.display());
    Ok(config)
}

pub(super) fn normalize_filesystem_config(config: &mut SessionConfig) -> anyhow::Result<()> {
    let Some(filesystem) = config.overlayfs.as_mut() else {
        return Ok(());
    };
    reject_ask_file_policy(&filesystem.access_policy)?;
    let mut mount_target: Option<PathBuf> = None;
    for mount in std::mem::take(&mut filesystem.mount) {
        let target = mount.target.unwrap_or_else(|| mount.source.clone());
        if target != mount.source {
            if let Some(existing) = &mount_target {
                anyhow::ensure!(
                    existing == &target,
                    "filesystem mounts with different targets cannot share one overlay view"
                );
            } else {
                mount_target = Some(target.clone());
            }
        }
        match mount.access {
            FilesystemAccessLevel::Deny
            | FilesystemAccessLevel::Ask
            | FilesystemAccessLevel::Warn => anyhow::bail!(
                "filesystem mounts require read, stage, or write; use --access for deny or warn"
            ),
            FilesystemAccessLevel::Stage => {
                filesystem.compose.push(mount.source);
            }
            FilesystemAccessLevel::Read | FilesystemAccessLevel::Write => {
                anyhow::ensure!(
                    target == mount.source,
                    "read/write shares require target to equal source"
                );
                config.task.filesystem.push(FilesystemCapability {
                    path: mount.source.display().to_string(),
                    access: if mount.access == FilesystemAccessLevel::Read {
                        FilesystemAccess::Read
                    } else {
                        FilesystemAccess::ReadWrite
                    },
                });
            }
        }
    }
    if let Some(target) = mount_target {
        filesystem.target = Some(target);
    }
    if filesystem.access.is_empty() {
        return Ok(());
    }
    let mut deny = filesystem.access_policy.deny().to_vec();
    let mut warn = filesystem.access_policy.warn().to_vec();
    for rule in std::mem::take(&mut filesystem.access) {
        match rule.level {
            FilesystemAccessLevel::Deny => deny.push(normalize_policy_glob(&rule.path)),
            FilesystemAccessLevel::Ask => {
                anyhow::bail!(
                    "ask file policies are no longer supported by the CLI; choose deny or warn explicitly"
                );
            }
            FilesystemAccessLevel::Warn => warn.push(normalize_policy_glob(&rule.path)),
            FilesystemAccessLevel::Read
            | FilesystemAccessLevel::Stage
            | FilesystemAccessLevel::Write => anyhow::bail!(
                "filesystem access rules use deny or warn; use --mount for read, stage, or write"
            ),
        }
    }
    filesystem.access_policy = pvisor_core::FileAccessPolicy::new(deny, warn)?;
    Ok(())
}

fn normalize_policy_glob(path: &str) -> String {
    path.strip_prefix("/workspace/")
        .or_else(|| path.strip_prefix("/workspace"))
        .unwrap_or(path.trim_start_matches('/'))
        .to_string()
}

pub(super) fn command_name(command: &[String]) -> Option<&str> {
    command
        .first()
        .and_then(|command| Path::new(command).file_name())
        .and_then(|name| name.to_str())
}

fn apply_command_defaults(config: &mut SessionConfig) {
    // CLI launches project a baseline plus named keys, independent of the executable.
    config.task.inherit_env = false;
    let program = command_name(&config.task.command);
    if config.task.agent == "agent"
        && let Some(name) = program
    {
        config.task.agent = name.to_owned();
    }
}

pub(super) fn network_driver(executor: TaskExecutorKind) -> OverlayNetMode {
    match executor {
        TaskExecutorKind::Vm => OverlayNetMode::Auto,
        TaskExecutorKind::Host => OverlayNetMode::Proxy,
    }
}

// Implicit drivers must pass the same checks as explicit selections.
pub(super) fn resolve_policy_drivers(config: &mut SessionConfig) {
    for (_, layer) in config.policies.scopes() {
        if layer.filesystem.is_some() {
            config
                .overlayfs
                .get_or_insert_with(OverlayFsSettings::default);
        }
        if layer.network.is_some() && config.overlaynet.mode == OverlayNetMode::Auto {
            config.overlaynet.mode = network_driver(config.task.executor);
        }
    }
}

pub(super) fn reject_ask_policies(
    policies: &pvisor_core::SessionPolicies,
    fallback: &pvisor_core::FileAccessPolicy,
) -> anyhow::Result<()> {
    reject_ask_file_policy(fallback)?;
    for (_, layer) in policies.scopes() {
        if let Some(policy) = &layer.filesystem {
            reject_ask_file_policy(policy)?;
        }
    }
    Ok(())
}

pub(super) fn reject_ask_file_policy(policy: &pvisor_core::FileAccessPolicy) -> anyhow::Result<()> {
    anyhow::ensure!(
        !policy.rules().iter().any(|(_, _, action)| *action == "ask"),
        "ask file policies are no longer supported by the CLI; choose deny or warn explicitly"
    );
    Ok(())
}

pub(super) fn reject_ask_config(config: &SessionConfig) -> anyhow::Result<()> {
    if let Some(overlay) = &config.overlayfs {
        anyhow::ensure!(
            !overlay
                .access
                .iter()
                .any(|rule| rule.level == FilesystemAccessLevel::Ask),
            "ask file policies are no longer supported by the CLI; choose deny or warn explicitly"
        );
        reject_ask_policies(&config.policies, &overlay.access_policy)
    } else {
        reject_ask_policies(&config.policies, &Default::default())
    }
}

pub(super) fn warn_safe_preset(config: &SessionConfig, explicit_grants: bool, offline_host: bool) {
    if offline_host {
        run_log!(
            "pVisor @host: requesting --network none (private network namespace, Gateway off)"
        );
    } else {
        run_log!(
            "pVisor --safe: executor={:?}, network={:?}; CLI > safe preset > config > defaults",
            config.task.executor,
            config.overlaynet.policy
        );
        for rule in &config.overlaynet.rules {
            run_log!(
                "pVisor --safe: allowed destination {:?}, ports {:?}",
                rule.host,
                rule.ports
            );
        }
        if config.overlaynet.policy == OverlayNetPolicy::Deny {
            run_log!(
                "pVisor --safe: ordinary egress denied; configured Gateway routes remain separate. Use --overlaynet-allow or configure Gateway routes for an unrecognized/custom Agent."
            );
        }
        if config.overlaynet.mode == OverlayNetMode::Off {
            run_log!("pVisor --safe warning: explicit CLI disabled OverlayNet");
        } else if config.overlaynet.mode == OverlayNetMode::Auto
            && config.task.executor != TaskExecutorKind::Vm
            && config.gateway.mode == GatewayMode::Off
        {
            run_log!(
                "pVisor --safe warning: explicit CLI selected auto without VM/Gateway; no selective proxy is installed"
            );
        }
        run_log!(
            "pVisor --safe warning: destination rules cannot distinguish inference from telemetry/upload APIs on the same host; Gateway routes are not an inference-path filter."
        );
    }
    run_log!(
        "pVisor --safe: deny rules block access; warn rules only report it. Glob rules cover the overlay view. Explicit shares, renamed copies and embedded secrets need separate rules. No bulk-read or tool-call attribution monitoring."
    );
    if let Some(overlay) = &config.overlayfs {
        run_log!(
            "pVisor --safe: file deny={:?}, warn={:?}",
            overlay.access_policy.deny(),
            overlay.access_policy.warn()
        );
    }
    if config
        .overlayfs
        .as_ref()
        .is_some_and(|overlay| !overlay.compose.is_empty())
    {
        run_log!(
            "pVisor --safe warning: configured extra file shares are preserved; sensitive files in these paths remain accessible"
        );
    }
    if explicit_grants {
        run_log!(
            "pVisor --safe warning: explicit CLI overrides preset network/filesystem defaults; additional destinations, credentials or files may be exposed"
        );
    }
    if config.vm.rootfs.as_deref() == Some(Path::new("/")) {
        run_log!(
            "pVisor --safe warning: host rootfs exposes host files, including credentials; the preset does not replace your rootfs"
        );
    }
}

pub(super) fn apply_task_options(config: &mut SessionConfig, args: TaskArgs) -> anyhow::Result<()> {
    // Reject legacy rules before --clear-access can erase them.
    reject_ask_config(config)?;
    // Resolve preset inputs first; explicit grants and restrictions still win below.
    apply_execution_options(config, &args.run, args.command, args.vm)?;
    apply_gateway(config, args.gateway, args.overlaynet.overlaynet);
    if args.run.policy.safe {
        config.task.profile = pvisor_core::ExecutionProfile::Safe;
    }
    if config.task.profile == pvisor_core::ExecutionProfile::Safe {
        let grants = if args.no_agent_defaults || args.overlaynet.overlaynet_deny_all {
            Vec::new()
        } else {
            agent::network_grants(config)
        };
        safe::apply_defaults(config, grants);
    }
    if args.run.policy.clear_pass_env {
        config.task.pass_env.clear();
    }
    if !args.run.policy.pass_env.is_empty() {
        config.task.pass_env = args.run.policy.pass_env;
    }
    if args.stage.is_some() {
        config.filesystem = FilesystemMode::Sandbox;
    }
    if let Some(mode) = args.run.policy.filesystem {
        config.filesystem = mode;
    }
    apply_filesystem(config, args.stage, args.overlayfs)?;
    apply_network(config, args.overlaynet);
    validate_prepared_workspace_request(config)?;
    reject_ask_config(config)?;
    apply_command_defaults(config);
    Ok(())
}

fn apply_execution_options(
    config: &mut SessionConfig,
    run: &TaskOverrides,
    command: Vec<String>,
    mut vm: VmOverrides,
) -> anyhow::Result<()> {
    let executor = run.executor.unwrap_or(if vm.vm {
        TaskExecutorKind::Vm
    } else {
        config.task.executor
    });
    let rootfs_source = vm.rootfs.take();
    anyhow::ensure!(
        rootfs_source.is_none() || executor != TaskExecutorKind::Host,
        "--rootfs requires --vm or run.executor = 'vm'"
    );
    anyhow::ensure!(
        vm.rootfs_base.is_some() == vm.rootfs_base_store.is_some(),
        "--rootfs-base and --rootfs-base-store are required together"
    );
    if vm.rootfs_base.is_some() || config.vm.prepared_rootfs.is_some() {
        anyhow::ensure!(
            executor == TaskExecutorKind::Vm,
            "prepared rootfs requires the VM executor"
        );
    }
    anyhow::ensure!(
        executor == TaskExecutorKind::Vm || (vm == VmOverrides::default() && run.cpu.is_none()),
        "VM options require --vm or run.executor = 'vm'"
    );
    anyhow::ensure!(
        executor == TaskExecutorKind::Vm || config.vm == pvisor::VmSettings::default(),
        "[vm] configuration requires --vm or run.executor = 'vm'"
    );
    config.task.executor = executor;
    if let (Some(id), Some(store)) = (&vm.rootfs_base, &vm.rootfs_base_store) {
        anyhow::ensure!(
            rootfs_source.is_none() && config.vm.rootfs.is_none() && config.vm.image.is_none(),
            "prepared rootfs conflicts with configured host/path/image rootfs sources"
        );
        config.vm.prepared_rootfs = Some(pvisor::PreparedBase {
            store: store.clone(),
            base: pvisor::environment_snapshot::BaseReference { id: id.clone() },
        });
    }
    anyhow::ensure!(
        rootfs_source.is_none() || config.vm.prepared_rootfs.is_none(),
        "--rootfs conflicts with vm.prepared_rootfs"
    );
    if let Some(source) = rootfs_source.as_deref() {
        let host_rootfs = source == "host";
        anyhow::ensure!(
            !host_rootfs || cfg!(target_os = "linux"),
            "--rootfs host is only supported on Linux"
        );
        if let Some(path) = source.strip_prefix("image=") {
            anyhow::ensure!(!path.is_empty(), "--rootfs image=<PATH> requires a path");
            config.vm.image = Some(path.to_string());
            config.vm.rootfs = None;
        } else {
            config.vm.rootfs = Some(PathBuf::from(if host_rootfs { "/" } else { source }));
            config.vm.image = None;
        }
        config.vm.rootfs_immutable = false;
    }
    if let Some(value) = &run.name {
        config.task.agent.clone_from(value);
    }
    if let Some(value) = run.timeout {
        config.task.timeout_ms = Some(value.0);
    }
    if let Some(value) = run.policy.stdio {
        config.task.stdio = value;
    }
    if run.policy.strict {
        config.task.policy = TaskPolicy::Enforce;
    }
    if let Some(value) = run.memory {
        config.task.resource_limits.memory_bytes = Some(value.0);
    }
    if let Some(value) = run.policy.max_processes {
        config.task.resource_limits.processes = Some(value);
    }
    if let Some(value) = run.policy.max_cpu_time {
        config.task.resource_limits.cpu_time_ms = Some(value.0);
    }
    if let Some(value) = run.policy.max_open_files {
        config.task.resource_limits.open_files = Some(value);
    }
    if let Some(value) = run.policy.max_file_size {
        config.task.resource_limits.file_size_bytes = Some(value.0);
    }
    if !command.is_empty() {
        config.task.command = command;
    }
    if executor == TaskExecutorKind::Vm {
        apply_vm(config, vm, run)?;
    }
    Ok(())
}

fn apply_vm(
    config: &mut SessionConfig,
    vm: VmOverrides,
    run: &TaskOverrides,
) -> anyhow::Result<()> {
    if let Some(value) = vm.vm_image_store {
        config.vm.image_store = Some(value);
    }
    if let Some(value) = vm.vm_library_dir {
        config.vm.library_dir = Some(value);
    }
    if let Some(value) = vm.vm_ram_backing {
        config.vm.ram_backing = Some(value);
    }
    if let Some(value) = vm.vm_memory_pool {
        config.vm.memory_pool = Some(value);
    } else if vm.vm_shared_memory_pool {
        config.vm.memory_pool = Some(PathBuf::from("auto"));
    }
    if let Some(value) = vm.vm_control_socket {
        config.vm.control_socket = Some(value);
    }
    if let Some(value) = run.cpu {
        config.vm.cpus = value;
    }
    if let Some(bytes) = run.memory {
        let mib = bytes.0.div_ceil(1024 * 1024);
        config.vm.memory_mib = u32::try_from(mib)
            .map_err(|_| anyhow::anyhow!("--memory value is too large for VM memory"))?;
    }
    Ok(())
}

fn apply_filesystem(
    config: &mut SessionConfig,
    stage: Option<PathBuf>,
    options: OverlayFsOverrides,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        options.workspace_base.is_some() == options.workspace_base_store.is_some(),
        "--workspace-base and --workspace-base-store are required together"
    );

    let enables_overlayfs = options.workspace_base.is_some()
        || !options.mounts.is_empty()
        || options.durability.is_some()
        || options.recording.is_some()
        || !options.access.is_empty()
        || options.clear_access
        || options.max_size.is_some()
        || stage.is_some();
    if enables_overlayfs {
        let overlayfs = config
            .overlayfs
            .get_or_insert_with(OverlayFsSettings::default);
        if let Some(path) = stage {
            overlayfs.stage = Some(path);
        }
        if let (Some(id), Some(store)) = (options.workspace_base, options.workspace_base_store) {
            let selected = pvisor::PreparedBase {
                store,
                base: pvisor::environment_snapshot::BaseReference { id },
            };
            anyhow::ensure!(
                overlayfs
                    .prepared_workspace
                    .as_ref()
                    .is_none_or(|existing| existing == &selected),
                "--workspace-base conflicts with configured overlayfs.prepared_workspace"
            );
            overlayfs.prepared_workspace = Some(selected);
        }
        if options.clear_access {
            overlayfs.access_policy = Default::default();
            overlayfs.access.clear();
        }
        overlayfs
            .access
            .extend(
                options
                    .access
                    .into_iter()
                    .map(|access| pvisor::FilesystemAccessRule {
                        path: access.path,
                        level: access.level.into(),
                    }),
            );
        if !options.mounts.is_empty() {
            overlayfs.compose.clear();
            overlayfs.mount = options
                .mounts
                .into_iter()
                .map(|mount| pvisor::FilesystemMount {
                    source: mount.source,
                    target: Some(mount.target),
                    access: mount.access.into(),
                })
                .collect();
        }
        if let Some(value) = options.max_size {
            overlayfs.stage_size_bytes = Some(value.0);
        }
        if let Some(value) = options.recording {
            overlayfs.recording = value;
        }
        if let Some(value) = options.durability {
            overlayfs.durability = value;
        }
    }

    if let Some(overlayfs) = &config.overlayfs {
        overlayfs
            .recording
            .validate(overlayfs.durability)
            .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

fn apply_network(config: &mut SessionConfig, options: OverlayNetOverrides) {
    let explicit_overlaynet_mode = options.overlaynet;
    let enables_overlaynet = !options.overlaynet_allow.is_empty()
        || !options.overlaynet_deny.is_empty()
        || !options.overlaynet_limit.is_empty()
        || options.overlaynet_deny_all
        || options.overlaynet_listen.is_some();
    if let Some(value) = explicit_overlaynet_mode {
        config.overlaynet.mode = value;
        if value == OverlayNetMode::Off {
            config.overlaynet.policy = OverlayNetPolicy::Public;
            config.overlaynet.allow.clear();
            config.overlaynet.rules.clear();
            config.overlaynet.deny.clear();
            config.overlaynet.limits.clear();
        }
    }
    if let Some(value) = options.overlaynet_listen {
        config.overlaynet.listen = value;
    }
    if options.overlaynet_deny_all {
        config.overlaynet.policy = OverlayNetPolicy::Deny;
        config.overlaynet.allow.clear();
        config.overlaynet.rules.clear();
        config.overlaynet.deny.clear();
        config.overlaynet.limits.clear();
    }
    if !options.overlaynet_allow.is_empty() {
        config.overlaynet.policy = OverlayNetPolicy::Allowlist;
        config.overlaynet.allow.clear();
        config.overlaynet.rules = options
            .overlaynet_allow
            .into_iter()
            .map(|target| target.0)
            .collect();
    }
    if !options.overlaynet_deny.is_empty() {
        config.overlaynet.deny = options
            .overlaynet_deny
            .into_iter()
            .map(|target| target.0)
            .collect();
    }
    if !options.overlaynet_limit.is_empty() {
        config.overlaynet.limits = options
            .overlaynet_limit
            .into_iter()
            .map(|limit| limit.0)
            .collect();
    }
    if enables_overlaynet && explicit_overlaynet_mode.is_none() {
        config.overlaynet.mode = network_driver(config.task.executor);
    }
}

fn apply_gateway(
    config: &mut SessionConfig,
    options: GatewayOverrides,
    explicit_overlaynet_mode: Option<OverlayNetMode>,
) {
    if let Some(value) = options.gateway_mode {
        config.gateway.mode = value;
        if value == GatewayMode::Route && explicit_overlaynet_mode.is_none() {
            config.overlaynet.mode = network_driver(config.task.executor);
        }
    }
    if let Some(value) = options.gateway_admin_listen {
        config.gateway.admin_listen = value;
    }
    if let Some(value) = options.gateway_session_header {
        config.gateway.session_header = value;
    }
}

pub(super) fn resolve_default_vm_rootfs(config: &mut SessionConfig) -> anyhow::Result<()> {
    if config.task.executor == TaskExecutorKind::Vm
        && config.vm.rootfs.is_none()
        && config.vm.image.is_none()
        && config.vm.prepared_rootfs.is_none()
    {
        config.vm.rootfs = Some(PathBuf::from("/"));
        config.vm.rootfs_immutable = false;
    }
    validate_vm_rootfs_platform(config)
}

fn validate_vm_rootfs_platform(config: &SessionConfig) -> anyhow::Result<()> {
    if config.task.executor == TaskExecutorKind::Vm
        && config.vm.rootfs.as_deref() == Some(Path::new("/"))
    {
        anyhow::ensure!(
            cfg!(target_os = "linux"),
            "the host root filesystem can only be used as a VM rootfs on Linux; use --rootfs image=<PATH> or --rootfs <PATH> with a prepared Linux rootfs"
        );
    }
    Ok(())
}

/// Host selection awaits the platform probe. Other constructors may already hold leases.
#[derive(Debug)]
pub(super) enum ValidatedExecutor {
    Host,
    Vm(Box<VmExecutor>),
}

pub(super) fn validate(config: &SessionConfig) -> anyhow::Result<ValidatedExecutor> {
    let safe = config.task.profile == pvisor_core::ExecutionProfile::Safe;
    validate_prepared_workspace_request(config)?;
    if let Some(peers) = &config.overlaynet.peers {
        peers.validate()?;
        anyhow::ensure!(
            config.task.executor == TaskExecutorKind::Vm
                && config.overlaynet.mode == OverlayNetMode::Auto,
            "peer networking requires a native VM with overlaynet mode auto"
        );
    }
    anyhow::ensure!(
        config.vm.control_socket.is_none() || config.task.executor == TaskExecutorKind::Vm,
        "vm.control_socket requires a VM executor"
    );
    config.vm.validate_ram_dedup()?;
    anyhow::ensure!(
        cfg!(feature = "gateway") || config.gateway.mode == GatewayMode::Off,
        "Gateway routing requires a build with the gateway feature"
    );
    anyhow::ensure!(
        safe || !config
            .task
            .filesystem
            .iter()
            .any(|grant| grant.access == FilesystemAccess::Read),
        "read-only shares require --safe"
    );
    if let Some(filesystem) = &config.overlayfs {
        anyhow::ensure!(
            filesystem.compose.is_empty() || filesystem.commit != OverlayFsCommit::Apply,
            "composed filesystem layers cannot be combined with automatic apply"
        );
    }
    if safe {
        safe::validate(config)?;
    }
    validate_vm_rootfs_platform(config)?;
    if config.task.command.is_empty() {
        bail!("missing Agent command; pass it after `--` or set run.command");
    }
    let overlay_path = config
        .overlayfs
        .as_ref()
        .and_then(|overlay| overlay.target.as_deref().or(overlay.merged_dir.as_deref()));
    if let Some(path) = overlay_path {
        anyhow::ensure!(
            path.is_absolute(),
            "filesystem workspace path must be an absolute Agent-visible path"
        );
        anyhow::ensure!(
            !path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir)),
            "filesystem workspace path must not contain .."
        );
    }
    let executor = match config.task.executor {
        TaskExecutorKind::Host => ValidatedExecutor::Host,
        TaskExecutorKind::Vm => {
            let vm = VmExecutor::new(config.vm.clone())?;
            let rootfs = config
                .vm
                .rootfs
                .as_deref()
                .context("VM execution requires vm.rootfs or --rootfs <PATH>")?;
            if overlay_path.is_none() {
                anyhow::ensure!(
                    config
                        .overlayfs
                        .as_ref()
                        .and_then(|overlay| overlay.base.as_deref())
                        == Some(rootfs),
                    "VM execution requires vm.rootfs as its OverlayFS base"
                );
            }
            anyhow::ensure!(
                config.overlaynet.mode != OverlayNetMode::Proxy,
                "pvisor-vm uses the smoltcp driver; choose --overlaynet auto or off"
            );
            ValidatedExecutor::Vm(Box::new(vm))
        }
    };
    if config.overlaynet.mode == OverlayNetMode::Off {
        if config.overlaynet.policy != OverlayNetPolicy::Public
            || !config.overlaynet.allow.is_empty()
            || !config.overlaynet.rules.is_empty()
            || !config.overlaynet.deny.is_empty()
            || !config.overlaynet.limits.is_empty()
        {
            bail!("OverlayNet policy options require --overlaynet auto or proxy");
        }
        if config.gateway.mode == GatewayMode::Route {
            bail!("Gateway routing requires OverlayNet auto or proxy");
        }
    }
    if config.overlaynet.mode == OverlayNetMode::Proxy || config.gateway.mode == GatewayMode::Route
    {
        config
            .overlaynet
            .listen
            .parse::<std::net::SocketAddr>()
            .with_context(|| {
                format!(
                    "invalid OverlayNet listen address {}",
                    config.overlaynet.listen
                )
            })?;
    }
    if config.overlaynet.policy != OverlayNetPolicy::Allowlist
        && (!config.overlaynet.allow.is_empty() || !config.overlaynet.rules.is_empty())
    {
        bail!("OverlayNet allow entries and rules require overlaynet.policy = 'allowlist'");
    }
    if config.gateway.mode == GatewayMode::Off && !config.gateway.routes.is_empty() {
        bail!("Gateway routes require gateway.mode = 'route'");
    }
    Ok(executor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::test_support::preset_args;
    use clap::{CommandFactory, Parser};
    use pvisor::FilesystemMount;
    use pvisor_core::network::{NetworkAccessRule, NetworkBandwidthLimit};
    use pvisor_vm::api::RuntimeSupport;

    #[test]
    fn spec_format_is_detected_from_content() {
        let temp = tempfile::tempdir().unwrap();
        let json = temp.path().join("config.toml");
        std::fs::write(&json, b"  {\"run_id\": \"x\" }").unwrap();
        assert!(
            load_session_config(&preset_args(&["--config", json.to_str().unwrap()]), None)
                .unwrap_err()
                .to_string()
                .contains("--config requires a TOML")
        );
        std::fs::write(&json, b"[run]\nagent = \"x\"\n").unwrap();
        assert!(
            load_spec(&json)
                .unwrap_err()
                .to_string()
                .contains("--spec requires a prepared JSON")
        );
    }

    #[test]
    fn explicit_file_replaces_personal_defaults_and_cli_selects_the_safe_program() {
        let root = tempfile::tempdir().unwrap();
        let agents = root.path().join("pvisor/agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("claude.toml"), "[run]\ntimeout_ms = 123").unwrap();
        let personal = preset_args(&["--", "/opt/bin/claude"]);
        assert_eq!(
            load_session_config(&personal, Some(root.path()))
                .unwrap()
                .task
                .timeout_ms,
            Some(123)
        );
        let file = root.path().join("task.toml");
        std::fs::write(
            &file,
            "[run]\nprofile = 'safe'\ncommand = ['codex']\npass_env = ['OLD']",
        )
        .unwrap();
        let args = preset_args(&[
            "--config",
            file.to_str().unwrap(),
            "--name",
            "codex",
            "--pass-env",
            "NEW",
            "--",
            "/opt/bin/claude",
        ]);
        let mut config = load_session_config(&args, Some(root.path())).unwrap();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.task.timeout_ms, None);
        assert_eq!(config.task.agent, "codex");
        assert!(!config.task.inherit_env);
        assert_eq!(config.task.pass_env, ["NEW"]);
        assert_eq!(config.overlaynet.rules.len(), 1);
        assert_eq!(config.overlaynet.rules[0].host, "api.anthropic.com");
    }

    #[test]
    fn safe_preset_uses_selected_executor_and_keeps_denials_and_limits() {
        let mut config = SessionConfig::default();
        config.overlaynet.allow.push("old.example".into());
        config.overlaynet.deny.push(NetworkAccessRule {
            host: "blocked.example".into(),
            ports: vec![443],
            transports: vec![],
            allow_private_ips: false,
        });
        config.overlaynet.limits.push(NetworkBandwidthLimit {
            host: None,
            port: None,
            bytes_per_second: 1024,
        });
        let original = config.overlaynet.clone();
        apply_task_options(
            &mut config,
            preset_args(&[
                "--safe",
                "--vm",
                "--rootfs",
                "image=local",
                "--",
                "unknown-agent",
            ]),
        )
        .unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Auto);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
        assert!(config.overlaynet.allow.is_empty());
        assert!(config.overlaynet.rules.is_empty());
        assert_eq!(config.overlaynet.deny, original.deny);
        assert_eq!(config.overlaynet.limits, original.limits);
    }

    #[cfg(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    #[test]
    fn safe_patch_validates_observation_after_explicit_vm_override() {
        let mut config = SessionConfig::default();
        config.vm.observe_vcpu_waits = true;
        let args = preset_args(&["--safe", "--vm", "--", "true"]);
        apply_task_options(&mut config, args).unwrap();
        assert!(config.vm.observe_vcpu_waits);
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
    }

    #[test]
    fn observation_requires_a_vm_after_option_resolution() {
        let mut config: SessionConfig =
            toml::from_str("[run]\nexecutor = 'vm'\n[vm]\nobserve_vcpu_waits = true").unwrap();
        apply_task_options(&mut config, preset_args(&["--", "true"])).unwrap();
        assert!(config.vm.observe_vcpu_waits);
        config.task.executor = TaskExecutorKind::Host;
        assert!(
            apply_task_options(&mut config, preset_args(&["--", "true"]))
                .unwrap_err()
                .to_string()
                .contains("requires --vm")
        );
    }

    #[test]
    fn control_socket_preserves_or_overrides_config_without_selecting_vm() {
        let mut config = SessionConfig::default();
        apply_task_options(
            &mut config,
            preset_args(&[
                "--vm",
                "--vm-control-socket",
                "/private/control.sock",
                "--",
                "true",
            ]),
        )
        .unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        assert_eq!(
            config.vm.control_socket,
            Some(PathBuf::from("/private/control.sock"))
        );
        apply_task_options(&mut config, preset_args(&["--", "true"])).unwrap();
        assert_eq!(
            config.vm.control_socket,
            Some(PathBuf::from("/private/control.sock"))
        );
        apply_task_options(
            &mut config,
            preset_args(&["--vm-control-socket", "/other/control.sock", "--", "true"]),
        )
        .unwrap();
        assert_eq!(
            config.vm.control_socket,
            Some(PathBuf::from("/other/control.sock"))
        );
        let mut configured = SessionConfig::default();
        configured.vm.control_socket = Some(PathBuf::from("/private/control.sock"));
        assert!(
            apply_task_options(&mut configured, preset_args(&["--", "true"]))
                .unwrap_err()
                .to_string()
                .contains("[vm]")
        );
        assert_eq!(configured.task.executor, TaskExecutorKind::Host);
        assert!(
            validate(&configured)
                .unwrap_err()
                .to_string()
                .contains("control_socket")
        );
    }

    #[test]
    fn control_socket_does_not_override_explicit_non_vm_executor() {
        let mut config = SessionConfig::default();
        config.task.executor = TaskExecutorKind::Host;
        let error = apply_task_options(
            &mut config,
            preset_args(&["--vm-control-socket", "/private/control.sock", "--", "true"]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("require --vm"));
    }

    #[test]
    fn executor_specific_options_never_select_or_replace_an_executor() {
        for flags in [
            &["--rootfs", "/guest"][..],
            &["--vm-ram-backing", "file"],
            &["--rootfs", "image=example"],
            &["--cpu", "2"],
            &["--image-store", "dir"],
            &["-M"],
        ] {
            let mut config = SessionConfig::default();
            let error = apply_task_options(&mut config, preset_args(flags)).unwrap_err();
            assert!(error.to_string().contains("--vm"), "{flags:?}: {error}");
        }
    }

    #[test]
    fn rootfs_uses_the_configured_executor_and_vm_flag_matches_toml() {
        let mut vm: SessionConfig = toml::from_str("[run]\nexecutor = 'vm'").unwrap();
        let mut alias = SessionConfig::default();
        apply_task_options(
            &mut vm,
            preset_args(&["--rootfs", "image=test", "--", "true"]),
        )
        .unwrap();
        apply_task_options(
            &mut alias,
            preset_args(&["--vm", "--rootfs", "image=test", "--", "true"]),
        )
        .unwrap();
        assert_eq!(vm.vm.image.as_deref(), Some("test"));
        assert_eq!(
            serde_json::to_value(vm).unwrap(),
            serde_json::to_value(alias).unwrap()
        );
    }

    #[rstest::rstest]
    #[case("", [false, false, false])]
    #[case("ram_compression = true", [true, false, false])]
    #[case("cold_ram_compression = true", [false, true, false])]
    #[case("ram_dedup = true", [false, false, true])]
    fn vm_tuning_survives_resource_and_command_overrides(
        #[case] setting: &str,
        #[case] expected: [bool; 3],
    ) {
        let mut config: SessionConfig =
            toml::from_str(&format!("[run]\nexecutor = 'vm'\n[vm]\n{setting}\n")).unwrap();
        apply_task_options(
            &mut config,
            preset_args(&["--memory", "1GiB", "--", "echo", "hello"]),
        )
        .unwrap();
        let vm = &config.vm;
        assert_eq!(
            [vm.ram_compression, vm.cold_ram_compression, vm.ram_dedup],
            expected
        );
        assert!(vm.ram_backing.is_none() && vm.memory_pool.is_none());
        assert_eq!(vm.memory_mib, 1024);
        assert_eq!(config.task.command, ["echo", "hello"]);
        let decoded: SessionConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(decoded.vm, config.vm);
    }

    #[test]
    fn configured_vm_paths_survive_cli_overrides() {
        let mut config: SessionConfig = toml::from_str(
            "[run]\nexecutor = 'vm'\n[vm]\nnode_socket = 'configured/node.sock'\nsnapshot_filesystem_pool = 'relative/path with spaces'\n",
        ).unwrap();
        let settings = config.vm.clone();
        apply_task_options(&mut config, preset_args(&["--timeout", "1s", "--", "true"])).unwrap();
        assert_eq!(config.vm, settings);
        assert_eq!(
            config.vm.node_socket.as_deref(),
            Some(Path::new("configured/node.sock"))
        );
        assert_eq!(
            config.vm.snapshot_filesystem_pool.as_deref(),
            Some(Path::new("relative/path with spaces"))
        );
        let decoded: SessionConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(decoded.vm, config.vm);
    }

    #[rstest::rstest]
    #[case("[vm]\nram_dedup = true", "host")]
    #[case("[vm]\nnode_socket = 'socket'", "host")]
    fn backend_settings_cannot_be_ignored(#[case] source: &str, #[case] executor: &str) {
        let mut config: SessionConfig =
            toml::from_str(&format!("[run]\nexecutor = '{executor}'\n{source}")).unwrap();
        let error = apply_task_options(&mut config, preset_args(&["--", "true"])).unwrap_err();
        assert!(error.to_string().contains("requires"), "{error}");
    }

    #[test]
    fn memory_pool_configures_an_explicit_vm_without_fuse() {
        let args = preset_args(&[
            "--vm",
            "--vm-memory-pool",
            "/private/tmp/pool/socket",
            "--",
            "bash",
        ]);
        let mut config = SessionConfig::default();
        assert!(config.vm.memory_pool.is_none());
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        assert_eq!(
            config.vm.memory_pool.as_deref(),
            Some(Path::new("/private/tmp/pool/socket"))
        );
        assert!(!config.vm.ram_compression);
        let encoded = toml::to_string(&config).unwrap();
        let decoded: SessionConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.vm.memory_pool, config.vm.memory_pool);
    }

    #[test]
    fn shared_pool_shortcut_preserves_guest_arguments() {
        let args = preset_args(&["--vm", "-M", "--", "bash", "-M"]);
        assert_eq!(args.command, ["bash", "-M"]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        assert_eq!(config.vm.memory_pool.as_deref(), Some(Path::new("auto")));
        assert!(
            TaskArgs::try_parse_from(["task", "-M", "--vm-memory-pool", "auto", "--", "bash"])
                .is_err()
        );
    }

    #[test]
    fn ram_dedup_conflicts_are_rejected_before_execution() {
        for option in [
            "ram_compression = true",
            "memory_pool = '/private/pool/socket'",
        ] {
            let mut config: SessionConfig = toml::from_str(&format!(
                "[run]\nexecutor = 'vm'\n[vm]\nram_dedup = true\n{option}"
            ))
            .unwrap();
            apply_task_options(&mut config, preset_args(&["--", "true"])).unwrap();
            assert!(
                validate(&config)
                    .unwrap_err()
                    .to_string()
                    .contains("vm.ram_dedup")
            );
        }
    }

    #[test]
    fn safe_agent_defaults_only_change_network_grants_in_the_preset() {
        let resolve = |args: &[&str]| {
            let mut config = SessionConfig::default();
            config.task.pass_env.push("CONFIG_TOKEN".into());
            apply_task_options(&mut config, preset_args(args)).unwrap();
            normalize_filesystem_config(&mut config).unwrap();
            validate(&config).unwrap();
            config
        };
        let shell = resolve(&["--safe", "--", "sh"]);
        let offline = resolve(&["--safe", "--no-agent-defaults", "--", "sh"]);
        assert_eq!(shell.overlaynet.policy, OverlayNetPolicy::Allowlist);
        assert_eq!(offline.overlaynet.policy, OverlayNetPolicy::Deny);
        for config in [shell, offline] {
            assert_eq!(config.task.profile, pvisor_core::ExecutionProfile::Safe);
            assert_eq!(config.filesystem, FilesystemMode::Sandbox);
            assert!(config.task.pass_env.is_empty());
            let files = config.overlayfs.unwrap().access_policy;
            assert!(files.denied(Path::new("project/.ssh")));
            assert!(!files.denied(Path::new("project/.env")));
            assert!(files.warn().iter().any(|pattern| pattern == "**/.env"));
        }
    }

    #[test]
    fn replacing_file_defaults_requires_an_explicit_clear() {
        let mut config = SessionConfig::default();
        apply_task_options(
            &mut config,
            preset_args(&[
                "--safe",
                "--clear-access",
                "--access",
                "custom:warn",
                "--",
                "bash",
            ]),
        )
        .unwrap();
        normalize_filesystem_config(&mut config).unwrap();
        let policy = &config.overlayfs.unwrap().access_policy;
        assert_eq!(policy.warn(), ["custom"]);
        assert!(policy.deny().is_empty());
        assert!("secret:read".parse::<FilesystemAccessArg>().is_err());
        assert!("secret:warn".parse::<FilesystemAccessArg>().is_ok());
    }

    #[test]
    fn read_shares_are_read_only_capabilities_not_overlay_layers() {
        let mut config = SessionConfig::default();
        apply_task_options(
            &mut config,
            preset_args(&["--safe", "--mount", "/reference:read", "--", "bash"]),
        )
        .unwrap();
        normalize_filesystem_config(&mut config).unwrap();
        assert!(config.overlayfs.as_ref().unwrap().compose.is_empty());
        assert_eq!(config.task.filesystem[0].access, FilesystemAccess::Read);
        assert_eq!(config.task.filesystem[0].path, "/reference");
        validate(&config).unwrap();
        config.task.profile = pvisor_core::ExecutionProfile::Default;
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("read-only shares require --safe")
        );
    }

    #[test]
    fn invalid_filesystem_settings_only_recommend_supported_levels() {
        for (source, hint) in [
            (
                "[[overlayfs.mount]]\nsource = '/reference'\naccess = 'deny'",
                "--access for deny or warn",
            ),
            (
                "[[overlayfs.access]]\npath = 'secret'\nlevel = 'read'",
                "access rules use deny or warn",
            ),
        ] {
            let mut config = toml::from_str(source).unwrap();
            let error = normalize_filesystem_config(&mut config)
                .unwrap_err()
                .to_string();
            assert!(error.contains(hint) && !error.contains("ask"), "{error}");
        }
    }

    #[test]
    fn configured_ask_rules_are_rejected_even_when_cli_clears_them() {
        for source in [
            "[[overlayfs.access]]\npath = 'secrets/*.pem'\nlevel = 'ask'\n",
            "[policies.user.filesystem]\nask = ['secrets/*.pem']\n",
            "[policies.workspace.filesystem]\nask = ['secrets/*.pem']\n",
            "[policies.session.filesystem]\nask = ['secrets/*.pem']\n",
        ] {
            let mut config: SessionConfig = toml::from_str(source).unwrap();
            let error = apply_task_options(
                &mut config,
                preset_args(&["--safe", "--clear-access", "--", "bash"]),
            )
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("ask file policies are no longer supported")
            );
        }
        // Embedded/recorded settings carry the compiled policy rather than TOML access rules.
        let mut config = SessionConfig {
            overlayfs: Some(OverlayFsSettings {
                access_policy: pvisor_core::FileAccessPolicy::new_with_ask(
                    vec![],
                    vec!["secret".into()],
                    vec![],
                )
                .unwrap(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(
            reject_ask_config(&config)
                .unwrap_err()
                .to_string()
                .contains("ask file policies")
        );
        assert!(normalize_filesystem_config(&mut config).is_err());
        let layered = pvisor_core::FileAccessPolicy::layered(
            [(
                pvisor_core::PolicyScope::User,
                &config.overlayfs.as_ref().unwrap().access_policy,
            )],
            &Default::default(),
        );
        assert!(layered.ask().is_empty());
        config.overlayfs.as_mut().unwrap().access_policy =
            serde_json::from_value(serde_json::to_value(layered).unwrap()).unwrap();
        // Session composition must not erase asks nested in the raw fallback.
        assert!(
            reject_ask_config(&config)
                .unwrap_err()
                .to_string()
                .contains("ask file policies")
        );
    }

    #[test]
    fn safe_preset_requests_the_sandboxed_filesystem_view() {
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, preset_args(&["--safe", "--", "codex"])).unwrap();
        assert_eq!(config.filesystem, FilesystemMode::Sandbox);

        // An explicit --filesystem value still wins over the preset.
        let mut config = SessionConfig::default();
        apply_task_options(
            &mut config,
            preset_args(&["--safe", "--filesystem", "host", "--", "codex"]),
        )
        .unwrap();
        assert_eq!(config.filesystem, FilesystemMode::Host);
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("requires --filesystem sandbox")
        );
    }

    #[test]
    fn listeners_default_to_ephemeral_and_honor_explicit_ports() {
        let config = SessionConfig::default();
        assert_eq!(config.overlaynet.listen, "127.0.0.1:0");
        assert_eq!(config.gateway.admin_listen, "127.0.0.1:0");

        for (listen, admin) in [
            ("127.0.0.1:0", "127.0.0.1:0"),
            ("127.0.0.1:19081", "127.0.0.1:9876"),
            ("127.0.0.1:19082", "127.0.0.1:9877"),
        ] {
            let mut config = SessionConfig::default();
            apply_task_options(
                &mut config,
                preset_args(&[
                    "--overlaynet-listen",
                    listen,
                    "--gateway-admin-listen",
                    admin,
                    "--",
                    "true",
                ]),
            )
            .unwrap();
            validate(&config).unwrap();
            assert_eq!(config.overlaynet.listen, listen);
            assert_eq!(config.gateway.admin_listen, admin);
        }
    }

    #[test]
    fn toml_safe_profile_resolves_the_same_preset_as_the_cli_flag() {
        let mut from_toml: SessionConfig = toml::from_str("[run]\nprofile = 'safe'\n").unwrap();
        apply_task_options(&mut from_toml, preset_args(&["--", "codex"])).unwrap();
        let mut from_cli = SessionConfig::default();
        apply_task_options(&mut from_cli, preset_args(&["--safe", "--", "codex"])).unwrap();
        assert_eq!(
            serde_json::to_value(from_toml).unwrap(),
            serde_json::to_value(from_cli).unwrap()
        );
    }

    #[test]
    fn safe_preset_restores_agent_api_grants_and_accepts_explicit_grants() {
        for (program, hosts) in [
            (
                "codex",
                vec!["api.openai.com", "chatgpt.com", "ab.chatgpt.com"],
            ),
            (
                "/opt/bin/codex",
                vec!["api.openai.com", "chatgpt.com", "ab.chatgpt.com"],
            ),
            (
                "bash",
                vec!["api.openai.com", "chatgpt.com", "ab.chatgpt.com"],
            ),
            (
                "sh",
                vec!["api.openai.com", "chatgpt.com", "ab.chatgpt.com"],
            ),
            (
                "zsh",
                vec!["api.openai.com", "chatgpt.com", "ab.chatgpt.com"],
            ),
            (
                "fish",
                vec!["api.openai.com", "chatgpt.com", "ab.chatgpt.com"],
            ),
            ("claude", vec!["api.anthropic.com"]),
            ("gemini", vec!["generativelanguage.googleapis.com"]),
            ("zcode", vec![]),
            ("unknown-agent", vec![]),
        ] {
            let mut config = SessionConfig::default();
            apply_task_options(&mut config, preset_args(&["--safe", "--", program])).unwrap();
            assert_eq!(
                config.overlaynet.policy,
                if hosts.is_empty() {
                    OverlayNetPolicy::Deny
                } else {
                    OverlayNetPolicy::Allowlist
                }
            );
            assert_eq!(
                config
                    .overlaynet
                    .rules
                    .iter()
                    .map(|rule| rule.host.as_str())
                    .collect::<Vec<_>>(),
                hosts
            );
            assert!(
                config
                    .overlaynet
                    .rules
                    .iter()
                    .all(|rule| rule.ports == [443]
                        && rule.transports.is_empty()
                        && !rule.allow_private_ips)
            );
            assert_eq!(config.filesystem, FilesystemMode::Sandbox);
            apply_task_options(
                &mut config,
                preset_args(&[
                    "--safe",
                    "--overlaynet-allow",
                    "api.example.com:443",
                    "--",
                    program,
                ]),
            )
            .unwrap();
            assert!(
                config
                    .overlaynet
                    .rules
                    .iter()
                    .any(|rule| rule.host == "api.example.com" && rule.ports == [443])
            );
        }
    }

    #[test]
    fn safe_routing_suppresses_direct_client_grants() {
        let mut config: SessionConfig = toml::from_str(
            "[gateway]\nmode = 'route'\n[[gateway.routes]]\nname = '*'\nupstream = 'https://model.example/v1'"
        ).unwrap();
        apply_task_options(
            &mut config,
            preset_args(&["--safe", "--", "/opt/bin/claude"]),
        )
        .unwrap();
        assert_eq!(config.gateway.mode, GatewayMode::Route);
        assert_eq!(config.gateway.routes.len(), 1);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
        assert!(config.overlaynet.allow.is_empty());
        assert!(config.overlaynet.rules.is_empty());
    }

    #[test]
    fn safe_preset_precedence_preserves_unrelated_config_and_explicit_overrides() {
        let source = r#"
[run]
command = ["claude"]
executor = "vm"
timeout_ms = 1234
pass_env = ["CONFIG_SECRET"]
[overlaynet]
mode = "off"
policy = "public"
[overlayfs]
[[overlayfs.mount]]
source = "/configured/share"
access = "read"
"#;
        let mut config: SessionConfig = toml::from_str(source).unwrap();
        apply_task_options(&mut config, preset_args(&["--safe"])).unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        assert_eq!(config.task.timeout_ms, Some(1234));
        assert!(config.task.pass_env.is_empty());
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Auto);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Allowlist);
        assert_eq!(config.overlaynet.rules[0].host, "api.anthropic.com");
        assert_eq!(
            config.overlayfs.as_ref().unwrap().mount[0].source,
            PathBuf::from("/configured/share")
        );
        assert_eq!(
            config.overlayfs.as_ref().unwrap().commit,
            OverlayFsCommit::Manual
        );

        let mut config: SessionConfig = toml::from_str(source).unwrap();
        config.task.executor = TaskExecutorKind::Host;
        apply_task_options(
            &mut config,
            preset_args(&[
                "--safe",
                "--overlaynet-allow",
                "inference.example:8443",
                "--pass-env",
                "CLI_TOKEN",
                "--mount",
                "/explicit/share:read",
                "--",
                "codex",
            ]),
        )
        .unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Host);
        assert_eq!(config.task.timeout_ms, Some(1234));
        assert_eq!(config.task.pass_env, ["CLI_TOKEN"]);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
        assert_eq!(config.overlaynet.rules.len(), 1);
        assert_eq!(config.overlaynet.rules[0].host, "inference.example");
        assert_eq!(config.overlaynet.rules[0].ports, [8443]);
        assert_eq!(
            config.overlayfs.as_ref().unwrap().mount[0].source,
            PathBuf::from("/explicit/share")
        );

        let mut config: SessionConfig = toml::from_str(source).unwrap();
        apply_task_options(&mut config, preset_args(&[])).unwrap();
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Off);
        assert_eq!(config.task.pass_env, ["CONFIG_SECRET"]);
        assert_eq!(
            config.overlayfs.as_ref().unwrap().mount[0].source,
            PathBuf::from("/configured/share")
        );
    }

    #[test]
    fn safe_requires_isolation_without_a_separate_sandbox_option() {
        let args = preset_args(&["--safe", "--", "/bin/true"]);
        assert!(args.run.policy.safe);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Host);
        validate(&config).unwrap();
        config.overlaynet.mode = OverlayNetMode::Off;
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("--safe requires OverlayNet")
        );
        apply_task_options(
            &mut config,
            preset_args(&["--safe", "--vm", "--", "claude"]),
        )
        .unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Auto);
        assert!(
            !TaskArgs::command()
                .get_arguments()
                .any(|arg| arg.get_long() == Some("sandbox"))
        );
        assert!(
            toml::from_str::<SessionConfig>(
                r#"[run]
sandbox = "required""#
            )
            .is_err()
        );
    }

    #[test]
    fn filesystem_policy_is_independent_from_overlaynet() {
        let args = preset_args(&[
            "--overlaynet-deny-all",
            "--filesystem",
            "sandbox",
            "--",
            "true",
        ]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.filesystem, FilesystemMode::Sandbox);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);

        let args = preset_args(&["--overlaynet-deny-all", "--", "true"]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.filesystem, FilesystemMode::Host);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
    }

    #[test]
    fn stage_requests_a_private_filesystem_unless_explicitly_overridden() {
        for network in [None, Some("--overlaynet-deny-all")] {
            for filesystem in [None, Some("host")] {
                let mut args = vec!["--stage", "/tmp/stage"];
                if let Some(network) = network {
                    args.push(network);
                }
                if let Some(filesystem) = filesystem {
                    args.extend(["--filesystem", filesystem]);
                }
                args.extend(["--", "true"]);
                let mut config = SessionConfig::default();
                apply_task_options(&mut config, preset_args(&args)).unwrap();
                assert_eq!(
                    config.overlayfs.unwrap().stage.as_deref(),
                    Some(Path::new("/tmp/stage"))
                );
                assert_eq!(
                    config.filesystem,
                    if filesystem.is_some() {
                        FilesystemMode::Host
                    } else {
                        FilesystemMode::Sandbox
                    }
                );
            }
        }
    }

    #[test]
    fn retired_record_table_is_rejected() {
        assert!(
            toml::from_str::<SessionConfig>("[record]\ndestination = \"/tmp/e\"\n").is_err(),
            "the retired record table must not silently disable recording"
        );
    }

    #[rstest::rstest]
    #[case::executor("[run]\nexecutor = 'container'")]
    #[case::host("[run]\nexecutor = 'host'\n[container]\nnetwork = 'none'")]
    #[case::vm("[run]\nexecutor = 'vm'\n[container]\nimage = 'test'")]
    #[case::platform("[container]\nplatform = 'linux-amd64'")]
    fn native_oci_settings_are_rejected_before_overrides(#[case] source: &str) {
        assert!(toml::from_str::<SessionConfig>(source).is_err());
    }

    #[test]
    fn policy_selected_proxy_respects_explicit_off_and_vm_auto() {
        let mut config = SessionConfig::default();
        config.task.command = vec!["true".into()];
        config.policies.workspace.network = Some(Default::default());
        config.policies.session.filesystem = Some(Default::default());
        resolve_policy_drivers(&mut config);
        assert!(config.overlayfs.is_some());
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
        config.overlaynet.mode = OverlayNetMode::Off;
        resolve_policy_drivers(&mut config);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Off);
        config.task.executor = TaskExecutorKind::Vm;
        config.overlaynet.mode = OverlayNetMode::Auto;
        resolve_policy_drivers(&mut config);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Auto);
    }

    #[test]
    fn cli_selects_and_configures_vm_executor() {
        let temporary = tempfile::tempdir().unwrap();
        let libraries = temporary.path().join("lib");
        std::fs::create_dir(&libraries).unwrap();
        let args = preset_args(&[
            "--vm",
            "--rootfs",
            temporary.path().to_str().unwrap(),
            "--vm-library-dir",
            libraries.to_str().unwrap(),
            "--memory",
            "4294967296",
            "--cpu",
            "4",
            "--",
            "agent",
        ]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        assert_eq!(config.vm.rootfs.as_deref(), Some(temporary.path()));
        assert_eq!(config.vm.library_dir.as_deref(), Some(libraries.as_path()));
        assert_eq!(config.vm.memory_mib, 4096);
        assert_eq!(config.vm.cpus, 4);
    }

    #[test]
    fn ram_backing_flag_overrides_vm_config() {
        let mut config: SessionConfig =
            toml::from_str("[vm]\nram_backing = 'old.ram'\nram_compression = true").unwrap();
        apply_task_options(
            &mut config,
            preset_args(&["--vm", "--vm-ram-backing", "new ram.file", "--", "agent"]),
        )
        .unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        assert!(config.vm.ram_compression);
        assert_eq!(
            config.vm.ram_backing.as_deref(),
            Some(Path::new("new ram.file"))
        );
    }

    #[test]
    fn vm_defaults_to_host_root_without_an_image() {
        let mut config = SessionConfig::default();
        config.task.executor = TaskExecutorKind::Vm;
        assert!(config.vm.image.is_none());
        let result = resolve_default_vm_rootfs(&mut config);
        assert_eq!(result.is_ok(), cfg!(target_os = "linux"));
        assert_eq!(config.vm.rootfs.as_deref(), Some(Path::new("/")));
        assert!(config.vm.image.is_none());
    }

    #[test]
    fn vm_preserves_explicit_root_sources() {
        let mut config = SessionConfig::default();
        config.task.executor = TaskExecutorKind::Vm;
        config.vm.image = Some("ubuntu:latest".into());
        resolve_default_vm_rootfs(&mut config).unwrap();
        assert!(config.vm.rootfs.is_none());
        assert_eq!(config.vm.image.as_deref(), Some("ubuntu:latest"));
        config.vm.rootfs = Some(PathBuf::from("/prepared-root"));
        resolve_default_vm_rootfs(&mut config).unwrap();
        assert_eq!(
            config.vm.rootfs.as_deref(),
            Some(Path::new("/prepared-root"))
        );
    }

    #[cfg(not(feature = "gateway"))]
    #[test]
    fn unavailable_gateway_is_rejected_before_execution() {
        let mut config = SessionConfig::default();
        config.gateway.mode = GatewayMode::Route;
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("gateway feature")
        );
    }

    #[test]
    fn host_rootfs_obeys_the_linux_vm_boundary() {
        let args = preset_args(&["--vm", "--rootfs", "host", "--", "/bin/true"]);
        let mut config = SessionConfig::default();
        let result = apply_task_options(&mut config, args);

        #[cfg(target_os = "linux")]
        {
            result.unwrap();
            assert_eq!(config.task.executor, TaskExecutorKind::Vm);
            assert_eq!(config.vm.rootfs.as_deref(), Some(Path::new("/")));
            assert!(config.vm.image.is_none());
            assert!(!config.vm.rootfs_immutable);
        }
        #[cfg(not(target_os = "linux"))]
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("only supported on Linux")
        );
    }

    #[test]
    fn host_rootfs_conflicts_with_other_vm_rootfs_sources() {
        for rootfs_value in ["image=/tmp/rootfs-image", "/tmp/rootfs"] {
            let error = TaskArgs::try_parse_from([
                "task",
                "--rootfs",
                "host",
                "--rootfs",
                rootfs_value,
                "--",
                "/bin/true",
            ])
            .unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn host_rootfs_rejects_an_explicit_non_vm_executor() {
        let args = preset_args(&["--rootfs", "host", "--", "/bin/true"]);
        let error = apply_task_options(&mut SessionConfig::default(), args).unwrap_err();
        assert!(error.to_string().contains("requires --vm"));
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    #[test]
    fn vm_rejects_the_host_only_explicit_proxy_mode() {
        let temporary = tempfile::tempdir().unwrap();
        let mut config = SessionConfig::default();
        config.task.command = vec!["agent".into()];
        config.task.executor = TaskExecutorKind::Vm;
        config.vm.rootfs = Some(temporary.path().to_path_buf());
        // Static builds already own their kernel and reject a dynamic firmware
        // directory. Set up valid VM inputs before checking the proxy contract.
        #[cfg(not(all(target_os = "linux", target_env = "musl", target_arch = "x86_64")))]
        {
            config.vm.library_dir = Some(temporary.path().to_path_buf());
            std::fs::write(
                temporary
                    .path()
                    .join(pvisor_vm::api::VmPlatform::firmware_name()),
                [],
            )
            .unwrap();
        }
        config.overlayfs = Some(OverlayFsSettings {
            base: Some(temporary.path().to_path_buf()),
            ..OverlayFsSettings::default()
        });
        config.overlaynet.mode = OverlayNetMode::Proxy;
        let error = validate(&config).unwrap_err();
        assert!(error.to_string().contains("smoltcp driver"));
    }

    #[test]
    fn explicit_off_is_not_overridden_by_vm_policy_flags() {
        let args = preset_args(&[
            "--vm",
            "--overlaynet",
            "off",
            "--overlaynet-deny-all",
            "--",
            "true",
        ]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Off);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    #[test]
    fn overlayfs_path_is_valid_for_vm_executor() {
        let mut config = SessionConfig::default();
        config.task.command = vec!["true".into()];
        config.overlayfs = Some(OverlayFsSettings {
            base: Some("/tmp/project".into()),
            target: Some("/workspace".into()),
            ..OverlayFsSettings::default()
        });
        let rootfs = tempfile::tempdir().unwrap();
        config.vm.rootfs = Some(rootfs.path().to_owned());
        if pvisor_vm::api::VmPlatform::embedded_kernel().is_none() {
            std::fs::write(
                rootfs
                    .path()
                    .join(pvisor_vm::api::VmPlatform::firmware_name()),
                b"local firmware fixture",
            )
            .unwrap();
            config.vm.library_dir = Some(rootfs.path().to_owned());
        }
        config.task.executor = TaskExecutorKind::Vm;
        assert!(validate(&config).is_ok());
    }

    #[test]
    fn cli_exposes_overlay_path_and_ordered_compose_layers() {
        let args = preset_args(&[
            "--vm",
            "--rootfs",
            "image=ubuntu:latest",
            "--mount",
            "/tmp/project:read",
            "--stage",
            "/tmp/stage",
            "--",
            "/bin/true",
        ]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        let overlay = config.overlayfs.unwrap();
        assert_eq!(overlay.mount[0].source, PathBuf::from("/tmp/project"));
        assert_eq!(overlay.mount[0].target, Some(PathBuf::from("/tmp/project")));
        assert_eq!(overlay.stage.as_deref(), Some(Path::new("/tmp/stage")));
    }

    #[test]
    fn image_configures_the_daemonless_vm_executor() {
        let args = preset_args(&[
            "--vm",
            "--rootfs",
            "image=ubuntu:24.04",
            "--image-store",
            "/tmp/pvisor-images",
            "--",
            "/bin/true",
        ]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.task.executor, TaskExecutorKind::Vm);
        assert_eq!(config.vm.image.as_deref(), Some("ubuntu:24.04"));
        assert_eq!(
            config.vm.image_store.as_deref(),
            Some(Path::new("/tmp/pvisor-images"))
        );
        assert!(config.vm.rootfs.is_none());
    }

    #[test]
    fn cli_lists_replace_config_lists() {
        let mut config = SessionConfig::default();
        config.overlaynet.allow = vec!["old.example".into()];
        let args = preset_args(&["--overlaynet-allow", "new.example", "--", "true"]);
        apply_task_options(&mut config, args).unwrap();
        assert!(config.overlaynet.allow.is_empty());
        assert_eq!(config.overlaynet.rules.len(), 1);
        assert_eq!(config.overlaynet.rules[0].host, "new.example");
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Allowlist);
    }

    #[test]
    fn safe_defaults_disable_inheritance_and_cli_maps_resource_limits() {
        let args = preset_args(&[
            "--pass-env",
            "EXPLICIT_TOKEN",
            "--memory",
            "1048576",
            "--max-processes",
            "8",
            "--max-open-files",
            "32",
            "--overlayfs-max-size",
            "2MiB",
            "--",
            "true",
        ]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert!(!config.task.inherit_env);
        assert_eq!(config.task.pass_env, ["EXPLICIT_TOKEN"]);
        assert_eq!(config.task.resource_limits.memory_bytes, Some(1_048_576));
        assert_eq!(config.task.resource_limits.processes, Some(8));
        assert_eq!(config.task.resource_limits.open_files, Some(32));
        assert_eq!(
            config
                .overlayfs
                .as_ref()
                .and_then(|overlay| overlay.stage_size_bytes),
            Some(2 * 1024 * 1024)
        );
    }

    #[test]
    fn safe_environment_never_grants_inheritance_by_program_or_session_name() {
        let mut codex = SessionConfig::default();
        apply_task_options(
            &mut codex,
            preset_args(&["--safe", "--name", "other", "--", "/usr/bin/codex"]),
        )
        .unwrap();
        assert!(!codex.task.inherit_env);

        let mut shell = SessionConfig::default();
        apply_task_options(
            &mut shell,
            preset_args(&[
                "--safe",
                "--name",
                "codex",
                "--pass-env",
                "AUTH_TOKEN",
                "--",
                "bash",
            ]),
        )
        .unwrap();
        assert!(!shell.task.inherit_env);
        assert_eq!(shell.task.pass_env, ["AUTH_TOKEN"]);
    }

    #[test]
    fn no_agent_defaults_keeps_safe_isolation_without_client_grants() {
        for program in ["codex", "zcode", "claude", "bash"] {
            let mut config = SessionConfig::default();
            apply_task_options(
                &mut config,
                preset_args(&["--safe", "--no-agent-defaults", "--", program]),
            )
            .unwrap();
            assert!(!config.task.inherit_env);
            assert_eq!(config.filesystem, FilesystemMode::Sandbox);
            assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
            assert!(config.overlaynet.rules.is_empty());
        }
    }

    #[test]
    fn simple_network_flags_repeat_and_infer_policy() {
        let args = preset_args(&[
            "--overlaynet-allow",
            "api.example.com:443",
            "--overlaynet-allow",
            "packages.example.com",
            "--overlaynet-deny",
            "169.254.0.0/16",
            "--overlaynet-deny",
            "bad.example.com:80",
            "--overlaynet-limit",
            "10mbps",
            "--overlaynet-limit",
            "api.example.com:443=2mbps",
            "--",
            "true",
        ]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();

        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Allowlist);
        assert_eq!(config.overlaynet.rules.len(), 2);
        assert_eq!(config.overlaynet.rules[0].ports, [443]);
        assert_eq!(config.overlaynet.deny.len(), 2);
        assert_eq!(config.overlaynet.deny[1].ports, [80]);
        assert_eq!(config.overlaynet.limits.len(), 2);
        assert_eq!(config.overlaynet.limits[0].bytes_per_second, 1_250_000);
        assert_eq!(
            config.overlaynet.limits[1].host.as_deref(),
            Some("api.example.com")
        );
        assert_eq!(config.overlaynet.limits[1].bytes_per_second, 250_000);
        assert!(config.task.workspace.is_none());
        validate(&config).unwrap();
    }

    #[test]
    fn overlaynet_without_value_defaults_to_proxy() {
        let args = preset_args(&["--overlaynet", "--", "true"]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
    }

    #[test]
    fn deny_all_is_discoverable_and_replaces_configured_policy_details() {
        let args = preset_args(&["--overlaynet-deny-all", "--", "true"]);
        let mut config = SessionConfig::default();
        config.overlaynet.allow = vec!["old.example".into()];
        config.overlaynet.deny = vec![NetworkAccessRule {
            host: "blocked.example".into(),
            ports: Vec::new(),
            transports: Vec::new(),
            allow_private_ips: false,
        }];
        config.overlaynet.limits = vec![NetworkBandwidthLimit {
            host: None,
            port: None,
            bytes_per_second: 1_000,
        }];

        apply_task_options(&mut config, args).unwrap();

        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
        assert!(config.overlaynet.allow.is_empty());
        assert!(config.overlaynet.rules.is_empty());
        assert!(config.overlaynet.deny.is_empty());
        assert!(config.overlaynet.limits.is_empty());
    }

    #[test]
    fn gateway_routing_enables_overlaynet_without_a_driver_flag() {
        let args = preset_args(&["--gateway-mode", "route", "--", "true"]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(config.gateway.mode, GatewayMode::Route);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
    }

    #[test]
    fn capture_cannot_silently_become_unrecorded_routing() {
        for setting in [
            "mode = 'capture'",
            "debug = true",
            "debug = false",
            "level = 'full'",
            "level = 'dialogue'",
        ] {
            let source = format!("[gateway]\n{setting}");
            assert!(
                toml::from_str::<SessionConfig>(&source).is_err(),
                "{setting}"
            );
        }
    }

    #[test]
    fn structured_rules_survive_resource_overrides_but_not_a_new_allowlist() {
        let mut config: SessionConfig = toml::from_str(
            r#"
[run]
executor = "vm"
[overlaynet]
mode = "auto"
policy = "allowlist"
[[overlaynet.rules]]
host = "localhost.localdomain"
ports = [8080]
allow_private_ips = true
"#,
        )
        .unwrap();
        apply_task_options(
            &mut config,
            preset_args(&["--memory", "256MiB", "--", "true"]),
        )
        .unwrap();
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Auto);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Allowlist);
        assert_eq!(config.overlaynet.rules.len(), 1);
        assert_eq!(config.overlaynet.rules[0].host, "localhost.localdomain");
        assert_eq!(config.overlaynet.rules[0].ports, [8080]);
        assert!(config.overlaynet.rules[0].allow_private_ips);
        apply_task_options(
            &mut config,
            preset_args(&["--overlaynet-allow", "new.example:443"]),
        )
        .unwrap();
        assert_eq!(config.overlaynet.rules.len(), 1);
        assert_eq!(config.overlaynet.rules[0].host, "new.example");
        assert_eq!(config.overlaynet.rules[0].ports, [443]);
        assert!(!config.overlaynet.rules[0].allow_private_ips);
    }

    #[test]
    fn stage_durability_defaults_to_checkpoint_and_accepts_strict_override() {
        use pvisor_core::overlay::StageDurability;
        let args = preset_args(&[
            "--stage",
            "/tmp/stage",
            "--stage-durability",
            "strict",
            "--",
            "true",
        ]);
        assert_eq!(args.overlayfs.durability, Some(StageDurability::Strict));
        assert_eq!(
            OverlayFsSettings::default().durability,
            StageDurability::Checkpoint
        );
        assert!("unsupported".parse::<StageDurability>().is_err());
    }
    #[test]
    fn ephemeral_stage_durability_survives_frontend_override() {
        use pvisor_core::overlay::StageDurability;
        let args = preset_args(&[
            "--stage",
            "/tmp/ephemeral-stage",
            "--stage-durability",
            "ephemeral",
            "--",
            "true",
        ]);
        let mut config = SessionConfig::default();
        apply_task_options(&mut config, args).unwrap();
        assert_eq!(
            config.overlayfs.as_ref().unwrap().durability,
            StageDurability::Ephemeral
        );
        let encoded =
            serde_json::to_string(&config.overlayfs.as_ref().unwrap().durability).unwrap();
        assert_eq!(encoded, "\"ephemeral\"");
        assert_eq!(
            serde_json::from_str::<StageDurability>(&encoded).unwrap(),
            StageDurability::Ephemeral
        );
    }

    #[test]
    fn composed_layers_cannot_be_auto_applied() {
        let config = SessionConfig {
            task: pvisor::TaskSettings {
                command: vec!["true".into()],
                ..pvisor::TaskSettings::default()
            },
            overlayfs: Some(OverlayFsSettings {
                compose: vec!["/tmp/layer".into()],
                commit: OverlayFsCommit::Apply,
                ..OverlayFsSettings::default()
            }),
            ..SessionConfig::default()
        };
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("cannot be combined")
        );
    }

    #[test]
    fn compose_replaces_configured_layers_and_enables_overlayfs() {
        let args = preset_args(&[
            "--mount",
            "/tmp/first:read",
            "--mount",
            "/tmp/second:read",
            "--",
            "true",
        ]);
        let mut config = SessionConfig {
            overlayfs: Some(OverlayFsSettings {
                mount: vec![FilesystemMount {
                    source: "/tmp/old".into(),
                    target: Some("/tmp/old".into()),
                    access: FilesystemAccessLevel::Read,
                }],
                ..OverlayFsSettings::default()
            }),
            ..SessionConfig::default()
        };
        apply_task_options(&mut config, args).unwrap();
        let mounts = config.overlayfs.unwrap().mount;
        assert_eq!(mounts[0].source, PathBuf::from("/tmp/first"));
        assert_eq!(mounts[1].source, PathBuf::from("/tmp/second"));
    }
}
