//! Device assembly and confinement in the single-threaded VMM subprocess.
use crate::env::{self, runner::NETWORK_FD_ENV};
use crate::execution_inputs::ImageStorage;
use anyhow::Context;
use pvisor_init::api::GuestConfig;
use pvisor_overlaynet::api::VmNetworkConfiguration;
use pvisor_vm::api::{
    DeferredRoot, GuestKernel, MachineRestore, OverlayConfig, RuntimeSupport, VmBuilder, VmConfig,
    VmConfiguration, VmPlatform, VmRuntime, VmmHandle,
};
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) enum Boot {
    Fresh(Option<File>),
    Restore(MachineRestore),
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    LiveFork(MachineRestore, Option<File>),
}

type AssignRoot = Box<dyn FnOnce(&mut DeferredRoot) -> anyhow::Result<()> + Send>;

pub(crate) enum Root {
    Overlay,
    Stage,
    Deferred(AssignRoot),
}

pub(crate) enum Filesystem {
    Overlay(Box<OverlayConfig>),
    Share {
        source: PathBuf,
        read_only: bool,
        managed: bool,
    },
}

fn configure_image(
    vm: &mut impl VmConfiguration,
    shared_kernel_base: Option<PathBuf>,
) -> anyhow::Result<Root> {
    if let Some(base) = shared_kernel_base {
        vm.shared_kernel_base(base)?;
    }
    vm.task_stdio(-1, 1, 2)?;
    Ok(Root::Stage)
}

