//! Project a resolved launch into the existing RunSpec wire format.
use super::{
    PROJECT_APPLY_SCOPE_KEY, ProjectApplyScope, SessionService,
    paths::{fork_stage_candidate, paths_overlap},
};
use crate::runtime::{RunLineage, default_run_home, run::validate_spec, session_execution};
use crate::{
    FilesystemMode, RunConfig, RunExecutorKind, RunPolicy, RunStdio, VmExecutionInputs,
    VmStageStdio, cache::PreparedImage, sandbox,
};
use anyhow::{Context, ensure};
use pvisor_core::{
    FilesystemAccess, FilesystemCapability, PolicyMode, ProcessInvocation, RunInvocation,
    RunProfile, RunSpec, StdioMode,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Explicit guest overrides for a whole-root staged VM task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageLaunch {
    /// Absolute Linux guest working directory, independent of the host project.
    pub cwd: PathBuf,
    /// Forward stdin instead of supplying EOF.
    pub interactive: bool,
    /// Optional terminal size in nonzero rows and columns.
    pub tty: Option<[u16; 2]>,
    /// Explicit guest environment, applied after inherited and image defaults.
    pub env: BTreeMap<String, String>,
    /// Names removed from defaults before explicit values are applied.
    pub unset_env: Vec<String>,
}

/// Resolved bindings for a new Session, not a resume or execution-state restore.
pub struct ConfiguredLaunch<'a> {
    /// Unique, nonempty, path-safe Run identifier.
    pub run_id: &'a str,
    /// Canonical host workspace used for policy resolution and project scope.
    pub workspace: &'a Path,
    /// Canonical Session storage, also supplied to the runtime builder.
    pub storage: &'a Path,
    /// Whole-root VM overrides; absent for ordinary workspace launches.
    pub stage: Option<&'a StageLaunch>,
    /// Prepared VM image defaults. Keep the separate attachment alive through teardown.
    pub image: Option<&'a PreparedImage>,
    /// Source Session and checkpoint when branching a workspace.
    pub lineage: Option<&'a RunLineage>,
}

impl SessionService {
    /// Build a fresh process request from a resolved configuration and its bindings.
    ///
    /// Resolve the command, executor, policy defaults, mounts and file rules first.
    /// Reads the caller's environment and checks filesystem paths, but does not
    /// create storage, start drivers or reserve resources. Errors leave inputs
    /// untouched. Executor and capability admission still occur in `prepare_managed`.
    pub fn configured_spec(
        config: &RunConfig,
        launch: ConfiguredLaunch<'_>,
    ) -> anyhow::Result<RunSpec> {
        let run = &config.run;
        let (program, args) = run
            .command
            .split_first()
            .context("missing Agent command; pass it after `--` or set run.command")?;
        ensure!(
            launch.workspace.is_absolute() && launch.storage.is_absolute(),
            "workspace and Session storage must be absolute"
        );
        ensure!(
            run.executor == RunExecutorKind::Vm
                || (launch.stage.is_none() && launch.image.is_none()),
            "guest stage and image inputs require the VM executor"
        );
        ensure!(
            config
                .overlayfs
                .as_ref()
                .is_none_or(|fs| fs.mount.is_empty() && fs.access.is_empty()),
            "resolve filesystem mounts and access rules before building the RunSpec"
        );
        let mut spec = RunSpec::process(launch.run_id, &run.agent, program);
        spec.policies = config.policies.clone();
        spec.runtime.timeout_ms = run.timeout_ms;
        spec.runtime.profile = run.profile;
        spec.runtime.resource_limits = run.resource_limits.clone();
        if run.policy == RunPolicy::Enforce {
            spec.runtime.policy_mode = PolicyMode::Enforce;
        }
        validate_spec(&spec)?;
        spec.capabilities.filesystem =
            resolve_filesystem_grants(config, launch.workspace, launch.storage)?;
        let RunInvocation::Process(process) = &mut spec.invocation;
        process.args = args.to_vec();
        process.stdin = if launch.stage.is_none_or(|stage| stage.interactive) {
            StdioMode::Inherit
        } else {
            StdioMode::Null
        };
        process.stdout = match run.stdio {
            RunStdio::Inherit => StdioMode::Inherit,
            RunStdio::Capture => StdioMode::Capture,
        };
        process.stderr = process.stdout;
        process.cwd = match launch.stage {
            Some(stage) => Some(stage.cwd.display().to_string()),
            None if config.overlayfs.is_none() => Some(launch.workspace.display().to_string()),
            None => None,
        };
        project_environment(process, config, &launch)?;
        spec.metadata.insert(
            "pvisor.environment".into(),
            json!({
                "inherits_host": process.inherit_env,
                "projected_keys": process.env.keys().collect::<Vec<_>>(),
            }),
        );
        spec.metadata.insert(
            "pvisor.workspace".into(),
            launch.workspace.display().to_string().into(),
        );
        let overlay = config.overlayfs.as_ref();
        spec.metadata.insert("pvisor.stage".into(), json!({
            "scope": "whole-rootfs",
            "path": overlay.and_then(|fs| fs.stage.as_ref()).map(|path| path.display().to_string()),
            "size_limit_bytes": overlay.and_then(|fs| fs.stage_size_bytes),
        }));
        spec.metadata.insert(
            "pvisor.filesystem.mode".into(),
            serde_json::to_value(config.filesystem)?,
        );
        if run.profile == RunProfile::Safe {
            ensure!(
                config.filesystem == FilesystemMode::Sandbox,
                "safe profile requires filesystem confinement"
            );
            spec.metadata
                .insert(sandbox::REQUIRED_SANDBOX_KEY.into(), true.into());
            spec.metadata
                .insert(sandbox::LANDLOCK_SANDBOX_KEY.into(), true.into());
        }
        if let Some(lineage) = launch.lineage {
            spec.metadata
                .insert("pvisor.lineage".into(), serde_json::to_value(lineage)?);
        }
        if let Some(path) = &config.gateway.zcode_builtin_config {
            spec.metadata.insert(
                "pvisor.gateway.zcode_builtin_config".into(),
                serde_json::to_value(path.canonicalize()?)?,
            );
        }
        if let Some(profile) = config.gateway.profile {
            spec.metadata.insert(
                "pvisor.gateway.profile".into(),
                serde_json::to_value(profile)?,
            );
        }
        if run.executor == RunExecutorKind::Vm {
            project_vm(&mut spec, config, &launch)?;
        }
        Ok(spec)
    }
}

