//! Resolve the policy workspace, overlay layers, storage and external result paths.
use super::canonical_candidate;
use anyhow::Context;
use pvisor::{
    OverlayFsCommit, OverlayFsSettings, OverlayHint, RunConfig, RunExecutorKind, default_run_home,
};
use pvisor_journal::api::{DurableFiles, Persistence};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) fn resolve_layout(
    config: &mut RunConfig,
    workspace: &Path,
    whole_root: bool,
) -> anyhow::Result<()> {
    if config.run.executor == RunExecutorKind::Vm {
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        anyhow::bail!(
            "VM execution is unsupported on Intel macOS; use Linux x86_64 or Apple Silicon macOS"
        );
        #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
        {
            let rootfs = config
                .vm
                .rootfs
                .as_deref()
                .context("VM execution requires vm.rootfs or --rootfs <PATH>")?;
            config.vm.rootfs = Some(resolve_directory(rootfs, "libkrun rootfs")?);
            config.run.workspace = Some(workspace.to_owned());
            let has_guest_overlay = config
                .overlayfs
                .as_ref()
                .and_then(|overlay| overlay.target.as_ref())
                .is_some();
            if !has_guest_overlay && !whole_root {
                let overlay = config
                    .overlayfs
                    .get_or_insert_with(OverlayFsSettings::default);
                // The workspace has its own staged mount, separate from the guest rootfs.
                overlay.base = Some(workspace.to_owned());
                overlay.target = Some(workspace.to_owned());
                overlay.commit = OverlayFsCommit::Manual;
            }
            #[cfg(all(target_os = "linux", target_env = "musl", target_arch = "x86_64"))]
            anyhow::ensure!(
                config.vm.library_dir.is_none(),
                "--vm-library-dir is unavailable in the static musl build; libkrun's kernel bundle is embedded"
            );
        }
    } else {
        if config
            .overlayfs
            .as_ref()
            .is_some_and(|fs| fs.base.is_some())
        {
            config.run.workspace = Some(workspace.to_owned());
        }
        // On host/container runs the path is a real host mount point visible
        // to the Agent. VM runs keep `target` as the guest-visible path.
        if let Some(overlay) = &mut config.overlayfs
            && overlay.merged_dir.is_none()
        {
            overlay.merged_dir = overlay.target.take();
        }
    }
    Ok(())
}

pub(super) fn check_new_result_file(path: &Path) -> anyhow::Result<()> {
    use std::io::ErrorKind;
    match path.symlink_metadata() {
        Ok(_) => anyhow::bail!(
            "--result-file {} already exists; choose a new path",
            path.display()
        ),
        // A blocked parent remains a post-completion publication error.
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("check --result-file {}", path.display())),
    }
}

pub(super) fn publish_result_file(
    path: &Path,
    value: &impl serde::Serialize,
) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Persistence::create_dir_all_durable(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    Persistence::sync_directory(parent)
}

/// Session storage is opaque: optional frontend exports must not write into it.
/// `storage` is already canonical. Resolve ordinary aliases without creating the
/// export path; this is admission, not a reservation against concurrent rebinding.
pub(super) fn validate_result_file_destination(path: &Path, storage: &Path) -> anyhow::Result<()> {
    let mut prefix = path.to_path_buf();
    let mut suffix = Vec::new();
    let mut destination = loop {
        match canonical_candidate(&prefix) {
            Ok(candidate) => break candidate,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotADirectory) =>
            {
                // An external file blocking the export's parent must retain its
                // existing post-completion write error, not prevent the guest.
                // Resolve that file's identity to check storage containment only.
                suffix.push(
                    prefix
                        .file_name()
                        .context("result destination has no file name")?
                        .to_owned(),
                );
                prefix.pop();
            }
            Err(error) => return Err(error).context("resolve --result-file destination"),
        }
    };
    destination.extend(suffix.into_iter().rev());
    anyhow::ensure!(
        !destination.starts_with(storage),
        "--result-file must be outside task storage: {} is inside {}",
        path.display(),
        storage.display()
    );
    Ok(())
}

pub(super) fn resolve_workspace(workspace: &Path) -> anyhow::Result<PathBuf> {
    resolve_directory(workspace, "pVisor workspace")
}

