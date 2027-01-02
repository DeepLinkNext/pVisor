//! Apply verified layers under the manifest lock. A prefix is provisional until mounted.
use super::{
    ImageStore, PrefixView, PullProgress, RegistryClient, ResolvedImage, digest_hex, metadata,
    open_layer, unpack_observed,
};
use crate::image::store::{LocalStore, remove_import};
use anyhow::{Context, Result};
use std::{collections::BTreeMap, fs, ops::Range, path::Path};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use super::guest_index::Import as GuestIndex;

// Other hosts unpack the same layers without building an optional guest index.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
struct GuestIndex;

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
impl GuestIndex {
    fn new(_: bool) -> Result<Self> {
        Ok(Self)
    }
    fn record(&mut self, _: super::Change<'_>) {}
    fn reset_flat(&mut self) {}
    fn publish_flat(&mut self, _: &Path) {}
}

#[cfg(all(target_os = "linux", not(target_arch = "x86_64")))]
impl GuestIndex {
    fn save_prefix(&mut self, _: &Path) {}
    fn start_suffix(&mut self, _: &super::prefix::Prefix) {}
    fn publish_view(&mut self, _: &Path, _: &super::prefix::Prefix, _: &PrefixView) {}
}

struct Layers<'a> {
    store: &'a ImageStore,
    image: &'a ResolvedImage,
    registry: RegistryClient<'a>,
    // Only private downloads can be retired, and only after their last use.
    last_use: Option<BTreeMap<&'a str, usize>>,
    reported_prefix: usize,
    index: GuestIndex,
}

pub(super) fn extract(
    store: &ImageStore,
    image: &ResolvedImage,
    rootfs: &Path,
    progress: &mut dyn FnMut(PullProgress),
    retire_downloads: bool,
    prefix_store: Option<&LocalStore>,
) -> Result<Option<PrefixView>> {
    let mut layers = Layers::new(store, image, retire_downloads, prefix_store)?;
    #[cfg(target_os = "linux")]
    if let Some(pool) = prefix_store
        && let Some(view) = layers.try_prefix(pool, rootfs, progress)?
    {
        return Ok(Some(view));
    }
    layers.flat(rootfs, progress)?;
    Ok(None)
}

impl<'a> Layers<'a> {
    fn new(
        store: &'a ImageStore,
        image: &'a ResolvedImage,
        retire_downloads: bool,
        prefix_store: Option<&LocalStore>,
    ) -> Result<Self> {
        let disposable = retire_downloads && store.seeded_blobs.is_none();
        let last_use = disposable.then(|| {
            let mut uses = BTreeMap::new();
            for (i, layer) in image.layers.iter().enumerate() {
                if layer.digest != image.config_digest {
                    uses.insert(layer.digest.as_str(), i);
                }
            }
            uses
        });
        Ok(Self {
            store,
            image,
            registry: RegistryClient::new(
                &store.client,
                &store.blob_client,
                image.image_ref.clone(),
                store.credentials.as_ref(),
            ),
            last_use,
            reported_prefix: 0,
            index: GuestIndex::new(disposable && prefix_store.is_some())?,
        })
    }

    fn release_input(&self, index: usize) -> Result<()> {
        let digest = &self.image.layers[index].digest;
        if self
            .last_use
            .as_ref()
            .and_then(|uses| uses.get(digest.as_str()))
            == Some(&index)
        {
            let path = self
                .store
                .root
                .join("blobs/sha256")
                .join(digest_hex(digest)?);
            fs::remove_file(&path)
                .with_context(|| format!("release private OCI layer {}", path.display()))?;
        }
        Ok(())
    }

    fn apply(
        &mut self,
        indices: Range<usize>,
        destination: &Path,
        final_pass: bool,
        progress: &mut dyn FnMut(PullProgress),
    ) -> Result<()> {
        // Replaying an unmountable prefix must not duplicate any progress events.
        let mut silent = |_: PullProgress| {};
        let end = indices.end;
        for index in indices {
            let progress: &mut dyn FnMut(PullProgress) = if index < self.reported_prefix {
                &mut silent
            } else {
                &mut *progress
            };
            let layer = &self.image.layers[index];
            let blob = self.store.fetch_blob(&mut self.registry, layer, progress)?;
            progress(PullProgress::Extracting {
                digest: layer.digest.clone(),
            });
            let archive = open_layer(&blob, &layer.media_type, self.last_use.is_some())?;
            if final_pass {
                self.release_input(index)?;
            }
            unpack_observed(archive, destination, self.store.guest_image, |change| {
                self.index.record(change)
            })?;
            progress(PullProgress::LayerReady {
                digest: layer.digest.clone(),
                cached: false,
            });
        }
        if !final_pass {
            self.reported_prefix = end;
        }
        Ok(())
    }

