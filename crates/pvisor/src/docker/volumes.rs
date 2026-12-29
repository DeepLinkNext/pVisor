//! Public managed-volume discovery and removal; no access through private DTOs.
use super::*;

/// An owned local managed volume. Its name, not its backing path, is the public
/// selector. Both anonymous and named volumes are discoverable.
#[derive(Clone, Debug, Serialize)]
pub struct Volume {
    /// Safe volume name, without the internal anonymous binding prefix.
    pub name: String,
    /// Local driver; nonlocal driver options are unsupported.
    pub driver: String,
}

#[derive(Clone, Debug)]
pub(super) enum MountSource {
    Bind(PathBuf),
    Named(String),
}

pub(super) fn split_mount(text: &str) -> anyhow::Result<(Option<MountSource>, &Path, &str)> {
    let (source, target, mode) = match text.rsplit_once(':') {
        Some((pair, mode @ ("ro" | "rw" | "stage"))) => {
            let (source, target) = pair
                .rsplit_once(':')
                .context("mount mode requires SOURCE:TARGET")?;
            (Some(source), target, mode)
        }
        Some((source, target)) => (Some(source), target, "rw"),
        None => (None, text, "rw"),
    };
    let target = Path::new(target);
    validate_target(target)?;
    let source = source.map(|name| {
        if name.starts_with(['.', '/']) {
            MountSource::Bind(name.into())
        } else {
            MountSource::Named(name.into())
        }
    });
    Ok((source, target, mode))
}

impl Store {
    /// Resolve one run mount. Bind sources must exist. Named and anonymous
    /// volumes may be created after syntax validation and survive later failures.
    /// Only explicit binds support staged writes.
    pub fn resolve_mount(&self, text: &str) -> anyhow::Result<Mount> {
        let (source, target, mode) = split_mount(text)?;
        let staged = mode == "stage";
        ensure!(
            !staged || matches!(source, Some(MountSource::Bind(_))),
            "stage requires an explicit bind source, not a named or anonymous volume"
        );
        let (source, volume) = match source {
            Some(MountSource::Bind(path)) => (
                path.canonicalize()
                    .context("bind source must be an existing directory or ordinary file")?,
                None,
            ),
            Some(MountSource::Named(name)) => (self.volume(&name)?, Some(name)),
            None => {
                let name = uuid();
                (self.volume(&name)?, Some(format!("anonymous:{name}")))
            }
        };
        Ok(Mount {
            source,
            target: target.into(),
            read_only: mode == "ro",
            staged,
            volume,
        })
    }

    /// Create a named local volume or return an existing owned directory.
    /// Omission generates a unique name. This does not initialize image content;
    /// first writable container use does. Symlinks/foreign owners are refused.
    pub fn create_volume(&self, name: Option<&str>) -> anyhow::Result<Volume> {
        let _guard = self.lock()?;
        let name = name.map(str::to_owned).unwrap_or_else(uuid);
        self.volume(&name)?;
        Ok(Volume {
            name,
            driver: "local".into(),
        })
    }

    /// List valid owned volumes without creating them. Corrupt/foreign entries
    /// fail rather than being hidden or adopted.
    pub fn volumes(&self) -> anyhow::Result<Vec<Volume>> {
        let _guard = self.lock()?;
        let mut volumes = vec![];
        for entry in fs::read_dir(self.root.join("volumes"))? {
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid volume name"))?;
            if compose::volumes::is_staged_name(&name) {
                continue;
            }
            volumes.push(self.volume_record(&name)?);
        }
        volumes.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(volumes)
    }

    fn volume_record(&self, name: &str) -> anyhow::Result<Volume> {
        ensure!(valid_name(name), "invalid volume name");
        let metadata = fs::symlink_metadata(self.root.join("volumes").join(name))
            .with_context(|| format!("No such volume: {name}"))?;
        ensure!(
            metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() },
            "volume must be an owned directory: {name}"
        );
        Ok(Volume {
            name: name.into(),
            driver: "local".into(),
        })
    }

    /// Inspect an existing local volume. Never creates it or exposes private
    /// backing/control files. Existence is not permission for Compose adoption.
    pub fn inspect_volume(&self, name: &str) -> anyhow::Result<Volume> {
        let _guard = self.lock()?;
        self.volume_record(name)
    }

    /// Remove an unused volume under the catalog lock, including its data.
    /// References from stopped containers also block deletion. Compose ownership
    /// is cleared only after deletion. Retry an interrupted removal by name
    /// even if the owned path is now absent; substitutes are never removed.
    /// No force bypass is provided.
    pub fn remove_volume(&self, name: &str) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        ensure!(valid_name(name), "invalid volume name");
        compose::volumes::remove(self, name)
    }
}