pub(super) fn resolve_execution_workspace(
    config: &RunConfig,
    stage_launch: bool,
) -> anyhow::Result<PathBuf> {
    if stage_launch {
        return resolve_workspace(&std::env::current_dir()?);
    }
    let workspace = config
        .overlayfs
        .as_ref()
        .filter(|overlay| config.run.executor != RunExecutorKind::Vm || overlay.target.is_some())
        .and_then(|overlay| overlay.base.as_deref())
        .or(config.run.workspace.as_deref());
    match workspace {
        Some(path) => resolve_workspace(path),
        None => resolve_workspace(&std::env::current_dir()?),
    }
}

pub(super) fn resolve_run_storage(storage: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(storage)
        .with_context(|| format!("create pVisor task storage {}", storage.display()))?;
    storage
        .canonicalize()
        .with_context(|| format!("resolve pVisor task storage {}", storage.display()))
}

pub(super) fn default_storage(lower_dirs: &[PathBuf], run_id: &str) -> anyhow::Result<PathBuf> {
    let run_home = default_run_home();
    let run_home = if run_home.is_absolute() {
        run_home
    } else {
        std::env::current_dir()?.join(run_home)
    };
    let preferred = run_home.join(run_id);
    if lower_dirs
        .iter()
        .any(|layer| paths_overlap(layer, &preferred))
    {
        Ok(std::env::temp_dir().join("pvisor-runs").join(run_id))
    } else {
        Ok(preferred)
    }
}

fn resolve_directory(path: &Path, description: &str) -> anyhow::Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("resolve {description} {}", path.display()))?;
    anyhow::ensure!(
        path.is_dir(),
        "{description} must be a directory: {}",
        path.display()
    );
    Ok(path)
}

pub(super) fn resolve_storage_layout(
    config: &RunConfig,
    workspace: &Path,
    run_id: &str,
    whole_root: bool,
) -> anyhow::Result<(PathBuf, Option<OverlayHint>)> {
    let Some(fs) = &config.overlayfs else {
        let storage = resolve_run_storage(&default_storage(&[], run_id)?)?;
        return Ok((storage, None));
    };
    // A whole-root stage overlays the guest root, not the host policy workspace.
    let base = if whole_root {
        match fs.base.as_deref() {
            Some(base) if Some(base) == config.vm.rootfs.as_deref() => base.to_owned(),
            Some(base) => resolve_directory(base, "OverlayFS base")?,
            None => workspace.to_owned(),
        }
    } else {
        workspace.to_owned()
    };
    let mut lowers = Vec::with_capacity(fs.compose.len() + 1);
    for layer in fs.compose.iter().rev() {
        lowers.push(resolve_directory(layer, "OverlayFS compose layer")?);
    }
    lowers.push(base);
    let storage = match &fs.stage {
        Some(stage) => resolve_run_storage(stage)?,
        None => resolve_run_storage(&default_storage(&lowers, run_id)?)?,
    };
    for (index, layer) in lowers.iter().enumerate() {
        let role = if index + 1 == lowers.len() {
            "its base"
        } else {
            "a compose layer"
        };
        anyhow::ensure!(
            !layer.starts_with(&storage),
            "OverlayFS stage must not contain {role}: layer={}, stage={}",
            layer.display(),
            storage.display()
        );
    }
    let overlay = OverlayHint {
        durability: Some(fs.durability),
        recording: Some(fs.recording),
        access_policy: fs.access_policy.clone(),
        lower_dirs: lowers,
        stage_dir: Some(storage.clone()),
        merged_dir: fs.merged_dir.clone(),
        auto_apply: fs.commit == OverlayFsCommit::Apply,
        auto_discard: fs.commit == OverlayFsCommit::Drop,
        protect_target: config.run.executor == RunExecutorKind::Vm
            && config.vm.rootfs_immutable
            && fs.target.is_none(),
        ..OverlayHint::default()
    };
    Ok((storage, Some(overlay)))
}

