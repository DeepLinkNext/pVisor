//! Per-instruction file grants and context-scoped, serialized cache mounts.
use super::*;
use dockerfile::{RunMount, RunSource};

pub(super) fn validate(
    recipe: &dockerfile::Recipe,
    secrets: &BTreeMap<String, PathBuf>,
    ignore: &mut filesystem::Ignore,
) -> anyhow::Result<BTreeMap<String, (u64, u64)>> {
    let mut identities = BTreeMap::new();
    for (id, file) in secrets {
        ensure!(valid_name(id), "invalid build secret id");
        let meta = file
            .symlink_metadata()
            .with_context(|| format!("stat build secret {id}"))?;
        ensure!(
            meta.is_file(),
            "build secret {id} must be a regular nonsymlink file"
        );
        ignore.secrets.insert((meta.dev(), meta.ino()));
        identities.insert(id.clone(), (meta.dev(), meta.ino()));
    }
    for stage in recipe.stages.iter().filter(|s| s.needed) {
        for step in stage.steps.iter().filter(|s| s.name == "RUN") {
            for mount in dockerfile::run_arguments(&step.value)?.1 {
                if let RunSource::Secret { id, required: true } = mount.source {
                    ensure!(
                        secrets.contains_key(id),
                        "Dockerfile line {}: required build secret {id} is missing",
                        step.line
                    );
                }
            }
        }
    }
    Ok(identities)
}

pub(super) fn pin(
    work: &Path,
    secrets: &BTreeMap<String, PathBuf>,
    identities: &BTreeMap<String, (u64, u64)>,
) -> anyhow::Result<BTreeMap<String, file_bind::Share>> {
    let mut pins = BTreeMap::new();
    for (id, path) in secrets {
        let share =
            file_bind::Share::new(work, path).with_context(|| format!("pin build secret {id}"))?;
        let meta = File::open(share.path().join("file"))?.metadata()?;
        ensure!(
            identities[id] == (meta.dev(), meta.ino()),
            "build secret {id} changed during admission"
        );
        pins.insert(id.clone(), share);
    }
    Ok(pins)
}

// The guest creates an empty file before binding a secret. Only remove that
// placeholder, never a file already present in the image or a changed path.
pub(super) fn placeholders(core: &OverlayCore, mounts: &[Mount]) -> anyhow::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for mount in mounts.iter().filter(|mount| mount.read_only) {
        let target = mount.target.strip_prefix("/")?;
        let path = filesystem::resolve(core, target, false)?;
        if core.resolve_checked(&path)?.is_none() {
            paths.push(path);
        }
    }
    Ok(paths)
}

pub(super) fn cleanup(core: &OverlayCore, paths: &[PathBuf]) -> anyhow::Result<()> {
    for path in paths {
        if filesystem::resolve(core, path, false)? == *path
            && let Some(entry) = core.resolve_checked(path)?
        {
            let meta = fs::symlink_metadata(entry.path)?;
            if meta.is_file() && meta.len() == 0 {
                core.remove(path, false)?;
            }
        }
    }
    Ok(())
}

pub(super) fn resolve(
    builder: &Builder<'_>,
    targets: Vec<RunMount<'_>>,
) -> anyhow::Result<(Vec<Mount>, Vec<File>)> {
    let mut persistent = BTreeMap::new();
    if builder.grants.is_empty() {
        let ids: BTreeSet<_> = targets
            .iter()
            .filter_map(|mount| match mount.source {
                RunSource::Cache { persistent_id } => persistent_id,
                _ => None,
            })
            .collect();
        for id in ids {
            let key = digest(&serde_json::to_vec(&(&builder.context, id))?);
            persistent.insert(id, builder.cache.mount(&key[7..])?);
        }
    }
    let mut mounts = Vec::new();
    for RunMount { target, source } in targets {
        let (source, read_only) = match source {
            RunSource::Secret { id, .. } => {
                let Some(pin) = builder.grants.get(id) else {
                    continue;
                };
                (pin.path().join("file"), true)
            }
            RunSource::Cache { persistent_id } => {
                let path = if let Some((_, path)) = persistent_id.and_then(|id| persistent.get(id))
                {
                    path.clone()
                } else {
                    let key = digest(&serde_json::to_vec(&(
                        persistent_id,
                        persistent_id.is_none().then_some(&target),
                    ))?);
                    let path = builder.private.root.join(format!("cache-{}", &key[7..]));
                    private_directory(&path)?;
                    path
                };
                (path, false)
            }
        };
        mounts.push(Mount {
            source,
            target,
            read_only,
            staged: false,
            volume: None,
        });
    }
    Ok((
        mounts,
        persistent.into_values().map(|(lock, _)| lock).collect(),
    ))
}
