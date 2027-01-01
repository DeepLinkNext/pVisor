//! Local Image Pack pool usage, mark-and-sweep reclamation and verification.
use super::{Handle, PortableCache, Storage, validate_marker};
use anyhow::{Context, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

const DEFAULT_GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// Options for local image pool reclamation.
#[derive(Clone, Debug, Default)]
pub struct PoolPruneOptions {
    /// Delete every unreferenced revision and data object, regardless of age.
    /// Requires that no pull, import or build is writing the pool.
    pub all: bool,
    /// Keep unreferenced revisions and objects younger than this duration.
    /// Ignored when `all` is set. The default is 24 hours.
    pub until: Option<Duration>,
    /// Stop deleting unreferenced objects once the pool is at most this size.
    /// Referenced objects are never deleted to satisfy this target.
    pub keep_storage: Option<u64>,
    /// Compute the report without deleting anything.
    pub dry_run: bool,
}

/// Pool bytes and object counts observed before or after reclamation.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PoolUsage {
    /// Local pool format family, absent before the first publication.
    pub format: Option<String>,
    /// Revision directories under `meta/`.
    pub revisions: usize,
    /// Mutable tag HEAD records.
    pub heads: usize,
    /// Content objects under `data/`.
    pub objects: usize,
    /// Bytes occupied by metadata objects and HEAD records.
    pub metadata_bytes: u64,
    /// Bytes occupied by content objects.
    pub data_bytes: u64,
    /// Total bytes occupied by the local pool, including the format marker.
    pub total_bytes: u64,
    /// Catalog and container references supplied to the sweep.
    pub roots: usize,
    /// When present, `roots` is a lower bound, not a complete shared-pool count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roots_warning: Option<String>,
    /// Files in obsolete writable projections.
    pub projection_files: usize,
    /// Bytes in obsolete writable projections.
    pub projection_bytes: u64,
}

/// Result of a local pool sweep.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PoolPruneReport {
    /// Whether the sweep only computed candidates.
    pub dry_run: bool,
    /// Revision directories inspected.
    pub scanned_revisions: usize,
    /// Revisions retained by references, age or the storage target.
    pub retained_revisions: usize,
    /// Revision directories eligible for deletion.
    pub candidate_revisions: usize,
    /// Revision directories deleted.
    pub removed_revisions: usize,
    /// HEAD records deleted.
    pub removed_heads: usize,
    /// Interrupted import staging directories reclaimed by the caller.
    pub removed_staging: usize,
    /// Stale writable projection directories reclaimed by the caller.
    pub removed_projections: usize,
    /// Content objects inspected.
    pub scanned_objects: usize,
    /// Content objects deleted.
    pub removed_objects: usize,
    /// Pool bytes before the sweep.
    pub bytes_before: u64,
    /// Pool bytes after the sweep, projected for a dry run.
    pub bytes_after: u64,
    /// Bytes reclaimed by this sweep, or reclaimable bytes in a dry run.
    pub bytes_removed: u64,
    /// True when the remaining pool exceeds `keep_storage`.
    pub over_quota: bool,
}

/// Result of verifying every reachable object for the supplied roots.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PoolVerifyReport {
    /// Immutable revisions verified.
    pub revisions: usize,
    /// Content objects read and checked.
    pub objects: usize,
    /// Total content bytes read.
    pub bytes: u64,
}

struct Revision {
    handle: Handle,
    path: PathBuf,
    modified: SystemTime,
    bytes: u64,
}

struct Candidate {
    revision: Revision,
    head: Option<(PathBuf, String)>,
    reclaimable: u64,
}

struct PoolObject {
    bytes: u64,
    // None protects the object. Zero means orphaned; otherwise the count of
    // oldest candidates that must be removed before this object is unreferenced.
    after: Option<usize>,
}

struct Closure {
    data: BTreeMap<String, u64>,
}

fn cache(pool: &Path) -> anyhow::Result<PortableCache> {
    let storage = Storage::Pool(Arc::new(super::super::pool::PoolStorage::open(
        pool.to_owned(),
        false,
    )?));
    Ok(PortableCache::new(storage, None, true))
}

