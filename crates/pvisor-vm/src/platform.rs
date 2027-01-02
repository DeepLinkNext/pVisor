//! Shared platform discovery and firmware policy.
use crate::api::*;
use std::{
    io,
    path::{Path, PathBuf},
};

impl RuntimeSupport for VmPlatform {
    fn init_logging(filter: &str) {
        let mut logger =
            env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter));
        #[cfg(unix)]
        logger.format_timestamp_micros();
        let _ = logger.try_init();
    }

    fn embedded_kernel() -> Option<KernelImage> {
        crate::firmware::embedded_kernel(
            crate::experimental_kernel::selection().ok()? == GuestKernel::RustNative,
        )
    }
    fn firmware_name() -> &'static str {
        crate::firmware_store::firmware_name()
    }

    fn bundled_firmware_path(kernel: GuestKernel) -> io::Result<Option<PathBuf>> {
        crate::firmware_store::bundled_path(kernel)
    }
    fn has_embedded_kernel(kernel: GuestKernel) -> bool {
        match kernel {
            GuestKernel::Linux => cfg!(pvisor_embedded_kernel),
            GuestKernel::RustNative => cfg!(pvisor_embedded_native_kernel),
        }
    }
    fn has_workspace_wal() -> bool {
        cfg!(all(
            target_os = "linux",
            target_arch = "x86_64",
            feature = "init-blob",
            pvisor_stage_wal,
            pvisor_stage_inodes,
            not(any(feature = "tee", feature = "efi", feature = "aws-nitro"))
        ))
    }
    fn validate_guest_writeback() -> io::Result<()> {
        #[cfg(unix)]
        if let Some(value) = std::env::var_os(crate::env::fs::WRITEBACK) {
            crate::env::fs::guest_writeback(&value)?;
        }
        Ok(())
    }
    fn resolve_firmware_path(directory: Option<&Path>) -> io::Result<PathBuf> {
        crate::firmware_store::resolve(directory)
    }

    fn cold_ram_activity() -> ColdRamActivity {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            crate::cold_ram::activity()
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            crate::cold_ram_linux::activity()
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "linux", target_arch = "x86_64")
        )))]
        {
            ColdRamActivity::default()
        }
    }
    fn capabilities() -> Capabilities {
        Capabilities {
            architecture: {
                #[cfg(target_arch = "aarch64")]
                {
                    Architecture::Aarch64
                }
                #[cfg(target_arch = "x86_64")]
                {
                    Architecture::X86_64
                }
                #[cfg(target_arch = "riscv64")]
                {
                    Architecture::Riscv64
                }
            },
            hypervisor: {
                #[cfg(windows)]
                {
                    Hypervisor::Whp
                }
                #[cfg(target_os = "macos")]
                {
                    Hypervisor::Hvf
                }
                #[cfg(target_os = "linux")]
                {
                    Hypervisor::Kvm
                }
            },
            machine_snapshot: cfg!(any(
                all(target_os = "macos", target_arch = "aarch64"),
                all(target_os = "linux", target_arch = "x86_64")
            )) && !cfg!(any(feature = "tee", feature = "aws-nitro")),
            cold_ram_faults: cfg!(all(target_os = "macos", target_arch = "aarch64"))
                || (cfg!(all(target_os = "linux", target_arch = "x86_64"))
                    && !cfg!(any(feature = "tee", feature = "aws-nitro"))),
        }
    }
}