    fn flat(&mut self, rootfs: &Path, progress: &mut dyn FnMut(PullProgress)) -> Result<()> {
        let hex = digest_hex(&self.image.prepared.digest)?;
        let partial = rootfs.with_file_name(format!(".{hex}.partial-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&partial)?;
        self.index.reset_flat();
        let result = (|| -> Result<()> {
            metadata::init_root(&partial)?;
            self.apply(0..self.image.layers.len(), &partial, true, progress)?;
            fs::rename(&partial, rootfs)?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = remove_import(&partial);
            return Err(error);
        }
        self.index.publish_flat(rootfs);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn try_prefix(
        &mut self,
        pool: &LocalStore,
        rootfs: &Path,
        progress: &mut dyn FnMut(PullProgress),
    ) -> Result<Option<PrefixView>> {
        use super::{prefix, prefix_view};
        use std::time::Instant;

        let started = Instant::now();
        if !crate::env::cache::experiment_setting(
            "PVISOR_OCI_PREFIX_REUSE",
            crate::env::os("PVISOR_OCI_PREFIX_REUSE").as_deref(),
        )? || !prefix_view::available()?
        {
            return Ok(None);
        }
        let image = self.image;
        let Some(base) = prefix::acquire(pool, &image.platform, &image.layers, |root, layers| {
            metadata::init_root(root)?;
            self.apply(0..layers.len(), root, false, progress)?;
            prefix_view::index_hardlinks(root)?;
            self.index.save_prefix(root);
            Ok(())
        })?
        else {
            return Ok(None);
        };
        let Some(view) = prefix_view::mount(&base.root, &self.store.root, rootfs)? else {
            return Ok(None);
        };
        let suffix_started = Instant::now();
        self.index.start_suffix(&base);
        if base.reused {
            for layer in &image.layers[..base.len] {
                progress(PullProgress::LayerReady {
                    digest: layer.digest.clone(),
                    cached: true,
                });
            }
        } else {
            for index in 0..self.reported_prefix {
                self.release_input(index)?;
            }
        }
        self.apply(base.len..image.layers.len(), rootfs, true, progress)?;
        crate::util::write_private_json(
            &self.store.root.join("prefix-import.json"),
            &serde_json::json!({
                "key": base.key,
                "layers": base.len,
                "reused": base.reused,
                "acquire_and_mount_ms": (suffix_started - started).as_millis(),
                "suffix_apply_ms": suffix_started.elapsed().as_millis(),
            }),
        )?;
        self.index.publish_view(rootfs, &base, &view);
        Ok(Some(view))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::oci::{Descriptor, ImageReference, PreparedImage};
    use sha2::{Digest, Sha256};

    #[rstest::rstest]
    #[case::private_download(true)]
    #[case::retained_download(false)]
    fn flat_replay_reports_each_layer_once_and_respects_last_use(
        #[case] retire: bool,
    ) -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = ImageStore::new(Some(temp.path().to_owned()))?;
        let archive = [0u8; 1024]; // Empty tar: two end-of-archive blocks.
        let hex = crate::util::encode_hex(&Sha256::digest(archive));
        let path = store.root.join("blobs/sha256").join(&hex);
        fs::write(&path, archive)?;
        let layer = Descriptor {
            digest: format!("sha256:{hex}"),
            media_type: "application/vnd.oci.image.layer.v1.tar".into(),
            size: Some(archive.len() as u64),
            platform: None,
        };
        let image = ResolvedImage {
            prepared: PreparedImage {
                rootfs: temp.path().join("root"),
                digest: format!("sha256:{}", "a".repeat(64)),
                env: BTreeMap::new(),
                entrypoint: vec![],
                cmd: vec![],
            },
            reference: "example.invalid/image".into(),
            image_ref: ImageReference::parse("example.invalid/image")?,
            config_digest: format!("sha256:{}", "b".repeat(64)),
            #[cfg(target_os = "linux")]
            platform: "linux/amd64".into(),
            layers: vec![layer.clone(), layer],
        };
        let mut layers = Layers::new(&store, &image, retire, None)?;
        let mut events = Vec::new();
        let mut report = |event| events.push(event);
        layers.apply(0..1, temp.path(), false, &mut report)?;
        layers.apply(0..1, temp.path(), true, &mut report)?;
        assert!(path.exists());
        layers.apply(1..2, temp.path(), true, &mut report)?;
        assert_eq!(path.exists(), !retire);
        assert!(matches!(
            events.as_slice(),
            [
                PullProgress::Verifying { .. },
                PullProgress::Extracting { .. },
                PullProgress::LayerReady { cached: false, .. },
                PullProgress::Verifying { .. },
                PullProgress::Extracting { .. },
                PullProgress::LayerReady { cached: false, .. },
            ]
        ));
        Ok(())
    }
}