/// Whether the local pool contains the revision named by an immutable handle.
pub(crate) fn contains_handle(pool: &Path, handle: &str) -> anyhow::Result<bool> {
    let handle = Handle::parse(handle)?;
    Ok(pool.join(handle.prefix()).is_dir())
}

fn initialized(pool: &Path) -> anyhow::Result<bool> {
    ensure!(
        !pool.join("pool-format.json").try_exists()?,
        "unsupported prerelease local pool"
    );
    let path = pool.join("format.json");
    if !path.try_exists()? {
        ensure!(
            fs::read_dir(pool)?.next().is_none(),
            "missing format.json in nonempty image pool: {}",
            pool.display()
        );
        return Ok(false);
    }
    let marker = fs::read(path).context("read image pool format")?;
    validate_marker(&marker)?;
    Ok(true)
}

fn check_component(value: &str, label: &str) -> anyhow::Result<()> {
    ensure!(
        !value.is_empty()
            && value != "."
            && value != ".."
            && !value.contains('/')
            && value.as_bytes().iter().all(|b| b.is_ascii()),
        "invalid {label} component"
    );
    Ok(())
}

fn check_hex(value: &str, label: &str) -> anyhow::Result<()> {
    ensure!(
        value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid {label}"
    );
    Ok(())
}

fn modified(path: &Path) -> SystemTime {
    fs::symlink_metadata(path)
        .and_then(|metadata| metadata.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn entries(path: &Path) -> anyhow::Result<Vec<PathBuf>> {
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let mut output = Vec::new();
    for entry in fs::read_dir(path)? {
        output.push(entry?.path());
    }
    output.sort();
    Ok(output)
}

fn tree_bytes(path: &Path) -> anyhow::Result<u64> {
    let mut bytes: u64 = 0;
    walk_files(path, |_, _, metadata| {
        bytes = bytes.saturating_add(metadata.len());
        Ok(())
    })?;
    Ok(bytes)
}

fn revisions(pool: &Path) -> anyhow::Result<Vec<Revision>> {
    let mut output = Vec::new();
    for image in entries(&pool.join("meta"))? {
        let image_key = image
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid pool image key")?
            .to_owned();
        check_hex(&image_key, "pool image key")?;
        ensure!(
            fs::symlink_metadata(&image)?.is_dir(),
            "invalid pool image entry"
        );
        for platform in entries(&image.join("platforms"))? {
            let platform_name = platform
                .file_name()
                .and_then(|name| name.to_str())
                .context("invalid pool platform")?
                .to_owned();
            check_component(&platform_name, "pool platform")?;
            ensure!(
                fs::symlink_metadata(&platform)?.is_dir(),
                "invalid pool platform entry"
            );
            for revision in entries(&platform.join("revisions"))? {
                let revision_name = revision
                    .file_name()
                    .and_then(|name| name.to_str())
                    .context("invalid pool revision")?
                    .to_owned();
                check_hex(&revision_name, "pool revision")?;
                ensure!(
                    fs::symlink_metadata(&revision)?.is_dir(),
                    "invalid pool revision entry"
                );
                ensure!(
                    fs::symlink_metadata(revision.join("COMMIT.json"))?.is_file(),
                    "pool revision has no COMMIT"
                );
                output.push(Revision {
                    bytes: tree_bytes(&revision)?,
                    handle: Handle {
                        image_key: image_key.clone(),
                        platform: platform_name.clone(),
                        revision: revision_name,
                    },
                    modified: modified(&revision),
                    path: revision,
                });
            }
        }
    }
    Ok(output)
}

fn closure(cache: &PortableCache, handle: &Handle) -> anyhow::Result<Closure> {
    let image = cache.load(handle)?;
    let data = cache
        .verified_inventory(&image, None)?
        .inventory()
        .map(|(key, length)| (key.to_owned(), length))
        .collect();
    Ok(Closure { data })
}

fn walk_files(
    root: &Path,
    mut visit: impl FnMut(&Path, &Path, fs::Metadata) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if !root.try_exists()? {
        return Ok(());
    }
    let mut pending = vec![root.to_owned()];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let child = entry.path();
            let metadata = fs::symlink_metadata(&child)?;
            if metadata.is_dir() {
                pending.push(child);
            } else {
                ensure!(metadata.is_file(), "pool contains a non-file object");
                let relative = child
                    .strip_prefix(root)?
                    .to_str()
                    .context("non-UTF-8 pool object path")?
                    .to_owned();
                visit(&child, Path::new(&relative), metadata)?;
            }
        }
    }
    Ok(())
}

