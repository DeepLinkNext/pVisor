//! Guest kernel identity and sizing shared by admission and VM construction.
use serde::{Deserialize, Serialize};
use std::{ffi::OsStr, io};

/// Guest resources in a launch plan. Defaults to two vCPUs and 512 MiB.
/// The backend validates both limits before boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmShape {
    /// Requested nonzero vCPU count.
    pub cpus: u8,
    /// Requested nonzero guest RAM in MiB.
    pub memory_mib: u32,
}

impl Default for VmShape {
    fn default() -> Self {
        Self {
            cpus: 2,
            memory_mib: 512,
        }
    }
}

/// Embedded payload requested for one VM. Platform availability is checked by the VMM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuestKernel {
    /// Standard Linux kernel.
    #[default]
    Linux,
    /// Experimental Rust kernel.
    RustNative,
}

impl GuestKernel {
    /// Process-local selector passed to the isolated VM runner.
    pub const SELECTOR: &'static str = "PVISOR_GUEST_KERNEL";

    /// Read the current process selector once. Invalid values fail as in [`Self::parse`].
    pub fn selected() -> io::Result<Self> {
        Self::parse(std::env::var_os(Self::SELECTOR).as_deref())
    }

    /// Decode a selector without accessing the environment. Only absence defaults to Linux.
    /// Unknown, empty and non-Unicode values return InvalidInput.
    pub fn parse(value: Option<&OsStr>) -> io::Result<Self> {
        let Some(value) = value else {
            return Ok(Self::Linux);
        };
        [Self::Linux, Self::RustNative]
            .into_iter()
            .find(|kernel| value == kernel.as_env())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} must be linux or rust-native", Self::SELECTOR),
                )
            })
    }

    /// Exact selector spelling for a child process.
    pub const fn as_env(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::RustNative => "rust-native",
        }
    }

    /// Reject unsupported native-kernel sizes for the current architecture.
    /// Linux adds no kernel-specific limits. Backend and caller limits still apply.
    pub fn validate_shape(self, VmShape { cpus, memory_mib }: VmShape) -> io::Result<()> {
        if self == Self::Linux {
            return Ok(());
        }
        let x86 = cfg!(target_arch = "x86_64");
        let limit = if x86 { 64 } else { 1 };
        if !(1..=limit).contains(&cpus) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("rust-native requires 1..={limit} vCPUs (requested {cpus})"),
            ));
        }
        // AP stacks and per-CPU workers consume RAM before PID 1 runs.
        let minimum = if x86 {
            16.max((3 * u32::from(cpus)).div_ceil(2))
        } else {
            256
        };
        if memory_mib < minimum {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "rust-native requires at least {minimum} MiB RAM for {cpus} vCPUs (requested {memory_mib} MiB)"
                ),
            ));
        }
        Ok(())
    }
}
