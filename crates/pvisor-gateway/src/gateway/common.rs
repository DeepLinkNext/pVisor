//! Shared helpers for model forwarding.

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use pvisor_core::ModelAccessPolicy;
use pvisor_overlaynet::api::ForwardingHeaders;

use super::identity::Call;
use crate::config::ProxyConfig;

pub(crate) fn model_access_policy(config: &ProxyConfig) -> ModelAccessPolicy {
    let allowed_models = config
        .models
        .iter()
        .map(|route| route.name.clone())
        .collect();
    let providers: Vec<String> = config
        .models
        .iter()
        .filter_map(|route| route.provider.clone())
        .collect();
    // If any route omits an explicit provider, keep the provider policy open.
    // An empty provider list still enforces model identity.
    let allowed_providers = if providers.len() == config.models.len() {
        providers
    } else {
        Vec::new()
    };
    ModelAccessPolicy {
        allowed_models,
        allowed_providers,
    }
}

/// Reframing invalidates the upstream length. Translation also replaces encoding and media type.
pub(super) fn response_builder(
    status: StatusCode,
    headers: &HeaderMap,
    replacement_type: Option<&'static str>,
    call: &Call,
) -> axum::http::response::Builder {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        if !ForwardingHeaders::skip_response_header_after_reframing(
            headers,
            name.as_str(),
            replacement_type.is_some(),
        ) {
            builder = builder.header(name, value);
        }
    }
    if let Some(content_type) = replacement_type {
        builder = builder.header("content-type", content_type);
    }
    builder
        .header("x-pvisor-call-id", call.call_id.as_str())
        .header("x-pvisor-trace-id", call.trace_id.as_str())
}
