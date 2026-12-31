//! Gateway status and aggregate network counters.

use pvisor_overlaynet::api::{InterceptionCoverage, InterceptionObservation};
use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use pvisor_overlaynet::api::{InterceptionMetrics, InterceptionProfile, InterceptionSnapshot};

#[derive(Clone)]
pub struct AdminState {
    pub listen: String,
    pub admin_listen: String,
    pub started_at: String,
    pub active_requests: Arc<std::sync::atomic::AtomicUsize>,
    pub interception_metrics: InterceptionMetrics,
}

#[derive(Serialize)]
pub struct StatusResponse {
    pub listen: String,
    pub admin: String,
    pub started_at: String,
    pub active_requests: usize,
    pub interception: InterceptionProfile,
    pub interception_metrics: InterceptionSnapshot,
}

pub fn admin_router(state: AdminState) -> Router {
    Router::new()
        .route("/admin/status", get(status_handler))
        .with_state(state)
}

async fn status_handler(State(st): State<AdminState>) -> Json<StatusResponse> {
    Json(StatusResponse {
        listen: st.listen.clone(),
        admin: st.admin_listen.clone(),
        started_at: st.started_at.clone(),
        active_requests: st
            .active_requests
            .load(std::sync::atomic::Ordering::Relaxed),
        interception: InterceptionProfile::explicit_proxy(),
        interception_metrics: st.interception_metrics.snapshot(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn status_reports_both_listen_addresses() {
        let response = status_handler(State(AdminState {
            listen: "127.0.0.1:9875".into(),
            admin_listen: "127.0.0.1:9876".into(),
            started_at: "2026-07-31T00:00:00Z".into(),
            active_requests: Arc::new(std::sync::atomic::AtomicUsize::new(3)),
            interception_metrics: InterceptionMetrics::default(),
        }))
        .await;

        assert!(
            serde_json::to_value(&response.0)
                .unwrap()
                .get("sessions")
                .is_none()
        );
        assert_eq!(response.0.listen, "127.0.0.1:9875");
        assert_eq!(response.0.admin, "127.0.0.1:9876");
        assert_eq!(response.0.active_requests, 3);
        assert!(
            response.0.interception.strength
                != pvisor_overlaynet::api::InterceptionStrength::NonBypassable
        );
        assert_eq!(
            response.0.interception_metrics,
            InterceptionSnapshot::default()
        );
    }
}