pub(super) fn paths_overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{
        config::{
            apply_run_options, normalize_filesystem_config, validate_prepared_workspace_request,
        },
        test_support::preset_args,
    };
    use pvisor::FilesystemAccessLevel;
    use pvisor_core::{FilesystemAccess, FilesystemCapability};
    fn launch_overlay(
        config: &RunConfig,
        workspace: &Path,
        storage: &Path,
    ) -> anyhow::Result<Option<OverlayHint>> {
        let mut config = config.clone();
        if let Some(fs) = &mut config.overlayfs {
            fs.stage.get_or_insert_with(|| storage.to_owned());
        }
        config.run.workspace = Some(workspace.to_owned());
        let workspace = resolve_execution_workspace(&config, false)?;
        resolve_layout(&mut config, &workspace, false)?;
        Ok(resolve_storage_layout(&config, &workspace, "test", false)?.1)
    }

    #[test]
    fn stage_recording_requires_ephemeral_and_survives_config_and_hint() {
        use pvisor_core::overlay::{StageDurability, StageRecording};
        for durability in ["checkpoint", "strict"] {
            let mut config = RunConfig::default();
            let args = preset_args(&[
                "--stage-durability",
                durability,
                "--stage-recording",
                "off",
                "--",
                "true",
            ]);
            assert!(
                apply_run_options(&mut config, args)
                    .unwrap_err()
                    .to_string()
                    .contains("requires ephemeral")
            );
        }
        let mut config = RunConfig::default();
        apply_run_options(
            &mut config,
            preset_args(&[
                "--stage-durability",
                "ephemeral",
                "--stage-recording",
                "off",
                "--",
                "true",
            ]),
        )
        .unwrap();
        let settings = config.overlayfs.as_ref().unwrap();
        assert_eq!(settings.recording, StageRecording::Off);
        assert_eq!(settings.durability, StageDurability::Ephemeral);
        let encoded = serde_json::to_string(settings).unwrap();
        let decoded: OverlayFsSettings = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.recording, StageRecording::Off);
        let temp = tempfile::tempdir().unwrap();
        let hint = launch_overlay(&config, temp.path(), &temp.path().join("stage"))
            .unwrap()
            .unwrap();
        assert_eq!(hint.recording, Some(StageRecording::Off));
        assert_eq!(OverlayFsSettings::default().recording, StageRecording::On);
        assert!("disabled".parse::<StageRecording>().is_err());
    }

    fn prepared_workspace_config(root: &Path, workspace: &Path) -> RunConfig {
        let mut config = RunConfig::default();
        config.run.executor = RunExecutorKind::Vm;
        config.run.workspace = Some(workspace.to_owned());
        config.vm.prepared_rootfs = Some(pvisor::PreparedBase {
            store: root.join("root-store"),
            base: pvisor::BaseReference { id: "a".repeat(64) },
        });
        config.overlayfs = Some(OverlayFsSettings {
            prepared_workspace: Some(pvisor::PreparedBase {
                store: root.join("workspace-store"),
                base: pvisor::BaseReference { id: "b".repeat(64) },
            }),
            ..Default::default()
        });
        config
    }

    #[test]
    fn workspace_selector_flags_preserve_live_workspace_layout() {
        let root = tempfile::tempdir().unwrap();
        let live = root.path().join("live");
        let rootfs = root.path().join("rootfs");
        std::fs::create_dir(&live).unwrap();
        std::fs::create_dir(&rootfs).unwrap();
        let mut config = RunConfig::default();
        config.run.workspace = Some(live.clone());
        let args = preset_args(&[
            "--vm",
            "--rootfs-base-store",
            "/private/root-store",
            "--rootfs-base",
            &"a".repeat(64),
            "--workspace-base-store",
            "/private/workspace-store",
            "--workspace-base",
            &"b".repeat(64),
            "--",
            "true",
        ]);
        apply_run_options(&mut config, args).unwrap();
        assert_eq!(config.run.workspace.as_ref(), Some(&live));
        let selected = config
            .overlayfs
            .as_ref()
            .unwrap()
            .prepared_workspace
            .as_ref()
            .unwrap();
        assert_eq!(selected.store, Path::new("/private/workspace-store"));
        let wire = serde_json::to_value(&config).unwrap();
        assert_eq!(
            wire["overlayfs"]["prepared_workspace"]["base"]["id"],
            "b".repeat(64)
        );
        config.vm.rootfs = Some(rootfs.clone());
        config.overlayfs.as_mut().unwrap().base = Some(live.clone());
        config.overlayfs.as_mut().unwrap().target = Some(live.clone());
        let workspace = resolve_execution_workspace(&config, false).unwrap();
        resolve_layout(&mut config, &workspace, false).unwrap();
        assert_eq!(
            (config.vm.rootfs.unwrap(), config.run.workspace.unwrap()),
            (rootfs.canonicalize().unwrap(), live.canonicalize().unwrap())
        );
    }

    #[test]
    fn workspace_selector_rejects_unsupported_and_conflicting_requests() {
        let root = tempfile::tempdir().unwrap();
        let config = prepared_workspace_config(root.path(), root.path());
        for executor in [RunExecutorKind::Host, RunExecutorKind::Container] {
            let mut invalid = config.clone();
            invalid.run.executor = executor;
            assert!(
                validate_prepared_workspace_request(&invalid)
                    .unwrap_err()
                    .to_string()
                    .contains("native VM")
            );
        }
        let mut invalid = config.clone();
        invalid.vm.prepared_rootfs = None;
        assert!(
            validate_prepared_workspace_request(&invalid)
                .unwrap_err()
                .to_string()
                .contains("explicit prepared rootfs")
        );
        let mut invalid = config.clone();
        invalid
            .overlayfs
            .as_mut()
            .unwrap()
            .compose
            .push(root.path().into());
        assert!(
            validate_prepared_workspace_request(&invalid)
                .unwrap_err()
                .to_string()
                .contains("single lower")
        );
        let mut invalid = config.clone();
        invalid
            .overlayfs
            .as_mut()
            .unwrap()
            .mount
            .push(pvisor::FilesystemMount {
                source: root.path().into(),
                target: None,
                access: FilesystemAccessLevel::Stage,
            });
        assert!(
            validate_prepared_workspace_request(&invalid)
                .unwrap_err()
                .to_string()
                .contains("single lower")
        );
        let mut invalid = config.clone();
        invalid.overlayfs.as_mut().unwrap().target =
            Some(root.path().join("different-guest-target"));
        assert!(
            validate_prepared_workspace_request(&invalid)
                .unwrap_err()
                .to_string()
                .contains("custom guest workspace target")
        );
        let mut invalid = config.clone();
        invalid.run.filesystem.push(FilesystemCapability {
            path: root.path().display().to_string(),
            access: FilesystemAccess::Read,
        });
        assert!(
            validate_prepared_workspace_request(&invalid)
                .unwrap_err()
                .to_string()
                .contains("additional filesystem shares")
        );
        let error = apply_run_options(
            &mut config.clone(),
            preset_args(&[
                "--vm",
                "--workspace-base-store",
                "/other/store",
                "--workspace-base",
                &"c".repeat(64),
                "--",
                "true",
            ]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("conflicts with configured"));
    }

    #[test]
    fn safe_runs_use_persistent_session_storage() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace");
        let storage = temporary.path().join("session");
        std::fs::create_dir(&workspace).unwrap();
        let mut config = RunConfig::default();
        apply_run_options(&mut config, preset_args(&["--safe", "--", "bash"])).unwrap();
        normalize_filesystem_config(&mut config).unwrap();
        let overlay = launch_overlay(&config, &workspace, &storage)
            .unwrap()
            .unwrap();
        assert_eq!(overlay.stage_dir, Some(storage.canonicalize().unwrap()));
        assert!(!overlay.auto_discard);
        assert!(
            config
                .overlayfs
                .unwrap()
                .access_policy
                .denied(Path::new(".ssh/key"))
        );
    }

    #[test]
    fn result_destination_checks_implicit_selected_storage() {
        const ROOT: &str = "PVISOR_RESULT_STORAGE_TEST_ROOT";
        let module = module_path!().split_once("::").unwrap().1;
        let name = format!("{module}::result_destination_checks_implicit_selected_storage");
        if let Some(root) = std::env::var_os(ROOT) {
            let root = PathBuf::from(root);
            let config = RunConfig::default();
            assert!(config.overlayfs.is_none());
            let (storage, overlay) =
                resolve_storage_layout(&config, &root.join("w"), "run-implicit", false).unwrap();
            assert!(overlay.is_none());
            assert_eq!(storage, root.join("runs/run-implicit"));
            assert!(
                validate_result_file_destination(&storage.join("run-bundle.json"), &storage)
                    .unwrap_err()
                    .to_string()
                    .contains("--result-file must be outside task storage")
            );
            validate_result_file_destination(
                &root.join("runs/run-implicit2/result.json"),
                &storage,
            )
            .unwrap();
            assert_eq!(std::fs::read_dir(&storage).unwrap().count(), 0);
            std::fs::write(root.join("checked"), b"implicit storage validated").unwrap();
            return;
        }
        // Isolate environment/cwd in one native child; do not mutate process-wide
        // test state or consult the real user's HOME/Run Home.
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("w")).unwrap();
        std::fs::create_dir(root.join("h")).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .current_dir(&root)
            .env(ROOT, &root)
            .env("HOME", root.join("h"))
            .env("XDG_CONFIG_HOME", root.join("h/config"))
            .env("XDG_CACHE_HOME", root.join("h/cache"))
            .env("XDG_STATE_HOME", root.join("h/state"))
            .env("PVISOR_RUN_HOME", "runs")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!(
                    "implicit storage child exceeded its watchdog: {}",
                    root.display()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            std::fs::read(root.join("checked")).unwrap(),
            b"implicit storage validated"
        );
    }

    #[test]
    fn result_destination_resolves_existing_ancestor_aliases_and_external_obstructions() {
        let root = tempfile::Builder::new()
            .prefix("result-alias-")
            .tempdir()
            .unwrap()
            .keep()
            .canonicalize()
            .unwrap();
        let storage = resolve_run_storage(&root.join("stage")).unwrap();
        std::fs::create_dir(root.join("external")).unwrap();
        std::os::unix::fs::symlink(&storage, root.join("inside-alias")).unwrap();
        std::os::unix::fs::symlink(root.join("external"), root.join("outside-alias")).unwrap();
        std::fs::write(storage.join("blocked"), b"inside sentinel").unwrap();
        std::fs::write(root.join("external/blocked"), b"outside sentinel").unwrap();
        for path in [
            root.join("inside-alias/export/result.json"),
            storage.join("blocked/result.json"),
            storage.join("../stage/completion.json"),
        ] {
            assert!(
                validate_result_file_destination(&path, &storage)
                    .unwrap_err()
                    .to_string()
                    .contains("--result-file must be outside task storage")
            );
        }
        for path in [
            root.join("outside-alias/export/result.json"),
            root.join("outside-alias/blocked/result.json"),
            storage.join("../stage2/run-bundle.json"),
        ] {
            validate_result_file_destination(&path, &storage).unwrap();
        }
        assert_eq!(
            std::fs::read(storage.join("blocked")).unwrap(),
            b"inside sentinel"
        );
        assert_eq!(
            std::fs::read(root.join("external/blocked")).unwrap(),
            b"outside sentinel"
        );
        assert!(!root.join("external/export").exists());
        assert!(!storage.join("export").exists());
        assert!(!root.join("stage2").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_access_rules_follow_cli_safe_config_priority() {
        let source = r#"
[[overlayfs.access]]
path = "configured-secret"
level = "deny"
[[overlayfs.access]]
path = "configured-warning"
level = "warn"
"#;
        let mut config: RunConfig = toml::from_str(source).unwrap();
        apply_run_options(&mut config, preset_args(&["--safe", "--", "codex"])).unwrap();
        normalize_filesystem_config(&mut config).unwrap();
        let policy = &config.overlayfs.as_ref().unwrap().access_policy;
        assert!(policy.deny().contains(&"**/.ssh".into()));
        assert!(policy.deny().contains(&"configured-secret".into()));

        let mut config: RunConfig = toml::from_str(source).unwrap();
        apply_run_options(
            &mut config,
            preset_args(&[
                "--safe",
                "--access",
                "custom/*.pem:warn",
                "--access",
                "private/**:deny",
                "--",
                "codex",
            ]),
        )
        .unwrap();
        normalize_filesystem_config(&mut config).unwrap();
        let policy = &config.overlayfs.as_ref().unwrap().access_policy;
        assert!(policy.deny().contains(&"private/**".into()));
        assert!(policy.denied(Path::new(".ssh/key")));
        assert!(policy.warn().contains(&"custom/*.pem".into()));
        let overlay = launch_overlay(
            &config,
            Path::new("."),
            &tempfile::tempdir().unwrap().path().join("stage"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(&overlay.access_policy, policy);

        let mut config: RunConfig = toml::from_str(source).unwrap();
        apply_run_options(
            &mut config,
            preset_args(&["--access", "../outside:deny", "--", "codex"]),
        )
        .unwrap();
        assert!(normalize_filesystem_config(&mut config).is_err());
    }

    #[test]
    fn vm_resolves_a_guest_overlay_separate_from_the_rootfs() {
        let temporary = tempfile::tempdir().unwrap();
        let rootfs = temporary.path().join("rootfs");
        let project = temporary.path().join("project");
        std::fs::create_dir(&rootfs).unwrap();
        std::fs::create_dir(&project).unwrap();
        let mut config = RunConfig::default();
        config.vm.rootfs = Some(rootfs.clone());
        config.overlayfs = Some(OverlayFsSettings {
            base: Some(project.clone()),
            target: Some("/work/project".into()),
            ..OverlayFsSettings::default()
        });
        config.run.executor = RunExecutorKind::Vm;
        let resolved_workspace = resolve_execution_workspace(&config, false).unwrap();
        resolve_layout(&mut config, &resolved_workspace, false).unwrap();
        let resolved_rootfs = config.vm.rootfs.unwrap();
        assert_eq!(resolved_rootfs, rootfs.canonicalize().unwrap());
        assert_eq!(resolved_workspace, project.canonicalize().unwrap());
    }

    #[test]
    fn overlay_uses_the_policy_workspace_even_if_its_alias_changes() {
        let temp = tempfile::tempdir().unwrap();
        let alias = temp.path().join("alias");
        let project = temp.path().join("project");
        let other = temp.path().join("other");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(&project, &alias).unwrap();
        let mut config = RunConfig {
            overlayfs: Some(OverlayFsSettings {
                base: Some(alias.clone()),
                stage: Some(temp.path().join("stage")),
                ..Default::default()
            }),
            ..Default::default()
        };
        let workspace = resolve_execution_workspace(&config, false).unwrap();
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(other, alias).unwrap();
        resolve_layout(&mut config, &workspace, false).unwrap();
        let (storage, hint) = resolve_storage_layout(&config, &workspace, "test", false).unwrap();
        let hint = hint.unwrap();
        assert_eq!(hint.lower_dirs, [project.canonicalize().unwrap()]);
        assert_eq!(hint.stage_dir, Some(storage));
    }

    #[test]
    fn whole_root_stage_uses_guest_base_not_policy_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let mut config = RunConfig::default();
        config.run.executor = RunExecutorKind::Vm;
        config.vm.rootfs = Some(root.clone());
        config.vm.rootfs_immutable = true;
        config.overlayfs = Some(OverlayFsSettings {
            base: Some(root.clone()),
            stage: Some(temp.path().join("stage")),
            ..Default::default()
        });
        let (_, overlay) = resolve_storage_layout(&config, temp.path(), "test", true).unwrap();
        let hint = overlay.unwrap();
        assert_eq!(hint.lower_dirs, [root]);
        assert!(hint.protect_target);
    }

    #[test]
    fn overlayfs_uses_workspace_base_and_orders_compose_layers_above_it() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace");
        let bottom = temporary.path().join("bottom");
        let top = temporary.path().join("top");
        let storage = temporary.path().join("run");
        for path in [&workspace, &bottom, &top, &storage] {
            std::fs::create_dir_all(path).unwrap();
        }
        let workspace = workspace.canonicalize().unwrap();
        let bottom = bottom.canonicalize().unwrap();
        let top = top.canonicalize().unwrap();
        for (compose, expected) in [
            (vec![bottom.clone()], vec![&bottom, &workspace]),
            (
                vec![bottom.clone(), top.clone()],
                vec![&top, &bottom, &workspace],
            ),
        ] {
            let config = RunConfig {
                overlayfs: Some(OverlayFsSettings {
                    compose,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let hint = launch_overlay(&config, &workspace, &storage)
                .unwrap()
                .unwrap();
            assert_eq!(hint.lower_dirs.iter().collect::<Vec<_>>(), expected);
            assert_eq!(hint.stage_dir, Some(storage.canonicalize().unwrap()));
        }
    }

    #[test]
    fn overlayfs_allows_hidden_stage_inside_base_or_compose() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace");
        let compose = temporary.path().join("compose");
        let storage = temporary.path().join("run");
        std::fs::create_dir_all(workspace.join("stage")).unwrap();
        std::fs::create_dir_all(compose.join("stage")).unwrap();
        std::fs::create_dir_all(&storage).unwrap();

        for (base, layers, stage) in [
            (workspace.clone(), Vec::new(), workspace.join("stage")),
            (
                workspace.clone(),
                vec![compose.clone()],
                compose.join("stage"),
            ),
        ] {
            let config = RunConfig {
                overlayfs: Some(OverlayFsSettings {
                    base: Some(base),
                    compose: layers,
                    stage: Some(stage),
                    ..OverlayFsSettings::default()
                }),
                ..RunConfig::default()
            };
            assert!(launch_overlay(&config, &workspace, &storage).is_ok());
        }

        let config = RunConfig {
            overlayfs: Some(OverlayFsSettings {
                base: Some(workspace.clone()),
                stage: Some(temporary.path().to_path_buf()),
                ..OverlayFsSettings::default()
            }),
            ..RunConfig::default()
        };
        assert!(launch_overlay(&config, &workspace, &storage).is_err());
    }
}
