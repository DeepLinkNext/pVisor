//! Best-effort peer identification outside the forwarding path.

use std::collections::HashSet;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::injection::host_identity::machine_fingerprint_for_client;
use crate::injection::peer::resolve_peer_client;
use crate::runtime::session_env::read_root_session;

use super::storage::{CaptureRoute, trajectory_session_dir};

/// Only sessions outside the active capture root use a sidecar.
pub const SESSION_CLIENT_META_FILENAME: &str = "session-meta.yaml";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionClientMeta {
    pub peer: String,
    pub peer_port: u16,
    pub pid: u32,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_fp: Option<String>,
}

fn finalize_client_meta(mut meta: SessionClientMeta, peer: SocketAddr) -> SessionClientMeta {
    if meta.machine_fp.is_none() {
        let pid = (meta.pid > 0).then_some(meta.pid);
        meta.machine_fp = Some(machine_fingerprint_for_client(peer, pid));
    }
    meta
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionMetaFile {
    client: SessionClientMeta,
}

pub fn session_client_meta_path(storage: &Path, agent_id: &str, session_id: &str) -> PathBuf {
    storage
        .join(super::path::session_filename_stem(agent_id))
        .join(super::path::session_filename_stem(session_id))
        .join(SESSION_CLIENT_META_FILENAME)
}

pub fn session_client_meta_path_in_dir(session_dir: &Path) -> PathBuf {
    session_dir.join(SESSION_CLIENT_META_FILENAME)
}

pub fn load_session_client_meta(path: &Path) -> Result<Option<SessionClientMeta>> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let file: SessionMetaFile =
        serde_yaml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    Ok(Some(file.client))
}

pub fn write_session_client_meta(path: &Path, meta: &SessionClientMeta) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = SessionMetaFile {
        client: meta.clone(),
    };
    let yaml = serde_yaml::to_string(&file).context("serialize session-meta.yaml")?;
    fs::write(path, yaml).with_context(|| format!("write {}", path.display()))
}

fn is_capture_active(storage: &Path, route: &CaptureRoute) -> bool {
    read_root_session(storage)
        .as_deref()
        .zip(route.root_session.as_deref())
        .is_some_and(|(a, b)| a == b)
}

/// Records client metadata once per session (best-effort; ignores lookup failures).
pub struct SessionClientRegistry {
    recorded: Mutex<HashSet<String>>,
    cached: Mutex<std::collections::HashMap<String, Option<SessionClientMeta>>>,
    lookup_slots: std::sync::Arc<tokio::sync::Semaphore>,
}
impl Default for SessionClientRegistry {
    fn default() -> Self {
        Self {
            recorded: Mutex::default(),
            cached: Mutex::default(),
            lookup_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(4)),
        }
    }
}

impl SessionClientRegistry {
    /// Only cached metadata is returned on the request path. Filesystem access,
    /// process discovery and fingerprinting all run off the async executor.
    /// The first request may omit client metadata; forwarding never waits for it.
    pub fn cached_or_schedule(
        self: &std::sync::Arc<Self>,
        storage: &Path,
        agent_id: &str,
        route: &CaptureRoute,
        peer: SocketAddr,
    ) -> Option<SessionClientMeta> {
        let key = format!("{}|{agent_id}|{}", storage.display(), route.seq_key());
        let owner = self.clone();
        let storage = storage.to_path_buf();
        let agent_id = agent_id.to_owned();
        let route = route.clone();
        self.schedule_lookup(key, move || owner.ensure(&storage, &agent_id, &route, peer))
    }

    fn schedule_lookup(
        self: &std::sync::Arc<Self>,
        key: String,
        lookup: impl FnOnce() -> Option<SessionClientMeta> + Send + 'static,
    ) -> Option<SessionClientMeta> {
        let mut cache = self.cached.lock().ok()?;
        if let Some(meta) = cache.get(&key) {
            return meta.clone();
        }
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let permit = self.lookup_slots.clone().try_acquire_owned().ok()?;
        // None means pending or completed without metadata. Do not repeatedly
        // spawn probes for the same session after a timeout or lookup failure.
        cache.insert(key.clone(), None);
        drop(cache);
        let owner = self.clone();
        runtime.spawn_blocking(move || {
            let _permit = permit;
            let meta = lookup();
            if let Ok(mut cache) = owner.cached.lock() {
                cache.insert(key, meta);
            }
        });
        None
    }

