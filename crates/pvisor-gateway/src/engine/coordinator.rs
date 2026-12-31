//! Capture coordinator: one bounded scheduling owner per story.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;

use super::actors::{SessionActor, StoryActor, StoryActorDeps};
use super::apply_queue::ApplyDispatcher;
use super::prepare::CapturePreparer;
use super::story::{Story, StoryContext};
use super::wire::{LocalStoryCommand, StoryReply, StoryScope, run_main_route};
use super::{CallContext, Event};
use crate::dead_letter;
use crate::session::index::SessionIndexHandle;
use crate::sink::{CaptureEventObserver, CaptureOutput};
use crate::subagent_link::spawn_link_backfill_record;
use pvisor_core::trace::TraceFile;

pub(crate) struct CaptureRuntimeInner {
    preparer: CapturePreparer,
    // Enrichment is synchronous. Never hold this lock over a trace write or
    // a cross-story dispatch; the registry cannot become a scheduling cycle.
    run: Mutex<SessionActor>,
    shutdown: tokio::sync::Mutex<()>,
    pub(crate) story_deps: StoryActorDeps,
}

/// Each story owner performs preparation, recording and index updates in
/// FIFO order. Direct apply, async capture and read/barrier commands share it.
#[derive(Clone)]
pub struct CaptureRuntime {
    inner: Arc<CaptureRuntimeInner>,
    apply_dispatcher: ApplyDispatcher,
}

impl CaptureRuntime {
    /// Start live capture, share a recording or open the standalone trace.
    /// Writer startup failure returns an error before rebuilding projections.
    /// Initialization failure can leave newly created files on disk.
    pub async fn new(
        sink: Arc<dyn CaptureEventObserver>,
        index: SessionIndexHandle,
        storage: Arc<PathBuf>,
    ) -> Result<Self> {
        let recording = match sink.output() {
            CaptureOutput::Shared(file) => Some(file),
            CaptureOutput::Live => None,
            CaptureOutput::Local => Some(TraceFile::open(
                &storage.join(".capture/events.trace.jsonl"),
            )?),
        };
        let inner = Arc::new(CaptureRuntimeInner {
            preparer: CapturePreparer {
                storage: Arc::clone(&storage),
            },
            run: Mutex::new(SessionActor::new()),
            shutdown: tokio::sync::Mutex::new(()),
            story_deps: StoryActorDeps::new(sink, storage, recording, index),
        });
        let apply_dispatcher = ApplyDispatcher::new(Arc::clone(&inner))?;
        let runtime = Self {
            inner,
            apply_dispatcher,
        };
        runtime.restore_capture_state().await?;
        Ok(runtime)
    }

    #[cfg(test)]
    pub(crate) fn dispatcher_for_test(&self) -> &ApplyDispatcher {
        &self.apply_dispatcher
    }

    /// Restore only index and correlation state, not conversation bodies.
    async fn restore_capture_state(&self) -> Result<()> {
        let Some(file) = self.inner.story_deps.recording.clone() else {
            return Ok(());
        };
        let deps = self.inner.story_deps.clone();
        let stories = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut stories = HashMap::<String, HashSet<String>>::new();
            deps.index.clear_for_rebuild()?;
            file.visit(|record| {
                let event = record.event;
                if !crate::record::is_capture_event(&event) {
                    return Ok(());
                }
                let data = crate::record::capture_observation(&event)?;
                let key = data.story.story_id.as_str();
                if stories.len() >= super::apply_queue::MAX_RETAINED_STORIES
                    && !stories.contains_key(key)
                {
                    anyhow::bail!("capture retained story budget exhausted");
                }
                deps.index
                    .observe_content(&event, &data.story, &data.content)?;
                deps.remember_request(&event, data.correlation.call_id.as_deref())?;
                stories.entry(key.to_owned()).or_default().insert(event.id);
                Ok(())
            })?;
            Ok(stories)
        })
        .await??;
        self.apply_dispatcher.restore_workers(stories)
    }

    /// Non-blocking, bounded admission. Queue acceptance is not durable
    /// acceptance. Rejection records
    /// a capture gap, with best-effort bounded dead-letter reporting.
    pub fn spawn_apply(&self, ctx: impl Into<Arc<CallContext>>, event: Event) {
        self.apply_dispatcher.enqueue(ctx.into(), event);
    }

    /// Backpressured admission to the same FIFO as `spawn_apply`. Once admitted,
    /// dropping this future does not cancel the owned capture session.
    pub async fn apply(&self, ctx: &CallContext, event: Event) -> Result<()> {
        self.apply_dispatcher
            .apply(Arc::new(ctx.clone()), event)
            .await
    }

    /// Retry retained prepared input through the same bounded owner without
    /// re-running enrichment. Stamping preserves the original retry identity.
    pub(crate) async fn apply_prepared_record(
        &self,
        story: StoryContext,
        record: crate::record::CaptureRecord,
    ) -> Result<()> {
        let story_id = story.story_id.as_str().to_string();
        let command = LocalStoryCommand::persist_record(StoryScope { context: story }, record);
        story_reply_ack(self.apply_dispatcher.command(&story_id, command).await?)
    }

    /// Drain accepted capture work and rejected-event diagnostics queued before
    /// the writer marker, even with other runtime clones alive. Diagnostic
    /// completion is not fsync durability and excludes rejected/late diagnostics.
    pub async fn shutdown(self) -> Result<()> {
        // Once polled, shutdown owns its cleanup even if the caller cancels the
        // wait. Dropping a JoinHandle detaches rather than aborts this drain.
        tokio::spawn(async move {
            let _shutdown = self.inner.shutdown.lock().await;
            let drained = self.apply_dispatcher.shutdown().await;
            // Publish the index even when another story reported a gap.
            let indexed = self.inner.story_deps.index.flush_if_dirty();
            drained?;
            indexed?;
            Ok(())
        })
        .await?
    }

    /// Barrier behind accepted sessions, including the backfills they await. This
    /// is not a fence against producers that continue admitting new work.
    /// Rejected-event diagnostics use a separate writer; shutdown, not this
    /// capture barrier, explicitly drains that writer.
    pub async fn flush(&self) -> Result<()> {
        let _shutdown = self.inner.shutdown.lock().await;
        self.apply_dispatcher.flush().await?;
        self.inner.story_deps.index.flush_if_dirty()?;
        Ok(())
    }

    /// Reconstruct this story from the recorded trace behind its FIFO barrier.
    /// Live-only capture does not retain dialogue and cannot supply a snapshot.
    pub async fn story_snapshot(&self, context: &StoryContext) -> Result<Story> {
        anyhow::ensure!(
            self.inner.story_deps.recording.is_some(),
            "story snapshot requires recorded capture"
        );
        let reply = self
            .apply_dispatcher
            .command(
                context.story_id.as_str(),
                LocalStoryCommand::Snapshot {
                    scope: StoryScope {
                        context: context.clone(),
                    },
                },
            )
            .await?;
        match reply {
            StoryReply::Snapshot { story } => Ok(story),
            StoryReply::Ack => Err(anyhow::anyhow!("unexpected ack for snapshot")),
        }
    }
}

