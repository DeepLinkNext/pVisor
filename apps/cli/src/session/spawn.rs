//! Prepare configured Session launches and report their results.
use super::{
    args::{ContainerLaunch, RunArgs},
    config::{
        ValidatedExecutor, apply_run_options, load_run_config, normalize_filesystem_config,
        personal_config_root, reject_ask_config, resolve_default_vm_rootfs, resolve_policy_drivers,
        validate, warn_safe_preset,
    },
    execution,
    layout::{
        publish_result_file, resolve_execution_workspace, resolve_layout, resolve_storage_layout,
        validate_result_file_destination,
    },
};
use anyhow::Context;
use pvisor::session_service::policy::PolicySource;
use pvisor::session_service::{ConfiguredLaunch, LaunchFilesystem, SessionService, StageLaunch};
use pvisor::{
    FilesystemMode, OverlayFsCommit, OverlayFsSettings, OverlayNetMode, OverlayNetPolicy,
    ProcessExecutor, RunBundle, RunConfig, RunExecutor, RunExecutorKind, RunLineage,
    default_run_home, resolve_run,
};
use pvisor_core::RunState;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) async fn run(mut args: RunArgs) -> anyhow::Result<i32> {
    pvisor::startup_mark("cli.run_begin");
    if args.spec.is_some() {
        return super::spec::run(args).await;
    }
    // Host runs keep the best-effort lifecycle/evidence profile by default;
    // filesystem restrictions, staging, and network isolation remain opt-in.
    // `--safe` requests the Agent-aware preset on top of that.
    let run_id = format!("run-{}", uuid::Uuid::new_v4());
    let mut config = load_run_config(&args, personal_config_root().as_deref())?;
    let explicit_grants = args.has_explicit_grants();
    let agent_defaults = !args.no_agent_defaults;
    let workspace_from = args.workspace_from.take();
    let stage_launch = args.stage_launch.take();
    let container = args.container_launch.take();
    let result_file = args.result_file.take();
    apply_run_options(&mut config, args)?;
    normalize_filesystem_config(&mut config)?;
    let offline_host = container.is_some() && config.run.executor == RunExecutorKind::Host;
    // Legacy --name is a repeatable Agent label, not a container reservation.
    let container = container.or_else(|| {
        let staged_host = config.run.executor == RunExecutorKind::Host
            && config.run.profile == pvisor_core::RunProfile::Safe
            && config.overlayfs.is_some();
        staged_host.then_some(ContainerLaunch {
            name: None,
            logs: false,
        })
    });
    if config.run.profile == pvisor_core::RunProfile::Safe {
        warn_safe_preset(&config, explicit_grants, offline_host);
    }
    pvisor::startup_mark_run("cli.config_ready", &run_id);
    if stage_launch.is_some() {
        configure_root(&mut config, &run_id);
    }
    execute_config(
        config,
        run_id,
        Launch::Fresh(LaunchOptions {
            stage: stage_launch,
            workspace_from,
            container,
            offline_host,
            result_file,
            agent_defaults,
        }),
    )
    .await
}

fn configure_root(config: &mut RunConfig, run_id: &str) {
    let stage = config.overlayfs.take().and_then(|overlay| overlay.stage);
    config.overlayfs = Some(OverlayFsSettings {
        base: Some(PathBuf::from("/")),
        stage: Some(stage.unwrap_or_else(|| default_run_home().join(run_id))),
        commit: OverlayFsCommit::Manual,
        ..Default::default()
    });
    run_log!(
        "pVisor @root container — {run_id}: file changes stay staged; choose project results after review."
    );
    run_log!(
        "Read boundary: the live host-root view uses your host permissions and path exclusions; readable files may include HOME, credentials and project .env files. It is not a frozen system snapshot."
    );
    run_log!(
        "Credentials: inherited environment uses VM credential scrubbing; explicit -e values and readable credential files can still reach the agent/model."
    );
    run_log!(
        "Network: {}; resources: {} vCPUs / {} MiB guest RAM.",
        if config.overlaynet.mode == OverlayNetMode::Off {
            "offline (no guest NIC)"
        } else {
            "controlled IPv4 TCP/DNS egress; external effects cannot be undone by drop"
        },
        config.vm.cpus,
        config.vm.memory_mib
    );
    run_log!(
        "Agent approvals remain the agent's own configuration; staging does not disable them."
    );
}