fn configure_workspace(
    vm: &mut impl VmConfiguration,
    firmware: Option<&Path>,
    kernel: GuestKernel,
    signal: Option<UnixStream>,
    idle: Option<(bool, Duration)>,
    control_ready: Option<PathBuf>,
) -> anyhow::Result<()> {
    configure_runner_firmware(vm, firmware, kernel)?;
    if let Some(stream) = signal {
        vm.workload_signal_port(stream)?;
    }
    if kernel == GuestKernel::RustNative {
        vm.task_stdio(0, 1, 2)?;
    }
    if let Some((disable_compaction, minimum)) = idle {
        vm.guest_idle_handoff_with_policy(disable_compaction, minimum)?;
    }
    if let Some(path) = control_ready {
        vm.vsock_port(pvisor_init::api::CONTROL_READY_PORT, path, false)?;
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn firmware_read_only_paths(firmware: Option<&Path>) -> Vec<PathBuf> {
    // Grant the resolved target, not the directory containing a packaging symlink.
    firmware
        .into_iter()
        .flat_map(|file| file.parent().into_iter().chain(std::iter::once(file)))
        .map(Path::to_owned)
        .collect()
}

pub(super) fn configure_runner_firmware(
    vm: &mut impl VmConfiguration,
    firmware: Option<&Path>,
    kernel: GuestKernel,
) -> anyhow::Result<()> {
    if let Some(path) = firmware {
        anyhow::ensure!(
            path.is_absolute(),
            "selected VM firmware path must be absolute"
        );
        anyhow::ensure!(
            path.canonicalize()
                .context("resolve selected VM firmware file")?
                == path,
            "selected VM firmware path must be canonical"
        );
        vm.set_firmware_path(path.to_owned())
            .context("configure selected VM firmware")?;
    } else {
        anyhow::ensure!(
            VmPlatform::has_embedded_kernel(kernel),
            "VM runner requires an explicitly selected local firmware file"
        );
    }
    Ok(())
}

pub(crate) struct LaunchPlan {
    pub config: VmConfig,
    pub boot: Boot,
    pub snapshot: bool,
    pub readonly_flush_elision: bool,
    pub guest: GuestConfig,
    pub root: OverlayConfig,
    pub filesystems: Vec<(String, Filesystem)>,
    pub vsock_ports: BTreeMap<u32, PathBuf>,
    #[cfg(target_os = "linux")]
    pub access: Access,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
pub(crate) struct Access {
    pub read_only: Vec<PathBuf>,
    pub read_write: Vec<PathBuf>,
    pub pager: bool,
}

#[cfg(target_os = "linux")]
impl Access {
    fn add_pager_paths(&mut self) {
        if !self.pager {
            return;
        }
        // The pager rechecks VMA headroom before sharing or reclaiming guest pages.
        let limit = Path::new("/proc/sys/vm/max_map_count");
        if limit.is_file() {
            self.read_only.push(limit.to_owned());
        }
        if Path::new("/dev/userfaultfd").exists() {
            self.read_write.push("/dev/userfaultfd".into());
        }
    }

    fn overlay(&mut self, overlay: &OverlayConfig) {
        self.read_only.extend_from_slice(&overlay.lower_dirs);
        if let Some(index) = &overlay.baseline_content_index {
            self.read_only.push(index.file.clone());
        }
        self.read_write.push(overlay.upper_dir.clone());
        self.read_write.extend(overlay.work_dir.iter().cloned());
        self.read_write.extend(overlay.preimage_dir.iter().cloned());
    }

    fn install(
        mut self,
        root: &OverlayConfig,
        filesystems: &[(String, Filesystem)],
        ports: &BTreeMap<u32, PathBuf>,
    ) -> anyhow::Result<()> {
        self.overlay(root);
        for (_, device) in filesystems {
            match device {
                Filesystem::Overlay(overlay) => self.overlay(overlay),
                Filesystem::Share {
                    source, read_only, ..
                } => {
                    if *read_only {
                        self.read_only.push(source.clone());
                    } else {
                        self.read_write.push(source.clone());
                    }
                }
            }
        }
        self.read_write.extend(
            ports
                .values()
                .filter_map(|path| path.parent().map(ToOwned::to_owned)),
        );
        self.add_pager_paths();
        let mut span = crate::startup_profile::Span::start("runner.sandbox");
        crate::executor::sandbox::restrict_krun_runner(self.read_only, self.read_write, None)?;
        span.success(None);
        Ok(())
    }
}

pub(crate) struct Machine {
    vm: VmBuilder,
    live_fork: bool,
}

#[cfg(test)]
pub(crate) fn test_builder() -> impl VmConfiguration {
    VmBuilder::new(1, 128).unwrap()
}

impl LaunchPlan {
    pub(crate) fn image(
        self,
        shared_kernel_base: Option<PathBuf>,
        seeded: bool,
    ) -> anyhow::Result<(Machine, ImageStorage)> {
        #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
        let fresh = self.config.kernel == GuestKernel::RustNative
            && matches!(self.boot, Boot::Fresh(None))
            && !self.snapshot
            && shared_kernel_base.is_none();
        #[cfg(not(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64")))]
        let fresh = false;
        self.assemble("debug", fresh, seeded, |vm| {
            configure_image(vm, shared_kernel_base)
        })
    }

    pub(super) fn workspace(
        self,
        firmware: Option<&Path>,
        signal: Option<UnixStream>,
        idle: Option<(bool, Duration)>,
        root: Root,
        control_ready: Option<PathBuf>,
        workspace_receipt: bool,
    ) -> anyhow::Result<(Machine, ImageStorage)> {
        let kernel = self.config.kernel;
        self.assemble("trace", workspace_receipt, false, |vm| {
            configure_workspace(vm, firmware, kernel, signal, idle, control_ready)?;
            Ok(root)
        })
    }

    fn assemble(
        self,
        level: &str,
        _allow_workspace_wal: bool,
        seeded: bool,
        configure: impl FnOnce(&mut VmBuilder) -> anyhow::Result<Root>,
    ) -> anyhow::Result<(Machine, ImageStorage)> {
        #[cfg(target_os = "linux")]
        self.access
            .install(&self.root, &self.filesystems, &self.vsock_ports)?;
        if std::env::var_os("PVISOR_KRUN_LOG").is_some() {
            VmPlatform::init_logging(level);
        }
        let mut vm = VmBuilder::from_config(self.config)?;
        if self.readonly_flush_elision && self.config.kernel == GuestKernel::Linux {
            vm.request_readonly_flush_elision()?;
        }
        let live_fork = match self.boot {
            Boot::Fresh(backing) => {
                if let Some(file) = backing {
                    vm.ram_backing(file)?;
                }
                false
            }
            Boot::Restore(restore) => {
                vm.machine_restore(restore)?;
                false
            }
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Boot::LiveFork(restore, delta) => {
                if let Some(delta) = delta {
                    vm.machine_restore_with_branch_offload(restore, delta)?;
                } else {
                    vm.machine_restore(restore)?;
                }
                true
            }
        };
        let root_mode = configure(&mut vm)?;
        let (guest, filesystems) = (self.guest, self.filesystems);
        #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
        let (root_mode, guest, filesystems, profile) = {
            let mut guest = guest;
            let profile = if _allow_workspace_wal
                && self.config.kernel == GuestKernel::RustNative
                && !self.snapshot
                && !matches!(root_mode, Root::Deferred(_))
            {
                super::workspace_wal::attach(&mut vm, &self.root, &mut guest, &filesystems, seeded)?
            } else {
                ImageStorage::NativeReason(
                    if self.config.kernel != GuestKernel::RustNative {
                        "Linux firmware does not support workspace WAL"
                    } else {
                        "workspace WAL requires a fresh VM without snapshot or shared backing"
                    }
                    .into(),
                )
            };
            if matches!(profile, ImageStorage::WorkspaceWal(_)) {
                (Root::Overlay, guest, Vec::new(), profile)
            } else {
                (root_mode, guest, filesystems, profile)
            }
        };
        #[cfg(not(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64")))]
        let profile = ImageStorage::Native;
        if seeded {
            match &profile {
                ImageStorage::NativeReason(reason) => {
                    anyhow::bail!("saved workspace requires WAL: {reason}")
                }
                ImageStorage::Native => {
                    anyhow::bail!("saved workspace requires a WAL-enabled build")
                }
                #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
                ImageStorage::WorkspaceWal(_) => {}
            }
        }
        if self.snapshot {
            vm.snapshot_profile()?;
        }
        let network = inherited_network(&guest)?;
        if let Root::Deferred(assign) = root_mode {
            let mut root = DeferredRoot {
                overlay: self.root,
                guest,
            };
            vm.deferred_root(move || {
                assign(&mut root).map_err(io::Error::other)?;
                Ok(root)
            })?;
        } else {
            if matches!(root_mode, Root::Stage) {
                vm.stage_rootfs(self.root)?;
            } else {
                vm.overlay("/dev/root", self.root, 0)?;
            }
            vm.virtual_file(
                "/dev/root",
                pvisor_init::api::CONFIG_PATH,
                serde_json::to_vec(&guest)?,
                0o400,
                true,
            )?;
        }
        for (tag, device) in filesystems {
            match device {
                Filesystem::Overlay(overlay) => vm.overlay(&tag, *overlay, 0)?,
                Filesystem::Share {
                    source,
                    read_only,
                    managed,
                } => {
                    if managed {
                        vm.managed_filesystem(&tag, &source, read_only)?;
                    } else if read_only {
                        vm.read_only_filesystem(&tag, &source)?;
                    } else {
                        vm.filesystem(&tag, &source, 0)?;
                    }
                }
            }
        }
        if let Some((stream, mac)) = network {
            vm.network(stream, mac)?;
        }
        for (port, path) in self.vsock_ports {
            vm.vsock_port(port, path, true)?;
        }
        Ok((Machine { vm, live_fork }, profile))
    }
}

/// # Safety
/// An open, inheritable descriptor must be exclusively transferred by the
/// parent. Claim it before workers can close or reuse its number.
pub(super) unsafe fn take_inherited(fd: RawFd) -> io::Result<OwnedFd> {
    if fd <= 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "reserved descriptor",
        ));
    }
    // SAFETY: F_GETFD only queries the descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if flags & libc::FD_CLOEXEC != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "descriptor not inherited or already claimed",
        ));
    }
    // SAFETY: the parent transferred this slot across exec and the caller owns it.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: owned keeps the descriptor open across F_SETFD.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(owned)
}

