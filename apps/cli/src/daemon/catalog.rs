//! Prepared templates and S3/static publication.
use anyhow::Result;
use anyhow::{Context, ensure};
use fs2::FileExt;
use pvisor::docker::{Image, ImageRegistry, Store};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// A change to the ordered prepared-template registry configuration.
pub(crate) enum RegistryUpdate {
    /// Append the supplied source at lowest priority. Its location must be unique.
    Add(pvisor::docker::ImageRegistry),
    /// Remove the named source from future resolution. Existing bindings stay pinned.
    Remove(String),
    /// Move an existing source to a position in the current order.
    Move {
        /// Existing source name.
        name: String,
        /// One-based priority in `1..=registry count`.
        position: usize,
    },
}

/// Operator-provisioned E2B template settings, retained with each native identity.
/// These are not client-selected resources or a template build service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct E2bTemplate {
    /// Aggregate supervisor/VM CPU quota in millicores, from 10 through 8000.
    pub cpu_millis: u64,
    /// Hard supervisor/VM memory limit in bytes, including host overhead.
    pub memory_bytes: u64,
    /// Exact version of the real envd binary initialized by the trusted bootstrap.
    /// A three-component numeric version of at least 0.1.0 is required.
    pub envd_version: String,
}

/// Local manifest schema. `image` is a key, NOT a registry reference or path.
/// Entrypoint is a long-lived guest bootstrap, followed by requested workload
/// argv (or cmd when the request is empty). No executable runs on the host.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreparedImage {
    /// Private Docker image-store directory owning the pinned V2 pool.
    pub rootfs: PathBuf,
    /// Trusted long-lived guest bootstrap argv; must not execute on the host.
    pub entrypoint: Vec<String>,
    /// Default workload argv appended when the launch request supplies none.
    #[serde(default)]
    pub cmd: Vec<String>,
    /// Template guest environment, overridden by launch env without host inheritance.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional absolute firmware directory, retained for the lifetime of native state.
    #[serde(default)]
    pub library_dir: Option<PathBuf>,
    /// E2B-only image profile. Its bootstrap must initialize real envd with
    /// `PVISOR_ENVD_ACCESS_TOKEN` and publish it over guest vsock port 49983.
    /// Omission retains the OpenSandbox execd/egress bootstrap contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2b: Option<E2bTemplate>,
    /// Pinned shared-pool image. Its projection owner lives until VM teardown;
    /// mutable registry tags are never resolved during sandbox creation.
    pub pooled_image: pvisor::docker::Image,
    /// Managed execd/vsock bootstrap with pVisor's explicit unsupported-policy
    /// adapter, rather than a guest upstream egress process. Requires pooled_image.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_opensandbox: bool,
    /// Managed real E2B envd, initialized privately by the supervisor.
    /// Requires a pooled image and an E2B resource/version profile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_e2b: bool,
    /// Use the shared pvisor-guest process/file engine and host protocol adapters.
    /// No execd/envd is launched. Requires a pooled image; old manifests omit it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_guest: bool,
}

pub(crate) const ENVD_TOKEN_ENV: &str = "PVISOR_ENVD_ACCESS_TOKEN";
const MIB: u64 = 1024 * 1024;
impl E2bTemplate {
    pub(crate) fn validate(&self) -> Result<()> {
        let version: Vec<_> = self.envd_version.split('.').collect();
        ensure!(
            version.len() == 3
                && version.iter().all(|part| !part.is_empty()
                    && part.bytes().all(|byte| byte.is_ascii_digit())
                    && part.parse::<u32>().is_ok())
                && version
                    .iter()
                    .any(|part| part.parse::<u32>().unwrap_or(0) > 0),
            "invalid envd version"
        );
        ensure!(
            version[0].parse::<u32>()? > 0 || version[1].parse::<u32>()? > 0,
            "envd version must be at least 0.1.0"
        );
        validate_resources(self.cpu_millis, self.memory_bytes)
    }
}

