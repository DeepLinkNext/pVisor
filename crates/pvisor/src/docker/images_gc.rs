//! Local image pool maintenance exposed through the Docker image commands.
use super::*;
use crate::image::cache::{PoolPruneOptions, PoolPruneReport, PoolUsage, PoolVerifyReport};
use std::collections::BTreeSet;

/// Administrative changes to a local image pool's Docker home registry.
pub enum PoolOwners {
    /// Inspect registered directory identities, including unavailable homes.
    List,
    /// Declare all owners of a legacy pool, including the caller's home.
    Migrate(Vec<PathBuf>),
    /// Remove an empty home or explicitly attest that a lost identity is retired.
    Retire {
        /// Device and inode from the listing, separated by a colon.
        identity: String,
        /// The unavailable home is permanently decommissioned, not merely offline.
        confirm_lost: bool,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PoolCatalog {
    home: PathBuf,
    device: u64,
    inode: u64,
}

// A bare empty array is invalid. Last-owner retirement records an explicit
// empty inventory bound to the store where it was approved.
#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum CatalogRegistry {
    Owners(Vec<PoolCatalog>),
    Vacant { retired_all_in: [u64; 2] },
}

impl PoolCatalog {
    fn current(home: &Path) -> anyhow::Result<Self> {
        let meta = fs::symlink_metadata(home)?;
        Ok(Self {
            home: home.to_owned(),
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    fn matches(&self, other: &Self) -> bool {
        self.device == other.device && self.inode == other.inode
    }

    fn identity(&self) -> String {
        format!("{}:{}", self.device, self.inode)
    }

    fn available(&self) -> anyhow::Result<bool> {
        ensure!(self.home.is_absolute(), "invalid catalog path");
        Ok(existing_private_directory(&self.home)? && self.matches(&Self::current(&self.home)?))
    }

    fn open_locked(&self, owner: &Store) -> anyhow::Result<(Store, File)> {
        ensure!(
            self.available()?,
            "shared image catalog is missing or replaced: {}",
            self.home.display()
        );
        let lock = Store::catalog_lock_file(&self.home)?;
        lock.try_lock_exclusive().with_context(|| {
            format!(
                "shared image catalog busy: {}; retry later",
                self.home.display()
            )
        })?;
        ensure!(
            self.available()?,
            "shared image catalog changed during lock acquisition"
        );
        Ok((
            Store {
                root: self.home.clone(),
                images: owner.images.clone(),
                run_home: None,
                registry_credentials: None,
            },
            lock,
        ))
    }
}

impl Store {
    fn image_store_identity(&self) -> anyhow::Result<[u64; 2]> {
        let meta = fs::metadata(&self.images.root)?;
        Ok([meta.dev(), meta.ino()])
    }

    pub(super) fn check_image_pool(&self, image: &Image) -> anyhow::Result<()> {
        let pool = self.images.pool();
        ensure!(
            image.cache.location == pool,
            "image {:?} belongs to a different pool: {:?}, selected {:?}; restore the original PVISOR_IMAGE_STORE for this Docker home",
            image.reference,
            image.cache.location,
            pool
        );
        Ok(())
    }

    fn pool_catalogs(&self) -> anyhow::Result<Option<Vec<PoolCatalog>>> {
        let path = self.images.root.join("docker-catalogs-v1.json");
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            file.metadata()?.is_file(),
            "invalid image pool catalog registry"
        );
        let catalogs = match serde_json::from_reader(file)? {
            CatalogRegistry::Owners(entries) => {
                ensure!(!entries.is_empty(), "empty image pool catalog registry");
                entries
            }
            CatalogRegistry::Vacant { retired_all_in } => {
                ensure!(
                    retired_all_in == self.image_store_identity()?,
                    "vacant registry belongs to a different store"
                );
                Vec::new()
            }
        };
        let mut identities = BTreeSet::new();
        for catalog in &catalogs {
            ensure!(
                catalog.home.is_absolute() && identities.insert((catalog.device, catalog.inode)),
                "invalid or duplicate image pool catalog"
            );
        }
        Ok(Some(catalogs))
    }

    pub(super) fn is_registered_owner(&self) -> anyhow::Result<bool> {
        let current = PoolCatalog::current(&self.root)?;
        Ok(self
            .pool_catalogs()?
            .is_some_and(|owners| owners.iter().any(|entry| entry.matches(&current))))
    }

    /// Inspect or update image pool ownership. Returns a JSON plan; mutations
    /// require its exact `approval` token on a second call. No images are deleted.
    /// Stop writers first. Migration cannot discover offline catalogs: the caller
    /// must list every owner with its restored `images.json`. Retiring a lost
    /// home can expose its data to future GC.
    /// Registry and catalog locks fence validation and atomic replacement. On a
    /// write error inspect the registry before retrying, as rename may have committed.
    pub fn image_owners(
        &self,
        action: PoolOwners,
        approve: Option<&str>,
    ) -> anyhow::Result<serde_json::Value> {
        use serde_json::json;
        let _home = self.lock()?;
        let _gc = self.images.lock_file("pool-gc-v1.lock")?;
        let registry = self.pool_catalogs()?;
        let pool = self.images.pool();
        let mut owners = registry.clone().unwrap_or_default();
        let current = PoolCatalog::current(&self.root)?;
        let _locks;
        let change = match action {
            PoolOwners::List => {
                ensure!(approve.is_none(), "listing owners requires no approval");
                let mut entries = Vec::new();
                for owner in owners {
                    entries.push(json!({
                        "home": owner.home,
                        "identity": owner.identity(),
                        "available": owner.available()?,
                    }));
                }
                return Ok(json!({"pool":pool, "registered":registry.is_some(), "owners":entries}));
            }
            PoolOwners::Migrate(homes) => {
                ensure!(
                    registry.is_none() && pool.join("format.json").is_file(),
                    "migration requires an existing unregistered image pool"
                );
                let mut ids = BTreeSet::new();
                for home in homes {
                    ensure!(
                        home.is_absolute() && existing_private_directory(&home)?,
                        "expected an existing absolute private Docker home: {home:?}"
                    );
                    let entry = PoolCatalog::current(&home.canonicalize()?)?;
                    ensure!(
                        entry.home.join("images.json").is_file(),
                        "cannot migrate {:?} without images.json; restore the catalog first",
                        entry.home
                    );
                    ensure!(
                        ids.insert(entry.identity()),
                        "duplicate Docker home: {home:?}"
                    );
                    owners.push(entry);
                }
                ensure!(
                    owners.iter().any(|entry| entry.matches(&current)),
                    "include the current Docker home and every other owner in --migrate"
                );
                owners.sort_by(|a, b| a.home.cmp(&b.home));
                let mut roots = BTreeSet::new();
                self.collect_catalog_roots(&mut roots, true)?;
                _locks = self.lock_other_catalogs(owners.clone(), |peer| {
                    peer.collect_catalog_roots(&mut roots, true)
                })?;
                let roots = self
                    .images
                    .locked_pinned_roots(roots.into_iter().collect())?;
                self.images.verify_pool(&roots)?;
                json!({
                    "operation": "migrate",
                    "roots": roots,
                    "warning": "Confirm every historical Docker home is included before enabling GC",
                })
            }
            PoolOwners::Retire {
                identity,
                confirm_lost,
            } => {
                let index = owners
                    .iter()
                    .position(|entry| entry.identity() == identity)
                    .context("unknown owner identity; list image owners again")?;
                let entry = owners.remove(index);
                if entry.matches(&current) || entry.available()? {
                    ensure!(!confirm_lost, "cannot declare an available home lost");
                    let peer;
                    let target = if entry.matches(&current) {
                        self
                    } else {
                        let (store, lock) = entry.open_locked(self)?;
                        peer = store;
                        _locks = vec![lock];
                        &peer
                    };
                    target.ensure_no_retired_instances()?;
                    ensure!(
                        target.catalog()?.is_empty() && target.all()?.is_empty(),
                        "cannot retire a home with images or containers"
                    );
                } else {
                    ensure!(
                        confirm_lost,
                        "restore the missing owner or use --confirm-lost only after permanent decommissioning"
                    );
                }
                json!({
                    "operation": "retire",
                    "owner": entry,
                    "lost": confirm_lost,
                    "warning": "Future prune may reclaim data previously protected by this home",
                })
            }
        };
        let store_identity = self.image_store_identity()?;
        let pool_identity = match fs::symlink_metadata(&pool) {
            Ok(meta) => {
                ensure!(meta.is_dir(), "invalid image pool directory");
                Some([meta.dev(), meta.ino()])
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let mut plan = json!({
            "pool": pool,
            "pool_identity": pool_identity,
            "store_identity": store_identity,
            "before": registry,
            "after": owners,
            "change": change,
        });
        let token = blake3::hash(&serde_json::to_vec(&plan)?)
            .to_hex()
            .to_string();
        if let Some(approval) = approve {
            ensure!(
                approval == token,
                "ownership plan changed or invalid approval; preview again"
            );
            let updated = if owners.is_empty() {
                CatalogRegistry::Vacant {
                    retired_all_in: store_identity,
                }
            } else {
                CatalogRegistry::Owners(owners)
            };
            crate::util::write_private_json(
                &self.images.root.join("docker-catalogs-v1.json"),
                &updated,
            )?;
        }
        plan["approval"] = json!(token);
        plan["applied"] = json!(approve.is_some());
        Ok(plan)
    }

    // The caller holds the home lock. Publish an explicit empty inventory before
    // registration so a lost inventory is never mistaken for a new home.
    pub(super) fn register_pool_catalog(&self) -> anyhow::Result<()> {
        let _gc = self.images.lock_file("pool-gc-v1.lock")?;
        let mut catalogs = match self.pool_catalogs()? {
            Some(catalogs) => catalogs,
            // A populated pool predating registration may have offline owners.
            None if self.images.pool().try_exists()? => return Ok(()),
            None => Vec::new(),
        };
        let current = PoolCatalog::current(&self.root)?;
        if let Some(entry) = catalogs.iter_mut().find(|entry| entry.matches(&current)) {
            ensure!(
                self.root.join("images.json").is_file(),
                "registered Docker home {:?} is missing images.json; restore the catalog first",
                self.root
            );
            if entry.home == current.home {
                return Ok(());
            }
            entry.home = current.home;
        } else {
            // An empty tag catalog can still have stopped containers in another pool.
            for instance in self.all()? {
                self.check_image_pool(&instance.image)?;
            }
            if Self::read_catalog_at(&self.root)?.is_none() {
                crate::util::write_private_json(
                    &self.root.join("images.json"),
                    &Vec::<Image>::new(),
                )?;
            }
            catalogs.push(current);
        }
        crate::util::write_private_json(
            &self.images.root.join("docker-catalogs-v1.json"),
            &catalogs,
        )
    }

    // Never wait for a peer while holding our catalog lock. Sweeps also hold
    // the pool gate and keep the returned locks until deletion completes.
    fn lock_other_catalogs(
        &self,
        catalogs: Vec<PoolCatalog>,
        mut visit: impl FnMut(&Store) -> anyhow::Result<()>,
    ) -> anyhow::Result<Vec<File>> {
        let current = PoolCatalog::current(&self.root)?;
        let mut locks = Vec::new();
        for entry in catalogs {
            if entry.matches(&current) {
                continue;
            }
            let (peer, lock) = entry.open_locked(self)?;
            locks.push(lock);
            visit(&peer)?;
        }
        Ok(locks)
    }

    fn collect_catalog_roots(
        &self,
        roots: &mut BTreeSet<String>,
        verify_configs: bool,
    ) -> anyhow::Result<()> {
        self.ensure_no_retired_instances()?;
        let catalog = self.catalog()?;
        let instances = self.all()?;
        let pool = self.images.pool();
        let mut checked = BTreeSet::new();
        for image in catalog
            .values()
            .chain(instances.iter().map(|instance| &instance.image))
        {
            self.check_image_pool(image)?;
            if verify_configs && checked.insert(&image.id) {
                image.verified_config().with_context(|| {
                    format!("verify OCI config for {} ({})", image.reference, image.id)
                })?;
            }
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            if let Some(published) = super::early_image::published_cache(self, image)? {
                roots.insert(published.handle);
                continue;
            }
            let handle = &image.cache.handle;
            crate::image::cache::reject_retired_handle(handle)?;
            if !handle.starts_with("pvisor-image-pack:v1:") {
                continue;
            }
            let local = crate::image::cache::pool_contains_handle(&pool, handle)?;
            // A repository-backed image may intentionally have no local objects.
            // Treat a missing local revision as an error only when it has no
            // other verified source, so GC cannot hide local corruption.
            if local || image.cache.repository.is_none() {
                roots.insert(handle.clone());
            }
        }
        Ok(())
    }

    fn ensure_no_retired_instances(&self) -> anyhow::Result<()> {
        let root = self.retired_root();
        if root.try_exists()? && fs::read_dir(&root)?.next().is_some() {
            bail!("retired containers still reference images; finish container cleanup first");
        }
        Ok(())
    }

    /// Report local pool bytes and distinct registered catalog, container and sandbox roots.
    ///
    /// The snapshot excludes remote-only images and never contacts a registry.
    /// `roots_warning` identifies a partial count when peers cannot be inspected.
    pub fn pool_usage(&self) -> anyhow::Result<PoolUsage> {
        let _guard = self.lock()?;
        let mut roots = BTreeSet::new();
        self.collect_catalog_roots(&mut roots, false)?;
        let warning = match self.pool_catalogs()? {
            Some(catalogs) => self
                .lock_other_catalogs(catalogs, |peer| {
                    peer.collect_catalog_roots(&mut roots, false)
                })
                .err()
                .map(|error| format!("{error:#}")),
            None if self.images.pool().try_exists()? => {
                Some("unknown image pool catalog owners".into())
            }
            None => None,
        };
        let count = self.images.pinned_roots(roots.into_iter().collect())?.len();
        let mut usage = self.images.pool_usage(count)?;
        usage.roots_warning = warning;
        (usage.projection_files, usage.projection_bytes) = self.images.projection_usage()?;
        Ok(usage)
    }

    /// Reclaim unreferenced local pool revisions and content objects.
    ///
    /// Catalog tags and containers in all registered homes, and sandbox leases,
    /// pin their revisions. Unknown or unavailable owners block the sweep. Interrupted
    /// import staging and unreferenced cold imports are also reclaimed.
    /// `options.all` requires that no pull, build or import is writing the
    /// pool; the default grace period protects an in-flight publication.
    pub fn prune_images(&self, options: &PoolPruneOptions) -> anyhow::Result<PoolPruneReport> {
        self.prune_images_with_roots(&[], options)
    }

    /// Reclaim the pool while treating additional immutable handles as roots.
    ///
    /// Owners such as the daemon's prepared-template catalog can pass handles
    /// that are not in the Docker catalog. Handles without a local revision are
    /// ignored because they have no local objects to protect.
    pub fn prune_images_with_roots(
        &self,
        extra_roots: &[String],
        options: &PoolPruneOptions,
    ) -> anyhow::Result<PoolPruneReport> {
        let _guard = self.lock()?;
        let mut roots = BTreeSet::new();
        self.collect_catalog_roots(&mut roots, false)?;
        self.add_local_roots(&mut roots, extra_roots)?;
        self.prune_pool_roots(roots, options)
    }

    /// Reclaim the pool using `roots` plus mandatory leases and other homes' roots.
    /// Only this home's catalog and instances are omitted. An owner with a separate durable
    /// catalog uses this so build/intermediate entries cannot pin old revisions.
    /// Handles without a local revision are ignored.
    pub fn prune_images_with_exact_roots(
        &self,
        roots: &[String],
        options: &PoolPruneOptions,
    ) -> anyhow::Result<PoolPruneReport> {
        let _guard = self.lock()?;
        self.ensure_no_retired_instances()?;
        self.catalog()?;
        let mut selected = BTreeSet::new();
        self.add_local_roots(&mut selected, roots)?;
        self.prune_pool_roots(selected, options)
    }

    fn add_local_roots(
        &self,
        roots: &mut BTreeSet<String>,
        handles: &[String],
    ) -> anyhow::Result<()> {
        for handle in handles {
            if crate::image::cache::pool_contains_handle(&self.images.pool(), handle)? {
                roots.insert(handle.clone());
            }
        }
        Ok(())
    }

    fn prune_pool_roots(
        &self,
        mut roots: BTreeSet<String>,
        options: &PoolPruneOptions,
    ) -> anyhow::Result<PoolPruneReport> {
        let mut report = {
            let _gc = self.images.lock_file("pool-gc-v1.lock")?;
            let catalogs = match self.pool_catalogs()? {
                Some(catalogs) => catalogs,
                None if !self.images.pool().try_exists()? => Vec::new(),
                None => bail!(
                    "cannot safely prune an image pool with unknown catalog owners; see pvisor image owners --help to migrate"
                ),
            };
            let _peers = self.lock_other_catalogs(catalogs, |peer| {
                peer.collect_catalog_roots(&mut roots, false)
            })?;
            self.images
                .prune_locked_pool(&roots.into_iter().collect::<Vec<_>>(), options)?
        };
        if !options.dry_run {
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            super::early_image::collect(self)?;
            report.removed_staging = self.images.prune_staging()?;
            let until = options
                .until
                .unwrap_or_else(|| Duration::from_secs(24 * 60 * 60));
            report.removed_projections = self.images.prune_projections(options.all, until)?;
        }
        Ok(report)
    }

    /// Verify OCI configs and content reachable from this home, all registered
    /// peers, their containers and sandbox pins. A different pool binding or
    /// unavailable registered peer fails validation before reporting success.
    ///
    /// Remote payloads are not fetched. Missing registered catalogs, invalid
    /// configs, incomplete revision metadata and damaged blobs fail verification.
    /// Counts describe the Image Pack pool only.
    pub fn verify_images(&self) -> anyhow::Result<PoolVerifyReport> {
        let _guard = self.lock()?;
        let mut roots = BTreeSet::new();
        self.collect_catalog_roots(&mut roots, true)?;
        if let Some(catalogs) = self.pool_catalogs()? {
            self.lock_other_catalogs(catalogs, |peer| {
                peer.collect_catalog_roots(&mut roots, true)
            })?;
        }
        self.images
            .verify_pool(&self.images.pinned_roots(roots.into_iter().collect())?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::cache::{PoolPruneOptions, publish_local_image};
    use crate::image::oci::{ImageStore, PreparedImage};
    use std::collections::BTreeMap;

    fn publish(
        store: &Store,
        source: &ImageStore,
        reference: &str,
        byte: u8,
        body: &[u8],
    ) -> Image {
        let digest = format!("sha256:{}", (byte as char).to_string().repeat(64));
        let rootfs = source.root.join("rootfs-v3/sha256").join(&digest[7..]);
        fs::create_dir_all(&rootfs).unwrap();
        fs::write(rootfs.join("payload"), body).unwrap();
        store.register_pool_catalog().unwrap();
        let handle = publish_local_image(
            &store.images.pool(),
            source,
            &PreparedImage {
                rootfs,
                digest: digest.clone(),
                env: BTreeMap::new(),
                entrypoint: vec![],
                cmd: vec![],
            },
            reference,
            "amd64",
        )
        .unwrap();
        use sha2::{Digest, Sha256};
        let config = format!(r#"{{"config":{{}},"fixture":{byte}}}"#);
        let id = format!(
            "sha256:{}",
            crate::util::encode_hex(&Sha256::digest(config.as_bytes()))
        );
        store.images.retain_config(&id, config.as_bytes()).unwrap();
        Image {
            reference: reference.into(),
            id,
            digest,
            platform: "linux/amd64".into(),
            cache: CachedImage {
                location: store.images.pool(),
                handle,
                repository: None,
                mirrors: vec![],
            },
            env: BTreeMap::new(),
            entrypoint: vec![],
            cmd: vec![],
            cwd: PathBuf::from("/"),
            user: "root".into(),
            stop_signal: 15,
            volumes: vec![],
            created_ms: 0,
        }
    }

    #[rstest::rstest]
    #[case::missing(false)]
    #[case::changed(true)]
    fn verify_rejects_bad_local_config(#[case] change: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().join("docker")).unwrap();
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let image = publish(&store, &source, "example:verify", b'a', b"data");
        let path = store.image_config_path(&image).unwrap();
        store
            .save_catalog(&BTreeMap::from([(
                image_reference_key(&image.reference).unwrap(),
                image,
            )]))
            .unwrap();
        store.verify_images().unwrap();
        let replacement = change.then(|| {
            let mut bytes = fs::read(&path).unwrap();
            bytes.push(b'\n');
            bytes
        });
        if let Some(bytes) = &replacement {
            fs::write(&path, bytes).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        let error = store.verify_images().unwrap_err();
        assert!(
            error.to_string().contains("OCI config for example:verify"),
            "{error:#}"
        );
        assert!(store.inspect_image("example:verify").is_err());
        assert_eq!(fs::read(path).ok(), replacement);
    }

    #[rstest::rstest]
    fn missing_registered_catalog_never_authorizes_cleanup_or_retirement() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = Store::open(tmp.path().join("owner")).unwrap();
        let peer = Store::open_with_images(tmp.path().join("peer"), owner.images.clone()).unwrap();
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let image = publish(&owner, &source, "example:keep", b'a', b"shared");
        let path = owner.root.join("images.json");
        assert_eq!(fs::read(&path).unwrap(), b"[]");
        owner
            .save_catalog(&BTreeMap::from([(
                image_reference_key(&image.reference).unwrap(),
                image,
            )]))
            .unwrap();
        let saved = tmp.path().join("backup.json");
        fs::rename(&path, &saved).unwrap();
        for caller in [&owner, &peer] {
            assert!(caller.verify_images().is_err());
            for dry_run in [true, false] {
                let options = PoolPruneOptions {
                    all: true,
                    dry_run,
                    ..Default::default()
                };
                assert!(caller.prune_images(&options).is_err());
                assert!(caller.prune_images_with_exact_roots(&[], &options).is_err());
            }
            let action = PoolOwners::Retire {
                identity: PoolCatalog::current(&owner.root).unwrap().identity(),
                confirm_lost: false,
            };
            assert!(caller.image_owners(action, None).is_err());
        }
        assert!(!path.exists());
        fs::rename(saved, &path).unwrap();
        assert_eq!(peer.verify_images().unwrap().objects, 1);
        owner.rmi("example:keep", false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"[]");
        assert_eq!(
            peer.prune_images(&PoolPruneOptions {
                all: true,
                ..Default::default()
            })
            .unwrap()
            .removed_objects,
            1
        );
    }

    #[rstest::rstest]
    fn moved_home_cannot_declare_itself_lost_and_rebinds_on_write() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = Store::open(tmp.path().join("a")).unwrap();
        let peer = Store::open_with_images(tmp.path().join("b"), owner.images.clone()).unwrap();
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let image = publish(&owner, &source, "example:keep", b'a', b"shared");
        owner
            .save_catalog(&BTreeMap::from([(
                image_reference_key(&image.reference).unwrap(),
                image,
            )]))
            .unwrap();
        let dest = tmp.path().join("moved");
        // Keep the shared pool at its original path while moving only the Docker home.
        let peer_home =
            Store::open_with_images(tmp.path().join("writer"), owner.images.clone()).unwrap();
        peer_home.save_catalog(&owner.catalog().unwrap()).unwrap();
        fs::rename(peer_home.root, &dest).unwrap();
        let moved = Store::open_with_images(dest, owner.images.clone()).unwrap();
        let action = PoolOwners::Retire {
            identity: PoolCatalog::current(&moved.root).unwrap().identity(),
            confirm_lost: true,
        };
        assert!(moved.image_owners(action, None).is_err());
        assert!(peer.verify_images().is_err());
        moved.tag("example:keep", &["trial:alias".into()]).unwrap();
        assert_eq!(peer.verify_images().unwrap().objects, 1);
    }

    #[rstest::rstest]
    fn migration_validates_all_homes_and_retirement_rechecks_ownership() {
        let tmp = tempfile::tempdir().unwrap();
        let a = Store::open(tmp.path().join("owner")).unwrap();
        let b = Store::open_with_images(tmp.path().join("peer"), a.images.clone()).unwrap();
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let image = publish(&a, &source, "example:keep", b'a', b"shared");
        b.save_catalog(&BTreeMap::from([(
            image_reference_key(&image.reference).unwrap(),
            image,
        )]))
        .unwrap();
        let registry = a.images.root.join("docker-catalogs-v1.json");
        fs::remove_file(&registry).unwrap();
        let migrate = || PoolOwners::Migrate(vec![a.root.clone(), b.root.clone()]);
        let lock = b.lock().unwrap();
        assert!(a.image_owners(migrate(), None).is_err());
        drop(lock);
        let preview = a.image_owners(migrate(), None).unwrap();
        assert!(!registry.exists());
        let original = tmp.path().join("original");
        let pool = a.images.pool();
        fs::rename(&pool, &original).unwrap();
        let handle = b
            .catalog()
            .unwrap()
            .into_values()
            .next()
            .unwrap()
            .cache
            .handle;
        crate::image::cache::export_pool(&original, &handle, &pool).unwrap();
        assert!(
            a.image_owners(migrate(), Some(preview["approval"].as_str().unwrap()))
                .is_err()
        );
        fs::rename(&pool, tmp.path().join("copy")).unwrap();
        fs::rename(original, &pool).unwrap();
        assert!(a.image_owners(migrate(), Some("invalid")).is_err());
        assert!(!registry.exists());
        a.image_owners(migrate(), Some(preview["approval"].as_str().unwrap()))
            .unwrap();
        assert!(a.image_owners(migrate(), None).is_err());
        assert_eq!(a.verify_images().unwrap().objects, 1);
        let retire = || PoolOwners::Retire {
            identity: PoolCatalog::current(&b.root).unwrap().identity(),
            confirm_lost: false,
        };
        assert!(a.image_owners(retire(), None).is_err());
        b.rmi("example:keep", false).unwrap();
        let preview = a.image_owners(retire(), None).unwrap();
        let token = preview["approval"].as_str().unwrap();
        let c = Store::open_with_images(tmp.path().join("third"), a.images.clone()).unwrap();
        c.register_pool_catalog().unwrap();
        assert!(a.image_owners(retire(), Some(token)).is_err());
        let preview = a.image_owners(retire(), None).unwrap();
        a.image_owners(retire(), Some(preview["approval"].as_str().unwrap()))
            .unwrap();
        fs::rename(b.root, tmp.path().join("offline")).unwrap();
        assert_eq!(a.pool_usage().unwrap().revisions, 1);
        assert!(a.pool_usage().unwrap().roots_warning.is_none());
    }

    #[rstest::rstest]
    fn lost_home_needs_explicit_attestation_and_review() {
        let tmp = tempfile::tempdir().unwrap();
        let a = Store::open(tmp.path().join("owner")).unwrap();
        let b = Store::open_with_images(tmp.path().join("peer"), a.images.clone()).unwrap();
        b.register_pool_catalog().unwrap();
        let identity = PoolCatalog::current(&b.root).unwrap().identity();
        let retire = |confirm_lost| PoolOwners::Retire {
            identity: identity.clone(),
            confirm_lost,
        };
        assert!(a.image_owners(retire(true), None).is_err());
        let offline = tmp.path().join("offline");
        fs::rename(&b.root, &offline).unwrap();
        assert!(a.image_owners(retire(false), None).is_err());
        let preview = a.image_owners(retire(true), None).unwrap();
        let approval = Some(preview["approval"].as_str().unwrap());
        fs::rename(&offline, &b.root).unwrap();
        assert!(a.image_owners(retire(true), approval).is_err());
        fs::rename(&b.root, &offline).unwrap();
        a.image_owners(retire(true), approval).unwrap();
        assert!(a.pool_catalogs().unwrap().unwrap().is_empty());
        a.register_pool_catalog().unwrap();
        assert_eq!(a.pool_catalogs().unwrap().unwrap().len(), 1);
        fs::write(a.images.root.join("docker-catalogs-v1.json"), b"[]").unwrap();
        assert!(a.prune_images(&PoolPruneOptions::default()).is_err());
    }

    #[rstest::rstest]
    fn read_only_home_is_not_a_persistent_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = Store::open(tmp.path().join("owner")).unwrap();
        let registry = owner.images.root.join("docker-catalogs-v1.json");
        let preview = PoolPruneOptions {
            all: true,
            dry_run: true,
            ..Default::default()
        };
        owner.prune_images(&preview).unwrap();
        assert!(!registry.exists());
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let image = publish(&owner, &source, "example:keep", b'a', b"shared");
        owner
            .save_catalog(&BTreeMap::from([(
                image_reference_key(&image.reference).unwrap(),
                image,
            )]))
            .unwrap();
        let before = fs::read(&registry).unwrap();
        let observer =
            Store::open_with_images(tmp.path().join("job"), owner.images.clone()).unwrap();
        assert_eq!(observer.pool_usage().unwrap().roots, 1);
        assert_eq!(observer.verify_images().unwrap().objects, 1);
        assert_eq!(
            observer.prune_images(&preview).unwrap().removed_revisions,
            0
        );
        assert_eq!(fs::read(&registry).unwrap(), before);
        fs::rename(observer.root, tmp.path().join("offline")).unwrap();
        owner.rmi("example:keep", false).unwrap();
        assert_eq!(
            owner
                .prune_images(&PoolPruneOptions {
                    dry_run: false,
                    ..preview
                })
                .unwrap()
                .removed_revisions,
            1
        );
    }

    #[rstest::rstest]
    fn verified_content_must_come_from_the_bound_pool() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = Store::open(tmp.path().join("owner")).unwrap();
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let image = publish(&owner, &source, "example:keep", b'a', b"shared");
        let copy = crate::image::store::LocalStore::open(tmp.path().join("copy")).unwrap();
        crate::image::cache::export_pool(&owner.images.pool(), &image.cache.handle, &copy.pool())
            .unwrap();
        assert_eq!(
            copy.verify_pool(std::slice::from_ref(&image.cache.handle))
                .unwrap()
                .objects,
            1
        );
        owner
            .save_catalog(&BTreeMap::from([(
                image_reference_key(&image.reference).unwrap(),
                image,
            )]))
            .unwrap();
        let auditor =
            Store::open_with_images(tmp.path().join("audit"), owner.images.clone()).unwrap();
        fs::remove_dir_all(owner.images.pool().join("data")).unwrap();
        assert!(owner.verify_images().is_err());
        assert!(auditor.verify_images().is_err());
        let switched = Store::open_with_images(owner.root.clone(), copy).unwrap();
        let path = owner.root.join("images.json");
        let saved = fs::read(&path).unwrap();
        assert!(switched.rmi("example:keep", false).is_err());
        assert!(
            switched
                .pull("example:keep")
                .unwrap_err()
                .to_string()
                .contains("different pool")
        );
        assert_eq!(fs::read(path).unwrap(), saved);
        for error in [
            switched.verify_images().unwrap_err(),
            switched.pool_usage().unwrap_err(),
            switched
                .prune_images(&PoolPruneOptions::default())
                .unwrap_err(),
        ] {
            assert!(
                error.to_string().contains("PVISOR_IMAGE_STORE"),
                "{error:#}"
            );
        }
    }

    #[rstest::rstest]
    #[case::ordinary(None)]
    #[case::quota(Some(0))]
    fn shared_pool_protects_other_catalogs_until_last_tag_is_removed(
        #[case] keep_storage: Option<u64>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let a = Store::open(tmp.path().join("a")).unwrap();
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let image = publish(&a, &source, "example:keep", b'a', b"shared");
        a.save_catalog(&BTreeMap::from([(
            image_reference_key(&image.reference).unwrap(),
            image,
        )]))
        .unwrap();
        a.tag("example:keep", &["trial:alias".into()]).unwrap();
        let b = Store::open_with_images(tmp.path().join("b"), a.images.clone()).unwrap();
        let mut options = PoolPruneOptions {
            all: true,
            keep_storage,
            ..Default::default()
        };
        let busy = a.lock().unwrap();
        assert!(b.prune_images(&options).is_err());
        drop(busy);
        a.rmi("example:keep", false).unwrap();
        for dry in [true, false] {
            options.dry_run = dry;
            let report = b.prune_images(&options).unwrap();
            assert_eq!(report.removed_revisions, 0);
            assert_eq!(report.removed_objects, 0);
            assert_eq!(
                b.prune_images_with_exact_roots(&[], &options)
                    .unwrap()
                    .removed_revisions,
                0
            );
            assert_eq!(a.verify_images().unwrap().revisions, 1);
        }
        a.rmi("trial:alias", false).unwrap();
        assert_eq!(b.prune_images(&options).unwrap().removed_revisions, 1);
    }

    #[rstest::rstest]
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn shared_pool_protects_a_stopped_container_after_forced_untag() {
        let tmp = tempfile::tempdir().unwrap();
        let a = Store::open(tmp.path().join("a")).unwrap();
        let b = Store::open_with_images(tmp.path().join("b"), a.images.clone()).unwrap();
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let image = publish(&a, &source, "fixture:latest", b'a', b"payload");
        a.save_catalog(&BTreeMap::from([(
            image_reference_key(&image.reference).unwrap(),
            image,
        )]))
        .unwrap();
        let stopped = a
            .create(Create {
                command: vec!["true".into()],
                ..crate::docker::tests::request()
            })
            .unwrap();
        a.rmi("fixture:latest", true).unwrap();
        let options = PoolPruneOptions {
            all: true,
            ..Default::default()
        };
        assert_eq!(b.prune_images(&options).unwrap().removed_revisions, 0);
        assert_eq!(a.verify_images().unwrap().objects, 1);
        a.remove(&stopped.id, false).unwrap();
        assert_eq!(b.prune_images(&options).unwrap().removed_revisions, 1);
    }

    #[rstest::rstest]
    #[case::legacy(true)]
    #[case::offline(false)]
    fn unknown_owners_block_pool_sweep(#[case] legacy: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let a = Store::open(tmp.path().join("a")).unwrap();
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let image = publish(&a, &source, "example:keep", b'a', b"shared");
        if legacy {
            fs::remove_file(a.images.root.join("docker-catalogs-v1.json")).unwrap();
        } else {
            let peer = Store::open_with_images(tmp.path().join("peer"), a.images.clone()).unwrap();
            peer.save_catalog(&BTreeMap::from([(
                image_reference_key(&image.reference).unwrap(),
                image,
            )]))
            .unwrap();
            fs::rename(peer.root, tmp.path().join("offline")).unwrap();
        }
        let b = Store::open_with_images(tmp.path().join("b"), a.images.clone()).unwrap();
        assert!(
            b.prune_images(&PoolPruneOptions {
                all: true,
                ..Default::default()
            })
            .is_err()
        );
        assert_eq!(a.pool_usage().unwrap().revisions, 1);
        assert!(a.pool_usage().unwrap().roots_warning.is_some());
        if !legacy {
            assert!(a.verify_images().is_err());
        }
    }

    #[test]
    fn store_prune_keeps_catalog_images_and_reclaims_untagged_revisions() {
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::open(temporary.path().join("docker")).unwrap();
        let source = ImageStore::new(Some(temporary.path().join("source"))).unwrap();
        let keep = publish(&store, &source, "example:keep", b'a', b"keep");
        let _stale = publish(&store, &source, "example:stale", b'b', b"stale");
        store
            .save_catalog(&BTreeMap::from([(
                image_reference_key(&keep.reference).unwrap(),
                keep,
            )]))
            .unwrap();

        assert_eq!(store.pool_usage().unwrap().revisions, 2);
        let report = store
            .prune_images(&PoolPruneOptions {
                all: true,
                ..PoolPruneOptions::default()
            })
            .unwrap();
        assert_eq!(report.removed_revisions, 1);
        assert_eq!(store.pool_usage().unwrap().revisions, 1);
        assert_eq!(store.pool_usage().unwrap().roots, 1);
        store.verify_images().unwrap();
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn shared_leases_and_detached_generations_are_mandatory_gc_roots() {
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::open(temporary.path().join("docker")).unwrap();
        let source = ImageStore::new(Some(temporary.path().join("source"))).unwrap();
        let image = publish(&store, &source, "example:agent", b'a', b"agent");
        store
            .save_catalog(&BTreeMap::from([(
                image_reference_key(&image.reference).unwrap(),
                image.clone(),
            )]))
            .unwrap();
        let (bound, first) = store.pin_local_image(&image.reference).unwrap();
        let (_, second) = store.pin_local_image(&image.id).unwrap();
        assert_eq!(bound.cache.location, image.cache.location);
        assert_eq!(bound.cache.handle, image.cache.handle);
        store.rmi(&image.reference, true).unwrap();
        let prune = || {
            store
                .prune_images_with_exact_roots(
                    &[],
                    &PoolPruneOptions {
                        all: true,
                        ..Default::default()
                    },
                )
                .unwrap()
                .removed_revisions
        };
        drop(first);
        assert_eq!(prune(), 0);
        let generation = uuid::Uuid::new_v4();
        image.pin_generation(generation).unwrap();
        drop(second);
        assert_eq!(prune(), 0);
        assert_eq!(store.pool_usage().unwrap().roots, 1);
        store.verify_images().unwrap();
        image.release_generation(generation).unwrap();
        assert_eq!(prune(), 1);
    }

    #[test]
    fn external_roots_protect_prepared_templates_without_a_catalog_entry() {
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::open(temporary.path().join("docker")).unwrap();
        let source = ImageStore::new(Some(temporary.path().join("source"))).unwrap();
        let keep = publish(&store, &source, "prepared:keep", b'c', b"keep");
        let _stale = publish(&store, &source, "prepared:stale", b'd', b"stale");
        let roots = [keep.cache.handle.clone()];
        let report = store
            .prune_images_with_roots(
                &roots,
                &PoolPruneOptions {
                    all: true,
                    ..PoolPruneOptions::default()
                },
            )
            .unwrap();
        assert_eq!(report.removed_revisions, 1);
        assert!(store.images.pool_usage(0).unwrap().format.is_some());
        // The kept handle remains addressable through the pool.
        let pool = store.images.pool();
        assert!(crate::image::cache::pool_contains_handle(&pool, &roots[0]).unwrap());
    }

    #[test]
    fn exact_roots_ignore_catalog_and_instance_pins() {
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::open(temporary.path().join("docker")).unwrap();
        let source = ImageStore::new(Some(temporary.path().join("source"))).unwrap();
        let keep = publish(&store, &source, "prepared:keep", b'e', b"keep");
        let stale = publish(&store, &source, "prepared:stale", b'f', b"stale");
        store
            .save_catalog(&BTreeMap::from([
                (image_reference_key(&keep.reference).unwrap(), keep.clone()),
                (image_reference_key(&stale.reference).unwrap(), stale),
            ]))
            .unwrap();
        let report = store
            .prune_images_with_exact_roots(
                std::slice::from_ref(&keep.cache.handle),
                &PoolPruneOptions {
                    all: true,
                    ..PoolPruneOptions::default()
                },
            )
            .unwrap();
        assert_eq!(report.removed_revisions, 1);
        assert_eq!(store.pool_usage().unwrap().revisions, 1);
    }

    #[test]
    fn retired_container_records_block_a_sweep() {
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::open(temporary.path().join("docker")).unwrap();
        let retired = store.retired_root();
        fs::create_dir_all(&retired).unwrap();
        fs::create_dir(retired.join("pending")).unwrap();
        assert!(
            store
                .prune_images(&PoolPruneOptions {
                    all: true,
                    ..PoolPruneOptions::default()
                })
                .unwrap_err()
                .to_string()
                .contains("retired containers")
        );
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::image::cache::PoolPruneOptions;

    #[test]
    fn an_active_projection_lease_blocks_reclamation() {
        use fs2::FileExt;
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::open(temporary.path().join("docker")).unwrap();
        let projection = store.images.projections().join("active");
        fs::create_dir_all(&projection).unwrap();
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(projection.join("lease"))
            .unwrap();
        lease.lock_exclusive().unwrap();
        let report = store
            .prune_images(&PoolPruneOptions {
                all: true,
                ..PoolPruneOptions::default()
            })
            .unwrap();
        assert_eq!(report.removed_projections, 0);
        assert!(projection.exists());
        drop(lease);
        let report = store
            .prune_images(&PoolPruneOptions {
                all: true,
                ..PoolPruneOptions::default()
            })
            .unwrap();
        assert_eq!(report.removed_projections, 1);
        assert!(!projection.exists());
    }

    #[test]
    fn dry_run_preserves_projections_and_a_real_sweep_reclaims_them() {
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::open(temporary.path().join("docker")).unwrap();
        let projection = store.images.projections().join("old");
        fs::create_dir_all(&projection).unwrap();
        fs::write(projection.join("payload"), b"stale").unwrap();
        let dry = store
            .prune_images(&PoolPruneOptions {
                all: true,
                dry_run: true,
                ..PoolPruneOptions::default()
            })
            .unwrap();
        assert_eq!(dry.removed_projections, 0);
        assert!(projection.join("payload").is_file());
        let report = store
            .prune_images(&PoolPruneOptions {
                all: true,
                ..PoolPruneOptions::default()
            })
            .unwrap();
        assert_eq!(report.removed_projections, 1);
        assert!(!projection.exists());
    }
}
