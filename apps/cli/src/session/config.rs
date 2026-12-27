//! Load, merge and validate Session configuration before execution.
use super::{agent, args::*, safe};
use anyhow::{Context, bail};
pub(super) use pvisor::session_service::validate_prepared_workspace_request;
use pvisor::{
    ContainerExecutor, ContainerNetwork, FilesystemAccessLevel, FilesystemMode, GatewayMode,
    OverlayFsCommit, OverlayFsSettings, OverlayNetMode, OverlayNetPolicy, RunConfig,
    RunExecutorKind, RunPolicy, VmExecutor,
};
use pvisor_core::{FilesystemAccess, FilesystemCapability, RunSpec};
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

pub(super) fn load_spec(path: &Path) -> anyhow::Result<RunSpec> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("read delegated RunSpec from {}", path.display()))?;
    anyhow::ensure!(
        spec_is_json(&bytes),
        "--spec requires a prepared JSON RunSpec; use --config for TOML RunConfig files"
    );
    let spec: RunSpec = serde_json::from_slice(&bytes).context("decode delegated RunSpec")?;
    reject_ask_policies(&spec.policies, &Default::default())?;
    Ok(spec)
}

pub(super) fn load_run_config(args: &RunArgs, root: Option<&Path>) -> anyhow::Result<RunConfig> {
    if let Some(path) = &args.config {
        let source = std::fs::read_to_string(path)
            .with_context(|| format!("read pVisor Run config {}", path.display()))?;
        anyhow::ensure!(
            !spec_is_json(source.as_bytes()),
            "--config requires a TOML RunConfig; use --spec for prepared JSON RunSpecs"
        );
        return toml::from_str(&source)
            .with_context(|| format!("load pVisor Run config {}", path.display()));
    }
    if args.no_agent_defaults {
        return Ok(RunConfig::default());
    }
    let Some(name) = command_name(&args.command) else {
        return Ok(RunConfig::default());
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Ok(RunConfig::default());
    }
    let Some(root) = root else {
        return Ok(RunConfig::default());
    };
    let path = root.join("pvisor/agents").join(format!("{name}.toml"));
    let source = match std::fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RunConfig::default());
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

pub(super) fn normalize_filesystem_config(config: &mut RunConfig) -> anyhow::Result<()> {
    let Some(filesystem) = config.overlayfs.as_mut() else {
        return Ok(());
    };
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
                "filesystem mounts require read, stage, or write; use --access for deny, ask, or warn"
            ),
            FilesystemAccessLevel::Stage => {
                filesystem.compose.push(mount.source);
            }
            FilesystemAccessLevel::Read | FilesystemAccessLevel::Write => {
                anyhow::ensure!(
                    target == mount.source,
                    "read/write shares require target to equal source"
                );
                config.run.filesystem.push(FilesystemCapability {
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
                "filesystem access rules use deny, ask, or warn; use --mount for read, stage, or write"
            ),
        }
    }
    filesystem.access_policy = pvisor_core::FileAccessPolicy::new_with_ask(
        deny,
        filesystem.access_policy.ask().to_vec(),
        warn,
    )?;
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

fn apply_command_defaults(config: &mut RunConfig) {
    // CLI launches project a baseline plus named keys, independent of the executable.
    config.run.inherit_env = false;
    let program = command_name(&config.run.command);
    if config.run.agent == "agent"
        && let Some(name) = program
    {
        config.run.agent = name.to_owned();
    }
}

pub(super) fn network_driver(executor: RunExecutorKind) -> OverlayNetMode {
    match executor {
        RunExecutorKind::Vm => OverlayNetMode::Auto,
        RunExecutorKind::Host | RunExecutorKind::Container => OverlayNetMode::Proxy,
    }
}

