//! Filesystem ownership for a fresh configured execution.
use super::paths::{canonical_candidate, paths_overlap, reject_guest_exposure};
use crate::{
    FilesystemAccessLevel, PVisorBuilder, SessionConfig, TaskExecutorKind, VmExecutor,
    cache::{DirectImage, PreparedImage},
    default_session_home,
    environment_snapshot::SnapshotBase,
};
use anyhow::Context;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Leases acquired before storage creation. Dropping an unbound launch releases
/// its attachments; binding transfers them to the selected VM and workspace.
#[must_use]
pub struct LaunchFilesystem {
    rootfs: Option<SnapshotBase>,
    workspace: Option<SnapshotBase>,
    image: Option<PreparedImage>,
    attachment: Option<DirectImage>,
}

impl LaunchFilesystem {
    /// Authenticate prepared selectors and resolve a missing VM root from OCI.
    /// Call after normalizing mounts and control paths. May populate the cache;
    /// on failure leases are released and the partially resolved config must be discarded.
    pub async fn prepare(config: &mut SessionConfig) -> anyhow::Result<Self> {
        validate_prepared_workspace_request(config)?;
        let rootfs = open_prepared_rootfs(config)?;
        let workspace = open_prepared_workspace(config)?;
        let mut resources = Self {
            rootfs,
            workspace,
            image: None,
            attachment: None,
        };
        if config.task.executor == TaskExecutorKind::Vm && config.vm.rootfs.is_none() {
            let image = config
                .vm
                .image
                .clone()
                .context("VM image must be explicitly configured")?;
            let store = config.vm.image_store.clone();
            crate::diagnostics::diagnostic(format_args!("pVisor image: resolving {image}"));
            let (prepared, mount) =
                tokio::task::spawn_blocking(move || crate::cache::prepare_vm_image(&image, store))
                    .await
                    .context("OCI image preparation task failed")??;
            crate::diagnostics::diagnostic(format_args!(
                "pVisor image: {} ({})",
                prepared.digest,
                prepared.rootfs.display()
            ));
            config.vm.rootfs = Some(prepared.rootfs.clone());
            config.vm.rootfs_immutable = true;
            if config.task.command.is_empty() {
                config.task.command = prepared.entrypoint.clone();
                config.task.command.extend(prepared.cmd.clone());
            }

            resources.image = Some(prepared);
            resources.attachment = mount;
        }
        Ok(resources)
    }

    /// Borrow OCI defaults for request projection before transferring ownership.
    pub fn image(&self) -> Option<&PreparedImage> {
        self.image.as_ref()
    }

    /// Consume the leases and select the matching native VM. The live canonical
    /// workspace remains the apply target. Binding failures release the resources;
    /// accepted executions retain them through teardown after the caller drops its handle.
    pub fn bind_vm(
        self,
        builder: PVisorBuilder,
        mut executor: VmExecutor,
        workspace: &Path,
    ) -> anyhow::Result<PVisorBuilder> {
        if let Some(base) = self.rootfs {
            executor = executor.with_rootfs_base(base)?;
        }
        if let Some(image) = self.attachment {
            executor.retain_image(image)?;
        }
        let executor = Arc::new(executor);
        if let Some(base) = self.workspace {
            builder.with_workspace_base(base, workspace.to_owned(), executor)
        } else {
            Ok(builder.executor(executor))
        }
    }
}

/// Check selector compatibility before opening catalogs or creating storage.
pub fn validate_prepared_workspace_request(config: &SessionConfig) -> anyhow::Result<()> {
    let Some(overlay) = config
        .overlayfs
        .as_ref()
        .filter(|overlay| overlay.prepared_workspace.is_some())
    else {
        return Ok(());
    };
    anyhow::ensure!(
        config.task.executor == TaskExecutorKind::Vm,
        "prepared workspace requires the native VM executor"
    );
    anyhow::ensure!(
        config.vm.prepared_rootfs.is_some(),
        "prepared workspace requires an explicit prepared rootfs selector"
    );
    anyhow::ensure!(
        config.vm.image.is_none(),
        "prepared workspace conflicts with vm.image"
    );
    anyhow::ensure!(
        overlay.compose.is_empty()
            && !overlay
                .mount
                .iter()
                .any(|mount| mount.access == FilesystemAccessLevel::Stage),
        "prepared workspace supports a single lower and cannot compose staged layers"
    );
    anyhow::ensure!(
        config.task.filesystem.is_empty() && overlay.mount.is_empty(),
        "prepared workspace does not support additional filesystem shares"
    );
    if let Some(target) = &overlay.target {
        let live = config
            .task
            .workspace
            .clone()
            .unwrap_or(std::env::current_dir()?);
        anyhow::ensure!(
            target == &canonical_candidate(&live)?,
            "prepared workspace does not support a custom guest workspace target"
        );
    }
    Ok(())
}