    pub fn ensure(
        &self,
        storage: &Path,
        agent_id: &str,
        route: &CaptureRoute,
        peer: SocketAddr,
    ) -> Option<SessionClientMeta> {
        let session_dir = trajectory_session_dir(storage, agent_id, route);
        let path = session_client_meta_path_in_dir(&session_dir);
        let persist = !is_capture_active(storage, route);
        if persist && let Ok(Some(existing)) = load_session_client_meta(&path) {
            return Some(finalize_client_meta(existing, peer));
        }

        let key = format!("{}|{agent_id}|{}", storage.display(), route.seq_key());
        {
            let guard = self.recorded.lock().ok()?;
            if guard.contains(&key) {
                return None;
            }
        }

        let meta = match resolve_peer_client(peer) {
            Ok(Some(m)) => Some(m),
            Ok(None) => {
                tracing::debug!(
                    target: "pvisor_gateway",
                    %peer,
                    session_id = %route.session_id,
                    "session client: no process found for peer port"
                );
                None
            }
            Err(e) => {
                tracing::warn!(
                    target: "pvisor_gateway",
                    %peer,
                    session_id = %route.session_id,
                    "session client lookup failed: {e:#}"
                );
                None
            }
        };

        let Some(meta) = meta else {
            self.recorded.lock().ok()?.insert(key);
            return None;
        };

        let meta = finalize_client_meta(meta, peer);

        if persist && write_session_client_meta(&path, &meta).is_err() {
            return None;
        }

        self.recorded.lock().ok()?.insert(key);
        tracing::debug!(
            target: "pvisor_gateway",
            peer = %meta.peer,
            pid = meta.pid,
            session_id = %route.session_id,
            command = %meta.command,
            "session client recorded"
        );
        Some(meta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[rstest::rstest]
    fn poisoned_lookup_cache_does_not_schedule_or_return_cached_metadata() {
        let registry = std::sync::Arc::new(SessionClientRegistry::default());
        assert!(
            std::panic::catch_unwind(|| {
                let _guard = registry.cached.lock().unwrap();
                panic!("injected lookup cache failure");
            })
            .is_err()
        );
        assert!(
            registry
                .schedule_lookup("key".into(), || panic!("must not probe"))
                .is_none()
        );
        assert_eq!(registry.lookup_slots.available_permits(), 4);
    }

    #[rstest::rstest]
    fn poisoned_recorded_registry_does_not_probe_or_persist() {
        let dir = tempfile::tempdir().unwrap();
        let registry = SessionClientRegistry::default();
        assert!(
            std::panic::catch_unwind(|| {
                let _guard = registry.recorded.lock().unwrap();
                panic!("injected recorded registry failure");
            })
            .is_err()
        );
        let route = CaptureRoute {
            root_session: None,
            session_id: "s".into(),
            storage_session_id: "s".into(),
            subagent_id: None,
        };
        assert!(
            registry
                .ensure(
                    dir.path(),
                    "a",
                    &route,
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
                )
                .is_none()
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn session_meta_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-meta.yaml");
        let meta = SessionClientMeta {
            peer: "127.0.0.1:54321".into(),
            peer_port: 54321,
            pid: 4242,
            command: "python3 agent.py --verbose".into(),
            machine_fp: Some("abc123".into()),
        };
        write_session_client_meta(&path, &meta).unwrap();
        let loaded = load_session_client_meta(&path).unwrap().unwrap();
        assert_eq!(loaded, meta);
    }

    #[test]
    fn active_capture_does_not_trust_legacy_child_or_write_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path();
        std::fs::create_dir_all(storage.join(".capture")).unwrap();
        std::fs::write(storage.join(".capture/run_session"), "sess-a").unwrap();
        std::fs::write(
            storage.join(".capture/run_child.yaml"),
            "pid: 4242\ncommand: stale\n",
        )
        .unwrap();

        let registry = SessionClientRegistry::default();
        let peer = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let route = CaptureRoute {
            root_session: Some("sess-a".into()),
            session_id: "sess-a".into(),
            storage_session_id: "sess-a".into(),
            subagent_id: None,
        };
        assert!(registry.ensure(storage, "agent", &route, peer).is_none());
        assert!(
            !session_client_meta_path_in_dir(&storage.join("agent/sess-a")).exists(),
            "capture run should not write session-meta.yaml"
        );
    }
}

#[cfg(test)]
mod background_lookup_tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    fn meta() -> SessionClientMeta {
        SessionClientMeta {
            peer: "127.0.0.1:1234".into(),
            peer_port: 1234,
            pid: 42,
            command: "agent".into(),
            machine_fp: Some("known".into()),
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn blocked_lookup_does_not_block_request_or_duplicate_work() {
        let registry = Arc::new(SessionClientRegistry::default());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        assert!(
            registry
                .schedule_lookup("session".into(), move || {
                    let _ = started_tx.send(());
                    release_rx
                        .recv_timeout(std::time::Duration::from_secs(2))
                        .unwrap();
                    Some(meta())
                })
                .is_none()
        );
        started_rx.await.unwrap();
        assert!(
            registry
                .schedule_lookup("session".into(), || panic!("duplicate lookup"))
                .is_none()
        );
        // A current-thread runtime is still responsive while discovery is blocked.
        tokio::task::yield_now().await;
        release_tx.send(()).unwrap();
        let value = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Some(value) =
                    registry.schedule_lookup("session".into(), || panic!("cache miss"))
                {
                    break value;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(value, meta());
    }
    #[tokio::test]
    async fn concurrent_probes_are_bounded_and_slots_are_released() {
        let registry = Arc::new(SessionClientRegistry::default());
        let count = Arc::new(AtomicUsize::new(0));
        let mut release = Vec::new();
        for i in 0..4 {
            let (tx, rx) = std::sync::mpsc::channel();
            release.push(tx);
            let count = count.clone();
            assert!(
                registry
                    .schedule_lookup(i.to_string(), move || {
                        count.fetch_add(1, Ordering::SeqCst);
                        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
                        None
                    })
                    .is_none()
            );
        }
        assert!(
            registry
                .schedule_lookup("overflow".into(), || panic!("unbounded probe"))
                .is_none()
        );
        for tx in release {
            tx.send(()).unwrap();
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while registry.lookup_slots.available_permits() != 4 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 4);
        assert!(
            registry
                .schedule_lookup("0".into(), || panic!("failed probe retried"))
                .is_none()
        );
        assert!(!registry.cached.lock().unwrap().contains_key("overflow"));
    }
}