/// Compute local pool usage without changing it.
pub(crate) fn usage(pool: &Path, roots: usize) -> anyhow::Result<PoolUsage> {
    let mut usage = PoolUsage {
        roots,
        ..PoolUsage::default()
    };
    if !pool.try_exists()? {
        return Ok(usage);
    }
    if !initialized(pool)? {
        return Ok(usage);
    }
    usage.format = Some("image-pack-v1".into());
    usage.revisions = revisions(pool)?.len();
    walk_files(&pool.join("meta"), |path, _, metadata| {
        if path.file_name().and_then(|name| name.to_str()) == Some("HEAD.json") {
            usage.heads += 1;
        }
        usage.metadata_bytes = usage.metadata_bytes.saturating_add(metadata.len());
        Ok(())
    })?;
    walk_files(&pool.join("data"), |_, _, metadata| {
        usage.objects += 1;
        usage.data_bytes = usage.data_bytes.saturating_add(metadata.len());
        Ok(())
    })?;
    usage.total_bytes = tree_bytes(pool)?;
    Ok(usage)
}

fn referenced(
    roots: &[String],
    revisions: &[Revision],
) -> anyhow::Result<BTreeSet<(String, String, String)>> {
    let available: BTreeSet<_> = revisions
        .iter()
        .map(|revision| {
            (
                revision.handle.image_key.clone(),
                revision.handle.platform.clone(),
                revision.handle.revision.clone(),
            )
        })
        .collect();
    let mut marked = BTreeSet::new();
    for root in roots {
        let handle = Handle::parse(root)?;
        ensure!(
            available.contains(&(
                handle.image_key.clone(),
                handle.platform.clone(),
                handle.revision.clone()
            )),
            "referenced revision is missing from the local pool: {root}"
        );
        marked.insert((handle.image_key, handle.platform, handle.revision));
    }
    Ok(marked)
}

fn mark_objects(
    cache: &PortableCache,
    objects: &mut BTreeMap<String, PoolObject>,
    revision: &Revision,
    after: Option<usize>,
) -> anyhow::Result<()> {
    let reachable = closure(cache, &revision.handle)
        .with_context(|| format!("validate pool revision {}", revision.handle.encode()))?;
    for (key, length) in reachable.data {
        let Some(object) = objects.get_mut(&key) else {
            // An absent blob frees no bytes. Protected revisions must still be complete.
            ensure!(after.is_some(), "retained pool object is missing: {key}");
            continue;
        };
        ensure!(
            object.bytes == length,
            "retained pool object is invalid: {key}"
        );
        if object.after.is_some() {
            object.after = after;
        }
    }
    Ok(())
}

