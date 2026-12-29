//! Ordered, lazy-initialized mirrors of one immutable publication.
use super::{
    location::Repository,
    storage::{Storage, StoredObject},
};
use anyhow::{Context, ensure};
use std::{
    ops::Range,
    sync::Mutex,
    time::{Duration, Instant},
};

pub(super) const MAX_MIRRORS: usize = 8;
const EXECUTION: Duration = Duration::from_secs(5);
const TOTAL: Duration = Duration::from_secs(30);

pub(crate) struct Mirrors {
    sources: Vec<(String, Mutex<Option<Storage>>)>,
    pid: u32,
}

pub(crate) fn validate(locations: &[String]) -> anyhow::Result<()> {
    ensure!(
        !locations.is_empty() && locations.len() <= MAX_MIRRORS,
        "require 1..=8 ordered repositories"
    );
    let publication = locations[0]
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    ensure!(
        publication.len() == 64 && publication.bytes().all(|b| b.is_ascii_hexdigit()),
        "mirrors require a pinned publication SHA-256"
    );
    for (index, location) in locations.iter().enumerate() {
        ensure!(
            location.trim_end_matches('/').rsplit('/').next() == Some(publication),
            "mirrors must pin the same publication"
        );
        ensure!(!locations[..index].contains(location), "duplicate mirror");
        validate_root(location)?;
    }
    Ok(())
}

pub(crate) fn validate_root(location: &str) -> anyhow::Result<()> {
    Repository::parse(location).map(|_| ())
}

pub(crate) fn open(location: &str) -> anyhow::Result<Storage> {
    Repository::parse(location)?.open(true)
}

impl Mirrors {
    pub(super) fn new(locations: &[String]) -> anyhow::Result<Self> {
        validate(locations)?;
        Ok(Self {
            pid: std::process::id(),
            sources: locations
                .iter()
                .map(|s| (s.clone(), Mutex::new(None)))
                .collect(),
        })
    }

    pub(super) fn read(
        &self,
        key: &str,
        range: Option<Range<u64>>,
        limit: usize,
        mut valid: impl FnMut(&[u8]) -> anyhow::Result<()>,
    ) -> anyhow::Result<StoredObject> {
        self.try_sources(key, |storage, budget| {
            let object = storage
                .read_timed(key, range.clone(), limit, budget)?
                .context("missing repository object")?;
            valid(&object.bytes)?;
            Ok(Some(object))
        })?
        .context("missing repository object")
    }

    pub(super) fn read_versioned<T>(
        &self,
        key: &str,
        range: Option<Range<u64>>,
        limit: usize,
        mut decode: impl FnMut(StoredObject) -> anyhow::Result<T>,
    ) -> anyhow::Result<Option<T>> {
        self.try_sources(key, |storage, budget| {
            // Local reads synthesize an ETag; remote reads carry the service token.
            let object = if storage.is_local() {
                storage.read_versioned(key, range.clone(), limit, Ok)?
            } else {
                storage.read_timed(key, range.clone(), limit, budget)?
            };
            object.map(&mut decode).transpose()
        })
    }

