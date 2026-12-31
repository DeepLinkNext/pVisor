//! Gateway sink adapter for the OverlayNet proxy server.

use async_trait::async_trait;
use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pvisor_overlaynet::api::OverlayProxy;

use pvisor_overlaynet::api::{OverlayRequestContext, OverlayServerState, OverlaySink};

use super::forward::forward;
use super::identity::{ephemeral_session_id, extract_session_from_headers};
use super::state::GatewayState;

pub(crate) fn build_router(state: GatewayState) -> Router {
    let client_token = state.client_token.clone();
    let server = OverlayServerState::new(
        state.control_controller.clone(),
        state.clone(),
        state.active_requests.clone(),
    )
    .with_resolved_address_policy(state.resolved_address_policy)
    .with_interception_metrics(state.interception_metrics.clone())
    .with_bandwidth_registry(state.bandwidth_registry.clone());
    let router = pvisor_overlaynet::api::OverlayProxy::into_router(server);
    let Some(token) = client_token else {
        return router;
    };
    router.layer(axum::middleware::from_fn(
        move |mut request: Request, next: axum::middleware::Next| {
            let token = token.clone();
            async move {
                let model_request = request.method() != axum::http::Method::CONNECT
                    && (request.uri().authority().is_none()
                        || crate::protocol::ProtocolKind::from_path(request.uri().path())
                            != crate::protocol::ProtocolKind::Unknown);
                if model_request && !super::auth::consume_local_token(request.headers_mut(), &token)
                {
                    return (
                        StatusCode::UNAUTHORIZED,
                        "Execution Gateway credential required",
                    )
                        .into_response();
                }
                next.run(request).await
            }
        },
    ))
}

#[async_trait]
impl OverlaySink for GatewayState {
    type RequestContext = ();

    fn request_context(
        &self,
        request: &Request,
    ) -> anyhow::Result<OverlayRequestContext<Self::RequestContext>> {
        let session_id =
            extract_session_from_headers(request.headers(), &self.config.session_header)
                .or_else(|| self.root_session.clone())
                .unwrap_or_else(ephemeral_session_id);
        Ok(OverlayRequestContext {
            policy: self.network_policy.clone(),
            root_session_id: self.root_session.clone(),
            execution_id: self.execution_id.clone(),
            session_id,
            sink: (),
        })
    }

    async fn handle(
        &self,
        request: Request,
        _peer: std::net::SocketAddr,
        context: &OverlayRequestContext<Self::RequestContext>,
    ) -> anyhow::Result<Response> {
        if !self.gateway_enabled {
            return Ok((
                StatusCode::BAD_REQUEST,
                "relative request requires Gateway mode",
            )
                .into_response());
        }
        forward(self, request, &context.session_id).await
    }

    fn download_wait(
        &self,
        _context: &OverlayRequestContext<Self::RequestContext>,
    ) -> anyhow::Result<Option<Box<dyn pvisor_overlaynet::api::DownloadWait>>> {
        match &self.model_wait {
            Some(lifecycle) => lifecycle.reserve_download(),
            None => Ok(None),
        }
    }

    fn accepts(&self, request: &Request) -> bool {
        self.gateway_enabled
            && crate::protocol::ProtocolKind::from_path(request.uri().path())
                != crate::protocol::ProtocolKind::Unknown
    }

    fn observe(
        &self,
        _context: &OverlayRequestContext<()>,
        _event: pvisor_overlaynet::api::ProxyEvent<'_>,
    ) {
    }
}
