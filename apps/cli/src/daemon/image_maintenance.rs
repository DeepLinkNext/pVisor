//! Automatic maintenance for the daemon's prepared image store.
use crate::daemon::contracts::PreparedCatalog;
use pvisor::docker::{PoolPruneOptions, PoolPruneReport, PoolUsage, Store};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const GC_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const ERROR_LIMIT: usize = 512;
static ACTIVE: OnceLock<Arc<ImageMaintenance>> = OnceLock::new();

struct State {
    usage: Option<PoolUsage>,
    runs: u64,
    failures: u64,
    last_started_ms: Option<u64>,
    last_finished_ms: Option<u64>,
    last_duration_ms: Option<u64>,
    last_reclaimed_bytes: u64,
    last_removed_revisions: usize,
    last_removed_objects: usize,
    last_removed_heads: usize,
    last_removed_staging: usize,
    last_removed_projections: usize,
    over_quota: bool,
    last_error: Option<String>,
}

struct CacheStats {
    endpoint: String,
    token: Option<String>,
}

struct ImageMaintenance {
    images_dir: PathBuf,
    state_dir: PathBuf,
    store: Store,
    max_bytes: Option<u64>,
    cache: Option<CacheStats>,
    state: Mutex<State>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn error_text(error: &anyhow::Error) -> String {
    let mut text = format!("{error:#}");
    if text.len() > ERROR_LIMIT {
        let end = text
            .char_indices()
            .map(|(index, character)| index + character.len_utf8())
            .take_while(|end| *end <= ERROR_LIMIT)
            .last()
            .unwrap_or(0);
        text.truncate(end);
        text.push_str("...");
    }
    text
}

impl ImageMaintenance {
    fn new(
        images_dir: PathBuf,
        state_dir: PathBuf,
        max_bytes: Option<u64>,
        cache_endpoint: Option<String>,
    ) -> anyhow::Result<Self> {
        let store = Store::open(images_dir.join("store"))?;
        let usage = store.pool_usage().ok();
        Ok(Self {
            images_dir,
            state_dir,
            store,
            max_bytes,
            cache: cache_endpoint.map(|endpoint| CacheStats {
                endpoint,
                token: std::env::var("PVISOR_CACHE_TOKEN").ok(),
            }),
            state: Mutex::new(State {
                usage,
                runs: 0,
                failures: 0,
                last_started_ms: None,
                last_finished_ms: None,
                last_duration_ms: None,
                last_reclaimed_bytes: 0,
                last_removed_revisions: 0,
                last_removed_objects: 0,
                last_removed_heads: 0,
                last_removed_staging: 0,
                last_removed_projections: 0,
                over_quota: false,
                last_error: None,
            }),
        })
    }

    fn run_once(&self) -> anyhow::Result<PoolPruneReport> {
        let result = (|| {
            let catalog = PreparedCatalog::new(self.images_dir.clone()).list()?;
            let pool = self.store.image_pool_location();
            let mut roots: BTreeSet<_> = catalog
                .into_iter()
                .filter(|(_, image)| image.cache.location == pool)
                .map(|(_, image)| image.cache.handle)
                .collect();
            roots.extend(crate::daemon::runtime::active_image_handles(
                &self.state_dir,
            )?);
            let roots: Vec<_> = roots.into_iter().collect();
            self.store.prune_images_with_exact_roots(
                &roots,
                &PoolPruneOptions {
                    all: false,
                    until: None,
                    keep_storage: self.max_bytes,
                    dry_run: false,
                },
            )
        })();
        let usage = self.store.pool_usage().ok();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.runs = state.runs.saturating_add(1);
        state.last_finished_ms = Some(now_ms());
        state.usage = usage;
        match &result {
            Ok(report) => {
                state.last_reclaimed_bytes = report.bytes_removed;
                state.last_removed_revisions = report.removed_revisions;
                state.last_removed_objects = report.removed_objects;
                state.last_removed_heads = report.removed_heads;
                state.last_removed_staging = report.removed_staging;
                state.last_removed_projections = report.removed_projections;
                state.over_quota = report.over_quota;
                state.last_error = None;
            }
            Err(error) => {
                state.failures = state.failures.saturating_add(1);
                state.last_error = Some(error_text(error));
            }
        }
        result
    }

    fn record_failure(&self, error: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.failures = state.failures.saturating_add(1);
        state.last_error = Some(error.to_owned());
    }

