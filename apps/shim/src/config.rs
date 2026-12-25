//! Node-level shim defaults, re-read at every Create like the injection
//! catalogue: editing the file applies to the next task without a restart.
//! An absent file keeps every default; a present-but-invalid file fails
//! Create so a typo never silently widens or narrows a node's posture.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default config location; `PVISOR_SHIM_CONFIG` overrides it (tests, staging).
const DEFAULT_CONFIG_PATH: &str = "/etc/pvisor-shim/config.json";

fn config_path() -> PathBuf {
    std::env::var_os("PVISOR_SHIM_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH))
}

/// Node-wide settings; all sections optional.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct NodeConfig {
    /// VM-task defaults (feature `vm`).
    pub(crate) vm: VmNodeConfig,
}

/// VM-task node defaults. `default_network` uses the annotation's value
/// syntax (`off`, `public`, `allowlist=<entries>`) and only applies where
/// the pod sets no `io.pvisor.vm.network` annotation; `auto_expose` lets
/// the runner expose guest TCP listeners in the pod network namespace as
/// the control channel reports them; `guest_kernel` selects the embedded
/// guest kernel for VM tasks on this node.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct VmNodeConfig {
    pub(crate) default_network: Option<String>,
    pub(crate) auto_expose: bool,
    pub(crate) expose_budget: usize,
    pub(crate) guest_kernel: VmGuestKernel,
}

/// Embedded guest kernel selected for one VM task.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum VmGuestKernel {
    /// The default Linux guest kernel embedded in the shim.
    #[default]
    Linux,
    /// The trimmed Rust native kernel embedded in the shim.
    RustNative,
}

impl VmGuestKernel {
    /// Environment value consumed by pvisor-vm when the VM runner starts.
    pub(crate) const fn as_env(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::RustNative => "rust-native",
        }
    }
}

impl Default for VmNodeConfig {
    /// The exposure budget keeps its documented default both for a missing
    /// file and for a `vm` object without `expose_budget`.
    fn default() -> Self {
        Self {
            default_network: None,
            auto_expose: false,
            expose_budget: default_expose_budget(),
            guest_kernel: VmGuestKernel::Linux,
        }
    }
}

/// Exposure proxies per task before further listeners are skipped (logged).
fn default_expose_budget() -> usize {
    64
}

/// Read the node config. A missing file is the all-defaults config; any
/// other read or parse failure names the file and fails the Create.
pub(crate) fn load() -> Result<NodeConfig, String> {
    load_from(&config_path())
}

fn load_from(path: &Path) -> Result<NodeConfig, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(NodeConfig::default());
        }
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    let config: NodeConfig = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse {}: {error}", path.display()))?;
    if config.vm.expose_budget == 0 {
        return Err(format!(
            "parse {}: vm.expose_budget must be nonzero",
            path.display()
        ));
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_path(contents: &str) -> PathBuf {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.json");
        std::fs::write(&path, contents).unwrap();
        // Keep the file after the handle drops: load_from only needs the path.
        let _ = directory.keep();
        path
    }

    #[test]
    fn missing_file_is_all_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let config = load_from(&directory.path().join("absent.json")).unwrap();
        assert_eq!(config.vm.default_network, None);
        assert!(!config.vm.auto_expose);
        assert_eq!(config.vm.expose_budget, 64);
        assert_eq!(config.vm.guest_kernel, VmGuestKernel::Linux);
    }

    #[test]
    fn legacy_config_without_guest_kernel_defaults_linux() {
        let path = temporary_path(r#"{"vm":{"default_network":"public","auto_expose":true}}"#);
        let config = load_from(&path).unwrap();
        assert_eq!(config.vm.default_network.as_deref(), Some("public"));
        assert!(config.vm.auto_expose);
        assert_eq!(config.vm.expose_budget, 64);
        assert_eq!(config.vm.guest_kernel, VmGuestKernel::Linux);
    }

    #[test]
    fn full_config_parses_with_documented_fields() {
        let path = temporary_path(
            r#"{"vm":{"default_network":"public","auto_expose":true,"expose_budget":16,"guest_kernel":"rust-native"}}"#,
        );
        let config = load_from(&path).unwrap();
        assert_eq!(config.vm.default_network.as_deref(), Some("public"));
        assert!(config.vm.auto_expose);
        assert_eq!(config.vm.expose_budget, 16);
        assert_eq!(config.vm.guest_kernel, VmGuestKernel::RustNative);
    }

    #[test]
    fn invalid_json_unknown_fields_and_zero_budget_fail_closed() {
        let not_json = temporary_path("not json");
        assert!(load_from(&not_json).unwrap_err().contains("parse"));

        let unknown = temporary_path(r#"{"vm":{},"unexpected":1}"#);
        assert!(load_from(&unknown).unwrap_err().contains("unexpected"));

        let zero = temporary_path(r#"{"vm":{"expose_budget":0}}"#);
        assert!(load_from(&zero).unwrap_err().contains("expose_budget"));

        let bad_kernel = temporary_path(r#"{"vm":{"guest_kernel":"rust"}}"#);
        let error = load_from(&bad_kernel).unwrap_err();
        assert!(
            error.contains("unknown variant") && error.contains("rust-native"),
            "{error}"
        );
    }
}
