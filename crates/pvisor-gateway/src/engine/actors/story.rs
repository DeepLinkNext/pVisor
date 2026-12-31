//! Story state and I/O, owned by the per-story scheduler.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use pvisor_core::trace::{TraceEntry, TraceFile};

use super::super::wire::{LocalStoryCommand, StoryReply};
use crate::sink::CaptureEventObserver;

/// Dependencies shared by story scheduling owners.
#[derive(Clone)]
pub(crate) struct StoryActorDeps {
    pub sink: Arc<dyn CaptureEventObserver>,
    pub storage: Arc<PathBuf>,
    pub recording: Option<TraceFile>,
    pub index: crate::session::index::SessionIndexHandle,
    requests: Arc<std::sync::Mutex<HashMap<(String, String), String>>>,
}

impl StoryActorDeps {
    pub fn new(
        sink: Arc<dyn CaptureEventObserver>,
        storage: Arc<PathBuf>,
        recording: Option<TraceFile>,
        index: crate::session::index::SessionIndexHandle,
    ) -> Self {
        Self {
            sink,
            storage,
            recording,
            index,
            requests: Default::default(),
        }
    }

    pub(crate) fn remember_request(&self, event: &TraceEntry, call: Option<&str>) -> Result<()> {
        if event.name() == "llm.request"
            && let Some(call) = call
        {
            self.requests
                .lock()
                .map_err(|_| anyhow::anyhow!("capture request registry mutex poisoned"))?
                .insert((event.trace_id.clone(), call.to_owned()), event.id.clone());
        }
        Ok(())
    }
}

/// Per-story writer. Only committed identities survive the request.
pub(crate) struct StoryActor {
    deps: StoryActorDeps,
    seen: HashSet<String>,
}

impl StoryActor {
    pub fn new(deps: StoryActorDeps, seen: HashSet<String>) -> Self {
        Self { deps, seen }
    }

    pub(crate) async fn handle(&mut self, cmd: LocalStoryCommand) -> Result<StoryReply> {
        match cmd {
            LocalStoryCommand::Flush => {}
            LocalStoryCommand::Snapshot { scope } => {
                let file = self
                    .deps
                    .recording
                    .clone()
                    .context("story snapshot requires recorded capture")?;
                let story = tokio::task::spawn_blocking(move || {
                    super::super::egress::recorded_story(&file, scope.context)
                })
                .await??;
                return Ok(StoryReply::Snapshot { story });
            }
            LocalStoryCommand::PersistRecord { record: rec, scope } => {
                let story = scope.context;
                let call = rec.call_id.clone();
                let dependency = if rec.kind == "llm.request" {
                    rec.parent_call_id.clone()
                } else {
                    call.clone()
                };
                let mut event = rec.into_event(story.clone())?;
                let cause = {
                    let requests =
                        self.deps.requests.lock().map_err(|_| {
                            anyhow::anyhow!("capture request registry mutex poisoned")
                        })?;
                    dependency
                        .and_then(|call| requests.get(&(event.trace_id.clone(), call)).cloned())
                };
                if let Some(cause) = cause {
                    event.caused_by.push(cause);
                }
                if self.seen.contains(&event.id) {
                    return Ok(StoryReply::Ack);
                }
                if let Some(file) = self.deps.recording.clone() {
                    let saved = event.clone();
                    tokio::task::spawn_blocking(move || file.append(saved))
                        .await?
                        .context("capture commit")?;
                } else {
                    // The causal reference was attached after encoding.
                    event.validate()?;
                }
                self.seen.insert(event.id.clone());
                self.deps.remember_request(&event, call.as_deref())?;
                self.deps
                    .index
                    .observe_content(&event, &story, &event.data.payload["content"])?;
                let observer = Arc::clone(&self.deps.sink);
                let storage = self.deps.storage.clone();
                let observed = tokio::task::spawn_blocking(move || {
                    if let Err(error) = observer.observe(&event) {
                        tracing::warn!("post-commit capture observer failed: {error:#}");
                        crate::dead_letter::append_trajectory_dead_letter(
                            storage.as_path(),
                            &story.agent_id,
                            &story.route.session_id,
                            story.route.root_session.as_deref(),
                            &[event],
                            &error.to_string(),
                        )?;
                    }
                    Ok::<_, anyhow::Error>(())
                })
                .await;
                if let Err(error) = observed
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result)
                {
                    tracing::warn!("post-commit observer diagnostics failed: {error:#}");
                }
            }
        }
        Ok(StoryReply::Ack)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::root_request(None)]
    #[case::child_request(Some("parent"))]
    #[tokio::test]
    async fn poisoned_request_registry_rejects_before_commit(#[case] parent: Option<&str>) {
        let dir = tempfile::tempdir().unwrap();
        let journal = TraceFile::open(&dir.path().join("events.trace.jsonl")).unwrap();
        let index = crate::session::index::SessionIndexStore::open(dir.path()).unwrap();
        let deps = StoryActorDeps::new(
            Arc::new(crate::sink::NoopCaptureObserver::new()),
            Arc::new(dir.path().to_path_buf()),
            Some(journal.clone()),
            index.clone_handle(),
        );
        assert!(
            std::panic::catch_unwind(|| {
                let _guard = deps.requests.lock().unwrap();
                panic!("injected request registry failure");
            })
            .is_err()
        );
        let context = crate::engine::StoryContext::from_route(
            crate::session::storage::CaptureRoute {
                root_session: Some("run".into()),
                session_id: "s".into(),
                storage_session_id: "run".into(),
                subagent_id: None,
            },
            "a",
        );
        let mut actor = StoryActor::new(deps, HashSet::new());
        let record = serde_json::from_value(serde_json::json!({
            "kind": "llm.request", "event_id": "fixed", "payload": {},
            "call_id": "c", "parent_call_id": parent
        }))
        .unwrap();
        let command = LocalStoryCommand::persist_record(
            super::super::super::wire::StoryScope { context },
            record,
        );
        for _ in 0..2 {
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                actor.handle(command.clone()),
            )
            .await
            .unwrap();
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("request registry mutex poisoned")
            );
        }
        assert!(journal.records().unwrap().is_empty());
        assert!(actor.seen.is_empty());
    }
}
