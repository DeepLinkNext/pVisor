//! Resolve container stages without reinterpreting failed Session lookups as containers.
use anyhow::{Context, ensure};
use pvisor::docker::{Container, Store};
use std::path::{Path, PathBuf};

/// Split only the target argument. Never reinterpret an existing path as
/// permission to launch a different workspace.
pub(crate) fn split_version(selector: &Path) -> anyhow::Result<Option<(PathBuf, String)>> {
    let Some((source, suffix)) = selector.to_str().and_then(|s| s.rsplit_once('@')) else {
        return Ok(None);
    };
    if source.is_empty() || suffix.contains('/') {
        return Ok(None);
    }
    let valid = |value: &str| {
        let number = value.strip_prefix('v').unwrap_or(value);
        matches!(value, "initial" | "latest")
            || pvisor::session_service::WorkspaceStorage::valid_name(value)
            || (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
    };
    if !valid(suffix)
        && !suffix
            .split_once("..")
            .is_some_and(|(a, b)| valid(a) && valid(b))
    {
        return Ok(None);
    }
    ensure!(
        !present(selector)?,
        "ambiguous version selector {selector:?}: a local path exists; use the full container ID or an explicit --at option"
    );
    Ok(Some((source.into(), suffix.into())))
}

pub(crate) fn take_version(
    selector: &mut Option<PathBuf>,
    at: &mut Option<String>,
) -> anyhow::Result<()> {
    if let Some(path) = selector
        && let Some((source, version)) = split_version(path)?
    {
        ensure!(at.is_none(), "use either SOURCE@VERSION or --at, not both");
        *path = source;
        *at = Some(version);
    }
    Ok(())
}

/// Prefer the catalog name only when it cannot select a workspace or task.
pub(crate) fn container_argument<'a>(name: &'a str, id: &'a str) -> &'a str {
    if name != "last"
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        && !present(Path::new(name)).unwrap_or(true)
        && matches!(
            pvisor::lookup_session_id(Path::new(name), &pvisor::default_session_home()),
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
    Status,
    Unsupported(&'static str),
}

pub(crate) struct Source {
    pub record: pvisor::ExecutionRecord,
    pub apply_selector: Option<PathBuf>,
    pub container: Option<ContainerHint>,
}

impl Source {
    fn selector(selector: Option<PathBuf>, storage: &Path, status: bool) -> anyhow::Result<Self> {
        Ok(Self {
            record: if status {
                pvisor::session_service::SessionService::resolve_status_target(
                    selector.as_deref(),
                    storage,
                )?
            } else {
                pvisor::resolve_session(selector.as_deref(), storage)?
            },
            apply_selector: selector,
            container: None,
        })
    }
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
    let status = matches!(hint, MountHint::Status);
    let Some(selector) = selector else {
        ensure!(mount.is_none(), "--mount requires a container name/id");
        return Source::selector(None, storage, status);
    };
    if mount.is_none()
        && let Some(source) = find_session_source(
            selector,
            storage,
            if status {
                Lookup::Status
            } else {
                Lookup::Stage
            },
        )?
    {
        return Ok(source);
    }
    let name = selector
        .to_str()
        .context("container selector must be UTF-8")?;
    let stage = Store::discover()?.staged_mount_stage(name, mount).map_err(|error| {
        let Some(info) = error.downcast_ref::<pvisor::docker::MountSelectionError>() else {
            if matches!(hint, MountHint::Review(args) if args.versions || args.at.is_some() || args.from.is_some()) {
                return error.context("history unavailable: versions require a stopped run with confirmed completion. After an interruption preserve the workspace; a publication alone is not a completed run");
            }
            return error;
        };
        let Some(option) = info.targets.iter().find_map(|path| mount_option(path)) else {
            return error;
        };
        let suggestion = match hint {
            MountHint::Review(args) if args.versions => {
                format!("Example: pvisor history {} {option}", info.id)
            }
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
            MountHint::Status | MountHint::Unsupported(_) => {
                let command = match hint {
                    MountHint::Unsupported(command) => command,
                    _ => "status",
                };
                format!(
                "{command} does not support --mount. To inspect changes only: pvisor review {} {option} --diff", info.id
                )
            }
        };
        anyhow::anyhow!("{error}; {suggestion}")
    })?;
    let mut argument = crate::terminal::shell::quote_path(selector);
    if let Some(target) = mount {
        argument.push_str(" --mount ");
        argument.push_str(&crate::terminal::shell::quote_path(target));
    }
    Ok(Source {
        record: pvisor::ExecutionRecord::read(&stage)?,
        apply_selector: None,
        container: (!argument.chars().any(char::is_control)).then_some(ContainerHint {
            argument,
            mounted: mount.is_some(),
        }),
    })
}

/// Only a confirmed miss permits container selection. Preserve path components
/// for apply's separate checks on internal stage paths and symlink aliases.
pub(crate) fn session_source(selector: &Path, storage: &Path) -> anyhow::Result<Option<Source>> {
    find_session_source(selector, storage, Lookup::Stage)
}

/// Never let live image routing take precedence over a path or Session.
pub(crate) fn image(
    selector: &Path,
    storage: &Path,
) -> anyhow::Result<Option<Box<pvisor::docker::Instance>>> {
    if selector.file_name() != Some(selector.as_os_str())
        || selector == Path::new("last")
        || present(selector)?
        || pvisor::lookup_session_id(selector, storage)?.is_some()
    {
        return Ok(None);
    }
    let Some(name) = selector.to_str() else {
        return Ok(None);
    };
    match Store::find_existing_container(name)? {
        Some(Container::Image(instance)) => Ok(Some(instance)),
        _ => Ok(None),
    }
}

/// For exec and kill, only explicit paths may select a local workspace.
pub(crate) fn control_target(
    selector: &str,
    storage: &Path,
) -> anyhow::Result<Option<pvisor::ExecutionRecord>> {
    // A Docker name must not scan the task history or resolve to a task label.
    let task_id = selector
        .strip_prefix("run-")
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok());
    if !selector.contains('/') && selector != "last" && !task_id {
        return Ok(None);
    }
    Ok(
        find_session_source(Path::new(selector), storage, Lookup::Control)?
            .map(|source| source.record),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lookup {
    Stage,
    Status,
    Control,
}

fn find_session_source(
    selector: &Path,
    storage: &Path,
    lookup: Lookup,
) -> anyhow::Result<Option<Source>> {
    let status = lookup == Lookup::Status;
    let control = lookup == Lookup::Control;
    if selector == Path::new("last") {
        if let Some(container) = Store::find_existing_container("last")? {
            anyhow::bail!(
                "ambiguous stage selector last: use an explicit stage path for the workspace task or the full container ID {}",
                container.id()
            );
        }
        return Source::selector(Some(selector.to_owned()), storage, status).map(Some);
    }
    if selector.file_name() != Some(selector.as_os_str()) {
        return Source::selector(Some(selector.to_owned()), storage, status).map(Some);
    }
    if !control && present(selector)? {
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
        return Source::selector(Some(Path::new(".").join(selector)), storage, status).map(Some);
    }
    let lookup = if status {
        pvisor::session_service::SessionService::lookup_status_target
    } else {
        pvisor::lookup_session_id
    };
    let Some(record) = lookup(selector, storage)? else {
        return Ok(None);
    };
    let stage = record.stage_dir();
    if let Some(container) = Store::find_existing_container(&record.session_id)
        .with_context(|| format!("cannot rule out a container match; use {}", stage.display()))?
    {
        let same_task = matches!(&container, Container::Staged(binding)
            if container.id() == record.session_id && binding.record()?.stage_dir() == stage);
        // An exact registered ID keeps container signal semantics. A stage
        // path or last explicitly requests cooperative task cancellation.
        if same_task && control {
            return Ok(None);
        }
        if !same_task {
            let hint = if container.id() == record.session_id {
                "a unique container ID prefix"
            } else {
                "the full container ID"
            };
            anyhow::bail!(
                "ambiguous stage selector {}: use {} for the native task or {hint} for container {}",
                record.session_id,
                stage.display(),
                container.id()
            );
        }
    }
    Ok(Some(Source {
        record,
        apply_selector: None,
        container: None,
    }))
}

fn present(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod version_tests {
    use super::*;

    #[test]
    fn only_the_last_suffix_selects_a_version() {
        let temp = tempfile::tempdir().unwrap();
        for suffix in [
            "1",
            "v2",
            "latest",
            "initial",
            "2..3",
            "tag",
            "stable..latest",
        ] {
            let source = temp.path().join("work@tree");
            let target = temp.path().join(format!("work@tree@{suffix}"));
            assert_eq!(
                split_version(&target).unwrap(),
                Some((source, suffix.to_string()))
            );
            std::fs::create_dir(&target).unwrap();
            assert!(split_version(&target).is_err());
        }
        for path in ["@root", "@host", "name@bad.tag", "a@1/b", "plain"] {
            assert!(split_version(Path::new(path)).unwrap().is_none());
        }
    }
}
