//! Report shared image usage. Periodic pruning of ordinary images requires an explicit quota.
use pvisor::docker::{PoolPruneOptions, PoolPruneReport, PoolUsage, Store};
use serde_json::{Value, json};
use std::{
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
    fn for_store(store: Store, max_bytes: Option<u64>, cache_endpoint: Option<String>) -> Self {
        let usage = store.pool_usage().ok();
        Self {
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
        }
    }

    fn run_once(&self) -> anyhow::Result<PoolPruneReport> {
        let result = if self.max_bytes.is_some() {
            self.store.prune_images(&PoolPruneOptions {
                keep_storage: self.max_bytes,
                ..Default::default()
            })
        } else {
            Ok(PoolPruneReport::default())
        };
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

/// Sample usage at startup and every six hours. Shared pruning requires a byte target.
pub(crate) fn start_image_maintenance(
    store: Store,
    max_bytes: Option<u64>,
    cache_endpoint: Option<String>,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let maintenance = Arc::new(ImageMaintenance::for_store(
        store,
        max_bytes,
        cache_endpoint,
    ));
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
    fn empty_store_sweep_is_safe_and_reports_metrics() {
        let temporary = tempfile::tempdir().unwrap();
        let images = temporary.path().join("images");
        let maintenance = ImageMaintenance::for_store(Store::open(images).unwrap(), Some(0), None);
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
mod image_tests {
    use super::*;
    use pvisor::docker::build::{BuildOptions, build};
    use std::{collections::BTreeMap, path::Path};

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
                platform: None,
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
                std::fs::File::open(platform.join("HEAD.json"))
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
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

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn bind_only_operator_selected_images_before_starting_gc() {
        use crate::daemon::contracts::{NativeRuntime, NativeRuntimeConfig, Runtime};
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let source = Store::open(base.join("ordinary")).unwrap();
        let image = build_image(&source, &base.join("context"));
        let images = base.join("images");
        std::fs::create_dir(&images).unwrap();
        let mut runtime = NativeRuntime::new(NativeRuntimeConfig {
            state_dir: base.join("state"),
            owner: "test-owner".into(),
            cgroup_root: base.join("groups"),
            executable: std::env::current_exe().unwrap(),
        })
        .unwrap();
        let mapping = format!("agent:v1={}", image.id);
        assert!(
            runtime
                .allow_images(&source, &[mapping.clone(), mapping.clone()])
                .is_err()
        );
        assert!(
            runtime
                .allow_images(&source, &["bad=missing".into()])
                .is_err()
        );
        runtime.allow_images(&source, &[mapping]).unwrap();
        assert!(runtime.allows_image("agent:v1"));
        assert!(!runtime.allows_image("missing"));
        assert!(!runtime.allows_image(&image.id));
        store_assert_no_copy(&source, &images, &image);
        assert!(!images.join("agent:v1.json").exists());
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn store_assert_no_copy(source: &Store, images: &Path, image: &pvisor::docker::Image) {
        assert_eq!(std::fs::read_dir(images).unwrap().count(), 0);
        source.rmi(&image.reference, true).unwrap();
        let report = source
            .prune_images(&PoolPruneOptions {
                all: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(report.removed_revisions, 0);
        source.open_image(image).unwrap();
    }

    #[test]
    fn startup_allowlist_protects_idle_revisions_from_gc() {
        let temporary = tempfile::tempdir().unwrap();
        let images = temporary.path().join("images");
        let store = Store::open(images.join("store")).unwrap();
        let image = build_image(&store, &temporary.path().join("context"));
        age_revisions(&store.image_pool_location());
        let (_, lease) = store.pin_local_image(&image.id).unwrap();
        store.rmi(&image.reference, true).unwrap();
        let maintenance = ImageMaintenance::for_store(store, Some(0), None);
        assert_eq!(maintenance.run_once().unwrap().removed_revisions, 0);
        drop(lease);
        assert_eq!(maintenance.run_once().unwrap().removed_revisions, 1);
    }

    #[test]
    fn maintenance_never_prunes_shared_images_without_a_quota() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().join("store")).unwrap();
        let image = build_image(&store, &tmp.path().join("context"));
        store.rmi(&image.reference, true).unwrap();
        age_revisions(&store.image_pool_location());
        let maintenance = ImageMaintenance::for_store(store, None, None);
        assert_eq!(maintenance.run_once().unwrap().removed_revisions, 0);
        assert_eq!(maintenance.store.pool_usage().unwrap().revisions, 1);
    }
}