/// Reclaim unreferenced revisions and content objects from a local pool.
///
/// The caller supplies every live catalog/container handle in `roots`. A
/// revision absent from `roots` is deleted only when it is older than the
/// grace period (or `all` is set), so an in-flight publication is not reaped.
/// All retained references are validated before anything is deleted;
/// malformed or corrupt metadata fails closed.
pub(crate) fn prune(
    pool: &Path,
    roots: &[String],
    options: &PoolPruneOptions,
) -> anyhow::Result<PoolPruneReport> {
    let mut report = PoolPruneReport {
        dry_run: options.dry_run,
        ..PoolPruneReport::default()
    };
    if !pool.try_exists()? {
        ensure!(roots.is_empty(), "image pool is missing");
        return Ok(report);
    }
    if !initialized(pool)? {
        ensure!(roots.is_empty(), "image pool is not initialized");
        return Ok(report);
    }
    let before = usage(pool, roots.len())?;
    report.bytes_before = before.total_bytes;
    report.scanned_objects = before.objects;
    let revisions = revisions(pool)?;
    report.scanned_revisions = revisions.len();
    let marked = referenced(roots, &revisions)?;
    let grace = options.until.unwrap_or(DEFAULT_GRACE);
    let cutoff = SystemTime::now()
        .checked_sub(grace)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let old_enough = |time: SystemTime| options.all || time <= cutoff;

    let mut heads = BTreeMap::new();
    walk_files(&pool.join("meta"), |path, _, metadata| {
        if path.file_name().and_then(|name| name.to_str()) == Some("HEAD.json") {
            let platform = path.parent().context("HEAD has no platform")?;
            let image = platform
                .parent()
                .and_then(Path::parent)
                .context("HEAD has no image directory")?;
            let image_key = image
                .file_name()
                .and_then(|n| n.to_str())
                .context("invalid HEAD image")?;
            let platform_name = platform
                .file_name()
                .and_then(|n| n.to_str())
                .context("invalid HEAD platform")?;
            let head = super::decode_head(&fs::read(path)?, image_key, platform_name)?;
            heads.insert(
                (head.image_key, head.platform, head.revision[7..].to_owned()),
                (
                    path.to_owned(),
                    metadata.len(),
                    metadata.modified()?,
                    head.publication_id,
                ),
            );
        }
        Ok(())
    })?;
    let mut objects = BTreeMap::new();
    walk_files(&pool.join("data"), |_, relative, metadata| {
        let key = format!(
            "data/{}",
            relative.to_str().context("non-UTF-8 pool object path")?
        );
        objects.insert(
            key,
            PoolObject {
                bytes: metadata.len(),
                after: old_enough(metadata.modified()?).then_some(0),
            },
        );
        Ok(())
    })?;
    let cache = cache(pool)?;
    let mut candidates = Vec::new();
    for revision in revisions {
        let key = (
            revision.handle.image_key.clone(),
            revision.handle.platform.clone(),
            revision.handle.revision.clone(),
        );
        let head = heads.remove(&key);
        if marked.contains(&key)
            || !old_enough(revision.modified)
            || head
                .as_ref()
                .is_some_and(|(_, _, time, _)| !old_enough(*time))
        {
            mark_objects(&cache, &mut objects, &revision, None)?;
        } else {
            candidates.push(Candidate {
                reclaimable: revision.bytes + head.as_ref().map_or(0, |(_, bytes, _, _)| *bytes),
                revision,
                head: head.map(|(path, _, _, publication)| (path, publication)),
            });
        }
    }
    report.candidate_revisions = candidates.len();

    // With a target, a shared blob is reclaimed only with its last candidate.
    // Without a target every candidate goes, even an unreadable stale revision.
    if options.keep_storage.is_some() {
        candidates.sort_by_key(|c| c.revision.modified);
        for (index, candidate) in candidates.iter().enumerate() {
            mark_objects(&cache, &mut objects, &candidate.revision, Some(index + 1))?;
        }
    }
    let mut remove_objects = Vec::new();
    let mut remaining = report.bytes_before;
    for (key, object) in &objects {
        match object.after {
            None => {}
            Some(0) => {
                if options.keep_storage.is_none_or(|keep| remaining > keep) {
                    remove_objects.push(key);
                    remaining = remaining.saturating_sub(object.bytes);
                }
            }
            Some(count) => candidates[count - 1].reclaimable += object.bytes,
        }
    }
    for candidate in &candidates {
        if options.keep_storage.is_some_and(|keep| remaining <= keep) {
            break;
        }
        remaining = remaining.saturating_sub(candidate.reclaimable);
        report.removed_revisions += 1;
        report.removed_heads += usize::from(candidate.head.is_some());
    }
    report.retained_revisions = report.scanned_revisions - report.removed_revisions;
    remove_objects.extend(objects.iter().filter_map(|(key, object)| {
        object
            .after
            .filter(|&n| n > 0 && n <= report.removed_revisions)
            .map(|_| key)
    }));
    report.removed_objects = remove_objects.len();
    report.bytes_removed = report.bytes_before.saturating_sub(remaining);
    report.bytes_after = remaining;
    if !options.dry_run {
        for candidate in candidates.into_iter().take(report.removed_revisions) {
            if let Some((head, publication)) = candidate.head {
                // HEAD is mutable. Do not unlink a replacement published after planning.
                let _lock = super::super::storage::lock_mutable_object(&head)?;
                let handle = &candidate.revision.handle;
                let current =
                    super::decode_head(&fs::read(&head)?, &handle.image_key, &handle.platform)?;
                ensure!(
                    current.revision[7..] == handle.revision
                        && current.publication_id == publication,
                    "image HEAD changed while pruning; retry"
                );
                fs::remove_file(head)?;
            }
            fs::remove_dir_all(candidate.revision.path)?;
        }
        for key in remove_objects {
            fs::remove_file(pool.join(key))?;
        }
        report.bytes_after = usage(pool, roots.len())?.total_bytes;
    }
    report.over_quota = options
        .keep_storage
        .is_some_and(|keep| report.bytes_after > keep);
    Ok(report)
}

