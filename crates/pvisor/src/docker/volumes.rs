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
    Anonymous,
}

pub(super) fn split_mount(text: &str) -> anyhow::Result<(MountSource, &Path, &str)> {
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
    let source = source.map_or(MountSource::Anonymous, |name| {
        if name.starts_with(['.', '/']) {
            MountSource::Bind(name.into())
        } else {
            MountSource::Named(name.into())
        }
    });
    Ok((source, target, mode))
}

impl Mount {
    pub(super) fn anonymous(target: PathBuf) -> Self {
        Self {
            source: PathBuf::new(),
            target,
            read_only: false,
            staged: false,
            volume: Some("anonymous:".into()),
        }
    }
}

// Held inside the catalog lock. Only unpublished, empty directories created
// by this admission may be rolled back.
#[derive(Default)]
pub(super) struct NewVolumes(Vec<PathBuf>);

impl NewVolumes {
    pub(super) fn allocate(&mut self, store: &Store, mount: &mut Mount) -> anyhow::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        if mount.volume.as_deref() != Some("anonymous:") {
            return Ok(());
        }
        ensure!(
            mount.source.as_os_str().is_empty() && !mount.read_only && !mount.staged,
            "invalid anonymous volume request"
        );
        let name = uuid();
        let path = store.root.join("volumes").join(&name);
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        self.0.push(path.clone());
        mount.source = path;
        mount.volume = Some(format!("anonymous:{name}"));
        Ok(())
    }

    pub(super) fn commit(mut self) {
        self.0.clear();
    }
}

impl Drop for NewVolumes {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_dir(path);
        }
    }
}

impl Store {
    /// Resolve one run mount. Bind sources must exist. Named volumes may be
    /// created immediately. Anonymous storage is allocated during admission.
    /// Only explicit binds support staged writes.
    pub fn resolve_mount(&self, text: &str) -> anyhow::Result<Mount> {
        let (source, target, mode) = split_mount(text)?;
        let staged = mode == "stage";
        ensure!(
            !staged || matches!(source, MountSource::Bind(_)),
            "stage requires an explicit bind source, not a named or anonymous volume"
        );
        let (source, volume) = match source {
            MountSource::Bind(path) => (
                path.canonicalize().with_context(|| {
                    format!("bind source must be an existing directory or ordinary file: {path:?}")
                })?,
                None,
            ),
            MountSource::Named(name) => (self.volume(&name)?, Some(name)),
            MountSource::Anonymous => return Ok(Mount::anonymous(target.into())),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::rollback(false)]
    #[case::published(true)]
    fn anonymous_admission_owns_only_new_volumes(#[case] publish: bool) {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path().join("store")).unwrap();
        let named = store.resolve_mount("existing:/data").unwrap();
        let data = named.source.join("data");
        fs::write(&data, b"keep").unwrap();
        let mut mounts = [
            named,
            store.resolve_mount("/a").unwrap(),
            store.resolve_mount("/b").unwrap(),
        ];
        assert_eq!(store.volumes().unwrap().len(), 1);
        {
            let _lock = store.lock().unwrap();
            let mut new = NewVolumes::default();
            for mount in &mut mounts {
                new.allocate(&store, mount).unwrap();
            }
            assert_ne!(mounts[1].source, mounts[2].source);
            assert!(mounts.iter().all(|mount| mount.source.is_dir()));
            if publish {
                new.commit();
            }
        }
        assert_eq!(store.volumes().unwrap().len(), if publish { 3 } else { 1 });
        assert_eq!(fs::read(data).unwrap(), b"keep");
    }
}