#[derive(Default)]
pub(super) struct LaunchOptions {
    workspace_from: Option<PathBuf>,
    stage: Option<StageLaunch>,
    container: Option<ContainerLaunch>,
    offline_host: bool,
    result_file: Option<PathBuf>,
    agent_defaults: bool,
}

pub(super) enum Launch {
    Fresh(LaunchOptions),
    WorkspaceFork {
        admission: Option<pvisor::docker::ContainerAdmission>,
        lineage: RunLineage,
        parent_isolation: pvisor_core::IsolationKind,
    },
}

pub(super) async fn execute_config(
    mut config: RunConfig,
    run_id: String,
    launch: Launch,
) -> anyhow::Result<i32> {
    // A workspace branch must use its parent's policy, never today's defaults.
    let (policy_source, lineage, options, child_admission) = match launch {
        Launch::Fresh(options) => (PolicySource::CurrentDefaults, None, options, None),
        Launch::WorkspaceFork {
            admission,
            lineage,
            parent_isolation,
        } => (
            PolicySource::Inherited(parent_isolation),
            Some(lineage),
            LaunchOptions::default(),
            admission,
        ),
    };
    let whole_root = options.stage.is_some();
    let safe = config.run.profile == pvisor_core::RunProfile::Safe;
    // Resolve the same workspace used by the eventual executor before reading
    // policy defaults. Overlay bases can select a workspace different from cwd.
    let workspace = resolve_execution_workspace(&config, whole_root)?;
    policy_source.load_defaults(&mut config, &workspace, personal_config_root().as_deref())?;
    // Scoped capabilities select cooperative proxying instead of a private namespace.
    if options.offline_host {
        anyhow::ensure!(
            config
                .policies
                .scopes()
                .into_iter()
                .all(|(_, layer)| layer.network.is_none()),
            "@host --network none conflicts with scoped network policy"
        );
    }
    reject_ask_config(&config)?;
    if config.run.executor == RunExecutorKind::Vm {
        config.vm.memory_pool = config
            .vm
            .memory_pool
            .take()
            .map(crate::host::daemon::resolve_pool)
            .transpose()?;
        config.vm.control_socket = config
            .vm
            .control_socket
            .as_deref()
            .map(pvisor::host_transport::instance_socket_override)
            .transpose()?;
    }
    pvisor::startup_mark_run("cli.rootfs_begin", &run_id);
    resolve_default_vm_rootfs(&mut config)?;
    let filesystem = LaunchFilesystem::prepare(&mut config).await?;
    resolve_layout(&mut config, &workspace, whole_root)?;
    resolve_policy_drivers(&mut config);
    let executor = validate(&config)?;
    anyhow::ensure!(
        cfg!(target_os = "linux")
            || config.run.executor == RunExecutorKind::Vm
            || config.overlayfs.is_none(),
        "Host staging requires Linux FUSE; use --executor vm with a Linux image or prepared rootfs"
    );

    #[cfg(target_os = "linux")]
    let filesystem_isolated = config.filesystem == FilesystemMode::Sandbox;

    // Probe rootless support while resolving independent launch inputs. The
    // probe replays the launcher's own setup, so it needs this executable.
    #[cfg(target_os = "linux")]
    let rootless_probe = matches!(executor, ValidatedExecutor::Host).then(|| {
        tokio::task::spawn_blocking(move || match std::env::current_exe() {
            Ok(launcher) => pvisor::rootless_runtime_available(&launcher, !filesystem_isolated),
            Err(_) => false,
        })
    });

    if config.overlaynet.mode == OverlayNetMode::Proxy && !safe {
        run_log!(
            "pVisor OverlayNet boundary: explicit cooperative proxy; direct sockets remain ambient"
        );
    } else if config.run.executor == RunExecutorKind::Vm
        && config.overlaynet.mode == OverlayNetMode::Auto
    {
        run_log!(
            "pVisor OverlayNet boundary: non-bypassable pvisor-vm virtio-net → smoltcp IPv4 TCP/DNS"
        );
    }

    if config.run.executor == RunExecutorKind::Container {
        let mut sources = vec![workspace.clone()];
        sources.extend(
            config
                .container
                .mounts
                .iter()
                .map(|mount| mount.source.clone()),
        );
        if let Some(rootfs) = &config.container.rootfs
            && rootfs != Path::new("/")
        {
            sources.push(rootfs.clone());
        }
        crate::host::reject_guest_exposure(sources)?;
    }
    let (storage, overlay) = resolve_storage_layout(&config, &workspace, &run_id, whole_root)?;
    if let Some(path) = &options.result_file {
        validate_result_file_destination(path, &storage)?;
    }
    let lineage = match options.workspace_from.as_deref() {
        Some(parent) => {
            anyhow::ensure!(
                config.run.executor == RunExecutorKind::Vm
                    && safe
                    && !whole_root
                    && config
                        .overlayfs
                        .as_ref()
                        .is_some_and(
                            |fs| fs.target.as_deref() == Some(&workspace) && fs.compose.is_empty()
                        ),
                "workspace continuation requires a safe project VM"
            );
            Some(SessionService::seed_project(parent, &workspace, &storage)?)
        }
        None => lineage,
    };
    let overlay_enabled = overlay.is_some();
    let builder = execution::builder(
        &config,
        &storage,
        overlay.unwrap_or_default(),
        options.agent_defaults,
    )?;

    #[cfg(feature = "gateway")]
    if config.gateway.debug {
        pvisor_gateway::runtime::debug::enable_debug_stderr();
        pvisor_gateway::runtime::debug::enable_debug(&storage)?;
    }

    let event_sink = Arc::new(super::trajectory::open(&config, &storage)?);

    #[cfg(target_os = "linux")]
    let rootless_available = match rootless_probe {
        Some(probe) => probe.await.context("rootless capability probe failed")?,
        None => false,
    };

    let foreground_logs = options.container.as_ref().is_some_and(|launch| launch.logs)
        && config.run.stdio == pvisor::RunStdio::Inherit;
    if foreground_logs {
        config.run.stdio = pvisor::RunStdio::Capture;
    }
    let mut spec = SessionService::configured_spec(
        &config,
        ConfiguredLaunch {
            run_id: &run_id,
            workspace: &workspace,
            storage: &storage,
            stage: options.stage.as_ref(),
            image: filesystem.image(),
            lineage: lineage.as_ref(),
        },
    )?;
    spec.metadata.insert("pvisor.frontend".into(), "cli".into());
    let builder = builder.event_sink(event_sink);
    #[cfg(target_os = "linux")]
    let mut landlock_only_boundary = false;
    let builder = match executor {
        ValidatedExecutor::Host => {
            let executor = host_executor(
                safe,
                #[cfg(target_os = "linux")]
                filesystem_isolated,
                #[cfg(target_os = "linux")]
                rootless_available,
            )?;
            let descriptor = executor.descriptor();
            policy_source.validate_executor(&descriptor)?;
            #[cfg(target_os = "linux")]
            {
                landlock_only_boundary =
                    descriptor.isolation == pvisor_core::IsolationKind::SandboxedProcess;
            }
            builder.executor(Arc::new(executor))
        }
        ValidatedExecutor::Container(executor) => {
            policy_source.validate_executor(&executor.descriptor())?;
            builder.executor(executor)
        }
        ValidatedExecutor::Vm(executor) => {
            pvisor::startup_mark_run("cli.vm_inputs_ready", &run_id);
            policy_source.validate_executor(&executor.descriptor())?;
            filesystem.bind_vm(builder, *executor, &workspace)?
        }
    };
    let pvisor = builder.build();

    report_boundaries(
        &config,
        &workspace,
        &storage,
        overlay_enabled,
        #[cfg(target_os = "linux")]
        landlock_only_boundary,
    );
    pvisor::startup_mark_run("cli.session_begin", &run_id);
    let host_name = options.container.as_ref().and_then(|c| c.name.as_deref());
    let admission = options
        .container
        .as_ref()
        .map(|launch| pvisor::docker::ContainerAdmission::reserve(&run_id, launch.name.as_deref()))
        .transpose()?
        .or(child_admission);
    let mut prepared = SessionService::prepare_managed(&pvisor, spec, config)?;
    if foreground_logs {
        prepared = prepared.with_foreground_logs()?;
    }
    let managed = prepared.start().await?;
    drop(pvisor);
    let registration = resolve_run(Some(&storage), &storage).and_then(|record| {
        record.register_discovery(&default_run_home())?;
        if let Some(admission) = admission {
            admission.publish(&record)?;
        }
        Ok(())
    });
    if let Err(error) = registration {
        managed.cancel();
        let drained = match managed.wait().await {
            Ok(_) => "confirmed".to_owned(),
            Err(error) => format!("failed: {error:#}"),
        };
        return Err(error).with_context(|| {
            format!(
                "Session discovery registration failed after launch; workload effects may remain. \
                 Inspect the explicit stage {}. Cancellation/drain: {drained}",
                storage.display()
            )
        });
    }
    execution::announce(managed.handle());
    pvisor::startup_mark_run("cli.session_started", &run_id);
    let result = execution::wait(managed).await?;
    pvisor::startup_mark_run("cli.run_finished", &run_id);
    if let Some(path) = options.result_file {
        publish_result_file(&path, &result)
            .with_context(|| format!("write RunResult to --result-file {}", path.display()))?;
    }
    report_result(
        &run_id,
        &storage,
        &result,
        whole_root,
        options.offline_host.then_some(host_name.unwrap_or(&run_id)),
    )
}