    fn try_sources<T>(
        &self,
        key: &str,
        mut read: impl FnMut(&Storage, Duration) -> anyhow::Result<Option<T>>,
    ) -> anyhow::Result<Option<T>> {
        ensure!(
            self.pid == std::process::id(),
            "reopen mirror client after fork"
        );
        let deadline = Instant::now() + TOTAL;
        let mut errors = Vec::new();
        for (location, slot) in &self.sources {
            let now = Instant::now();
            if now >= deadline {
                errors.push("mirror read deadline exhausted".into());
                break;
            }
            let source_deadline = deadline.min(now + EXECUTION);
            let result = (|| {
                let storage = {
                    let mut slot = slot
                        .lock()
                        .map_err(|_| anyhow::anyhow!("mirror initialization lock poisoned"))?;
                    match slot.as_ref() {
                        Some(storage) => storage.clone(),
                        None => slot.insert(open(location)?).clone(),
                    }
                };
                let budget = source_deadline.saturating_duration_since(Instant::now());
                ensure!(!budget.is_zero(), "mirror read deadline exhausted");
                read(&storage, budget)
            })();
            match result {
                Ok(Some(object)) => return Ok(Some(object)),
                Ok(None) => {}
                Err(error) => errors.push(format!("{location}: {error:#}")),
            }
        }
        if errors.is_empty() {
            Ok(None)
        } else {
            anyhow::bail!("all pinned mirrors failed for {key}: {}", errors.join("; "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    fn versioned_read_falls_back_after_one_source_budget_and_keeps_local_etag() {
        // The TCP handshake succeeds, but the first source never sends headers.
        let stalled = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let directory = tempfile::tempdir().unwrap();
        let hash = "a".repeat(64);
        let local = directory.path().join(&hash);
        std::fs::create_dir(&local).unwrap();
        std::fs::write(local.join("HEAD.json"), b"current").unwrap();
        let mirrors = Mirrors::new(&[
            format!("http://{}/{hash}", stalled.local_addr().unwrap()),
            format!("file://{}", local.display()),
        ])
        .unwrap();
        let started = Instant::now();
        let object = mirrors
            .read_versioned("HEAD.json", None, 64, Ok)
            .unwrap()
            .unwrap();
        assert!(started.elapsed() < EXECUTION * 2);
        stalled.set_nonblocking(true).unwrap();
        stalled.accept().unwrap();
        assert_eq!(object.bytes, b"current");
        assert_eq!(object.version.e_tag, Some(super::super::hash(b"current")));
    }

    #[rstest::rstest]
    fn missing_versions_are_optional_but_verified_content_is_required() {
        let directory = tempfile::tempdir().unwrap();
        let mut roots = Vec::new();
        for name in ["primary", "fallback"] {
            let root = directory.path().join(name).join("a".repeat(64));
            std::fs::create_dir_all(&root).unwrap();
            roots.push(format!("file://{}", root.display()));
        }
        let mirrors = Mirrors::new(&roots).unwrap();
        assert!(
            mirrors
                .read_versioned("absent", None, 8, Ok)
                .unwrap()
                .is_none()
        );
        assert!(mirrors.read("absent", None, 8, |_| Ok(())).is_err());
        for (root, value) in roots.iter().zip(["bad", "good"]) {
            let path = std::path::Path::new(root.strip_prefix("file://").unwrap());
            std::fs::write(path.join("data"), value).unwrap();
        }
        let object = mirrors
            .read("data", None, 8, |bytes| {
                ensure!(bytes == b"good", "corrupt");
                Ok(())
            })
            .unwrap();
        assert_eq!(object.bytes, b"good");
    }

    #[test]
    fn mirror_contract_pins_versions_bounds_sources_and_survives_handoff() {
        let hash = "a".repeat(64);
        let roots = vec![
            format!("https://cdn.example/{hash}"),
            format!("s3://images/{hash}"),
        ];
        validate(&roots).unwrap();
        let local = format!("file:///tmp/cache/{hash}");
        let cloud = format!("gs://images/{hash}");
        assert!(
            !super::super::client::ClientBinding::repository(&local, &[])
                .unwrap()
                .needs_read_bridge()
                .unwrap()
        );
        assert!(
            super::super::client::ClientBinding::repository(&local, &[cloud])
                .unwrap()
                .needs_read_bridge()
                .unwrap()
        );
        let mut inherited = Mirrors::new(&roots).unwrap();
        inherited.pid = std::process::id().wrapping_add(1);
        assert!(
            inherited
                .read("format.json", None, 1024, |_| Ok(()))
                .err()
                .unwrap()
                .to_string()
                .contains("after fork")
        );
        assert!(validate(&[]).is_err());
        assert!(validate(&[roots[0].clone(), roots[0].clone()]).is_err());
        assert!(
            validate(&[
                roots[0].clone(),
                format!("https://other.example/{}", "b".repeat(64))
            ])
            .is_err()
        );
        assert!(validate(&[format!("https://user:placeholder@cdn.example/{hash}")]).is_err());
        let too_many: Vec<_> = (0..9)
            .map(|i| format!("https://mirror-{i}.example/{hash}"))
            .collect();
        assert!(validate(&too_many).is_err());
        let client = super::super::CacheClient::from_repositories(&roots).unwrap();
        let binding = client.binding();
        assert!(binding.resolved_source().unwrap().needs_host_network());
        let mut wire = serde_json::to_value(binding).unwrap();
        assert_eq!(wire["mirrors"][0], roots[1]);
        super::super::CacheClient::from_binding(serde_json::from_value(wire.clone()).unwrap())
            .unwrap();
        wire["read_only"] = false.into();
        assert!(
            super::super::CacheClient::from_binding(serde_json::from_value(wire).unwrap()).is_err()
        );
    }
}
