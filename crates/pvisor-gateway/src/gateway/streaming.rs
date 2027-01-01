//! Backpressured SSE delivery and protocol conversion.

use axum::body::Body;
use axum::http::HeaderMap;
use axum::response::Response;
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::Value;
use tokio_stream::wrappers::ReceiverStream;

use super::identity::{Call, ModelEventKind};
use super::reasoning::ReasoningCacheHandle;
use crate::conversion::StreamTranslator;
use crate::model_wait::{ModelResponseStream, ModelStreamEvent};

const STREAM_CLIENT_QUEUE: usize = 16;

fn body_item(item: ModelStreamEvent) -> Option<Result<Bytes, std::io::Error>> {
    match item {
        ModelStreamEvent::Chunk(data) => Some(data.map_err(std::io::Error::other)),
        ModelStreamEvent::Flush(ack) => {
            let _ = ack.send(());
            None
        }
    }
}

pub(super) fn request_wants_stream(body: Option<&Value>) -> bool {
    body.and_then(|v| v.get("stream"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub(super) fn should_stream_to_client(headers: &HeaderMap, requested: bool) -> bool {
    requested
        || headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("text/event-stream"))
}

pub(super) fn streaming_llm_response(
    builder: axum::http::response::Builder,
    mut stream: ModelResponseStream,
    mut stop: tokio::sync::watch::Receiver<()>,
    mut call: Call,
    mut translator: Option<StreamTranslator>,
    cache: Option<ReasoningCacheHandle>,
) -> anyhow::Result<Response> {
    let (tx, rx) = tokio::sync::mpsc::channel(STREAM_CLIENT_QUEUE);
    // A flush marker acknowledges ordered consumption by the HTTP writer, not a TCP ACK.
    let body = ReceiverStream::new(rx).filter_map(|item| std::future::ready(body_item(item)));
    let response = builder.body(Body::from_stream(body))?;
    call.phase = "stream_interrupted";
    tokio::spawn(async move {
        loop {
            let event = tokio::select! {
                _ = tx.closed() => {
                    return call.disconnected();
                },
                _ = stop.changed() => return,
                item = stream.next() => item,
            };
            let output = match event {
                None => break,
                Some(flush @ ModelStreamEvent::Flush(_)) => flush,
                Some(ModelStreamEvent::Chunk(Err(error))) => {
                    let _ = send_event(&tx, &mut stop, ModelStreamEvent::Chunk(Err(error))).await;
                    return;
                }
                Some(ModelStreamEvent::Chunk(Ok(chunk))) => {
                    call.bytes_received = call.bytes_received.saturating_add(chunk.len());
                    let chunk = match &mut translator {
                        None => chunk,
                        Some(t) => match t.forward_chunk(chunk) {
                            Ok(bytes) if bytes.is_empty() => continue,
                            Ok(bytes) => bytes,
                            Err(error) => {
                                let message = format!("stream translation failed: {error:#}");
                                let _ = send_event(
                                    &tx,
                                    &mut stop,
                                    ModelStreamEvent::Chunk(Err(message)),
                                )
                                .await;
                                return;
                            }
                        },
                    };
                    ModelStreamEvent::Chunk(Ok(chunk))
                }
            };
            if send_event(&tx, &mut stop, output).await.is_err() {
                if tx.is_closed() {
                    return call.disconnected();
                }
                return;
            }
        }
        if let Some(mut t) = translator.take() {
            let tail = match t.finish_stream() {
                Ok(bytes) => bytes,
                Err(error) => {
                    let message = format!("finish stream translation: {error:#}");
                    let _ = send_event(&tx, &mut stop, ModelStreamEvent::Chunk(Err(message))).await;
                    return;
                }
            };
            if !tail.is_empty()
                && send_event(&tx, &mut stop, ModelStreamEvent::Chunk(Ok(tail)))
                    .await
                    .is_err()
            {
                return;
            }
            if let Some(cache) = cache {
                let (ids, reasoning) = t.drain_reasoning_snapshot();
                if !ids.is_empty() && !reasoning.is_empty() {
                    cache.remember(&ids, &reasoning);
                }
            }
        }
        call.complete(ModelEventKind::StreamComplete);
    });
    Ok(response)
}

async fn send_event(
    tx: &tokio::sync::mpsc::Sender<ModelStreamEvent>,
    stop: &mut tokio::sync::watch::Receiver<()>,
    event: ModelStreamEvent,
) -> Result<(), ()> {
    tokio::select! {
        _ = stop.changed() => Err(()),
        result = tx.send(event) => result.map_err(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stream_request_enables_passthrough() {
        let body = serde_json::json!({"model":"m","stream":true,"messages":[]});
        assert!(should_stream_to_client(
            &HeaderMap::new(),
            request_wants_stream(Some(&body))
        ));
    }

    #[test]
    fn sse_response_enables_passthrough() {
        let mut h = HeaderMap::new();
        h.insert("content-type", "text/event-stream".parse().unwrap());
        assert!(should_stream_to_client(&h, false));
    }

    #[tokio::test]
    async fn batch_ack_is_emitted_by_body_consumption_in_queue_order() {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (ack, mut drained) = tokio::sync::oneshot::channel();
        tx.send(ModelStreamEvent::Chunk(Ok(Bytes::from_static(b"first"))))
            .await
            .unwrap();
        tx.send(ModelStreamEvent::Flush(ack)).await.unwrap();
        drop(tx);
        let mut body =
            ReceiverStream::new(rx).filter_map(|item| std::future::ready(body_item(item)));
        assert_eq!(
            body.next().await.unwrap().unwrap(),
            Bytes::from_static(b"first")
        );
        assert!(matches!(
            drained.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(body.next().await.is_none());
        drained.await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_interrupts_a_backpressured_sender() {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        tx.send(ModelStreamEvent::Chunk(Ok(Bytes::new())))
            .await
            .unwrap();
        let (stop_tx, mut stop) = tokio::sync::watch::channel(());
        stop_tx.send(()).unwrap();
        let result = tokio::time::timeout(
            Duration::from_millis(100),
            send_event(&tx, &mut stop, ModelStreamEvent::Chunk(Ok(Bytes::new()))),
        )
        .await
        .unwrap();
        assert!(result.is_err());
    }
}