fn report_result(
    run_id: &str,
    storage: &Path,
    result: &pvisor_core::RunResult,
    whole_root: bool,
    host_selector: Option<&str>,
) -> anyhow::Result<i32> {
    let record = resolve_run(Some(Path::new(run_id)), storage)
        .with_context(|| format!("load finalized Run record for {run_id}"))?;
    pvisor::startup_mark_run("cli.result_loaded", run_id);
    let bundle = RunBundle::read(&record.stage_dir()).with_context(|| {
        format!(
            "load finalized Run Bundle from {}",
            record.stage_dir().display()
        )
    })?;
    let bundle_path = RunBundle::path(&record.stage_dir());
    let stage_argument = crate::terminal::shell::quote_path(&record.stage_dir());
    run_log!("Run Bundle: {}", bundle_path.display());
    if let Some(selector) = host_selector {
        let name = super::stage_source::container_argument(selector, run_id);
        run_log!("Review: pvisor review {name} --diff");
        run_log!(
            "To reuse the name: review → optionally export → apply or discard remaining changes → pvisor rm {name}. Export alone keeps changes staged."
        );
    } else if !whole_root && bundle.filesystem.is_none() {
        run_log!("Review: pvisor status --review {}", stage_argument);
    }
    if let Some(filesystem) = &bundle.filesystem
        && host_selector.is_none()
    {
        if whole_root {
            run_log!("Review: pvisor review {run_id} --diff");
            run_log!(
                "Accept: pvisor apply {run_id} — choose project results interactively; scripts use --path <project-relative-path> or --all"
            );
            run_log!(
                "Preview: add --path <project-relative-path> --dry-run --diff. Unselected project and environment changes stay staged; apply does not run tests or restart services."
            );
            run_log!(
                "Discard: pvisor drop {run_id} — discards pending files, not already applied files or remote effects."
            );
            run_log!("Remove after resolving changes: pvisor rm {run_id}");
            run_log!("Review by storage path: pvisor review {stage_argument} --diff");
            if result.state != RunState::Completed || result.exit_code.is_some_and(|code| code != 0)
            {
                run_log!(
                    "Partial results: this command did not finish successfully; review changes before any handoff."
                );
            }
        } else {
            run_log!("Review: pvisor review {stage_argument} --diff");
            if bundle.safety.filesystem_changes_staged {
                if super::review::stage_is_empty(filesystem) {
                    run_log!("No pending changes in this stage.");
                } else {
                    run_log!("Choose files: pvisor apply {stage_argument} -i");
                    run_log!(
                        "Press d to preview, y to apply or q to quit. Unselected files stay staged."
                    );
                    run_log!(
                        "Discard remaining changes after review: pvisor drop -i {stage_argument}"
                    );
                }
            }
        }
    }

    if result.state != RunState::Completed {
        if let Some(failure) = &result.failure {
            run_log!(
                "pVisor task failed: {:?}: {}",
                failure.kind,
                failure.message
            );
        }
        for warning in &result.warnings {
            run_log!("pVisor task warning: {warning}");
        }
    }
    Ok(super::exit_code(result.state, result.exit_code))
}

