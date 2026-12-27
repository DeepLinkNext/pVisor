//! Resolve container stages without reinterpreting failed Session lookups as containers.
use anyhow::{Context, ensure};
use pvisor::docker::{Container, Store};
use std::path::{Path, PathBuf};

pub(crate) fn resolve(
    selector: Option<&Path>,
    storage: &Path,
    mount: Option<&Path>,
) -> anyhow::Result<Option<PathBuf>> {
    let Some(selector) = selector else {
        ensure!(mount.is_none(), "--mount requires a container name/id");
        return Ok(None);
    };
    if mount.is_none()
        && let Some(source) = session_source(selector, storage)?
    {
        return Ok(Some(source));
    }
    let name = selector
        .to_str()
        .context("container selector must be UTF-8")?;
    let stage = Store::discover()?.staged_mount_stage(name, mount)?;
    Ok(Some(stage))
}

/// Only a confirmed miss permits container selection. Preserve path components
/// for apply's separate checks on internal stage paths and symlink aliases.
pub(crate) fn session_source(selector: &Path, storage: &Path) -> anyhow::Result<Option<PathBuf>> {
    if selector == Path::new("last") {
        if let Some(container) = Store::find_existing_container("last")? {
            anyhow::bail!(
                "ambiguous stage selector last: use an explicit stage path for the workspace task or the full container ID {}",
                container.id()
            );
        }
        return Ok(Some(selector.to_owned()));
    }
    if selector.file_name() != Some(selector.as_os_str()) {
        return Ok(Some(selector.to_owned()));
    }
    if present(selector)? {
        if let Some(name) = selector.to_str()
            && let Some(container) = Store::find_existing_container(name)
                .with_context(|| {
                    format!(
                        "cannot rule out a container match; use ./{name} for the local path or a full container ID"
                    )
                })?
        {
            anyhow::bail!(
                "ambiguous stage selector {name}: use ./{name} for the local path or the full container ID {} (change directories if the ID also matches a local path)",
                container.id()
            );
        }
        return Ok(Some(Path::new(".").join(selector)));
    }
    let Some(record) = pvisor::lookup_run_id(selector, storage)? else {
        return Ok(None);
    };
    let stage = record.stage_dir();
    if let Some(container) = Store::find_existing_container(&record.run_id)
        .with_context(|| format!("cannot rule out a container match; use {}", stage.display()))?
    {
        let same_task = matches!(&container, Container::Staged(binding)
            if container.id() == record.run_id && binding.record()?.stage_dir() == stage);
        if !same_task {
            let hint = if container.id() == record.run_id {
                "a unique container ID prefix"
            } else {
                "the full container ID"
            };
            anyhow::bail!(
                "ambiguous stage selector {}: use {} for the native task or {hint} for container {}",
                record.run_id,
                stage.display(),
                container.id()
            );
        }
    }
    Ok(Some(stage))
}

fn present(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}
