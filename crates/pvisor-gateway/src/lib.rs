//! Authorized model routing and protocol conversion without local transcript storage.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod config;
pub mod conversion;
mod gateway;
pub mod injection;
pub mod llm;
pub mod model_wait;
pub mod protocol;
pub mod provider;
pub mod runtime;
pub mod understanding;
pub mod usage;

pub use gateway::models_list;
pub use gateway::{
    serve, serve_with_listeners_and_shutdown, serve_with_runtime_control, serve_with_shutdown,
    serve_with_shutdown_and_ready,
};

pub use gateway::{ModelEvent, ModelEventKind};