    fn snapshot(&self) -> Value {
        let (
            usage,
            runs,
            failures,
            started,
            finished,
            duration,
            reclaimed,
            revisions,
            objects,
            heads,
            staging,
            projections,
            over_quota,
            last_error,
        ) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.usage.clone(),
                state.runs,
                state.failures,
                state.last_started_ms,
                state.last_finished_ms,
                state.last_duration_ms,
                state.last_reclaimed_bytes,
                state.last_removed_revisions,
                state.last_removed_objects,
                state.last_removed_heads,
                state.last_removed_staging,
                state.last_removed_projections,
                state.over_quota,
                state.last_error.clone(),
            )
        };
        let cache = self.cache.as_ref().map(|cache| {
            let result =
                pvisor::cache::CacheClient::new(cache.endpoint.clone(), cache.token.clone())
                    .and_then(|client| client.request(pvisor::cache::Request::Stats));
            match result {
                Ok((pvisor::cache::Response::Stats { stats }, _)) => serde_json::from_str(&stats)
                    .unwrap_or_else(|error| json!({"error": error.to_string()})),
                Ok(_) => json!({"error": "cache endpoint returned an unexpected response"}),
                Err(error) => json!({"error": format!("{error:#}")}),
            }
        });
        json!({
            "pool": usage,
            "gc": {
                "runs": runs,
                "failures": failures,
                "last_started_unix_ms": started,
                "last_finished_unix_ms": finished,
                "last_duration_ms": duration,
                "last_reclaimed_bytes": reclaimed,
                "last_removed_revisions": revisions,
                "last_removed_objects": objects,
                "last_removed_heads": heads,
                "last_removed_staging": staging,
                "last_removed_projections": projections,
                "over_quota": over_quota,
                "last_error": last_error,
            },
            "cache": cache,
        })
    }
}

async fn run(maintenance: Arc<ImageMaintenance>) {
    let mut interval = tokio::time::interval(GC_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let started = now_ms();
        {
            let mut state = maintenance
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.last_started_ms = Some(started);
        }
        let worker = maintenance.clone();
        let result = tokio::task::spawn_blocking(move || worker.run_once()).await;
        {
            let mut state = maintenance
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.last_duration_ms = Some(now_ms().saturating_sub(started));
        }
        match result {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => maintenance.record_failure(&error_text(&error)),
            Err(error) => maintenance.record_failure(&format!("maintenance task failed: {error}")),
        }
    }
}

/// Start periodic reclamation of daemon prepared templates.
///
/// The catalog manifests under `images_dir` and the image pins of durable
/// sandbox records under `state_dir` are roots. Replacing a template therefore
/// cannot reclaim a revision still used by a running or recovering sandbox.
/// Unreferenced revisions, content objects, abandoned imports and stale
/// projections are reclaimed. `max_bytes` is a soft target for the prepared
/// store; if referenced data exceeds it the GC reports `over_quota` but does
/// not delete references. `cache_endpoint` enables optional cache-worker
/// counters in the metrics snapshot. The task runs immediately and then every
/// six hours.
pub(crate) fn start_image_maintenance(
    images_dir: PathBuf,
    state_dir: PathBuf,
    max_bytes: Option<u64>,
    cache_endpoint: Option<String>,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let maintenance = Arc::new(ImageMaintenance::new(
        images_dir,
        state_dir,
        max_bytes,
        cache_endpoint,
    )?);
    ACTIVE
        .set(maintenance.clone())
        .map_err(|_| anyhow::anyhow!("image maintenance already started"))?;
    Ok(tokio::spawn(run(maintenance)))
}

pub(crate) fn snapshot() -> Option<Value> {
    ACTIVE.get().map(|maintenance| maintenance.snapshot())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_text_truncates_at_a_character_boundary() {
        let error = anyhow::anyhow!("{}中", "a".repeat(ERROR_LIMIT - 1));
        let text = error_text(&error);
        assert!(text.is_char_boundary(text.len() - 3));
        assert!(text.ends_with("..."));
        assert!(text.len() <= ERROR_LIMIT + 3);
    }

    #[test]
    fn empty_prepared_store_sweep_is_safe_and_reports_metrics() {
        let temporary = tempfile::tempdir().unwrap();
        let images = temporary.path().join("images");
        let state = temporary.path().join("state");
        let maintenance = ImageMaintenance::new(images, state, Some(0), None).unwrap();
        let report = maintenance.run_once().unwrap();
        assert_eq!(report.removed_revisions, 0);
        assert_eq!(report.removed_objects, 0);
        let value = maintenance.snapshot();
        assert_eq!(value["gc"]["runs"], 1);
        assert_eq!(value["gc"]["failures"], 0);
        assert_eq!(value["pool"]["format"], Value::Null);
        assert_eq!(value["pool"]["total_bytes"], 0);
        assert_eq!(value["cache"], Value::Null);
    }
}

