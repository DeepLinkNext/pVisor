//! Historical catalog and distribution records. New workloads use ordinary images.
mod catalog;
mod registry;

pub(crate) use catalog::{LegacyCatalog, LegacyE2b, LegacyImage, validate_image_profile};
pub(crate) use registry::Registry;