fn project_environment(
    process: &mut ProcessInvocation,
    config: &RunConfig,
    launch: &ConfiguredLaunch<'_>,
) -> anyhow::Result<()> {
    process.inherit_env = config.run.inherit_env && launch.image.is_none();
    if let Some(image) = launch.image {
        process.env.clone_from(&image.env);
    }
    if !process.inherit_env {
        project_safe_baseline_environment(&mut process.env);
    }
    for key in &config.run.pass_env {
        ensure!(
            valid_environment_name(key),
            "--pass-env requires a valid environment variable name, got {key:?}"
        );
        if let Ok(value) = std::env::var(key) {
            process.env.insert(key.clone(), value);
        }
    }
    if let Some(stage) = launch.stage {
        process.env.extend(stage.env.clone());
        process.env.insert("PVISOR_STAGE".into(), "1".into());
    }
    Ok(())
}

fn project_vm(
    spec: &mut RunSpec,
    config: &RunConfig,
    launch: &ConfiguredLaunch<'_>,
) -> anyhow::Result<()> {
    if config
        .vm
        .rootfs
        .as_deref()
        .is_some_and(|root| root != Path::new("/"))
    {
        let store =
            execution_store_location(config, launch.workspace, launch.storage, launch.run_id)?;
        spec.metadata.insert(
            session_execution::STORE_KEY.into(),
            serde_json::to_value(store)?,
        );
    }
    let target = config.overlayfs.as_ref().and_then(|fs| fs.target.clone());
    let mut inputs = VmExecutionInputs {
        guest_cwd: Some(
            target
                .clone()
                .or_else(|| launch.stage.map(|s| s.cwd.clone()))
                .unwrap_or_else(|| PathBuf::from("/")),
        ),
        overlay_target: target,
        ..Default::default()
    };
    if let Some(stage) = launch.stage {
        if launch.workspace != Path::new("/") {
            let scope = ProjectApplyScope::capture(launch.workspace)?;
            spec.metadata
                .insert(PROJECT_APPLY_SCOPE_KEY.into(), serde_json::to_value(scope)?);
        }
        inputs.env_unset.clone_from(&stage.unset_env);
        inputs.stage_stdio = Some(VmStageStdio {
            interactive: stage.interactive,
            tty: stage.tty,
        });
    }
    inputs.apply_to(spec)?;
    if let Some(image) = launch.image {
        spec.metadata
            .insert("pvisor.vm.image_digest".into(), image.digest.clone().into());
    }
    Ok(())
}

