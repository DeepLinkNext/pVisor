//! Authorize model requests and forward them through the selected protocol bridge.

use anyhow::Context;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use pvisor_core::{ModelCallRequest, SessionId};
use pvisor_overlaynet::api::ForwardingHeaders;
use serde_json::Value;

use super::action::{GatewayAction, authorize_action, authorize_upstream_path};
use super::auth::apply_upstream_headers;
use super::common::{model_access_policy, response_builder};
use super::identity::{Call, ModelEventKind, extract_claude_agent_id};
use super::models_list::build_models_response;
use super::router::resolve_route;
use super::state::GatewayState;
use super::streaming::{request_wants_stream, should_stream_to_client, streaming_llm_response};
use super::upstream::prepare_upstream_body;
use crate::config::{effective_provider, resolve_upstream_url};
use crate::conversion::{
    MAX_REQUEST_BODY_BYTES, MAX_RESPONSE_BODY_BYTES, ProtocolBridge, translate_error_for_bridge,
    translate_response_for_bridge,
};
use crate::model_wait::{PendingModelWait, unless_stopped};
use crate::understanding::understand_request_value;

async fn read_request_body(body: Body, limit: usize) -> Result<Bytes, (StatusCode, String)> {
    let mut stream = body.into_data_stream();
    let mut bytes = BytesMut::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "failed to read LLM request body".to_owned(),
            )
        })?;
        if chunk.len() > limit - bytes.len() {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("LLM request body exceeds {limit} bytes"),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes.freeze())
}

