//! Model forwarding on top of OverlayNet.

mod action;
mod admin;
mod auth;
mod common;
mod dispatch;
mod forward;
mod identity;
mod model;
pub mod models_list;
mod reasoning;
mod router;
mod shutdown;
mod state;
mod streaming;
mod upstream;

pub use identity::{ModelEvent, ModelEventKind};
pub(crate) use reasoning::{
    MAX_REASONING_BYTES, MAX_REASONING_TOOLS, MAX_TOOL_ID_BYTES, ReasoningCacheHandle,
};
pub(crate) use state::serve_with_runtime;
pub use state::{
    serve, serve_with_listeners_and_shutdown, serve_with_runtime_control, serve_with_shutdown,
    serve_with_shutdown_and_ready,
};