pub(crate) fn verify(pool: &Path, roots: &[String]) -> anyhow::Result<PoolVerifyReport> {
    let mut report = PoolVerifyReport::default();
    if !pool.try_exists()? {
        ensure!(roots.is_empty(), "image pool is missing");
        return Ok(report);
    }
    if !initialized(pool)? {
        ensure!(roots.is_empty(), "image pool is not initialized");
        return Ok(report);
    }
    let revisions = revisions(pool)?;
    let marked = referenced(roots, &revisions)?;
    let cache = cache(pool)?;
    for revision in revisions {
        let key = (
            revision.handle.image_key.clone(),
            revision.handle.platform.clone(),
            revision.handle.revision.clone(),
        );
        if !marked.contains(&key) {
            continue;
        }
        let image = cache.load(&revision.handle)?;
        let reachable = cache.verified_inventory(&image, None)?;
        for (object, length) in reachable.inventory() {
            let bytes = cache
                .storage
                .get(object)?
                .with_context(|| format!("missing pool object {object}"))?;
            ensure!(
                bytes.len() as u64 == length,
                "pool object length mismatch: {object}"
            );
            reachable.verify(object, &bytes)?;
            report.objects += 1;
            report.bytes = report.bytes.saturating_add(bytes.len() as u64);
        }
        report.revisions += 1;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::cache::publish_local_image;
    use crate::image::oci::{ImageStore, PreparedImage};
    use std::collections::BTreeMap;

    fn publish(pool: &Path, source: &ImageStore, reference: &str, byte: u8, body: &[u8]) -> String {
        let digest = format!("sha256:{}", (byte as char).to_string().repeat(64));
        let rootfs = source.root.join("rootfs-v3/sha256").join(&digest[7..]);
        fs::create_dir_all(&rootfs).unwrap();
        if rootfs.join("file").exists() {
            assert_eq!(fs::read(rootfs.join("file")).unwrap(), body);
        } else {
            fs::write(rootfs.join("file"), body).unwrap();
        }
        publish_local_image(
            pool,
            source,
            &PreparedImage {
                rootfs,
                digest,
                env: BTreeMap::new(),
                entrypoint: vec![],
                cmd: vec![],
            },
            reference,
            "amd64",
        )
        .unwrap()
    }

    fn fixture() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        ImageStore,
        String,
        String,
    ) {
        let temporary = tempfile::tempdir().unwrap();
        let source = ImageStore::new(Some(temporary.path().join("source"))).unwrap();
        let pool = temporary.path().join("pool");
        let keep = publish(&pool, &source, "example:keep", b'a', b"keep");
        let stale = publish(&pool, &source, "example:stale", b'b', b"stale");
        (temporary, pool, source, keep, stale)
    }

    #[test]
    fn sweep_removes_only_unreferenced_revisions_and_their_objects() {
        let (_temporary, pool, _source, keep, stale) = fixture();
        let before = usage(&pool, 1).unwrap();
        assert_eq!(before.format.as_deref(), Some("image-pack-v1"));
        assert_eq!(before.revisions, 2);
        assert_eq!(before.heads, 2);

        let report = prune(
            &pool,
            std::slice::from_ref(&keep),
            &PoolPruneOptions {
                all: true,
                ..PoolPruneOptions::default()
            },
        )
        .unwrap();
        assert_eq!(report.removed_revisions, 1);
        assert_eq!(report.removed_heads, 1);
        assert!(report.removed_objects >= 1);
        let after = usage(&pool, 1).unwrap();
        assert_eq!(after.revisions, 1);
        assert_eq!(after.heads, 1);
        assert!(after.total_bytes < before.total_bytes);
        verify(&pool, std::slice::from_ref(&keep)).unwrap();

        // The removed handle is no longer addressable through the pool.
        assert!(!contains_handle(&pool, &stale).unwrap());
        assert!(contains_handle(&pool, &keep).unwrap());
    }

    #[test]
    fn dry_run_and_keep_storage_do_not_delete_referenced_data() {
        let (_temporary, pool, _source, keep, stale) = fixture();
        let before = usage(&pool, 1).unwrap();
        let dry = prune(
            &pool,
            std::slice::from_ref(&keep),
            &PoolPruneOptions {
                all: true,
                dry_run: true,
                ..PoolPruneOptions::default()
            },
        )
        .unwrap();
        assert_eq!(dry.removed_revisions, 1);
        assert_eq!(usage(&pool, 1).unwrap().revisions, 2);

        let kept = prune(
            &pool,
            std::slice::from_ref(&keep),
            &PoolPruneOptions {
                all: true,
                keep_storage: Some(before.total_bytes),
                ..PoolPruneOptions::default()
            },
        )
        .unwrap();
        assert_eq!(kept.removed_revisions, 0);
        assert_eq!(kept.retained_revisions, 2);
        assert_eq!(kept.removed_objects, 0);
        assert_eq!(kept.bytes_removed, 0);
        verify(&pool, &[keep.clone(), stale.clone()]).unwrap();
        assert_eq!(usage(&pool, 1).unwrap().revisions, 2);

        let tiny = prune(
            &pool,
            std::slice::from_ref(&keep),
            &PoolPruneOptions {
                all: true,
                keep_storage: Some(0),
                ..PoolPruneOptions::default()
            },
        )
        .unwrap();
        assert!(tiny.over_quota);
        assert_eq!(tiny.removed_revisions, 1);
        assert!(!contains_handle(&pool, &stale).unwrap());
    }

    #[rstest::rstest]
    #[case::no_limit(None)]
    #[case::below_target(Some(u64::MAX))]
    #[case::unreachable_target(Some(0))]
    fn preview_matches_sweep_including_objects_and_heads(#[case] keep_storage: Option<u64>) {
        let (_tmp, pool, _source, keep, _) = fixture();
        let roots = [keep];
        let mut options = PoolPruneOptions {
            all: true,
            keep_storage,
            dry_run: true,
            ..Default::default()
        };
        let mut preview = prune(&pool, &roots, &options).unwrap();
        assert_eq!(usage(&pool, 1).unwrap().total_bytes, preview.bytes_before);
        options.dry_run = false;
        let actual = prune(&pool, &roots, &options).unwrap();
        preview.dry_run = false;
        assert_eq!(
            serde_json::to_value(preview).unwrap(),
            serde_json::to_value(&actual).unwrap()
        );
        assert_eq!(
            actual.bytes_removed,
            actual.bytes_before - actual.bytes_after
        );
        assert_eq!(actual.over_quota, keep_storage == Some(0));
        verify(&pool, &roots).unwrap();
    }

    #[rstest::rstest]
    #[case::shared(b"keep")]
    #[case::distinct(b"other")]
    fn quota_stops_after_first_revision_and_preserves_remaining_blobs(#[case] body: &[u8]) {
        let tmp = tempfile::tempdir().unwrap();
        let source = ImageStore::new(Some(tmp.path().join("source"))).unwrap();
        let pool = tmp.path().join("pool");
        let old = publish(&pool, &source, "example:old", b'a', b"keep");
        let new = publish(&pool, &source, "example:new", b'b', body);
        let path = pool.join(Handle::parse(&old).unwrap().prefix());
        fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        let before = usage(&pool, 0).unwrap();
        let report = prune(
            &pool,
            &[],
            &PoolPruneOptions {
                all: true,
                keep_storage: Some(before.total_bytes - 1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.removed_revisions, 1);
        assert_eq!(report.retained_revisions, 1);
        assert_eq!(report.removed_objects, usize::from(body != b"keep"));
        assert!(!contains_handle(&pool, &old).unwrap());
        verify(&pool, &[new]).unwrap();
    }

    #[rstest::rstest]
    #[case::missing_inventory("objects.bin", None)]
    #[case::corrupt_inventory("objects.bin", Some(false))]
    #[case::extended_index("index.bin", Some(true))]
    fn full_checks_reject_incomplete_metadata(#[case] name: &str, #[case] append: Option<bool>) {
        use crate::image::cache::published_local_image;
        let (tmp, pool, _, keep, stale) = fixture();
        let path = pool.join(Handle::parse(&keep).unwrap().prefix()).join(name);
        if let Some(append) = append {
            let mut bytes = fs::read(&path).unwrap();
            if append {
                bytes.push(0);
            } else {
                bytes[0] ^= 1;
            }
            fs::write(path, bytes).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
        let roots = std::slice::from_ref(&keep);
        let error = verify(&pool, roots).unwrap_err();
        assert!(format!("{error:#}").contains(name), "{error:#}");
        assert!(published_local_image(&pool, "example:keep", "amd64", None).is_err());
        assert!(super::super::export_pool(&pool, &keep, &tmp.path().join("out")).is_err());
        assert!(
            prune(
                &pool,
                roots,
                &PoolPruneOptions {
                    all: true,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(contains_handle(&pool, &stale).unwrap());
    }

    #[rstest::rstest]
    fn inventory_must_match_reachable_blobs_even_with_a_valid_descriptor() {
        use super::super::{Commit, frames, hash};
        let (_tmp, pool, _, keep, _) = fixture();
        let mut handle = Handle::parse(&keep).unwrap();
        let dir = pool.join(handle.prefix());
        let mut commit: Commit =
            serde_json::from_slice(&fs::read(dir.join("COMMIT.json")).unwrap()).unwrap();
        let bytes = frames::encode(&Vec::<(String, u64)>::new()).unwrap();
        let descriptor = commit.metadata.get_mut("objects.bin").unwrap();
        descriptor.bytes = bytes.len() as u64;
        descriptor.sha256 = hash(&bytes);
        fs::write(dir.join("objects.bin"), bytes).unwrap();
        let encoded = serde_json::to_vec(&commit).unwrap();
        handle.revision = hash(&encoded)[7..].to_owned();
        fs::write(dir.join("COMMIT.json"), encoded).unwrap();
        fs::rename(dir, pool.join(handle.prefix())).unwrap();
        let error = verify(&pool, &[handle.encode()]).unwrap_err();
        assert!(
            format!("{error:#}").contains("inventory disagrees"),
            "{error:#}"
        );
    }

    #[rstest::rstest]
    fn nonempty_pool_without_format_is_not_an_empty_store() {
        let (_tmp, pool, _, keep, _) = fixture();
        fs::remove_file(pool.join("format.json")).unwrap();
        assert!(usage(&pool, 0).is_err());
        assert!(verify(&pool, &[]).is_err());
        assert!(prune(&pool, &[], &PoolPruneOptions::default()).is_err());
        assert!(contains_handle(&pool, &keep).unwrap());
    }

    #[rstest::rstest]
    fn quota_can_reclaim_an_unreferenced_revision_with_a_missing_blob() {
        let (_tmp, pool, _, keep, stale) = fixture();
        let orphan = closure(&cache(&pool).unwrap(), &Handle::parse(&stale).unwrap()).unwrap();
        fs::remove_file(pool.join(orphan.data.keys().next().unwrap())).unwrap();
        let options = PoolPruneOptions {
            all: true,
            keep_storage: Some(0),
            ..Default::default()
        };
        assert!(prune(&pool, std::slice::from_ref(&stale), &options).is_err());
        let report = prune(&pool, std::slice::from_ref(&keep), &options).unwrap();
        assert_eq!(report.removed_revisions, 1);
        assert_eq!(report.removed_objects, 0);
        assert_eq!(
            report.bytes_before - report.bytes_after,
            report.bytes_removed
        );
        verify(&pool, &[keep]).unwrap();
    }

    #[rstest::rstest]
    fn explicit_pull_cannot_reuse_a_head_with_missing_payload() {
        use crate::image::cache::published_local_image;
        let (_tmp, pool, source, keep, _) = fixture();
        let digest = format!("sha256:{}", "a".repeat(64));
        let lookup = || published_local_image(&pool, "example:keep", "amd64", Some(&digest));
        assert!(lookup().unwrap().is_some());
        let image = closure(&cache(&pool).unwrap(), &Handle::parse(&keep).unwrap()).unwrap();
        let path = pool.join(image.data.keys().next().unwrap());
        fs::remove_file(&path).unwrap();
        assert!(lookup().unwrap().is_none());
        publish(&pool, &source, "example:keep", b'a', b"keep");
        assert!(lookup().unwrap().is_some());
        verify(&pool, &[keep]).unwrap();
        let mut damaged = fs::read(&path).unwrap();
        damaged[0] ^= 1;
        fs::write(&path, damaged).unwrap();
        let changed = format!("sha256:{}", "b".repeat(64));
        assert!(
            published_local_image(&pool, "example:keep", "amd64", Some(&changed))
                .unwrap()
                .is_none()
        );
        assert!(
            lookup()
                .unwrap_err()
                .to_string()
                .contains("digest mismatch")
        );
        fs::write(path, b"").unwrap();
        assert!(lookup().is_err());
    }

    #[test]
    fn fresh_unreferenced_revisions_are_protected_by_grace() {
        let (_temporary, pool, _source, keep, stale) = fixture();
        let report = prune(
            &pool,
            std::slice::from_ref(&keep),
            &PoolPruneOptions {
                until: Some(Duration::from_secs(24 * 60 * 60)),
                ..PoolPruneOptions::default()
            },
        )
        .unwrap();
        assert_eq!(report.removed_revisions, 0);
        assert!(contains_handle(&pool, &stale).unwrap());
    }

    #[test]
    fn corrupt_referenced_revision_fails_before_any_deletion() {
        let (_temporary, pool, _source, keep, stale) = fixture();
        let root = pool.join(Handle::parse(&keep).unwrap().prefix());
        let data = root.join("manifest.json");
        let mut bytes = fs::read(&data).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&data, bytes).unwrap();
        let before = usage(&pool, 1).unwrap();
        let error = prune(
            &pool,
            std::slice::from_ref(&keep),
            &PoolPruneOptions {
                all: true,
                ..PoolPruneOptions::default()
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("validate pool revision"));
        assert_eq!(usage(&pool, 1).unwrap().total_bytes, before.total_bytes);
        assert!(contains_handle(&pool, &stale).unwrap());
    }

    #[test]
    fn missing_referenced_object_fails_before_any_deletion() {
        let (_temporary, pool, _source, keep, stale) = fixture();
        let cache = cache(&pool).unwrap();
        let closure = closure(&cache, &Handle::parse(&keep).unwrap()).unwrap();
        let object = closure.data.keys().next().unwrap();
        fs::remove_file(pool.join(object)).unwrap();
        let error = prune(
            &pool,
            std::slice::from_ref(&keep),
            &PoolPruneOptions {
                all: true,
                ..PoolPruneOptions::default()
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("retained pool object"));
        assert!(contains_handle(&pool, &stale).unwrap());
        assert!(verify(&pool, std::slice::from_ref(&keep)).is_err());
    }

    #[test]
    fn missing_referenced_revision_fails_closed() {
        let (_temporary, pool, _source, _keep, _stale) = fixture();
        let missing = format!(
            "pvisor-image-pack:v1:{}:linux/amd64:{}",
            "c".repeat(64),
            "d".repeat(64)
        );
        assert!(prune(&pool, &[missing], &PoolPruneOptions::default()).is_err());
    }
}