pub(super) async fn forward(
    state: &GatewayState,
    req: Request,
    session_id: &str,
) -> anyhow::Result<Response> {
    let (parts, body) = req.into_parts();
    if ForwardingHeaders::is_websocket_upgrade(&parts.headers) {
        return Ok((
            StatusCode::NOT_IMPLEMENTED,
            "WebSocket transport is not supported by the Gateway; use HTTPS",
        )
            .into_response());
    }
    let cfg = &state.config;
    // A model name in an administrative request is not a model grant.
    let (protocol, path_model) = match authorize_action(&parts.method, &parts.uri, &parts.headers) {
        Ok(GatewayAction::ModelsList) => {
            return Ok(axum::Json(build_models_response(cfg)).into_response());
        }
        Ok(GatewayAction::ModelRequest {
            protocol,
            path_model,
        }) => (protocol, path_model),
        Err(reason) => return Ok((StatusCode::FORBIDDEN, reason).into_response()),
    };
    let body = match read_request_body(body, MAX_REQUEST_BODY_BYTES).await {
        Ok(body) => body,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    let json = serde_json::from_slice::<Value>(&body).ok();
    let body_model = json.as_ref().and_then(|v| v.get("model")?.as_str());
    if let (Some(path_model), Some(body_model)) = (path_model, body_model)
        && body_model.strip_prefix("models/").unwrap_or(body_model) != path_model
    {
        return Ok((
            StatusCode::FORBIDDEN,
            "request body model conflicts with the model API path",
        )
            .into_response());
    }
    let client_model = path_model.or(body_model).unwrap_or("_unknown").to_owned();
    let client_stream = request_wants_stream(json.as_ref());
    let path = parts.uri.path();
    let stream_request = client_stream
        || path
            .trim_end_matches('/')
            .ends_with(":streamGenerateContent");
    let resolved = resolve_route(&cfg.models, &client_model)?;
    let route = resolved.route;
    let upstream_model = resolved.upstream_model;
    let bridge = ProtocolBridge::needed(protocol, route);
    let upstream_protocol = bridge.upstream_protocol(protocol);
    let provider = effective_provider(route, upstream_protocol);
    let mut call = Call::start(&parts.headers, state.model_events.clone());
    let upstream_path = bridge.upstream_path(path, &upstream_model, stream_request)?;
    let upstream_path =
        authorize_upstream_path(&upstream_path, upstream_protocol, &upstream_model)?;
    let mut upstream_url = resolve_upstream_url(route, &upstream_path, upstream_protocol)?;
    if stream_request
        && bridge.needs_request_translation()
        && upstream_protocol == crate::protocol::ProtocolKind::Gemini
    {
        upstream_url.query_pairs_mut().append_pair("alt", "sse");
    } else if let Some(q) = parts.uri.query() {
        upstream_url.set_query(Some(q));
    }

    let model_request = ModelCallRequest {
        session_id: state.root_session.clone().map(SessionId::new),
        execution_id: state
            .execution_id
            .clone()
            .map(pvisor_core::ExecutionId::new),
        call_id: call.call_id.clone(),
        client_model: client_model.clone(),
        upstream_model: upstream_model.clone(),
        provider: provider.as_str().to_string(),
        protocol: protocol.as_str().to_string(),
        upstream_host: upstream_url.host_str().unwrap_or_default().to_string(),
    };
    let decision = pvisor_core::ControlRequest::Model {
        policy: &model_access_policy(cfg),
        request: &model_request,
    }
    .decide(state.control_controller.as_ref())
    .context("authorize model call")?;
    if !decision.is_allowed() {
        call.phase = "model_denied";
        return Ok((
            StatusCode::FORBIDDEN,
            format!(
                "pvisor-gateway gateway: pVisor denied model `{client_model}` ({})",
                decision.reason.code()
            ),
        )
            .into_response());
    }

    // A client can partition its tool cache, never its host authorization.
    let cache = (bridge == ProtocolBridge::ResponsesToCompletions).then(|| {
        let agent = extract_claude_agent_id(&parts.headers);
        state.reasoning_cache.scoped(
            agent.as_deref().unwrap_or_default(),
            session_id,
            provider.as_str(),
            &upstream_url[..url::Position::AfterPath],
        )
    });
    let mut semantic = if bridge.needs_request_translation() && !body.is_empty() {
        Some(understand_request_value(
            protocol,
            json.as_ref().context("invalid model request")?,
        )?)
    } else {
        None
    };
    if let Some(payload) = &mut semantic {
        payload.request.model = Some(client_model.clone());
        payload.request.stream = stream_request;
    }
    let upstream_body = prepare_upstream_body(
        &body,
        semantic.as_ref(),
        resolved.model_rewritten && (path_model.is_none() || body_model.is_some()),
        &upstream_model,
        bridge,
        cache.as_ref(),
    )?;
    drop((semantic, json, body));
    call.phase = "authentication_failed";
    let request = state
        .client
        .request(parts.method, upstream_url)
        .body(upstream_body);
    let upstream_req = apply_upstream_headers(request, &parts.headers, route, upstream_protocol)?;

    // Only authorized requests with resolved credentials may reserve a wait.
    call.phase = "model_wait_entry_failed";
    let mut wait = PendingModelWait::reserve(state.model_wait.as_ref(), model_request)?;
    if let Some(wait) = &mut wait {
        wait.enter(state.stop.clone()).await?;
    }
    call.phase = "upstream_connect_failed";
    let send = async { upstream_req.send().await.context("upstream request") };
    let sent = if wait.is_some() {
        unless_stopped(state.stop.clone(), send).await
    } else {
        send.await
    };
    let mut upstream = match sent {
        Ok(response) => response,
        Err(error) => {
            if let Some(wait) = &mut wait {
                wait.before_delivery(state.stop.clone()).await?;
            }
            return Err(error);
        }
    };
    call.phase = "upstream_read_failed";
    let status = upstream.status();
    let headers = std::mem::take(upstream.headers_mut());
    // Supplier errors are buffered even when the client requested SSE.
    if status.is_success() && should_stream_to_client(&headers, client_stream) {
        let stream = upstream.bytes_stream().boxed();
        let stream = match wait {
            Some(wait) => wait.prepare_stream(stream, state.stop.clone()).await?,
            None => crate::model_wait::plain_stream(stream),
        };
        let translator = crate::conversion::StreamTranslator::new(bridge, protocol, &client_model);
        let builder = response_builder(
            status,
            &headers,
            bridge
                .needs_response_translation()
                .then_some("text/event-stream"),
            &call,
        );
        return streaming_llm_response(
            builder,
            stream,
            state.stop.clone(),
            call,
            translator,
            cache,
        );
    }
    let read = read_response_body_limited(upstream, MAX_RESPONSE_BODY_BYTES);
    let read = if let Some(wait) = &mut wait {
        let result = unless_stopped(state.stop.clone(), read).await;
        wait.before_delivery(state.stop.clone()).await?;
        result
    } else {
        read.await
    };
    let bytes = read?;
    call.phase = "response_translation_failed";
    let (body, rewritten) = if status.is_success() && !bridge.needs_response_translation() {
        let value: Value = serde_json::from_slice(&bytes)?;
        let object = value
            .as_object()
            .context("LLM response must be a JSON object")?;
        let key = if protocol == crate::protocol::ProtocolKind::Gemini {
            "usageMetadata"
        } else {
            "usage"
        };
        if let Some(usage) = object.get(key) {
            crate::usage::parse_semantic_usage(usage)?;
        }
        (bytes, false)
    } else if status.is_success() {
        let response = translate_response_for_bridge(bridge, &bytes, protocol, &client_model)?;
        (response.body, true)
    } else {
        let error = translate_error_for_bridge(bridge, &bytes, status)?;
        let rewritten = error != bytes;
        (error, rewritten)
    };
    let builder = response_builder(
        status,
        &headers,
        rewritten.then_some("application/json"),
        &call,
    );
    let response = builder.body(Body::from(body))?;
    call.complete(ModelEventKind::Response);
    Ok(response.into_response())
}

async fn read_response_body_limited(
    response: reqwest::Response,
    limit: usize,
) -> anyhow::Result<Bytes> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        anyhow::bail!("upstream response body exceeds {limit} bytes");
    }
    let mut body = BytesMut::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("read upstream response body")?;
        anyhow::ensure!(
            chunk.len() <= limit - body.len(),
            "upstream response body exceeds {limit} bytes"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn request_body_limit_and_read_failure_release_the_upload() {
        let limit = Duration::from_secs(5);
        for oversized in [false, true] {
            let (sender, receiver) = tokio::sync::mpsc::channel(2);
            sender.send(Ok(Bytes::from_static(b"ab"))).await.unwrap();
            sender
                .send(if oversized {
                    Ok(Bytes::from_static(b"cde"))
                } else {
                    Err(std::io::Error::other("injected upload failure"))
                })
                .await
                .unwrap();
            let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receiver));
            let response = tokio::time::timeout(limit, read_request_body(body, 4))
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(
                response.0,
                if oversized {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                }
            );
            tokio::time::timeout(limit, sender.closed()).await.unwrap();
        }
        let chunks = futures_util::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"ab")),
            Ok(Bytes::from_static(b"cd")),
        ]);
        assert_eq!(
            tokio::time::timeout(limit, read_request_body(Body::from_stream(chunks), 4))
                .await
                .unwrap()
                .unwrap(),
            b"abcd"[..]
        );
    }
}