// Implicit drivers must pass the same checks as explicit selections.
pub(super) fn resolve_policy_drivers(config: &mut RunConfig) {
    for (_, layer) in config.policies.scopes() {
        if layer.filesystem.is_some() {
            config
                .overlayfs
                .get_or_insert_with(OverlayFsSettings::default);
        }
        if layer.network.is_some() && config.overlaynet.mode == OverlayNetMode::Auto {
            config.overlaynet.mode = network_driver(config.run.executor);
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

pub(super) fn reject_ask_config(config: &RunConfig) -> anyhow::Result<()> {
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

pub(super) fn warn_safe_preset(config: &RunConfig, explicit_grants: bool, offline_host: bool) {
    if offline_host {
        run_log!(
            "pVisor @host: requesting --network none (private network namespace, Gateway off)"
        );
    } else {
        run_log!(
            "pVisor --safe: executor={:?}, network={:?}; CLI > safe preset > config > defaults",
            config.run.executor,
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
            && config.run.executor != RunExecutorKind::Vm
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
    if !config.container.mounts.is_empty()
        || config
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

pub(super) fn apply_run_options(config: &mut RunConfig, args: RunArgs) -> anyhow::Result<()> {
    // Reject legacy rules before --clear-access can erase them.
    reject_ask_config(config)?;
    // Resolve preset inputs first; explicit grants and restrictions still win below.
    apply_execution_options(config, &args.run, args.command, args.container, args.vm)?;
    apply_gateway(config, args.gateway, args.overlaynet.overlaynet);
    if args.run.safe {
        config.run.profile = pvisor_core::RunProfile::Safe;
    }
    if config.run.profile == pvisor_core::RunProfile::Safe {
        let grants = if args.no_agent_defaults || args.overlaynet.overlaynet_deny_all {
            Vec::new()
        } else {
            agent::network_grants(config)
        };
        safe::apply_defaults(config, grants);
    }
    if args.run.clear_pass_env {
        config.run.pass_env.clear();
    }
    if !args.run.pass_env.is_empty() {
        config.run.pass_env = args.run.pass_env;
    }
    if args.stage.is_some() {
        config.filesystem = FilesystemMode::Sandbox;
    }
    if let Some(mode) = args.run.filesystem {
        config.filesystem = mode;
    }
    apply_filesystem(config, args.stage, args.overlayfs)?;
    apply_network(config, args.overlaynet);
    if let Some(value) = args.record.record_destination {
        config.record.destination = Some(value);
    }
    for feature in args.features {
        config.features.enable(feature);
    }
    config.features.validate(config.run.executor)?;
    validate_prepared_workspace_request(config)?;
    reject_ask_config(config)?;
    apply_command_defaults(config);
    Ok(())
}

fn apply_execution_options(
    config: &mut RunConfig,
    run: &RunOverrides,
    command: Vec<String>,
    container: ContainerOverrides,
    mut vm: VmOverrides,
) -> anyhow::Result<()> {
    let executor = match (run.executor, vm.vm) {
        (None | Some(RunExecutorKind::Vm), true) => RunExecutorKind::Vm,
        (Some(_), true) => bail!("--vm cannot be combined with a non-vm --executor"),
        (selected, false) => selected.unwrap_or(config.run.executor),
    };
    let rootfs_source = vm.rootfs.take();
    let container_rootfs = executor == RunExecutorKind::Container;
    anyhow::ensure!(
        container_rootfs || container == ContainerOverrides::default(),
        "container options require --executor container or run.executor = 'container'"
    );
    anyhow::ensure!(
        rootfs_source.is_none() || executor != RunExecutorKind::Host,
        "--rootfs requires --executor vm or container"
    );
    anyhow::ensure!(
        vm.rootfs_base.is_some() == vm.rootfs_base_store.is_some(),
        "--rootfs-base and --rootfs-base-store are required together"
    );
    if vm.rootfs_base.is_some() || config.vm.prepared_rootfs.is_some() {
        anyhow::ensure!(
            !container_rootfs,
            "prepared rootfs cannot be combined with container execution"
        );
        anyhow::ensure!(
            executor == RunExecutorKind::Vm,
            "prepared rootfs requires the VM executor"
        );
    }
    anyhow::ensure!(
        executor == RunExecutorKind::Vm || (vm == VmOverrides::default() && run.cpu.is_none()),
        "VM options require --vm, --executor vm or run.executor = 'vm'"
    );
    config.run.executor = executor;
    if let (Some(id), Some(store)) = (&vm.rootfs_base, &vm.rootfs_base_store) {
        anyhow::ensure!(
            rootfs_source.is_none() && config.vm.rootfs.is_none() && config.vm.image.is_none(),
            "prepared rootfs conflicts with configured host/path/image rootfs sources"
        );
        config.vm.prepared_rootfs = Some(pvisor::PreparedRootfs {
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
        anyhow::ensure!(
            container.container_rootfs.is_none() && container.container_image.is_none(),
            "--rootfs conflicts with --container-rootfs and --container-image"
        );
        if let Some(path) = source.strip_prefix("image=") {
            anyhow::ensure!(!path.is_empty(), "--rootfs image=<PATH> requires a path");
            if container_rootfs {
                config.container.image = path.to_string();
                config.container.rootfs = None;
            } else {
                config.vm.image = Some(path.to_string());
                config.vm.rootfs = None;
                config.vm.rootfs_immutable = false;
            }
        } else {
            let root = PathBuf::from(if host_rootfs { "/" } else { source });
            if container_rootfs {
                config.container.rootfs = Some(root);
                config.container.image.clear();
            } else {
                config.vm.rootfs = Some(root);
                config.vm.image = None;
                config.vm.rootfs_immutable = false;
            }
        }
    }
    if let Some(value) = &run.name {
        config.run.agent.clone_from(value);
    }
    if let Some(value) = run.timeout {
        config.run.timeout_ms = Some(value.0);
    }
    if let Some(value) = run.stdio {
        config.run.stdio = value;
    }
    if run.strict {
        config.run.policy = RunPolicy::Enforce;
    }
    if let Some(value) = run.memory {
        config.run.resource_limits.memory_bytes = Some(value.0);
    }
    if let Some(value) = run.max_processes {
        config.run.resource_limits.processes = Some(value);
    }
    if let Some(value) = run.max_cpu_time {
        config.run.resource_limits.cpu_time_ms = Some(value.0);
    }
    if let Some(value) = run.max_open_files {
        config.run.resource_limits.open_files = Some(value);
    }
    if let Some(value) = run.max_file_size {
        config.run.resource_limits.file_size_bytes = Some(value.0);
    }
    if !command.is_empty() {
        config.run.command = command;
    }
    match executor {
        RunExecutorKind::Host => {}
        RunExecutorKind::Container => apply_container(config, container),
        RunExecutorKind::Vm => apply_vm(config, vm, run)?,
    }
    Ok(())
}

fn apply_container(config: &mut RunConfig, container: ContainerOverrides) {
    if let Some(value) = container.container_runtime {
        config.container.runtime = value;
    }
    if let Some(value) = container.container_image {
        config.container.image = value;
    }
    if let Some(value) = container.container_rootfs {
        config.container.rootfs = Some(value);
    }
    if let Some(value) = container.container_pvisor_binary {
        config.container.pvisor_binary = Some(value);
    }
    if let Some(value) = container.container_platform {
        config.container.platform = Some(value);
    }
    if let Some(value) = container.container_network {
        config.container.network = value;
    }
    if let Some(value) = container.container_workdir {
        config.container.workdir = Some(value);
    }
    if let Some(value) = container.container_user {
        config.container.user = Some(value);
    }
    if let Some(value) = container.container_read_only_rootfs {
        config.container.read_only_rootfs = value;
    }
    if !container.container_mount.is_empty() {
        config.container.mounts = container
            .container_mount
            .into_iter()
            .map(|mount| mount.0)
            .collect();
    }
}

fn apply_vm(config: &mut RunConfig, vm: VmOverrides, run: &RunOverrides) -> anyhow::Result<()> {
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
    if let Some(value) = vm.vm_node_socket {
        config.vm.node_socket = Some(value);
    }
    if let Some(value) = vm.vm_snapshot_filesystem_pool {
        config.vm.snapshot_filesystem_pool = Some(value);
    }
    if let Some(value) = vm.vm_ram_compression {
        config.vm.ram_compression = value;
    }
    if let Some(value) = vm.vm_cold_ram_compression {
        config.vm.cold_ram_compression = value;
    }
    if let Some(value) = vm.vm_ram_dedup {
        config.vm.ram_dedup = value;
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
    config: &mut RunConfig,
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

fn apply_network(config: &mut RunConfig, options: OverlayNetOverrides) {
    let explicit_overlaynet_mode = options.overlaynet;
    let enables_overlaynet = !options.overlaynet_allow.is_empty()
        || !options.overlaynet_deny.is_empty()
        || !options.overlaynet_limit.is_empty()
        || !options.overlaynet_rule.is_empty()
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
    if let Some(value) = options.overlaynet_policy {
        config.overlaynet.policy = value;
        if value != OverlayNetPolicy::Allowlist {
            config.overlaynet.allow.clear();
            config.overlaynet.rules.clear();
        }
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
    if !options.overlaynet_rule.is_empty() {
        config.overlaynet.rules = options
            .overlaynet_rule
            .into_iter()
            .map(|rule| rule.0)
            .collect();
    }
    if enables_overlaynet && explicit_overlaynet_mode.is_none() {
        config.overlaynet.mode = network_driver(config.run.executor);
    }
}

fn apply_gateway(
    config: &mut RunConfig,
    options: GatewayOverrides,
    explicit_overlaynet_mode: Option<OverlayNetMode>,
) {
    if let Some(value) = options.gateway_mode {
        config.gateway.mode = value;
        if value == GatewayMode::Capture && explicit_overlaynet_mode.is_none() {
            config.overlaynet.mode = network_driver(config.run.executor);
        }
    }
    if let Some(value) = options.gateway_admin_listen {
        config.gateway.admin_listen = value;
    }
    if let Some(value) = options.gateway_level {
        config.gateway.level = value.into();
    }
    if let Some(value) = options.gateway_session_header {
        config.gateway.session_header = value;
    }
    if let Some(value) = options.gateway_debug {
        config.gateway.debug = value;
    }

    if !options.gateway_route.is_empty() {
        config.gateway.routes = options
            .gateway_route
            .into_iter()
            .map(|route| route.0)
            .collect();
    }
}

pub(super) fn resolve_default_vm_rootfs(config: &mut RunConfig) -> anyhow::Result<()> {
    if config.run.executor == RunExecutorKind::Vm
        && config.vm.rootfs.is_none()
        && config.vm.image.is_none()
        && config.vm.prepared_rootfs.is_none()
    {
        config.vm.rootfs = Some(PathBuf::from("/"));
        config.vm.rootfs_immutable = false;
    }
    validate_vm_rootfs_platform(config)
}

fn validate_vm_rootfs_platform(config: &RunConfig) -> anyhow::Result<()> {
    if config.run.executor == RunExecutorKind::Vm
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
    Container(std::sync::Arc<ContainerExecutor>),
    Vm(Box<VmExecutor>),
}

pub(super) fn validate(config: &RunConfig) -> anyhow::Result<ValidatedExecutor> {
    let safe = config.run.profile == pvisor_core::RunProfile::Safe;
    validate_prepared_workspace_request(config)?;
    if let Some(peers) = &config.overlaynet.peers {
        peers.validate()?;
        anyhow::ensure!(
            config.run.executor == RunExecutorKind::Vm
                && config.overlaynet.mode == OverlayNetMode::Auto,
            "peer networking requires a native VM with overlaynet mode auto"
        );
    }
    anyhow::ensure!(
        config.vm.control_socket.is_none() || config.run.executor == RunExecutorKind::Vm,
        "vm.control_socket requires a VM executor"
    );
    config.vm.validate_ram_dedup()?;
    anyhow::ensure!(
        cfg!(feature = "gateway")
            || (config.gateway.mode == GatewayMode::Off && !config.gateway.debug),
        "Gateway capture/debug requires a build with the gateway feature"
    );
    anyhow::ensure!(
        safe || !config
            .run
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
    if config.run.command.is_empty() {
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
    anyhow::ensure!(
        config.container.platform.is_none() || config.run.executor == RunExecutorKind::Container,
        "container.platform requires the container executor and cannot be ignored by host/VM execution"
    );
    let executor = match config.run.executor {
        RunExecutorKind::Host => ValidatedExecutor::Host,
        RunExecutorKind::Container => {
            if config.overlaynet.mode == OverlayNetMode::Proxy
                && config.container.network != ContainerNetwork::Host
            {
                bail!("the in-process OverlayNet/Gateway requires container.network = \"host\"");
            }
            ValidatedExecutor::Container(std::sync::Arc::new(ContainerExecutor::new(
                config.container.clone(),
            )?))
        }
        RunExecutorKind::Vm => {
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
        if config.gateway.mode == GatewayMode::Capture {
            bail!("--gateway-mode capture requires OverlayNet auto or proxy");
        }
    }
    if config.overlaynet.mode == OverlayNetMode::Proxy
        || config.gateway.mode == GatewayMode::Capture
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
        bail!("OverlayNet allow entries and rules require --overlaynet-policy allowlist");
    }
    if config.gateway.mode == GatewayMode::Off && !config.gateway.routes.is_empty() {
        bail!("Gateway routes require --gateway-mode capture");
    }
    Ok(executor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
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
            load_run_config(&preset_args(&["--config", json.to_str().unwrap()]), None)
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
            load_run_config(&personal, Some(root.path()))
                .unwrap()
                .run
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
        let mut config = load_run_config(&args, Some(root.path())).unwrap();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.run.timeout_ms, None);
        assert_eq!(config.run.agent, "codex");
        assert!(!config.run.inherit_env);
        assert_eq!(config.run.pass_env, ["NEW"]);
        assert_eq!(config.overlaynet.rules.len(), 1);
        assert_eq!(config.overlaynet.rules[0].host, "api.anthropic.com");
    }

    #[test]
    fn safe_preset_uses_selected_executor_and_keeps_denials_and_limits() {
        let mut config = RunConfig::default();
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
        apply_run_options(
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
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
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
    fn safe_patch_does_not_validate_features_before_explicit_vm_override() {
        let mut config = RunConfig::default();
        config.features.workload_aware_memory_offloading = true;
        let args = preset_args(&["--safe", "--executor", "vm", "--", "true"]);
        apply_run_options(&mut config, args).unwrap();
        assert!(config.features.workload_aware_memory_offloading);
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
    }

    #[test]
    fn feature_config_cli_precedence_and_executor_validation() {
        use pvisor::features::Feature;
        let mut config: RunConfig = toml::from_str(
            "[run]\nexecutor = 'vm'\n[features]\nworkload-aware-memory-offloading = false",
        )
        .unwrap();
        let mut args = preset_args(&["--", "true"]);
        args.features = vec![Feature::WorkloadAwareMemoryOffloading];
        apply_run_options(&mut config, args).unwrap();
        assert!(config.features.workload_aware_memory_offloading);
        apply_run_options(&mut config, preset_args(&["--", "true"])).unwrap();
        assert!(config.features.workload_aware_memory_offloading);
        for executor in ["host", "container"] {
            assert!(
                apply_run_options(
                    &mut config.clone(),
                    preset_args(&["--executor", executor, "--", "true"])
                )
                .unwrap_err()
                .to_string()
                .contains("requires --executor vm")
            );
        }
        let mut args = preset_args(&["--", "true"]);
        args.features = vec![Feature::WorkloadAwareMemoryOffloading];
        assert!(apply_run_options(&mut RunConfig::default(), args).is_err());
    }

    #[test]
    fn control_socket_preserves_or_overrides_config_without_selecting_vm() {
        let mut config = RunConfig::default();
        apply_run_options(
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
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
        assert_eq!(
            config.vm.control_socket,
            Some(PathBuf::from("/private/control.sock"))
        );
        apply_run_options(&mut config, preset_args(&["--", "true"])).unwrap();
        assert_eq!(
            config.vm.control_socket,
            Some(PathBuf::from("/private/control.sock"))
        );
        apply_run_options(
            &mut config,
            preset_args(&["--vm-control-socket", "/other/control.sock", "--", "true"]),
        )
        .unwrap();
        assert_eq!(
            config.vm.control_socket,
            Some(PathBuf::from("/other/control.sock"))
        );
        let mut configured = RunConfig::default();
        configured.vm.control_socket = Some(PathBuf::from("/private/control.sock"));
        apply_run_options(&mut configured, preset_args(&["--", "true"])).unwrap();
        assert_eq!(configured.run.executor, RunExecutorKind::Host);
        assert!(
            validate(&configured)
                .unwrap_err()
                .to_string()
                .contains("control_socket")
        );
    }

    #[test]
    fn control_socket_does_not_override_explicit_non_vm_executor() {
        for executor in ["host", "container"] {
            let mut config = RunConfig::default();
            let error = apply_run_options(
                &mut config,
                preset_args(&[
                    "--executor",
                    executor,
                    "--vm-control-socket",
                    "/private/control.sock",
                    "--",
                    "true",
                ]),
            )
            .unwrap_err();
            assert!(error.to_string().contains("--executor vm"));
        }
    }

    #[test]
    fn executor_specific_options_never_select_or_replace_an_executor() {
        for flags in [
            &["--container-image", "example"][..],
            &["--container-pvisor-binary", "/unused"],
            &["--executor", "host", "--rootfs", "/guest"],
            &["--executor", "host", "--vm-ram-backing", "file"],
            &["--executor", "container", "--vm-ram-dedup=false"],
            &["--vm", "--container-image", "example"],
            &["--executor", "vm", "--container-image", "example"],
            &["--container-runtime", "runc", "--rootfs", "image=example"],
            &["--rootfs", "image=example"],
            &["--cpu", "2"],
            &["--image-store", "dir"],
            &["-M"],
        ] {
            let mut config = RunConfig::default();
            let error = apply_run_options(&mut config, preset_args(flags)).unwrap_err();
            assert!(
                error.to_string().contains("--executor"),
                "{flags:?}: {error}"
            );
        }
    }

    #[test]
    fn rootfs_uses_the_configured_executor_and_vm_alias_matches_explicit_vm() {
        let mut container: RunConfig = toml::from_str("[run]\nexecutor = 'container'").unwrap();
        apply_run_options(
            &mut container,
            preset_args(&["--rootfs", "/guest", "--", "true"]),
        )
        .unwrap();
        assert_eq!(
            container.container.rootfs.as_deref(),
            Some(Path::new("/guest"))
        );
        assert_eq!(container.vm, pvisor::VmSettings::default());
        let mut vm = RunConfig::default();
        let mut alias = RunConfig::default();
        apply_run_options(
            &mut vm,
            preset_args(&["--executor", "vm", "--rootfs", "image=test", "--", "true"]),
        )
        .unwrap();
        apply_run_options(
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

    #[test]
    fn vm_memory_bool_overrides_parse_and_apply_without_clobbering_omissions() {
        let mut defaults = RunConfig::default();
        let omitted = preset_args(&["--", "true"]);
        apply_run_options(&mut defaults, omitted.clone()).unwrap();
        assert!(!defaults.vm.cold_ram_compression && !defaults.vm.ram_dedup);
        for (index, flag) in [
            "--vm-ram-compression",
            "--vm-cold-ram-compression",
            "--vm-ram-dedup",
        ]
        .into_iter()
        .enumerate()
        {
            for (option, expected) in [
                (None, None),
                (Some(flag.to_owned()), Some(true)),
                (Some(format!("{flag}=true")), Some(true)),
                (Some(format!("{flag}=false")), Some(false)),
            ] {
                // No separator: a bare optional boolean must not consume the command.
                let values = match option.as_deref() {
                    Some(option) => vec![option, "echo", "hello"],
                    None => vec!["echo", "hello"],
                };
                let args = preset_args(&values);
                assert_eq!(
                    [
                        args.vm.vm_ram_compression,
                        args.vm.vm_cold_ram_compression,
                        args.vm.vm_ram_dedup,
                    ][index],
                    expected,
                    "{flag}: {option:?}"
                );
                for initial in [false, true] {
                    let mut config = RunConfig::default();
                    config.run.executor = RunExecutorKind::Vm;
                    match index {
                        0 => config.vm.ram_compression = initial,
                        1 => config.vm.cold_ram_compression = initial,
                        2 => config.vm.ram_dedup = initial,
                        _ => unreachable!(),
                    }
                    apply_run_options(&mut config, args.clone()).unwrap();
                    assert_eq!(
                        [
                            config.vm.ram_compression,
                            config.vm.cold_ram_compression,
                            config.vm.ram_dedup,
                        ][index],
                        expected.unwrap_or(initial),
                        "{flag}: {option:?}, initial={initial}"
                    );
                    assert_eq!(config.run.command, ["echo", "hello"]);
                    assert_eq!(config.run.executor, RunExecutorKind::Vm);
                    if !initial && option.as_deref() == Some(flag) {
                        assert_eq!(config.vm.ram_compression, flag == "--vm-ram-compression");
                        assert!(config.vm.ram_backing.is_none() && config.vm.memory_pool.is_none());
                        let settings = config.vm.clone();
                        apply_run_options(&mut config, omitted.clone()).unwrap();
                        assert_eq!(config.vm, settings, "{flag}");
                        let decoded: RunConfig =
                            toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
                        assert_eq!(decoded.vm, settings, "{flag}");
                    }
                }
            }
        }
    }

    #[test]
    fn vm_memory_path_overrides_preserve_omitted_config() {
        for flag in ["--vm-node-socket", "--vm-snapshot-filesystem-pool"] {
            let args = preset_args(&[flag, "relative/path with spaces", "--", "true"]);
            let mut config: RunConfig = toml::from_str(
                "[run]\nexecutor = 'vm'\n[vm]\nnode_socket = 'configured/node.sock'\nsnapshot_filesystem_pool = 'configured/snapshots'\n",
            )
            .unwrap();
            apply_run_options(&mut config, preset_args(&["--", "true"])).unwrap();
            assert_eq!(
                config.vm.node_socket.as_deref(),
                Some(Path::new("configured/node.sock"))
            );
            assert_eq!(
                config.vm.snapshot_filesystem_pool.as_deref(),
                Some(Path::new("configured/snapshots"))
            );
            if flag == "--vm-node-socket" {
                assert_eq!(
                    args.vm.vm_node_socket.as_deref(),
                    Some(Path::new("relative/path with spaces"))
                );
                assert!(args.vm.vm_snapshot_filesystem_pool.is_none());
            } else {
                assert_eq!(
                    args.vm.vm_snapshot_filesystem_pool.as_deref(),
                    Some(Path::new("relative/path with spaces"))
                );
                assert!(args.vm.vm_node_socket.is_none());
            }
            apply_run_options(&mut config, args).unwrap();
            assert_eq!(config.run.executor, RunExecutorKind::Vm);
            assert_eq!(
                config.vm.node_socket.as_deref(),
                Some(Path::new(if flag == "--vm-node-socket" {
                    "relative/path with spaces"
                } else {
                    "configured/node.sock"
                }))
            );
            assert_eq!(
                config.vm.snapshot_filesystem_pool.as_deref(),
                Some(Path::new(if flag == "--vm-snapshot-filesystem-pool" {
                    "relative/path with spaces"
                } else {
                    "configured/snapshots"
                }))
            );
            let settings = config.vm.clone();
            apply_run_options(&mut config, preset_args(&["--", "true"])).unwrap();
            assert_eq!(config.vm, settings);
            let decoded: RunConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(decoded.vm, config.vm);
        }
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
        let mut config = RunConfig::default();
        assert!(config.vm.memory_pool.is_none());
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
        assert_eq!(
            config.vm.memory_pool.as_deref(),
            Some(Path::new("/private/tmp/pool/socket"))
        );
        assert!(!config.vm.ram_compression);
        let encoded = toml::to_string(&config).unwrap();
        let decoded: RunConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.vm.memory_pool, config.vm.memory_pool);
    }

    #[test]
    fn shared_pool_shortcut_preserves_guest_arguments() {
        let args = preset_args(&["--vm", "-M", "--", "bash", "-M"]);
        assert_eq!(args.command, ["bash", "-M"]);
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
        assert_eq!(config.vm.memory_pool.as_deref(), Some(Path::new("auto")));
        assert!(
            Cli::try_parse_from([
                "pvisor",
                "spawn",
                "-M",
                "--vm-memory-pool",
                "auto",
                "--",
                "bash"
            ])
            .is_err()
        );
    }

    #[test]
    fn ram_dedup_conflicts_are_rejected_before_execution() {
        for option in ["--vm-ram-compression", "--vm-memory-pool"] {
            let values = if option == "--vm-memory-pool" {
                vec![
                    "--vm-ram-dedup",
                    option,
                    "/private/pool/socket",
                    "--",
                    "true",
                ]
            } else {
                vec!["--vm-ram-dedup", option, "--", "true"]
            };
            let mut config = RunConfig::default();
            config.run.executor = RunExecutorKind::Vm;
            apply_run_options(&mut config, preset_args(&values)).unwrap();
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
            let mut config = RunConfig::default();
            config.run.pass_env.push("CONFIG_TOKEN".into());
            apply_run_options(&mut config, preset_args(args)).unwrap();
            normalize_filesystem_config(&mut config).unwrap();
            validate(&config).unwrap();
            config
        };
        let shell = resolve(&["--safe", "--", "sh"]);
        let offline = resolve(&["--safe", "--no-agent-defaults", "--", "sh"]);
        assert_eq!(shell.overlaynet.policy, OverlayNetPolicy::Allowlist);
        assert_eq!(offline.overlaynet.policy, OverlayNetPolicy::Deny);
        for config in [shell, offline] {
            assert_eq!(config.run.profile, pvisor_core::RunProfile::Safe);
            assert_eq!(config.filesystem, FilesystemMode::Sandbox);
            assert!(config.run.pass_env.is_empty());
            let files = config.overlayfs.unwrap().access_policy;
            assert!(files.denied(Path::new("project/.ssh")));
            assert!(!files.denied(Path::new("project/.env")));
            assert!(files.warn().iter().any(|pattern| pattern == "**/.env"));
        }
    }

    #[test]
    fn replacing_file_defaults_requires_an_explicit_clear() {
        let mut config = RunConfig::default();
        apply_run_options(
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
        let mut config = RunConfig::default();
        apply_run_options(
            &mut config,
            preset_args(&["--safe", "--mount", "/reference:read", "--", "bash"]),
        )
        .unwrap();
        normalize_filesystem_config(&mut config).unwrap();
        assert!(config.overlayfs.as_ref().unwrap().compose.is_empty());
        assert_eq!(config.run.filesystem[0].access, FilesystemAccess::Read);
        assert_eq!(config.run.filesystem[0].path, "/reference");
        validate(&config).unwrap();
        config.run.profile = pvisor_core::RunProfile::Default;
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("read-only shares require --safe")
        );
    }

    #[test]
    fn configured_ask_rules_are_rejected_even_when_cli_clears_them() {
        for source in [
            "[[overlayfs.access]]\npath = 'secrets/*.pem'\nlevel = 'ask'\n",
            "[policies.user.filesystem]\nask = ['secrets/*.pem']\n",
            "[policies.workspace.filesystem]\nask = ['secrets/*.pem']\n",
            "[policies.session.filesystem]\nask = ['secrets/*.pem']\n",
        ] {
            let mut config: RunConfig = toml::from_str(source).unwrap();
            let error = apply_run_options(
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
        let mut config = RunConfig {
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
        let mut config = RunConfig::default();
        apply_run_options(&mut config, preset_args(&["--safe", "--", "codex"])).unwrap();
        assert_eq!(config.filesystem, FilesystemMode::Sandbox);

        // An explicit --filesystem value still wins over the preset.
        let mut config = RunConfig::default();
        apply_run_options(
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
        let config = RunConfig::default();
        assert_eq!(config.overlaynet.listen, "127.0.0.1:0");
        assert_eq!(config.gateway.admin_listen, "127.0.0.1:0");

        for (listen, admin) in [
            ("127.0.0.1:0", "127.0.0.1:0"),
            ("127.0.0.1:19081", "127.0.0.1:9876"),
            ("127.0.0.1:19082", "127.0.0.1:9877"),
        ] {
            let mut config = RunConfig::default();
            apply_run_options(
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
        let mut from_toml: RunConfig = toml::from_str("[run]\nprofile = 'safe'\n").unwrap();
        apply_run_options(&mut from_toml, preset_args(&["--", "codex"])).unwrap();
        let mut from_cli = RunConfig::default();
        apply_run_options(&mut from_cli, preset_args(&["--safe", "--", "codex"])).unwrap();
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
            let mut config = RunConfig::default();
            apply_run_options(&mut config, preset_args(&["--safe", "--", program])).unwrap();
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
            apply_run_options(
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
    fn safe_routed_capture_suppresses_direct_client_grants() {
        let mut config = RunConfig::default();
        apply_run_options(
            &mut config,
            preset_args(&[
                "--safe",
                "--gateway-mode",
                "capture",
                "--gateway-route",
                r#"name="*", upstream="https://model.example/v1""#,
                "--",
                "/opt/bin/claude",
            ]),
        )
        .unwrap();
        assert_eq!(config.gateway.mode, GatewayMode::Capture);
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
        let mut config: RunConfig = toml::from_str(source).unwrap();
        apply_run_options(&mut config, preset_args(&["--safe"])).unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
        assert_eq!(config.run.timeout_ms, Some(1234));
        assert!(config.run.pass_env.is_empty());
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

        let mut config: RunConfig = toml::from_str(source).unwrap();
        apply_run_options(
            &mut config,
            preset_args(&[
                "--safe",
                "--executor",
                "host",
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
        assert_eq!(config.run.executor, RunExecutorKind::Host);
        assert_eq!(config.run.timeout_ms, Some(1234));
        assert_eq!(config.run.pass_env, ["CLI_TOKEN"]);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
        assert_eq!(config.overlaynet.rules.len(), 1);
        assert_eq!(config.overlaynet.rules[0].host, "inference.example");
        assert_eq!(config.overlaynet.rules[0].ports, [8443]);
        assert_eq!(
            config.overlayfs.as_ref().unwrap().mount[0].source,
            PathBuf::from("/explicit/share")
        );

        let mut config: RunConfig = toml::from_str(source).unwrap();
        apply_run_options(&mut config, preset_args(&[])).unwrap();
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Off);
        assert_eq!(config.run.pass_env, ["CONFIG_SECRET"]);
        assert_eq!(
            config.overlayfs.as_ref().unwrap().mount[0].source,
            PathBuf::from("/configured/share")
        );
    }

    #[test]
    fn safe_requires_isolation_without_a_separate_sandbox_option() {
        let args = preset_args(&["--safe", "--", "/bin/true"]);
        assert!(args.run.safe);
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Host);
        validate(&config).unwrap();
        config.overlaynet.mode = OverlayNetMode::Off;
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("--safe requires OverlayNet")
        );
        apply_run_options(
            &mut config,
            preset_args(&["--safe", "--vm", "--", "claude"]),
        )
        .unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Auto);
        assert!(
            !Cli::command()
                .find_subcommand("spawn")
                .unwrap()
                .get_arguments()
                .any(|arg| arg.get_long() == Some("sandbox"))
        );
        assert!(
            toml::from_str::<RunConfig>(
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
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.filesystem, FilesystemMode::Sandbox);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);

        let args = preset_args(&["--overlaynet-deny-all", "--", "true"]);
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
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
                let mut config = RunConfig::default();
                apply_run_options(&mut config, preset_args(&args)).unwrap();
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
    fn cli_record_destination_is_the_only_persistence_selection() {
        let args = preset_args(&["--record-destination", "/tmp/events", "--", "codex"]);
        assert_eq!(
            args.record.record_destination.as_deref(),
            Some(std::path::Path::new("/tmp/events"))
        );
        assert!(
            toml::from_str::<RunConfig>("[record]\nformat = \"json\"\ndestination = \"/tmp/e\"\n")
                .is_err(),
            "record.format must be rejected by deny_unknown_fields"
        );
    }

    #[test]
    fn cli_selects_and_configures_container_executor() {
        let args = preset_args(&[
            "--executor",
            "container",
            "--container-runtime",
            "podman",
            "--container-image",
            "example/agent:latest",
            "--container-pvisor-binary",
            "/opt/artifacts/pvisor-linux-amd64",
            "--container-network",
            "none",
            "--container-read-only-rootfs",
            "--container-mount",
            r#"source="/tmp", target="/workspace", read_only=true"#,
            "--",
            "agent",
        ]);
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Container);
        assert_eq!(config.container.runtime, Path::new("podman"));
        assert_eq!(config.container.image, "example/agent:latest");
        assert_eq!(
            config.container.pvisor_binary.as_deref(),
            Some(Path::new("/opt/artifacts/pvisor-linux-amd64"))
        );
        assert_eq!(config.container.platform, None);
        assert_eq!(config.container.network, ContainerNetwork::None);
        assert!(config.container.read_only_rootfs);
        assert_eq!(config.container.mounts.len(), 1);
        assert!(config.container.mounts[0].read_only);
        validate(&config).unwrap();
    }

    #[test]
    fn cli_and_config_platform_selection_require_native_architecture() {
        for (cli_platform, config_platform, architecture) in [
            ("linux/amd64", "linux-amd64", "x86_64"),
            ("linux/arm64", "linux-arm64", "aarch64"),
        ] {
            let args = preset_args(&[
                "--executor",
                "container",
                "--container-image",
                "example/agent:latest",
                "--container-platform",
                cli_platform,
                "--",
                "agent",
            ]);
            let mut cli_config = RunConfig::default();
            apply_run_options(&mut cli_config, args).unwrap();
            assert_eq!(cli_config.run.executor, RunExecutorKind::Container);
            let file_config: RunConfig = toml::from_str(&format!(
                "[run]\nexecutor = 'container'\ncommand = ['agent']\n[container]\nimage = 'example/agent:latest'\nplatform = '{config_platform}'\n"
            ))
            .unwrap();
            for config in [cli_config, file_config] {
                let result = validate(&config);
                if std::env::consts::ARCH == architecture {
                    result.unwrap();
                } else {
                    assert!(
                        result
                            .unwrap_err()
                            .to_string()
                            .contains("cross-platform selection is not supported")
                    );
                }
            }
        }
    }

    #[test]
    fn container_platform_cannot_be_ignored_by_a_host_or_vm_config() {
        for executor in ["host", "vm"] {
            let config: RunConfig = toml::from_str(&format!(
                "[run]\nexecutor = '{executor}'\ncommand = ['agent']\n[container]\nplatform = 'linux-amd64'\n"
            ))
            .unwrap();
            assert!(
                validate(&config)
                    .unwrap_err()
                    .to_string()
                    .contains("container.platform requires the container executor")
            );
        }
    }

    #[test]
    fn policy_selected_proxy_obeys_the_same_container_checks_as_explicit_proxy() {
        let mut config = RunConfig::default();
        config.run.executor = RunExecutorKind::Container;
        config.run.command = vec!["true".into()];
        config.container.image = "local".into();
        config.container.network = ContainerNetwork::None;
        config.policies.workspace.network = Some(Default::default());
        config.policies.session.filesystem = Some(Default::default());
        resolve_policy_drivers(&mut config);
        assert!(config.overlayfs.is_some());
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("container.network")
        );

        config.overlaynet.mode = OverlayNetMode::Off;
        resolve_policy_drivers(&mut config);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Off);
        config.run.executor = RunExecutorKind::Vm;
        config.overlaynet.mode = OverlayNetMode::Auto;
        resolve_policy_drivers(&mut config);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Auto);
    }

    #[test]
    fn proxy_requires_host_network_for_container_executor() {
        let mut config = RunConfig::default();
        config.run.command = vec!["agent".into()];
        config.run.executor = RunExecutorKind::Container;
        config.container.image = "example/agent:latest".into();
        config.container.network = ContainerNetwork::Bridge;
        config.run.workspace = Some("/tmp/run".into());
        config.overlaynet.mode = OverlayNetMode::Proxy;
        let error = validate(&config).unwrap_err();
        assert!(error.to_string().contains("container.network = \"host\""));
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
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
        assert_eq!(config.vm.rootfs.as_deref(), Some(temporary.path()));
        assert_eq!(config.vm.library_dir.as_deref(), Some(libraries.as_path()));
        assert_eq!(config.vm.memory_mib, 4096);
        assert_eq!(config.vm.cpus, 4);
    }

    #[test]
    fn ram_backing_flag_overrides_vm_config() {
        let mut config = RunConfig::default();
        config.vm.ram_backing = Some("old.ram".into());
        apply_run_options(
            &mut config,
            preset_args(&[
                "--vm",
                "--vm-ram-backing",
                "new ram.file",
                "--vm-ram-compression",
                "--",
                "agent",
            ]),
        )
        .unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
        assert!(config.vm.ram_compression);
        assert_eq!(
            config.vm.ram_backing.as_deref(),
            Some(Path::new("new ram.file"))
        );
    }

    #[test]
    fn vm_defaults_to_host_root_without_an_image() {
        let mut config = RunConfig::default();
        config.run.executor = RunExecutorKind::Vm;
        assert!(config.vm.image.is_none());
        let result = resolve_default_vm_rootfs(&mut config);
        assert_eq!(result.is_ok(), cfg!(target_os = "linux"));
        assert_eq!(config.vm.rootfs.as_deref(), Some(Path::new("/")));
        assert!(config.vm.image.is_none());
    }

    #[test]
    fn vm_preserves_explicit_root_sources() {
        let mut config = RunConfig::default();
        config.run.executor = RunExecutorKind::Vm;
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
        let mut config = RunConfig::default();
        config.gateway.mode = GatewayMode::Capture;
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("gateway feature")
        );
        config.gateway.mode = GatewayMode::Off;
        config.gateway.debug = true;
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
        let mut config = RunConfig::default();
        let result = apply_run_options(&mut config, args);

        #[cfg(target_os = "linux")]
        {
            result.unwrap();
            assert_eq!(config.run.executor, RunExecutorKind::Vm);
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
            let error = Cli::try_parse_from([
                "pvisor",
                "spawn",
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
        let args = preset_args(&["--executor", "host", "--rootfs", "host", "--", "/bin/true"]);
        let error = apply_run_options(&mut RunConfig::default(), args).unwrap_err();
        assert!(error.to_string().contains("requires --executor vm"));
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    #[test]
    fn vm_rejects_the_host_only_explicit_proxy_mode() {
        let temporary = tempfile::tempdir().unwrap();
        let mut config = RunConfig::default();
        config.run.command = vec!["agent".into()];
        config.run.executor = RunExecutorKind::Vm;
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
            "--executor",
            "vm",
            "--overlaynet",
            "off",
            "--overlaynet-deny-all",
            "--",
            "true",
        ]);
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Off);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    #[test]
    fn overlayfs_path_is_valid_for_vm_executor() {
        let mut config = RunConfig::default();
        config.run.command = vec!["true".into()];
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
        config.run.executor = RunExecutorKind::Vm;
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
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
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
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.run.executor, RunExecutorKind::Vm);
        assert_eq!(config.vm.image.as_deref(), Some("ubuntu:24.04"));
        assert_eq!(
            config.vm.image_store.as_deref(),
            Some(Path::new("/tmp/pvisor-images"))
        );
        assert!(config.vm.rootfs.is_none());
    }

    #[test]
    fn cli_lists_replace_config_lists() {
        let mut config = RunConfig::default();
        config.overlaynet.allow = vec!["old.example".into()];
        let args = preset_args(&["--overlaynet-allow", "new.example", "--", "true"]);
        apply_run_options(&mut config, args).unwrap();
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
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert!(!config.run.inherit_env);
        assert_eq!(config.run.pass_env, ["EXPLICIT_TOKEN"]);
        assert_eq!(config.run.resource_limits.memory_bytes, Some(1_048_576));
        assert_eq!(config.run.resource_limits.processes, Some(8));
        assert_eq!(config.run.resource_limits.open_files, Some(32));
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
        let mut codex = RunConfig::default();
        apply_run_options(
            &mut codex,
            preset_args(&["--safe", "--name", "other", "--", "/usr/bin/codex"]),
        )
        .unwrap();
        assert!(!codex.run.inherit_env);

        let mut shell = RunConfig::default();
        apply_run_options(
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
        assert!(!shell.run.inherit_env);
        assert_eq!(shell.run.pass_env, ["AUTH_TOKEN"]);
    }

    #[test]
    fn no_agent_defaults_keeps_safe_isolation_without_client_grants() {
        for program in ["codex", "zcode", "claude", "bash"] {
            let mut config = RunConfig::default();
            apply_run_options(
                &mut config,
                preset_args(&["--safe", "--no-agent-defaults", "--", program]),
            )
            .unwrap();
            assert!(!config.run.inherit_env);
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
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();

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
        assert!(config.run.workspace.is_none());
        validate(&config).unwrap();
    }

    #[test]
    fn overlaynet_without_value_defaults_to_proxy() {
        let args = preset_args(&["--overlaynet", "--", "true"]);
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
    }

    #[test]
    fn deny_all_is_discoverable_and_replaces_configured_policy_details() {
        let args = preset_args(&["--overlaynet-deny-all", "--", "true"]);
        let mut config = RunConfig::default();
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

        apply_run_options(&mut config, args).unwrap();

        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
        assert!(config.overlaynet.allow.is_empty());
        assert!(config.overlaynet.rules.is_empty());
        assert!(config.overlaynet.deny.is_empty());
        assert!(config.overlaynet.limits.is_empty());
    }

    #[test]
    fn gateway_capture_enables_overlaynet_without_a_driver_flag() {
        let args = preset_args(&[
            "--gateway-mode",
            "capture",
            "--gateway-route",
            r#"name="openai", upstream="https://api.openai.com/v1""#,
            "--",
            "true",
        ]);
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.gateway.mode, GatewayMode::Capture);
        assert_eq!(config.overlaynet.mode, OverlayNetMode::Proxy);
    }

    #[test]
    fn cli_structured_rules_replace_config_rules() {
        let mut config = RunConfig::default();
        config.overlaynet.rules = vec![NetworkAccessRule {
            host: "old.example".into(),
            ports: vec![80],
            transports: Vec::new(),
            allow_private_ips: false,
        }];
        let args = preset_args(&[
            "--overlaynet-rule",
            r#"host="new.example", ports=[443], transports=["tcp_tunnel"]"#,
            "--",
            "true",
        ]);
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.overlaynet.rules.len(), 1);
        assert_eq!(config.overlaynet.rules[0].host, "new.example");
        assert_eq!(config.overlaynet.rules[0].ports, [443]);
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
        let mut config = RunConfig::default();
        apply_run_options(&mut config, args).unwrap();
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
        let config = RunConfig {
            run: pvisor::RunSettings {
                command: vec!["true".into()],
                ..pvisor::RunSettings::default()
            },
            overlayfs: Some(OverlayFsSettings {
                compose: vec!["/tmp/layer".into()],
                commit: OverlayFsCommit::Apply,
                ..OverlayFsSettings::default()
            }),
            ..RunConfig::default()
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
        let mut config = RunConfig {
            overlayfs: Some(OverlayFsSettings {
                mount: vec![FilesystemMount {
                    source: "/tmp/old".into(),
                    target: Some("/tmp/old".into()),
                    access: FilesystemAccessLevel::Read,
                }],
                ..OverlayFsSettings::default()
            }),
            ..RunConfig::default()
        };
        apply_run_options(&mut config, args).unwrap();
        let mounts = config.overlayfs.unwrap().mount;
        assert_eq!(mounts[0].source, PathBuf::from("/tmp/first"));
        assert_eq!(mounts[1].source, PathBuf::from("/tmp/second"));
    }
}