pub(crate) fn validate_argv_env(argv: &[String], env: &BTreeMap<String, String>) -> Result<()> {
    ensure!(
        argv.first().is_none_or(|s| !s.is_empty()),
        "empty guest executable"
    );
    let mut size = 0usize;
    for arg in argv {
        ensure!(!arg.contains('\0'), "guest argv contains NUL");
        size = size
            .checked_add(arg.len() + 1)
            .context("argv size overflow")?;
    }
    for (key, value) in env {
        ensure!(
            !key.is_empty()
                && key.bytes().enumerate().all(|(i, b)| b == b'_'
                    || b.is_ascii_alphabetic()
                    || (i > 0 && b.is_ascii_digit())),
            "invalid guest environment key"
        );
        ensure!(
            (!key.starts_with("PVISOR_")
                || matches!(key.as_str(), "PVISOR_EXECD_ACCESS_TOKEN" | ENVD_TOKEN_ENV))
                && !key.starts_with("AGENTCTL_"),
            "reserved native control environment key"
        );
        ensure!(!value.contains('\0'), "guest environment contains NUL");
        size = size
            .checked_add(key.len() + value.len() + 2)
            .context("environment size overflow")?;
    }
    ensure!(size <= 64 * 1024, "guest argv/environment exceeds 64 KiB");
    Ok(())
}

pub(crate) fn validate_image_profile(image: &PreparedImage) -> Result<()> {
    ensure!(
        !image.native_guest || (!image.native_opensandbox && !image.native_e2b),
        "native guest requires an exclusive pooled engine profile"
    );
    ensure!(
        !image.native_e2b || (image.e2b.is_some() && !image.native_opensandbox),
        "managed E2B requires a pooled E2B-only image"
    );
    ensure!(
        !image.native_opensandbox || image.e2b.is_none(),
        "managed OpenSandbox requires a pooled non-E2B image"
    );
    ensure!(
        (image.native_guest && image.entrypoint.is_empty())
            || (!image.entrypoint.is_empty() && image.entrypoint[0].starts_with('/')),
        "prepared guest bootstrap must be absolute"
    );
    if let Some(template) = &image.e2b {
        template.validate()?;
    }
    validate_argv_env(&image.entrypoint, &image.env)?;
    validate_argv_env(&image.cmd, &BTreeMap::new())?;
    Ok(())
}

pub(crate) fn cpu_quota(millis: u64) -> Result<u64> {
    ensure!(millis > 0, "CPU quota must be positive");
    millis.checked_mul(100).context("CPU quota overflow")
}

pub(crate) fn validate_resources(cpu_millis: u64, memory_bytes: u64) -> Result<()> {
    cpu_quota(cpu_millis)?;
    ensure!(
        cpu_millis >= 10,
        "native CPU quota must be at least 10 millicores (kernel minimum)"
    );
    ensure!(
        cpu_millis <= 8000,
        "native profile supports at most eight CPU quotas"
    );
    ensure!(
        memory_bytes >= 6 * MIB
            && memory_bytes / MIB <= u64::from(u32::MAX)
            && memory_bytes <= i64::MAX as u64,
        "native memory limit is not representable"
    );
    Ok(())
}

const REGISTRY_CONFIG: &str = ".distribution/config/registries.json";

/// A directory of prepared sandbox templates and its registry configuration.
pub(crate) struct PreparedCatalog {
    images: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryConfig {
    version: u32,
    registries: Vec<ImageRegistry>,
}

impl PreparedCatalog {
    pub(crate) fn new(images: PathBuf) -> Self {
        Self { images }
    }