impl CaptureRuntimeInner {
    pub(crate) async fn apply_to_story(
        &self,
        dispatcher: &ApplyDispatcher,
        story: &mut StoryActor,
        ctx: &CallContext,
        event: Event,
    ) -> Result<()> {
        let prepared = match self.preparer.prepare(&self.run, ctx, event.clone()) {
            Ok(p) => p,
            Err(e) => {
                record_dead_letter(self.story_deps.storage.as_path(), ctx, &event, &e, None);
                return Err(e);
            }
        };

        let mut backfill_error = None;
        if !prepared.backfills.is_empty() {
            let main = run_main_route(&self.run, ctx.route())?;
            let scope = StoryScope {
                context: StoryContext::from_route(main, ctx.agent_id()),
            };
            for bf in &prepared.backfills {
                let mut rec = spawn_link_backfill_record(&bf.parent_call_id, &bf.links, &ctx.call);
                crate::sink::retain_capture_content(&mut rec.payload, ctx.level);
                let cmd = LocalStoryCommand::persist_record(scope.clone(), rec);
                // Backfills flow only from subagents to the main story, never
                // the reverse. Same-owner work must not ask its own bounded FIFO.
                let reply = if &scope.context.story_id == ctx.story_id() {
                    story.handle(cmd.clone()).await
                } else {
                    dispatcher
                        .command_internal(scope.context.story_id.as_str(), cmd.clone())
                        .await
                };
                // A missing receipt is a capture gap, not merely a diagnostic.
                if let Err(error) = reply.and_then(story_reply_ack) {
                    dispatcher.record_failure(&error);
                    if let LocalStoryCommand::PersistRecord { scope, record } = &cmd
                        && let Err(dl) = dead_letter::append_prepared_dead_letter(
                            self.story_deps.storage.as_path(),
                            ctx,
                            &event,
                            &format!("{error:#}"),
                            &scope.context,
                            record,
                        )
                    {
                        // Diagnostic failure must not abandon the child's accepted session.
                        tracing::error!("prepared backfill dead letter write failed: {dl:#}");
                    }
                    tracing::warn!("spawn link backfill failed: {error:#}");
                    backfill_error.get_or_insert(error);
                }
            }
        }

        let cmd = prepared.story_cmd;
        if let Err(e) = story.handle(cmd.clone()).await.and_then(story_reply_ack) {
            let record = match cmd {
                LocalStoryCommand::PersistRecord { record, .. } => Some(*record),
                _ => None,
            };
            record_dead_letter(self.story_deps.storage.as_path(), ctx, &event, &e, record);
            return Err(e);
        }
        match backfill_error {
            Some(error) => Err(error.context("capture backfill has no receipt")),
            None => Ok(()),
        }
    }
}

pub type CaptureEngine = CaptureRuntime;

pub(crate) fn story_reply_ack(reply: StoryReply) -> Result<()> {
    match reply {
        StoryReply::Ack => Ok(()),
        StoryReply::Snapshot { .. } => Err(anyhow::anyhow!("unexpected snapshot reply")),
    }
}

fn record_dead_letter(
    storage: &Path,
    ctx: &CallContext,
    event: &Event,
    error: &anyhow::Error,
    prepared_record: Option<crate::record::CaptureRecord>,
) {
    if let Err(dl) = dead_letter::append_dead_letter_with_story(
        storage,
        ctx,
        event,
        &format!("{error:#}"),
        prepared_record,
        None,
    ) {
        tracing::error!("dead letter write failed: {dl:#}");
    }
}

#[cfg(test)]
mod reply_tests {
    use super::*;
    use crate::engine::story::{StoryId, TurnMachine};

    #[test]
    fn typed_ack_requires_an_ack_reply() {
        assert!(story_reply_ack(StoryReply::Ack).is_ok());
        let story = TurnMachine::with_context(StoryId::new("s"), "test", None).snapshot();
        let error = story_reply_ack(StoryReply::Snapshot { story }).unwrap_err();
        assert_eq!(error.to_string(), "unexpected snapshot reply");
    }
}
