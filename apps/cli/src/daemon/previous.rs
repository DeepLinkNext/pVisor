//! On-disk compatibility for existing single-node sandboxes only.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
/// Resource and protocol metadata embedded in pre-allowlist records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LegacyE2b {
    /// Aggregate supervisor/VM CPU quota in millicores, from 10 through 8000.
    pub cpu_millis: u64,
    /// Hard supervisor/VM memory limit in bytes, including host overhead.
    pub memory_bytes: u64,
    /// Protocol version advertised to the E2B SDK.
    /// A three-component numeric version of at least 0.1.0 is required.
    pub envd_version: String,
}

/// Embedded supervisor identity, not a source of new sandbox images.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LegacyImage {
    /// Private Docker image-store directory owning the pinned image pool.
    pub rootfs: PathBuf,
    /// Historical bootstrap argv; native workloads use the request or `cmd`.
    pub entrypoint: Vec<String>,
    /// Default workload argv appended when the launch request supplies none.
    #[serde(default)]
    pub cmd: Vec<String>,
    /// Template guest environment, overridden by launch env without host inheritance.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional absolute firmware directory, retained for the lifetime of native state.
    #[serde(default)]
    pub library_dir: Option<PathBuf>,
    /// E2B resource profile. Omission selects OpenSandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2b: Option<LegacyE2b>,
    /// Pinned shared-pool image. Its projection owner lives until VM teardown;
    /// mutable registry tags are never resolved during sandbox creation.
    pub pooled_image: pvisor::docker::Image,
    /// Retired execd marker. Never reinterpret a legacy identity as native.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_opensandbox: bool,
    /// Retired envd marker.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_e2b: bool,
    /// Use the shared pvisor-init process/file engine and host protocol adapters.
    /// No execd/envd is launched. Requires a pooled image; old manifests omit it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_guest: bool,
}

use crate::sandbox_validation::{validate_argv_env, validate_resources};
impl LegacyE2b {
    pub(crate) fn validate(&self) -> Result<()> {
        let version: Vec<_> = self.envd_version.split('.').collect();
        ensure!(
            version.len() == 3
                && version.iter().all(|part| !part.is_empty()
                    && part.bytes().all(|byte| byte.is_ascii_digit())
                    && part.parse::<u32>().is_ok())
                && version
                    .iter()
                    .any(|part| part.parse::<u32>().unwrap_or(0) > 0),
            "invalid envd version"
        );
        ensure!(
            version[0].parse::<u32>()? > 0 || version[1].parse::<u32>()? > 0,
            "envd version must be at least 0.1.0"
        );
        validate_resources(self.cpu_millis, self.memory_bytes)
    }
}

pub(crate) fn validate_image_profile(image: &LegacyImage) -> Result<()> {
    ensure!(
        image.native_guest && !image.native_opensandbox && !image.native_e2b,
        "native guest requires an exclusive pooled engine profile; authorize a native image with --sandbox-image"
    );
    ensure!(
        image.entrypoint.is_empty() || image.entrypoint[0].starts_with('/'),
        "prepared guest bootstrap must be absolute"
    );
    if let Some(template) = &image.e2b {
        template.validate()?;
    }
    validate_argv_env(&image.entrypoint, &image.env)?;
    validate_argv_env(&image.cmd, &BTreeMap::new())?;
    Ok(())
}