    pub(crate) fn list(&self) -> anyhow::Result<Vec<(String, Image)>> {
        let entries = match fs::read_dir(&self.images) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error.into()),
        };
        let mut images = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                let name = path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .context("invalid image name")?;
                validate_name(name)?;
                let image: PreparedImage = read_json(&path)?;
                images.push((name.to_owned(), image.pooled_image));
            }
        }
        images.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(images)
    }

    pub(crate) fn inspect(&self, name: &str) -> anyhow::Result<serde_json::Value> {
        validate_name(name)?;
        let image: PreparedImage = read_json(&self.images.join(format!("{name}.json")))?;
        let mut metadata = image.pooled_image.inspect()?;
        metadata["RepoTags"] = serde_json::json!([name]);
        Ok(metadata)
    }

    pub(crate) fn push(&self, name: &str, destination: &str) -> anyhow::Result<serde_json::Value> {
        Store::validate_image_destination(destination)?;
        let _lock = image_lock(&self.images, name)?;
        let image: PreparedImage = read_json(&self.images.join(format!("{name}.json")))?;
        let portable = serde_json::to_vec(&portable_template(&image))?;
        let source = Store::open(image.rootfs)?.publish_registry_image(
            &image.pooled_image,
            name,
            destination,
            &portable,
        )?;
        Ok(serde_json::json!({
            "source": source, "image_handle": image.pooled_image.cache.handle,
            "digest": image.pooled_image.digest, "platform": image.pooled_image.platform,
        }))
    }

    pub(crate) fn pull(
        &self,
        name: &str,
        source: Option<&str>,
        refresh: bool,
    ) -> anyhow::Result<Image> {
        if let Some(source) = source {
            Store::validate_image_source(source)?;
        }
        let _lock = image_lock(&self.images, name)?;
        let images = self.images.canonicalize()?;
        let manifest = images.join(format!("{name}.json"));
        ensure!(
            refresh || !manifest.try_exists()?,
            "image already exists; use --refresh"
        );
        let (bytes, mut repositories) = if let Some(source) = source {
            let repository = source.trim_end_matches('/').to_owned();
            (Store::read_image_repository(&repository)?, vec![repository])
        } else {
            let registries = PreparedCatalog::new(images.clone()).registries()?;
            ensure!(
                !registries.is_empty(),
                "image absent locally; configure registries or use --from"
            );
            let resolved = Store::resolve_image_repository(name, &registries)?;
            (resolved.template, resolved.repositories)
        };
        let mut image: PreparedImage = serde_json::from_slice(&bytes)?;
        validate_image_profile(&image)?;
        image.rootfs = images.join("store");
        let store = Store::open(image.rootfs.clone())?;
        image.pooled_image.cache.location = store.image_pool_location();
        image.pooled_image.cache.repository = Some(repositories.remove(0));
        image.pooled_image.cache.mirrors = repositories;
        image.library_dir = None;
        store.import_image_config(&image.pooled_image)?;
        drop(store.open_image(&image.pooled_image)?);
        write_json(&manifest, &image, refresh)?;
        Ok(image.pooled_image)
    }

    pub(crate) fn prepare(
        &self,
        name: &str,
        build: impl FnOnce(PathBuf) -> anyhow::Result<PreparedImage>,
    ) -> anyhow::Result<()> {
        validate_name(name)?;
        fs::create_dir_all(&self.images)?;
        let images = self.images.canonicalize()?;
        let _lock = image_lock(&images, name)?;
        let root = images.join("store");
        let manifest = build(root.clone())?;
        ensure!(
            manifest.rootfs == root,
            "prepared template belongs to a different store"
        );
        write_json(&images.join(format!("{name}.json")), &manifest, true)
    }

    pub(crate) fn registries(&self) -> anyhow::Result<Vec<ImageRegistry>> {
        let config: RegistryConfig = match read_json(&self.images.join(REGISTRY_CONFIG)) {
            Ok(config) => config,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(vec![]);
            }
            Err(error) => return Err(error),
        };
        ensure!(
            config.version == 1,
            "unsupported registry configuration version"
        );
        Store::validate_image_registries(&config.registries)?;
        Ok(config.registries)
    }

    pub(crate) fn update_registries(
        &self,
        update: RegistryUpdate,
    ) -> anyhow::Result<Vec<ImageRegistry>> {
        private_directory(&self.images.join(".distribution"))?;
        private_directory(&self.images.join(".distribution/config"))?;
        let _lock = lock(&self.images.join(".distribution/registries.lock"))?;
        let mut registries = self.registries()?;
        match update {
            RegistryUpdate::Add(mut registry) => {
                registry.location = registry.location.trim_end_matches('/').into();
                registries.push(registry);
            }
            RegistryUpdate::Remove(name) => {
                registries.remove(registry_index(&registries, &name)?);
            }
            RegistryUpdate::Move { name, position } => {
                ensure!(
                    position > 0 && position <= registries.len(),
                    "priority position must be in 1..=registry count"
                );
                let registry = registries.remove(registry_index(&registries, &name)?);
                registries.insert(position - 1, registry);
            }
        }
        Store::validate_image_registries(&registries)?;
        let config = RegistryConfig {
            version: 1,
            registries,
        };
        write_json(&self.images.join(REGISTRY_CONFIG), &config, true)?;
        Ok(config.registries)
    }
}

fn registry_index(registries: &[ImageRegistry], name: &str) -> anyhow::Result<usize> {
    registries
        .iter()
        .position(|registry| registry.name == name)
        .context("unknown registry")
}

fn validate_name(name: &str) -> anyhow::Result<()> {
    pvisor::docker::Store::validate_image_key(name)
}

fn private_directory(path: &Path) -> anyhow::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "image distribution state must be an owned private directory: {}",
        path.display()
    );
    Ok(())
}

fn lock(path: &Path) -> anyhow::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "unsafe image lock"
    );
    file.lock_exclusive()?;
    Ok(file)
}