fn inherited_network(guest: &GuestConfig) -> anyhow::Result<Option<(UnixStream, [u8; 6])>> {
    let Some(fd) = env::unicode(NETWORK_FD_ENV)? else {
        return Ok(None);
    };
    let fd = fd
        .parse::<RawFd>()
        .with_context(|| format!("parse {NETWORK_FD_ENV}"))?;
    let network = guest
        .network
        .as_ref()
        .context("network device requires guest network configuration")?;
    // SAFETY: the parent transfers only the guest endpoint of its socket pair.
    let stream = UnixStream::from(unsafe { take_inherited(fd)? });
    Ok(Some((
        stream,
        pvisor_overlaynet::api::VmNetworkConfig::guest_mac(network.address.into()),
    )))
}

impl Machine {
    pub(crate) fn run(self, ready: impl FnOnce(VmmHandle) -> io::Result<()>) -> io::Result<()> {
        if self.live_fork {
            self.vm.run_live_fork(ready)
        } else {
            self.vm.run(ready)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsRawFd, IntoRawFd};

    #[cfg(target_os = "linux")]
    #[rstest::rstest]
    #[case::ordinary(false)]
    #[case::pager(true)]
    fn pager_sysctl_access_is_file_scoped_and_read_only(#[case] pager: bool) {
        let mut access = Access {
            pager,
            ..Access::default()
        };
        access.add_pager_paths();
        let limit = Path::new("/proc/sys/vm/max_map_count");
        if pager && limit.is_file() {
            assert_eq!(access.read_only, [limit.to_owned()]);
        } else {
            assert!(access.read_only.is_empty());
        }
        let uffd = Path::new("/dev/userfaultfd");
        if pager && uffd.exists() {
            assert_eq!(access.read_write, [uffd.to_owned()]);
        } else {
            assert!(access.read_write.is_empty());
        }
    }

    #[test]
    fn image_profile_installs_task_stdio_and_staged_root() {
        let mut vm = test_builder();
        let root = configure_image(&mut vm, None).unwrap();
        assert!(matches!(root, Root::Stage));
        vm.vsock_port(
            pvisor_init::api::CONTROL_READY_PORT,
            "/tmp/ready".into(),
            false,
        )
        .unwrap();
        assert_eq!(
            vm.task_stdio(0, 1, 2).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn workspace_profile_rejects_relative_firmware_before_device_setup() {
        let mut vm = test_builder();
        let result = configure_workspace(
            &mut vm,
            Some(Path::new("relative")),
            GuestKernel::Linux,
            None,
            None,
            None,
        );
        assert!(result.err().unwrap().to_string().contains("absolute"));
        vm.task_stdio(0, 1, 2).unwrap();
    }

    #[test]
    fn workspace_reserves_only_the_requested_ready_port_and_leaves_linux_stdio_free() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().canonicalize().unwrap();
        let mut vm = test_builder();
        configure_workspace(
            &mut vm,
            Some(&path),
            GuestKernel::Linux,
            None,
            None,
            Some(path.clone()),
        )
        .unwrap();
        vm.task_stdio(0, 1, 2).unwrap();
        assert_eq!(
            vm.vsock_port(pvisor_init::api::CONTROL_READY_PORT, path, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn inherited_endpoint_is_claimed_once_and_closed_on_drop() {
        use std::io::Read;
        let (stream, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let raw = stream.into_raw_fd();
        // SAFETY: into_raw_fd transferred the socket to this test.
        assert_eq!(unsafe { libc::fcntl(raw, libc::F_SETFD, 0) }, 0);
        // SAFETY: raw is exclusively owned and marked inheritable.
        let owned = unsafe { take_inherited(raw) }.unwrap();
        assert_eq!(owned.as_raw_fd(), raw);
        // SAFETY: the live owner keeps the descriptor open for this query.
        assert_eq!(
            unsafe { libc::fcntl(raw, libc::F_GETFD) } & libc::FD_CLOEXEC,
            libc::FD_CLOEXEC
        );
        // SAFETY: a non-inheritable slot is rejected before ownership transfer.
        assert_eq!(
            unsafe { take_inherited(raw) }.unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            peer.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(owned);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }
}