fn launch_summary(config: &RunConfig, overlay_enabled: bool) -> String {
    let staging = if overlay_enabled {
        "staged workspace"
    } else {
        "workspace writes are direct"
    };
    let network = match (config.run.executor, config.overlaynet.mode) {
        #[cfg(target_os = "linux")]
        (RunExecutorKind::Host, OverlayNetMode::Proxy)
            if config.overlaynet.policy == OverlayNetPolicy::Deny
                && config.gateway.mode == pvisor::GatewayMode::Off =>
        {
            "none (private network namespace, external IP denied)".to_owned()
        }
        (RunExecutorKind::Vm, OverlayNetMode::Off) => "offline (no guest NIC)".to_owned(),
        (_, OverlayNetMode::Off) => "OverlayNet off".to_owned(),
        (_, mode) => format!("{mode:?}, policy={:?}", config.overlaynet.policy),
    };
    format!(
        "pVisor launch request: profile={:?}, filesystem={:?}, {staging}, network={network}",
        config.run.profile, config.filesystem
    )
}

fn report_boundaries(
    config: &RunConfig,
    workspace: &Path,
    storage: &Path,
    overlay_enabled: bool,
    #[cfg(target_os = "linux")] landlock_only_boundary: bool,
) {
    let filesystem_isolated = config.filesystem == FilesystemMode::Sandbox;
    let network_namespace_required = config.run.executor == RunExecutorKind::Host
        && config.overlaynet.policy == OverlayNetPolicy::Deny;
    run_log!("{}", launch_summary(config, overlay_enabled));
    run_log!("workspace: {}", workspace.display());
    if config.run.executor == RunExecutorKind::Host && overlay_enabled {
        run_log!(
            "Staged paths are relative to this workspace. For sibling directories, start in their common parent."
        );
    }
    run_log!("Task storage: {}", storage.display());
    match config.run.executor {
        RunExecutorKind::Host => {
            #[cfg(target_os = "linux")]
            {
                let process_boundary = if landlock_only_boundary {
                    "Landlock path policy on the host view; no namespaces created"
                } else if filesystem_isolated {
                    "rootless user/mount/PID namespaces + PID 1 reaper"
                } else if network_namespace_required {
                    "private network namespace + process supervisor"
                } else {
                    "host process"
                };
                run_log!(
                    "boundary: {process_boundary}; filesystem and network boundaries follow the selected policies"
                );
            }
            #[cfg(target_os = "macos")]
            if filesystem_isolated {
                run_log!(
                    "boundary: Seatbelt-enforced filesystem writes; reads and selective network policies remain ambient/cooperative"
                );
            } else if network_namespace_required {
                run_log!(
                    "boundary: Seatbelt-enforced deny-all network; filesystem access remains host-visible"
                );
            } else {
                run_log!(
                    "boundary: host process; filesystem access and selective network policies remain host-visible/cooperative"
                );
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            run_log!("boundary: review-only host process");
        }
        RunExecutorKind::Container => run_log!(
            "boundary: OCI container process; direct sockets remain outside proxy enforcement"
        ),
        RunExecutorKind::Vm if config.overlaynet.mode == OverlayNetMode::Off => {
            run_log!("boundary: pvisor-vm Linux guest without a network interface")
        }
        RunExecutorKind::Vm => {
            run_log!(
                "boundary: pvisor-vm Linux guest (KVM on Linux, HVF on macOS); virtio-net is owned by pVisor smoltcp and Gateway capture uses a virtual guest route"
            )
        }
    }
}

fn host_executor(
    safe: bool,
    #[cfg(target_os = "linux")] filesystem_isolated: bool,
    #[cfg(target_os = "linux")] rootless_available: bool,
) -> anyhow::Result<ProcessExecutor> {
    let executor = {
        #[cfg(target_os = "linux")]
        {
            // The --safe preset demands its boundary; the independent
            // --filesystem/--overlaynet policies stay best-effort and fall
            // back to the host process with a warning.
            if rootless_available {
                match ProcessExecutor::rootless_with_launcher(std::env::current_exe()?) {
                    Ok(executor) => executor,
                    Err(error) if safe => {
                        return Err(error)
                            .context("required sandbox unavailable: Linux rootless launcher");
                    }
                    Err(error) => {
                        run_log!(
                            "pVisor best-effort: rootless launcher unavailable ({error}); falling back to host process"
                        );
                        ProcessExecutor::default()
                    }
                }
            } else if !safe && filesystem_isolated && pvisor::landlock_only_runtime_available() {
                // When mount(2) is denied, Landlock provides path confinement without a synthetic root.
                run_log!(
                    "pVisor boundary: mount namespaces unavailable; using Landlock-only filesystem isolation"
                );
                match ProcessExecutor::landlock_only_with_launcher(std::env::current_exe()?) {
                    Ok(executor) => executor,
                    Err(error) => {
                        run_log!(
                            "pVisor best-effort: Landlock launcher unavailable ({error}); falling back to host process"
                        );
                        ProcessExecutor::default()
                    }
                }
            } else if safe {
                anyhow::bail!(
                    "required sandbox unavailable: Linux rootless namespaces must be enabled"
                );
            } else {
                run_log!(
                    "pVisor best-effort: user/mount/PID namespaces unavailable; falling back to host process"
                );
                ProcessExecutor::default()
            }
        }
        #[cfg(target_os = "macos")]
        {
            match ProcessExecutor::seatbelt_with_launcher(std::env::current_exe()?) {
                Ok(executor) => executor,
                Err(error) if safe => {
                    return Err(error)
                        .context("required sandbox unavailable: macOS Seatbelt launcher");
                }
                Err(error) => {
                    run_log!(
                        "pVisor best-effort: Seatbelt unavailable ({error}); falling back to host process"
                    );
                    ProcessExecutor::default()
                }
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            anyhow::ensure!(
                !safe,
                "required host sandbox is unsupported on this platform"
            );
            ProcessExecutor::default()
        }
    };
    Ok(executor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::test_support::preset_args;
    use pvisor::OverlayFsSettings;
    #[cfg(feature = "gateway")]
    use pvisor::{OverlayHint, PVisorConfig};

    #[tokio::test]
    async fn host_overlay_base_selects_policy_workspace_before_launch() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("actual-workspace");
        let decoy = root.path().join("configured-workspace");
        std::fs::create_dir_all(workspace.join(".pvisor")).unwrap();
        std::fs::create_dir_all(decoy.join(".pvisor")).unwrap();
        std::fs::write(
            decoy.join(".pvisor/policy.toml"),
            "[filesystem]\ndeny = ['wrong-workspace']\n",
        )
        .unwrap();
        let policy = workspace.join(".pvisor/policy.toml");
        std::fs::write(&policy, "[filesystem]\nask = ['secret']\n").unwrap();
        let mut config = RunConfig::default();
        config.run.workspace = Some(decoy);
        config.run.command = vec!["/bin/sh".into(), "-c".into(), "touch launched".into()];
        config.overlayfs = Some(OverlayFsSettings {
            base: Some(workspace.clone()),
            ..Default::default()
        });
        let error = execute_config(
            config.clone(),
            "workspace-policy-rejection".into(),
            Launch::Fresh(LaunchOptions {
                agent_defaults: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("ask file policies"));
        assert!(!workspace.join("launched").exists());

        std::fs::write(&policy, "[filesystem]\ndeny = ['secret']\n").unwrap();
        let selected = resolve_execution_workspace(&config, false).unwrap();
        assert_eq!(selected, workspace.canonicalize().unwrap());
        PolicySource::CurrentDefaults
            .load_defaults(&mut config, &selected, None)
            .unwrap();
        reject_ask_config(&config).unwrap();
        let effective = config.policies.filesystem(&Default::default());
        assert!(effective.denied(Path::new("secret")));
        assert!(!effective.denied(Path::new("wrong-workspace")));

        // VM overlay bases select the workspace only when they have a guest target.
        config.run.executor = RunExecutorKind::Vm;
        assert_ne!(
            resolve_execution_workspace(&config, false).unwrap(),
            selected
        );
        config.overlayfs.as_mut().unwrap().target = Some(PathBuf::from("/workspace"));
        assert_eq!(
            resolve_execution_workspace(&config, false).unwrap(),
            selected
        );
    }

    #[test]
    fn launch_summary_distinguishes_profile_staging_and_network() {
        let mut config = RunConfig::default();
        apply_run_options(
            &mut config,
            preset_args(&["--overlaynet", "off", "--", "sh"]),
        )
        .unwrap();
        let direct = launch_summary(&config, false);
        assert!(direct.contains("profile=Default"));
        assert!(direct.contains("workspace writes are direct"));
        assert!(direct.contains("network=OverlayNet off"));

        config.run.executor = RunExecutorKind::Vm;
        let offline = launch_summary(&config, true);
        assert!(offline.contains("profile=Default"));
        assert!(offline.contains("staged workspace"));
        assert!(offline.contains("network=offline (no guest NIC)"));

        let mut config = RunConfig::default();
        let host = RunArgs::safe_host(vec!["sh".into()], None, false);
        apply_run_options(&mut config, host).unwrap();
        let host = launch_summary(&config, true);
        assert!(host.contains("profile=Safe"));
        if cfg!(target_os = "linux") {
            assert!(host.contains("network=none") && !host.contains("network=Proxy"));
        } else {
            assert!(host.contains("policy=Deny"));
        }
    }

    #[test]
    fn host_target_pins_the_safe_host_and_disables_model_networking() {
        for program in ["claude", "bash", "true"] {
            let mut config = RunConfig::default();
            config.run.executor = RunExecutorKind::Vm;
            config.gateway.mode = pvisor::GatewayMode::Capture;
            let request = RunArgs::safe_host(vec![program.into()], None, false);
            apply_run_options(&mut config, request).unwrap();
            assert_eq!(config.run.executor, RunExecutorKind::Host);
            assert_eq!(config.run.profile, pvisor_core::RunProfile::Safe);
            assert_eq!(config.filesystem, FilesystemMode::Sandbox);
            assert!(config.overlayfs.is_some());
            assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
            assert_eq!(config.gateway.mode, pvisor::GatewayMode::Off);
            assert!(config.overlaynet.rules.is_empty());
        }
    }

    #[tokio::test]
    async fn offline_host_rejects_scoped_network_before_launch() {
        let mut config = RunConfig::default();
        config.policies.workspace.network = Some(Default::default());
        apply_run_options(
            &mut config,
            RunArgs::safe_host(vec!["true".into()], None, false),
        )
        .unwrap();
        let error = execute_config(
            config,
            "offline-host".into(),
            Launch::Fresh(LaunchOptions {
                offline_host: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("--network none conflicts"));
    }

    #[test]
    fn safe_preset_respects_explicit_network_disable_and_gateway_routes() {
        for (options, expected) in [
            (vec!["--overlaynet", "off"], OverlayNetPolicy::Public),
            (
                vec!["--overlaynet-policy", "public"],
                OverlayNetPolicy::Public,
            ),
            (vec!["--overlaynet-deny-all"], OverlayNetPolicy::Deny),
        ] {
            let mut args = vec!["--safe"];
            args.extend(options);
            args.extend(["--", "codex"]);
            let mut config = RunConfig::default();
            apply_run_options(&mut config, preset_args(&args)).unwrap();
            assert_eq!(config.overlaynet.policy, expected);
            assert!(config.overlaynet.rules.is_empty());
            if config.overlaynet.mode == OverlayNetMode::Off {
                assert!(validate(&config).is_err());
            }
        }
        let mut config = RunConfig::default();
        apply_run_options(
            &mut config,
            preset_args(&[
                "--safe",
                "--gateway-mode",
                "capture",
                "--gateway-route",
                r#"name="*", upstream="https://private.example/v1", api_key_env="PRIVATE_KEY""#,
                "--",
                "zcode",
            ]),
        )
        .unwrap();
        assert_eq!(config.overlaynet.policy, OverlayNetPolicy::Deny);
        #[cfg(feature = "gateway")]
        {
            let drivers =
                PVisorConfig::from_run_config(&config, Path::new("stage"), OverlayHint::default())
                    .unwrap();
            let proxy = drivers.gateway.unwrap().proxy;
            assert_eq!(proxy.network, drivers.network.network);
            assert_eq!(
                proxy.models[0].upstream.as_deref(),
                Some("https://private.example/v1")
            );
            assert_eq!(
                proxy.network.mode,
                pvisor_core::network::NetworkMode::NoNetwork
            );
        }
    }
}