fn project_safe_baseline_environment(env: &mut BTreeMap<String, String>) {
    for key in [
        "PATH",
        "HOME",
        "CODEX_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TERM",
        "COLORTERM",
        "TZ",
    ] {
        if let Ok(value) = std::env::var(key) {
            env.entry(key.into()).or_insert(value);
        }
    }
}

fn valid_environment_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
        && !name.as_bytes()[0].is_ascii_digit()
}

fn resolve_filesystem_grants(
    config: &RunConfig,
    workspace: &Path,
    storage: &Path,
) -> anyhow::Result<Vec<FilesystemCapability>> {
    ensure!(
        config.run.filesystem.is_empty() || config.run.executor == RunExecutorKind::Host,
        "filesystem grants currently require the host executor"
    );
    let grants: Vec<_> = config
        .run
        .filesystem
        .iter()
        .map(|grant| {
            let path = Path::new(&grant.path);
            ensure!(
                path.is_absolute(),
                "filesystem grant must be absolute: {}",
                path.display()
            );
            let path = path
                .canonicalize()
                .with_context(|| format!("resolve filesystem grant {}", path.display()))?;
            ensure!(
                !cfg!(target_os = "linux")
                    || grant.access != FilesystemAccess::Read
                    || !path.starts_with("/tmp"),
                "read-only filesystem grants must be outside the private /tmp: {}",
                path.display()
            );
            ensure!(
                (config
                    .overlayfs
                    .as_ref()
                    .is_some_and(|filesystem| filesystem.base.as_ref() == Some(&path)))
                    || (!paths_overlap(&path, workspace) && !paths_overlap(&path, storage)),
                "filesystem grant overlaps project or Session storage: {}",
                path.display()
            );
            Ok(FilesystemCapability {
                path: path.display().to_string(),
                access: grant.access,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    for read in grants
        .iter()
        .filter(|grant| grant.access == FilesystemAccess::Read)
    {
        for write in grants
            .iter()
            .filter(|grant| grant.access == FilesystemAccess::ReadWrite)
        {
            ensure!(
                !paths_overlap(Path::new(&read.path), Path::new(&write.path)),
                "read-only and writable filesystem grants overlap: {} and {}",
                read.path,
                write.path
            );
        }
    }
    Ok(grants)
}

// Keep immutable captures outside every guest backing root, including workspace-nested stages.
fn execution_store_location(
    config: &RunConfig,
    workspace: &Path,
    stage: &Path,
    run_id: &str,
) -> anyhow::Result<PathBuf> {
    let mut roots = vec![workspace.to_owned()];
    if let Some(root) = &config.vm.rootfs {
        roots.push(root.canonicalize()?);
    }
    if let Some(overlay) = &config.overlayfs {
        for root in &overlay.compose {
            roots.push(root.canonicalize()?);
        }
    }
    let mut candidates = vec![
        stage.join("execution-snapshots"),
        default_run_home().join("execution-snapshots").join(run_id),
        std::env::temp_dir()
            .join("pvisor-execution-snapshots")
            .join(run_id),
    ];
    if roots.iter().any(|root| stage.starts_with(root)) {
        // A nested stage cannot host its own backing copies. Prefer the nearest
        // outside ancestor, retaining the stage's filesystem where possible.
        // Directory link counts can differ between filesystems, so moving an
        // otherwise exact copy to the default run home can violate restoration.
        let mut ancestor = stage.parent();
        while let Some(parent) = ancestor {
            if roots.iter().all(|root| !parent.starts_with(root)) {
                if parent.parent().is_some() {
                    candidates.insert(0, parent.join("pvisor-execution-snapshots").join(run_id));
                }
                break;
            }
            ancestor = parent.parent();
        }
    }
    if let Some(pool) = &config.vm.snapshot_filesystem_pool {
        // Pooled snapshots need hard-linked references on the pool's volume.
        // Prefer a sibling store while keeping it outside guest-visible roots.
        let parent = pool
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        candidates.insert(0, parent.join("pvisor-execution-snapshots").join(run_id));
    }
    for candidate in candidates {
        let candidate = fork_stage_candidate(&candidate)?;
        if roots.iter().all(|root| !candidate.starts_with(root)) {
            return Ok(candidate);
        }
    }
    anyhow::bail!("no execution snapshot store outside guest backing roots")
}
