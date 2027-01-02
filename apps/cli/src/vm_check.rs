//! Owner-process VM preflight. Never boots a guest or changes host permissions.
#[derive(serde::Serialize)]
pub(super) struct Report {
    schema_version: u32,
    operation: &'static str,
    platform: &'static str,
    architecture: &'static str,
    pub(super) backend: &'static str,
    pub(super) can_create_vm: bool,
    pub(super) reason: String,
    pub(super) firmware: &'static str,
    boot_verified: bool,
    scope: &'static str,
}

pub(super) fn report() -> Report {
    let (backend, available, reason) = platform();
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    let firmware = {
        use pvisor_vm::api::{GuestKernel, RuntimeSupport, VmPlatform};
        if (std::env::var_os(GuestKernel::SELECTOR).is_none() && VmPlatform::has_workspace_wal())
            || GuestKernel::selected().is_ok_and(VmPlatform::has_embedded_kernel)
        {
            "embedded"
        } else if VmPlatform::resolve_firmware_path(None).is_ok() {
            "bundled_unloaded"
        } else {
            "missing"
        }
    };
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    let firmware = "unsupported";
    Report {
        schema_version: 1,
        operation: "vm-check",
        platform: std::env::consts::OS,
        architecture: std::env::consts::ARCH,
        backend,
        can_create_vm: available,
        reason,
        firmware,
        boot_verified: false,
        scope: "Empty VM creation only; firmware loading, rootfs, staging, guest tools and workflow capabilities are not verified",
    }
}

#[cfg(target_os = "linux")]
pub(super) fn open_kvm() -> anyhow::Result<std::fs::File> {
    use anyhow::Context;
    let device = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .context("open /dev/kvm for reading and writing")?;
    check_api_version(&device)?;
    Ok(device)
}

#[cfg(target_os = "linux")]
fn check_api_version(device: &std::fs::File) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::os::fd::AsRawFd;
    // SAFETY: The borrowed File keeps the fd open. KVM_GET_API_VERSION takes
    // a zero argument and does not access any userspace buffer.
    let version = unsafe { libc::ioctl(device.as_raw_fd(), 0xAE00, 0 as libc::c_ulong) };
    if version < 0 {
        return Err(std::io::Error::last_os_error()).context("query KVM API version on /dev/kvm");
    }
    anyhow::ensure!(version == 12, "KVM API version {version}, expected 12");
    Ok(())
}

#[cfg(target_os = "linux")]
fn kvm_failure(error: &anyhow::Error) -> String {
    let hint = match error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::raw_os_error)
    {
        Some(libc::ENOENT | libc::ENODEV | libc::ENXIO) => {
            "Check that KVM is enabled and /dev/kvm is exposed here. A VM host may need nested virtualization."
        }
        Some(libc::EROFS) => {
            "The device is read-only here. Ask the sandbox or container administrator to allow read/write access to /dev/kvm."
        }
        Some(libc::EACCES | libc::EPERM) => {
            "Check `id` and `ls -l /dev/kvm`, device permissions and sandbox ioctl policy. Restart the Agent host after changing permissions."
        }
        _ => "Check host virtualization support and the KVM API available to this process.",
    };
    format!(
        "KVM unavailable to this process: {error:#}. {hint} Retry `pvisor doctor --check-vm` in the same environment"
    )
}

#[cfg(target_os = "linux")]
fn platform() -> (&'static str, bool, String) {
    use anyhow::Context;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let probe = (|| -> anyhow::Result<()> {
        let device = open_kvm()?;
        // KVM_CREATE_VM returns an owned descriptor for machine type zero.
        let vm = unsafe { libc::ioctl(device.as_raw_fd(), 0xAE01, 0 as libc::c_ulong) };
        if vm < 0 {
            return Err(std::io::Error::last_os_error()).context("create empty VM on /dev/kvm");
        }
        drop(unsafe { OwnedFd::from_raw_fd(vm) });
        Ok(())
    })();
    match probe {
        Ok(()) => (
            "kvm",
            true,
            "KVM_CREATE_VM succeeded for this process".into(),
        ),
        Err(error) => ("kvm", false, kvm_failure(&error)),
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn platform() -> (&'static str, bool, String) {
    #[link(name = "Hypervisor", kind = "framework")]
    unsafe extern "C" {
        fn hv_vm_create(config: *const libc::c_void) -> i32;
        fn hv_vm_destroy() -> i32;
    }
    let result = unsafe { hv_vm_create(std::ptr::null()) };
    if result != 0 {
        return (
            "hvf",
            false,
            format!("HVF creation denied/unavailable: {result:#x}; check hypervisor entitlement"),
        );
    }
    let destroyed = unsafe { hv_vm_destroy() };
    (
        "hvf",
        destroyed == 0,
        if destroyed == 0 {
            "HVF empty VM creation and destruction succeeded".into()
        } else {
            format!("HVF destruction failed: {destroyed:#x}")
        },
    )
}

#[cfg(not(any(target_os = "linux", all(target_os = "macos", target_arch = "aarch64"))))]
fn platform() -> (&'static str, bool, String) {
    (
        "unsupported",
        false,
        "Plugin VM preflight is unsupported on this platform".into(),
    )
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[rstest::rstest]
    #[case::missing(libc::ENOENT, "nested virtualization")]
    #[case::sandbox(libc::EROFS, "read-only")]
    #[case::permissions(libc::EACCES, "ls -l /dev/kvm")]
    #[case::blocked_ioctl(libc::EPERM, "ioctl policy")]
    #[case::other(libc::EIO, "KVM API")]
    fn kvm_recovery_preserves_cause(#[case] errno: i32, #[case] hint: &str) {
        let cause = std::io::Error::from_raw_os_error(errno);
        let original = cause.to_string();
        let error = anyhow::Error::new(cause).context("probe /dev/kvm");
        let message = super::kvm_failure(&error);
        for part in [
            "probe /dev/kvm",
            &original,
            hint,
            "pvisor doctor --check-vm",
        ] {
            assert!(message.contains(part), "{message}");
        }
    }

    #[cfg(target_os = "linux")]
    #[rstest::rstest]
    fn failed_version_query_preserves_errno() {
        let file = tempfile::tempfile().unwrap();
        let error = super::check_api_version(&file).unwrap_err();
        assert_eq!(error.to_string(), "query KVM API version on /dev/kvm");
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(libc::ENOTTY)
        );
    }

    #[test]
    fn report_never_claims_a_booted_or_workflow_verified_guest() {
        let value = serde_json::to_value(super::report()).unwrap();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["operation"], "vm-check");
        assert_eq!(value["boot_verified"], false);
        assert!(value["can_create_vm"].is_boolean());
        assert!(!value["reason"].as_str().unwrap().is_empty());
    }
}
