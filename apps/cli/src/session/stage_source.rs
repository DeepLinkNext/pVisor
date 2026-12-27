//! Resolve container stages without reinterpreting failed Session lookups as containers.
use anyhow::{Context, ensure};
use pvisor::docker::{Container, Store};
use std::path::{Path, PathBuf};

/// Prefer the catalog name only when it cannot select a workspace or task.
pub(crate) fn container_argument<'a>(name: &'a str, id: &'a str) -> &'a str {
    if name != "last"
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        && !present(Path::new(name)).unwrap_or(true)
        && matches!(
            pvisor::lookup_run_id(Path::new(name), Path::new(super::DEFAULT_STORAGE)),
            Ok(None)
        )
    {
        name
    } else {
        id
    }
}

pub(crate) enum MountHint<'a> {
    Review(&'a super::review::ReviewArgs),
    Select,
    Unsupported(&'static str),
}

pub(crate) struct Source {
    pub path: Option<PathBuf>,
    pub container: Option<ContainerHint>,
}

/// Presentation only; never reopen an admitted stage with these arguments.
#[derive(Clone, Debug)]
pub(crate) struct ContainerHint {
    pub argument: String,
    pub mounted: bool,
}

pub(crate) fn mount_option(target: &Path) -> Option<String> {
    let path = target.to_str()?;
    (!path.chars().any(char::is_control))
        .then(|| format!("--mount '{}'", path.replace('\'', "'\\''")))
}

pub(crate) fn resolve(
    selector: Option<&Path>,
    storage: &Path,
    mount: Option<&Path>,
    hint: MountHint<'_>,
) -> anyhow::Result<Source> {
    let Some(selector) = selector else {
        ensure!(mount.is_none(), "--mount requires a container name/id");
        return Ok(Source {
            path: None,
            container: None,
        });
    };
    if mount.is_none()
        && let Some(source) = session_source(selector, storage)?
    {
        return Ok(Source {
            path: Some(source),
            container: None,
        });
    }
    let name = selector
        .to_str()
        .context("container selector must be UTF-8")?;
    let stage = Store::discover()?.staged_mount_stage(name, mount).map_err(|error| {
        let Some(info) = error.downcast_ref::<pvisor::docker::MountSelectionError>() else {
            return error;
        };
        let Some(option) = info.targets.iter().find_map(|path| mount_option(path)) else {
            return error;
        };
        let suggestion = match hint {
            MountHint::Review(args) => {
                let mut example = format!("Example: pvisor review {} {option}", info.id);
                for (enabled, flag) in [
                    (args.files, " --files"), (args.details, " --details"),
                    (args.history, " --history"), (args.json, " --json"),
                    (args.diff || !(args.files || args.details || args.history || args.json), " --diff"),
                ] {
                    if enabled { example.push_str(flag); }
                }
                example
            }
            MountHint::Select => format!(
                "choose the intended guest target and add or replace --mount in the original command (example: {option}); keep the same selection and approval flags"
            ),
            MountHint::Unsupported(command) => format!(
                "{command} does not support --mount. To inspect changes only: pvisor review {} {option} --diff", info.id
            ),
        };
        anyhow::anyhow!("{error}; {suggestion}")
    })?;
    let mut argument = crate::terminal::shell::quote_path(selector);
    if let Some(target) = mount {
        argument.push_str(" --mount ");
        argument.push_str(&crate::terminal::shell::quote_path(target));
    }
    Ok(Source {
        path: Some(stage),
        container: (!argument.chars().any(char::is_control)).then_some(ContainerHint {
            argument,
            mounted: mount.is_some(),
        }),
    })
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
