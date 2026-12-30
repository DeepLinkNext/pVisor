use crate::session::index::SessionIndexStore;

use super::fixtures::*;
use super::support::*;

#[tokio::test]
async fn story_snapshot_reflects_applied_turns() {
    let sink = RecordingSink::new();
    let dir = tempfile::tempdir().unwrap();
    let engine = test_engine(sink.clone(), dir.path()).await;
    let ctx = test_context();
    engine
        .apply(
            &ctx,
            Event::Request(RequestEvent {
                path: "/v1/chat/completions".into(),
                method: "POST".into(),
                url: None,
                body_bytes: 12,
                user_content: Some("hello".into()),
                body_json: None,
                semantic: None,
                model_rewritten: false,
                headers: vec![],
            }),
        )
        .await
        .unwrap();
    flush_engine(&engine).await;

    let snap = engine.story_snapshot(&ctx.story).await.unwrap();
    assert_eq!(snap.story_id.as_str(), ctx.story_id().as_str());
    assert_eq!(snap.turns.len(), 1);
    assert_eq!(snap.turns[0].user.as_ref().unwrap().text, "hello");
}

#[tokio::test]
async fn restart_recovers_active_stories_from_the_trace_alone() {
    let sink = RecordingSink::new();
    let dir = tempfile::tempdir().unwrap();
    let engine = test_engine(sink.clone(), dir.path()).await;
    let ctx = test_context();
    engine
        .apply(
            &ctx,
            Event::Request(RequestEvent {
                path: "/v1/chat/completions".into(),
                method: "POST".into(),
                url: None,
                body_bytes: 12,
                user_content: Some("hello".into()),
                body_json: None,
                semantic: None,
                model_rewritten: false,
                headers: vec![],
            }),
        )
        .await
        .unwrap();
    flush_engine(&engine).await;
    engine.shutdown().await.unwrap();

    assert!(!dir.path().join(".capture/story_snapshots.json").exists());
    let restarted = test_engine(RecordingSink::new(), dir.path()).await;
    let story = restarted.story_snapshot(&ctx.story).await.unwrap();
    assert_eq!(story.turns.len(), 1);
    assert_eq!(story.turns[0].user.as_ref().unwrap().text, "hello");
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_drains_spawned_apply_to_trace() {
    let sink = RecordingSink::new();
    let dir = tempfile::tempdir().unwrap();
    let engine = test_engine(sink.clone(), dir.path()).await;
    let ctx = test_context();
    engine.spawn_apply(
        ctx,
        Event::Request(RequestEvent {
            path: "/v1/chat/completions".into(),
            method: "POST".into(),
            url: None,
            body_bytes: 12,
            user_content: Some("queued hello".into()),
            body_json: None,
            semantic: None,
            model_rewritten: false,
            headers: vec![],
        }),
    );

    engine.shutdown().await.unwrap();

    let records =
        crate::engine::read_capture_records(&dir.path().join(".capture/events.trace.jsonl"))
            .unwrap();
    let story = crate::engine::rebuild_session_story("sess-1", "run-test", &records);
    assert_eq!(
        story.turns[0].user.as_ref().map(|b| b.text.as_str()),
        Some("queued hello")
    );
}

#[tokio::test]
async fn flush_persists_dirty_session_index() {
    let sink = RecordingSink::new();
    let dir = tempfile::tempdir().unwrap();
    let engine = test_engine(sink.clone(), dir.path()).await;
    let ctx = test_context();
    engine
        .apply(
            &ctx,
            Event::Request(RequestEvent {
                path: "/v1/chat/completions".into(),
                method: "POST".into(),
                url: None,
                body_bytes: 12,
                user_content: Some("ping".into()),
                body_json: None,
                semantic: None,
                model_rewritten: false,
                headers: vec![],
            }),
        )
        .await
        .unwrap();
    engine.flush().await.unwrap();

    let index = SessionIndexStore::load(dir.path()).unwrap();
    assert_eq!(index.sessions.len(), 1);
    assert_eq!(index.sessions[0].session_id, "sess-1");
    assert!(index.sessions[0].active);
}

#[tokio::test]
async fn flush_drains_spawned_apply_without_sleep() {
    let sink = RecordingSink::new();
    let dir = tempfile::tempdir().unwrap();
    let engine = test_engine(sink.clone(), dir.path()).await;
    let ctx = test_context();
    engine.spawn_apply(
        ctx,
        Event::Request(RequestEvent {
            path: "/v1/chat/completions".into(),
            method: "POST".into(),
            url: None,
            body_bytes: 12,
            user_content: Some("queued ping".into()),
            body_json: None,
            semantic: None,
            model_rewritten: false,
            headers: vec![],
        }),
    );

    engine.flush().await.unwrap();

    let records = sink.drain();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].payload["user_content"].as_str(),
        Some("queued ping")
    );
}
