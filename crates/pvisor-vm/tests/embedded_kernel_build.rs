//! Exercise build-time kernel generation for both product targets on any host.
#[cfg(feature = "init-blob")]
#[path = "../build_init.rs"]
mod build_init;
#[path = "../build_kernel.rs"]
mod build_kernel;
