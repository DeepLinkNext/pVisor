//! Self-contained immutable Image Pack publications for object storage and static mirrors.
use super::{
    location::Repository,
    portable::MAX_CONTROL,
    storage::{MAX_OBJECT, Storage},
};
use anyhow::{Context, ensure};
use std::path::Path;

pub(crate) fn validate_name(name: &str) -> anyhow::Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 128
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
        "invalid local image key"
    );
    Ok(())
}

pub(crate) fn read_repository_template(location: &str) -> anyhow::Result<Vec<u8>> {
    let storage = Repository::parse(location)?.open(true)?;
    let bytes = storage
        .read("image.json", None, MAX_CONTROL)?
        .context("repository has no complete image publication")?
        .bytes;
    // Our publisher uses the template hash as immutable directory identity.
    // Also accept externally maintained static roots without that convention.
    let name = location
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    if name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
        ensure!(
            &super::hash(&bytes)[7..] == name,
            "image publication identity mismatch"
        );
    }
    Ok(bytes)
}

pub(crate) fn read_repository_config(
    repositories: &[String],
    digest: &str,
) -> anyhow::Result<Option<Vec<u8>>> {
    let hex = crate::image::oci::digest_hex(digest)?;
    ensure!(
        !repositories.is_empty() && repositories.len() <= 8,
        "require 1..=8 repositories"
    );
    if repositories.len() > 1 {
        super::mirrors::validate(repositories)?;
    }
    let key = format!("configs/{hex}.json");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut errors = Vec::new();
    for repository in repositories {
        let result = (|| {
            let storage = super::mirrors::open(repository)?;
            let budget = deadline
                .saturating_duration_since(std::time::Instant::now())
                .min(std::time::Duration::from_secs(5));
            ensure!(!budget.is_zero(), "configuration read deadline exhausted");
            let Some(object) = storage.read_timed(&key, None, MAX_CONTROL, budget)? else {
                return Ok(None);
            };
            ensure!(
                super::hash(&object.bytes) == digest,
                "image config digest mismatch"
            );
            serde_json::from_slice::<serde_json::Value>(&object.bytes)?;
            Ok(Some(object.bytes))
        })();
        match result {
            Ok(Some(bytes)) => return Ok(Some(bytes)),
            Ok(None) => {}
            Err(error) => errors.push(format!("{error:#}")),
        }
    }
    ensure!(
        errors.is_empty(),
        "image configuration read failed: {}",
        errors.join("; ")
    );
    Ok(None)
}

pub(crate) fn publish_repository(
    source: &Path,
    destination: &str,
    template: &[u8],
) -> anyhow::Result<String> {
    validate_destination(destination)?;
    ensure!(
        !template.is_empty() && template.len() <= MAX_CONTROL,
        "invalid image template size"
    );
    let publication = &super::hash(template)[7..];
    let location = format!("{}/{publication}", destination.trim_end_matches('/'));
    let target = Repository::parse(&location)?.open(false)?;
    upload_tree(source, source, &target)?;
    // Sole visibility point: never expose a template before every dependency
    // has been acknowledged/reconciled. Repeated publication is idempotent.
    target.put_verified("image.json", template.to_vec())?;
    Ok(location)
}

pub(crate) fn validate_destination(destination: &str) -> anyhow::Result<()> {
    Repository::parse(destination)?.validate_writable()
}

fn upload_tree(root: &Path, directory: &Path, target: &Storage) -> anyhow::Result<()> {
    let mut entries = std::fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            upload_tree(root, &path, target)?;
        } else {
            ensure!(
                metadata.is_file() && metadata.len() <= MAX_OBJECT as u64,
                "invalid publication object"
            );
            let key = path
                .strip_prefix(root)?
                .to_str()
                .context("non-UTF-8 publication key")?;
            ensure!(
                key != "image.json",
                "publication source contains a visibility marker"
            );
            target.put_verified(key, std::fs::read(&path)?)?;
        }
    }
    Ok(())
}