fn open_prepared_rootfs(config: &mut SessionConfig) -> anyhow::Result<Option<SnapshotBase>> {
    let Some(mut selected) = config.vm.prepared_rootfs.clone() else {
        return Ok(None);
    };
    anyhow::ensure!(
        config.task.executor == TaskExecutorKind::Vm,
        "prepared rootfs requires the VM executor"
    );
    anyhow::ensure!(
        config.vm.image.is_none(),
        "prepared rootfs conflicts with vm.image"
    );
    selected.store = selected
        .store
        .canonicalize()
        .context("resolve prepared rootfs store")?;
    reject_guest_exposure([selected.store.clone()])?;
    let store = crate::environment_snapshot::SnapshotStore::new(&selected.store)?;
    let base = store.open_prepared_rootfs(&selected.base)?;
    if let Some(root) = &config.vm.rootfs {
        anyhow::ensure!(
            root.canonicalize()? == base.root(),
            "prepared rootfs generation does not match vm.rootfs"
        );
    }
    reject_guest_exposure([selected.store.clone(), base.root()])?;
    let mut independent = prepared_guest_sources(config)?;
    independent.extend(
        config
            .overlayfs
            .as_ref()
            .and_then(|overlay| overlay.prepared_workspace.as_ref())
            .map(|selected| selected.store.clone()),
    );
    for path in independent {
        let path = canonical_candidate(&path)?;
        anyhow::ensure!(
            !paths_overlap(&selected.store, &path),
            "prepared rootfs store must be independent of workspace/stage/guest sources: {}",
            path.display()
        );
    }
    config.vm.rootfs = Some(base.root());
    config.vm.rootfs_immutable = true;
    config.vm.prepared_rootfs = Some(selected);
    Ok(Some(base))
}

fn prepared_guest_sources(config: &SessionConfig) -> anyhow::Result<Vec<PathBuf>> {
    let mut independent = vec![
        config
            .task
            .workspace
            .clone()
            .unwrap_or(std::env::current_dir()?),
        default_session_home(),
    ];
    if let Some(overlay) = &config.overlayfs {
        independent.extend(overlay.base.iter().cloned());
        independent.extend(overlay.stage.iter().cloned());
        independent.extend(overlay.merged_dir.iter().cloned());
        independent.extend(overlay.compose.iter().cloned());
        independent.extend(overlay.mount.iter().map(|mount| mount.source.clone()));
    }
    independent.extend(
        config
            .task
            .filesystem
            .iter()
            .map(|access| PathBuf::from(&access.path)),
    );
    independent.extend(config.vm.ram_backing.iter().cloned());
    independent.extend(config.vm.control_socket.iter().cloned());
    independent.extend(config.vm.snapshot_filesystem_pool.iter().cloned());
    independent.extend(config.record.destination.iter().cloned());
    Ok(independent)
}

