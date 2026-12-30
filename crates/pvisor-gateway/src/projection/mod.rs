//! Capture eligibility filters.
//!
//! Canonical events remain the capture contract.

mod policy;

pub use policy::should_skip_record;
