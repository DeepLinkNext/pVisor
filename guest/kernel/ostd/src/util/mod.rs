// SPDX-License-Identifier: MPL-2.0

//! Utility types and methods.

mod either;
pub mod id_set;
mod macros;
pub(crate) mod ops;
pub(crate) mod range_alloc;
#[cfg(any(
    ktest,
    debug_assertions,
    all(target_arch = "x86_64", feature = "cvm_guest")
))]
pub(crate) mod range_counter;

pub use either::Either;
