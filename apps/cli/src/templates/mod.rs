//! Prepared VM images shared by image commands and sandbox deployments.
mod catalog;
mod prepare;
mod registry;

pub(crate) use catalog::{
    E2bTemplate, ENVD_TOKEN_ENV, PreparedCatalog, PreparedImage, cpu_quota, validate_argv_env,
    validate_image_profile, validate_resources,
};
pub(crate) use prepare::PrepareImage;
pub(crate) use registry::Registry;

pub(crate) const DEFAULT_IMAGES: &str = ".pvisor/images";