fn open_prepared_workspace(config: &mut SessionConfig) -> anyhow::Result<Option<SnapshotBase>> {
    let Some(mut selected) = config
        .overlayfs
        .as_ref()
        .and_then(|overlay| overlay.prepared_workspace.clone())
    else {
        return Ok(None);
    };
    selected.store = selected
        .store
        .canonicalize()
        .context("resolve prepared workspace store")?;
    reject_guest_exposure([selected.store.clone()])?;
    let rootfs = config
        .vm
        .prepared_rootfs
        .as_ref()
        .context("prepared rootfs selector missing")?;
    let rootfs_store = rootfs.store.canonicalize()?;
    anyhow::ensure!(
        !paths_overlap(&selected.store, &rootfs_store),
        "prepared workspace and rootfs stores must be independent trees"
    );
    let store = crate::environment_snapshot::SnapshotStore::new(&selected.store)?;
    let base = store
        .open_prepared_workspace(&selected.base)
        .context("authenticate prepared workspace catalog")?;
    reject_guest_exposure([selected.store.clone(), base.root()])?;
    let mut independent = prepared_guest_sources(config)?;
    independent.extend(config.vm.rootfs.iter().cloned());
    independent.push(rootfs_store);
    for path in independent {
        let path = canonical_candidate(&path)?;
        anyhow::ensure!(
            !paths_overlap(&selected.store, &path),
            "prepared workspace store must be independent of workspace/stage/guest sources: {}",
            path.display()
        );
    }
    if let Some(base_path) = config
        .overlayfs
        .as_ref()
        .and_then(|overlay| overlay.base.as_ref())
    {
        let target = config
            .task
            .workspace
            .clone()
            .unwrap_or(std::env::current_dir()?);
        anyhow::ensure!(
            base_path.canonicalize()? == target.canonicalize()?,
            "prepared workspace cannot replace the live workspace/base apply target"
        );
    }
    // Preserve the live workspace/base for VM layout and apply. The runtime's
    // typed, leased fresh-stage entry selects this generation as read baseline.
    config
        .overlayfs
        .as_mut()
        .context("prepared workspace requires OverlayFS settings")?
        .prepared_workspace = Some(selected);
    Ok(Some(base))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OverlayFsSettings;
    fn prepared_workspace_config(root: &Path, workspace: &Path) -> SessionConfig {
        let mut config = SessionConfig::default();
        config.task.executor = TaskExecutorKind::Vm;
        config.task.workspace = Some(workspace.to_owned());
        config.vm.prepared_rootfs = Some(crate::PreparedBase {
            store: root.join("root-store"),
            base: crate::BaseReference { id: "a".repeat(64) },
        });
        config.overlayfs = Some(OverlayFsSettings {
            prepared_workspace: Some(crate::PreparedBase {
                store: root.join("workspace-store"),
                base: crate::BaseReference { id: "b".repeat(64) },
            }),
            ..Default::default()
        });
        config
    }

    #[test]
    fn workspace_catalog_open_preserves_target_and_rejects_store_alias_exposure() {
        use crate::environment_snapshot::SnapshotStore;
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let live = root.path().join("live");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&live).unwrap();
        let live = live.canonicalize().unwrap();
        std::fs::write(source.join("file"), b"fixed generation").unwrap();
        let root_store = SnapshotStore::new(&root.path().join("root-store")).unwrap();
        let root_base = root_store.prepare_rootfs(&source).unwrap();
        let workspace_store = SnapshotStore::new(&root.path().join("workspace-store")).unwrap();
        let workspace_base = workspace_store.prepare_workspace(&source).unwrap();
        let mut config = prepared_workspace_config(root.path(), &live);
        config.vm.prepared_rootfs.as_mut().unwrap().base = root_base.reference().clone();
        config.vm.rootfs = Some(root_base.root());
        let overlay = config.overlayfs.as_mut().unwrap();
        overlay.base = Some(live.clone());
        overlay.target = Some(live.clone());
        overlay.prepared_workspace.as_mut().unwrap().base = workspace_base.reference().clone();
        let held = open_prepared_workspace(&mut config).unwrap().unwrap();
        assert_eq!(held.root(), workspace_base.root());
        assert_eq!(config.task.workspace.as_ref(), Some(&live));
        assert_eq!(
            config.overlayfs.as_ref().unwrap().base.as_ref(),
            Some(&live)
        );
        let alias = root.path().join("workspace-alias");
        std::os::unix::fs::symlink(root.path().join("workspace-store"), &alias).unwrap();
        config.overlayfs.as_mut().unwrap().stage = Some(alias.join("forbidden-stage"));
        assert!(
            open_prepared_workspace(&mut config)
                .err()
                .unwrap()
                .to_string()
                .contains("independent of workspace/stage/guest sources")
        );
    }
}
