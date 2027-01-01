//! Local image pool maintenance exposed through the Docker image commands.
use super::*;
use crate::image::cache::{PoolPruneOptions, PoolPruneReport, PoolUsage, PoolVerifyReport};
use std::collections::BTreeSet;

impl Store {
    fn local_pool_roots(
        &self,
        catalog: &BTreeMap<String, Image>,
        instances: &[Instance],
    ) -> anyhow::Result<Vec<String>> {
        let pool = self.images.pool();
        let mut roots = BTreeSet::new();
        for image in catalog
            .values()
            .chain(instances.iter().map(|instance| &instance.image))
        {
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
        Ok(roots.into_iter().collect())
    }

    fn ensure_no_retired_instances(&self) -> anyhow::Result<()> {
        let root = self.retired_root();
        if root.try_exists()? && fs::read_dir(&root)?.next().is_some() {
            bail!("retired containers still reference images; finish container cleanup first");
        }
        Ok(())
    }

    /// Report local pool bytes and distinct catalog, container and sandbox roots.
    ///
    /// The snapshot excludes remote-only images and never contacts a registry.
    pub fn pool_usage(&self) -> anyhow::Result<PoolUsage> {
        let _guard = self.lock()?;
        self.ensure_no_retired_instances()?;
        let catalog = self.catalog()?;
        let instances = self.all()?;
        let roots = self.local_pool_roots(&catalog, &instances)?;
        let mut usage = self
            .images
            .pool_usage(self.images.pinned_roots(roots)?.len())?;
        (usage.projection_files, usage.projection_bytes) = self.images.projection_usage()?;
        Ok(usage)
    }

    /// Reclaim unreferenced local pool revisions and content objects.
    ///
    /// Catalog tags, containers and sandbox leases pin their revisions. Interrupted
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
        self.ensure_no_retired_instances()?;
        let catalog = self.catalog()?;
        let instances = self.all()?;
        let mut roots: BTreeSet<_> = self
            .local_pool_roots(&catalog, &instances)?
            .into_iter()
            .collect();
        self.add_local_roots(&mut roots, extra_roots)?;
        self.prune_pool_roots(roots, options)
    }

    /// Reclaim the pool using `roots` plus mandatory leases; catalog tags and container
    /// instances are not added implicitly. An owner with a separate durable
    /// catalog uses this so build/intermediate entries cannot pin old revisions.
    /// Handles without a local revision are ignored.
    pub fn prune_images_with_exact_roots(
        &self,
        roots: &[String],
        options: &PoolPruneOptions,
    ) -> anyhow::Result<PoolPruneReport> {
        let _guard = self.lock()?;
        self.ensure_no_retired_instances()?;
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
        roots: BTreeSet<String>,
        options: &PoolPruneOptions,
    ) -> anyhow::Result<PoolPruneReport> {
        let roots: Vec<_> = roots.into_iter().collect();
        let mut report = self.images.prune_pool(&roots, options)?;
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

    /// Verify content reachable from the catalog, containers and sandbox pins.
    ///
    /// Remote-only images without local objects are skipped; a local root with a
    /// missing revision or corrupt object fails the operation.
    pub fn verify_images(&self) -> anyhow::Result<PoolVerifyReport> {
        let _guard = self.lock()?;
        self.ensure_no_retired_instances()?;
        let catalog = self.catalog()?;
        let instances = self.all()?;
        let roots = self.local_pool_roots(&catalog, &instances)?;
        self.images.verify_pool(&self.images.pinned_roots(roots)?)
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
        Image {
            reference: reference.into(),
            id: digest.clone(),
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