/// Preparation, publication and import serialize on the same image key.
fn image_lock(images: &Path, name: &str) -> anyhow::Result<File> {
    validate_name(name)?;
    private_directory(&images.join(".distribution"))?;
    let directory = images.join(".distribution/image-locks");
    private_directory(&directory)?;
    lock(&directory.join(format!("{name}.lock")))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= 1024 * 1024,
        "invalid image record"
    );
    Ok(serde_json::from_reader(file)?)
}

fn write_json(path: &Path, value: &impl Serialize, replace: bool) -> anyhow::Result<()> {
    let parent = path.parent().context("record requires parent")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(file.as_file_mut(), value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn portable_template(image: &PreparedImage) -> PreparedImage {
    let mut portable = image.clone();
    portable.rootfs = "/pvisor/store".into();
    portable.pooled_image.cache.location =
        Store::portable_image_pool_location(&image.pooled_image.cache.handle);
    portable.pooled_image.cache.repository = None;
    portable.pooled_image.cache.mirrors.clear();
    portable.library_dir = None;
    portable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_keys_cannot_collide_with_global_lock_namespaces() {
        let temp = tempfile::tempdir().unwrap();
        let name = "registries";
        let _image = image_lock(temp.path(), name).unwrap();
        let global = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(
                temp.path()
                    .join(".distribution")
                    .join(format!("{name}.lock")),
            )
            .unwrap();
        global
            .try_lock_exclusive()
            .expect("per-image and global locks must be different files");
    }

    #[test]
    fn image_keys_are_confined() {
        for name in ["../escape", ".hidden", "", "a/b"] {
            assert!(validate_name(name).is_err());
        }
        validate_name("python-3.12").unwrap();
    }

    #[test]
    fn records_are_atomic_and_new_imports_cannot_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("image.json");
        write_json(&path, &"original", false).unwrap();
        assert!(write_json(&path, &"updated", false).is_err());
        assert_eq!(read_json::<String>(&path).unwrap(), "original");
        write_json(&path, &"updated", true).unwrap();
        assert_eq!(read_json::<String>(&path).unwrap(), "updated");
    }

    #[test]
    fn configuration_never_shadows_a_valid_image_named_registries() {
        let temp = tempfile::tempdir().unwrap();
        let catalog = PreparedCatalog::new(temp.path().into());
        let image = temp.path().join("registries.json");
        std::fs::write(&image, b"local prepared image").unwrap();
        private_directory(&temp.path().join(".distribution")).unwrap();
        let policy = temp.path().join(".distribution/registries.json");
        std::fs::write(&policy, b"image publication policy").unwrap();
        assert!(catalog.registries().unwrap().is_empty());
        catalog
            .update_registries(RegistryUpdate::Add(ImageRegistry {
                name: "origin".into(),
                location: "https://origin.example/pvisor".into(),
                resolve: true,
            }))
            .unwrap();
        assert_eq!(catalog.registries().unwrap().len(), 1);
        assert_eq!(std::fs::read(image).unwrap(), b"local prepared image");
        assert_eq!(std::fs::read(policy).unwrap(), b"image publication policy");
    }

    #[test]
    fn configuration_is_versioned_bounded_and_strict_without_network_io() {
        let temp = tempfile::tempdir().unwrap();
        let catalog = PreparedCatalog::new(temp.path().into());
        private_directory(&temp.path().join(".distribution/config")).unwrap();
        write_json(
            &temp.path().join(REGISTRY_CONFIG),
            &serde_json::json!({
                "version": 99, "registries": []
            }),
            false,
        )
        .unwrap();
        assert!(catalog.registries().is_err());
        write_json(&temp.path().join(REGISTRY_CONFIG), &serde_json::json!({
            "version": 1, "registries": [
                {"name": "origin", "location": "https://origin.example/pvisor", "password": "not-a-real-secret"}
            ]
        }), true).unwrap();
        assert!(
            catalog.registries().is_err(),
            "unknown credential fields cannot be silently persisted"
        );
        let registry: ImageRegistry = serde_json::from_value(serde_json::json!({
            "name": "origin", "location": "https://origin.example/pvisor"
        }))
        .unwrap();
        assert!(
            registry.resolve,
            "legacy minimal entries resolve by default"
        );
        let mut entries: Vec<_> = (0..9)
            .map(|i| ImageRegistry {
                name: format!("r-{i}"),
                location: format!("https://r-{i}.example"),
                resolve: true,
            })
            .collect();
        assert!(Store::validate_image_registries(&entries).is_err());
        entries.truncate(1);
        entries[0].resolve = false;
        assert!(
            Store::resolve_image_repository("tiny", &entries).is_err(),
            "download-only sources must not be queried for names"
        );
    }
}