#[cfg(test)]
mod prepared_tests {
    use super::*;
    use pvisor::docker::build::{BuildOptions, build};
    use std::{collections::BTreeMap, os::unix::fs::OpenOptionsExt, path::Path};

    fn build_image(store: &Store, context: &std::path::Path) -> pvisor::docker::Image {
        std::fs::create_dir_all(context).unwrap();
        std::fs::write(context.join("payload"), b"payload").unwrap();
        std::fs::write(
            context.join("Dockerfile"),
            "FROM scratch\nCOPY payload /payload\nCMD [\"/payload\"]\n",
        )
        .unwrap();
        build(
            store,
            &BuildOptions {
                context: context.into(),
                file: context.join("Dockerfile"),
                tags: vec![],
                build_args: BTreeMap::new(),
                target: None,
                platform: Some("linux/amd64".into()),
                pull: false,
                no_cache: false,
                cpus: 1,
                memory_mib: 512,
                network: false,
                timeout: Duration::from_secs(60),
                quiet: true,
                output: None,
            },
        )
        .unwrap()
    }

    fn age_revisions(pool: &Path) {
        let old = SystemTime::now() - Duration::from_secs(48 * 60 * 60);
        for image in std::fs::read_dir(pool.join("meta")).unwrap() {
            let image = image.unwrap().path();
            for platform in std::fs::read_dir(image.join("platforms")).unwrap() {
                let platform = platform.unwrap().path();
                for revision in std::fs::read_dir(platform.join("revisions")).unwrap() {
                    let revision = revision.unwrap().path();
                    std::fs::File::open(&revision)
                        .unwrap()
                        .set_modified(old)
                        .unwrap();
                }
            }
        }
    }

    fn write_state_pin(
        state: &Path,
        name: &str,
        prepared: &crate::daemon::contracts::PreparedImage,
    ) {
        let directory = state.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join("identity.json"))
            .unwrap();
        serde_json::to_writer(&mut file, &serde_json::json!({"image": prepared})).unwrap();
        file.sync_all().unwrap();
    }

    #[test]
    fn prepared_manifest_handles_are_gc_roots() {
        let temporary = tempfile::tempdir().unwrap();
        let images = temporary.path().join("images");
        let store = Store::open(images.join("store")).unwrap();
        let image = build_image(&store, &temporary.path().join("context"));
        let prepared = crate::daemon::contracts::PreparedImage {
            rootfs: images.join("store"),
            entrypoint: vec![],
            cmd: vec![],
            env: BTreeMap::new(),
            library_dir: None,
            e2b: None,
            pooled_image: image,
            native_opensandbox: false,
            native_e2b: false,
            native_guest: false,
        };
        std::fs::write(
            images.join("keep.json"),
            serde_json::to_vec(&prepared).unwrap(),
        )
        .unwrap();
        let state = temporary.path().join("state");
        let maintenance = ImageMaintenance::new(images, state, Some(0), None).unwrap();
        let report = maintenance.run_once().unwrap();
        assert_eq!(report.removed_revisions, 0);
        let value = maintenance.snapshot();
        assert_eq!(value["gc"]["runs"], 1);
        assert!(value["pool"]["revisions"].as_u64().unwrap() >= 1);
    }

    #[test]
    fn active_sandbox_pin_prevents_reclaiming_a_replaced_template() {
        let temporary = tempfile::tempdir().unwrap();
        let images = temporary.path().join("images");
        let state = temporary.path().join("state");
        let store = Store::open(images.join("store")).unwrap();
        let image = build_image(&store, &temporary.path().join("context"));
        let prepared = crate::daemon::contracts::PreparedImage {
            rootfs: images.join("store"),
            entrypoint: vec![],
            cmd: vec![],
            env: BTreeMap::new(),
            library_dir: None,
            e2b: None,
            pooled_image: image,
            native_opensandbox: false,
            native_e2b: false,
            native_guest: false,
        };
        for image in store.images().unwrap() {
            store.rmi(&image.reference, true).unwrap();
        }
        write_state_pin(&state, "running", &prepared);
        age_revisions(&store.image_pool_location());

        let maintenance = ImageMaintenance::new(images, state.clone(), Some(0), None).unwrap();
        let report = maintenance.run_once().unwrap();
        assert_eq!(report.removed_revisions, 0);
        assert!(
            maintenance.snapshot()["pool"]["revisions"]
                .as_u64()
                .unwrap()
                >= 1
        );

        std::fs::remove_dir_all(&state).unwrap();
        let report = maintenance.run_once().unwrap();
        assert_eq!(report.removed_revisions, 1);
    }
}
