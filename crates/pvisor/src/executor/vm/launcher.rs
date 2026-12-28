//! Device assembly and confinement in the single-threaded VMM subprocess.
use crate::env::{self, runner::NETWORK_FD_ENV};
use anyhow::Context;
use pvisor_guest::api::GuestConfig;
use pvisor_overlaynet::api::VmNetworkConfiguration;
use pvisor_vm::api::{
    DeferredRoot, MachineRestore, OverlayConfig, RuntimeSupport, VmBuilder, VmConfig,
    VmConfiguration, VmPlatform, VmRuntime, VmmHandle,
};
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) enum FreshProfile {
    Standard,
    Snapshot,
    SharedKernel(PathBuf),
    Idle {
        disable_compaction: bool,
        minimum: Duration,
    },
}

pub(crate) enum Boot {
    Fresh(Option<File>, FreshProfile),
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

pub(crate) enum Firmware {
    Selected(Option<PathBuf>),
    Bundled,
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
            VmPlatform::embedded_kernel().is_some(),
            "VM runner requires an explicitly selected local firmware file"
        );
    }
    Ok(())
}

pub(crate) struct LaunchPlan {
    pub config: VmConfig,
    pub firmware: Firmware,
    pub boot: Boot,
    pub signal: Option<UnixStream>,
    pub stdin: Option<RawFd>,
    pub guest: GuestConfig,
    pub root: OverlayConfig,
    pub root_mode: Root,
    pub filesystems: Vec<(String, Filesystem)>,
    pub vsock_ports: BTreeMap<u32, PathBuf>,
    pub control_ready: Option<PathBuf>,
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
    fn overlay(&mut self, overlay: &OverlayConfig) {
        self.read_only.extend_from_slice(&overlay.lower_dirs);
        if let Some(index) = &overlay.baseline_content_index {
            self.read_only.push(index.file.clone());
        }
        self.read_write.push(overlay.upper_dir.clone());
        self.read_write.extend(overlay.work_dir.iter().cloned());
        self.read_write.extend(overlay.preimage_dir.iter().cloned());
    }

    fn install(mut self, plan: &LaunchPlan) -> anyhow::Result<()> {
        self.overlay(&plan.root);
        for (_, device) in &plan.filesystems {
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
            plan.vsock_ports
                .values()
                .chain(plan.control_ready.iter())
                .filter_map(|path| path.parent().map(ToOwned::to_owned)),
        );
        if self.pager && std::path::Path::new("/dev/userfaultfd").exists() {
            self.read_write.push("/dev/userfaultfd".into());
        }
        match &plan.firmware {
            Firmware::Selected(path) => self
                .read_only
                .extend(firmware_read_only_paths(path.as_deref())),
            Firmware::Bundled => {
                // Do not unpack an embedded kernel just to probe a restore.
                if VmPlatform::bundled_firmware_directory().is_some() {
                    self.read_only
                        .push(VmPlatform::resolve_firmware_path(None)?);
                }
            }
        }
        let mut span = crate::startup_profile::Span::start("runner.sandbox");
        crate::executor::sandbox::restrict_vm_runner(self.read_only, self.read_write)?;
        span.success(None);
        Ok(())
    }
}

pub(crate) struct Machine {
    vm: VmBuilder,
    live_fork: bool,
}

#[cfg(test)]
pub(super) fn test_builder() -> impl VmConfiguration {
    VmBuilder::new(1, 128).unwrap()
}

impl LaunchPlan {
    pub(crate) fn assemble(mut self) -> anyhow::Result<Machine> {
        #[cfg(target_os = "linux")]
        std::mem::take(&mut self.access).install(&self)?;
        if std::env::var_os("PVISOR_KRUN_LOG").is_some() {
            VmPlatform::init_logging(match self.firmware {
                Firmware::Selected(_) => "trace",
                Firmware::Bundled => "debug",
            });
        }
        let mut vm = VmBuilder::from_config(self.config)?;
        let live_fork = match self.boot {
            Boot::Fresh(backing, profile) => {
                if let Some(file) = backing {
                    vm.ram_backing(file)?;
                }
                match profile {
                    FreshProfile::Standard => {}
                    FreshProfile::Snapshot => vm.snapshot_profile()?,
                    FreshProfile::SharedKernel(base) => vm.shared_kernel_base(base)?,
                    FreshProfile::Idle {
                        disable_compaction,
                        minimum,
                    } => {
                        vm.guest_idle_handoff_with_policy(disable_compaction, minimum)?;
                    }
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
        if let Firmware::Selected(path) = self.firmware {
            configure_runner_firmware(&mut vm, path.as_deref())?;
        }
        if let Some(stream) = self.signal {
            vm.workload_signal_port(stream)?;
        }
        if let Some(stdin) = self.stdin {
            vm.task_stdio(stdin, 1, 2)?;
        }
        let network = inherited_network(&self.guest)?;
        if let Root::Deferred(assign) = self.root_mode {
            let mut root = DeferredRoot {
                overlay: self.root,
                guest: self.guest,
            };
            vm.deferred_root(move || {
                assign(&mut root).map_err(io::Error::other)?;
                Ok(root)
            })?;
        } else {
            if matches!(self.root_mode, Root::Stage) {
                vm.stage_rootfs(self.root)?;
            } else {
                vm.overlay("/dev/root", self.root, 0)?;
            }
            vm.virtual_file(
                "/dev/root",
                pvisor_guest::api::CONFIG_PATH,
                serde_json::to_vec(&self.guest)?,
                0o400,
                true,
            )?;
        }
        for (tag, device) in self.filesystems.drain(..) {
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
        if let Some(path) = self.control_ready {
            vm.vsock_port(pvisor_guest::api::CONTROL_READY_PORT, path, false)?;
        }
        Ok(Machine { vm, live_fork })
    }
}

fn inherited_network(guest: &GuestConfig) -> anyhow::Result<Option<(UnixStream, [u8; 6])>> {
    let Some(fd) = env::unicode(NETWORK_FD_ENV)? else {
        anyhow::ensure!(guest.network.is_none(), "missing guest network descriptor");
        return Ok(None);
    };
    let fd = fd
        .parse::<RawFd>()
        .with_context(|| format!("parse {NETWORK_FD_ENV}"))?;
    anyhow::ensure!(fd > 2, "invalid network descriptor");
    let network = guest
        .network
        .as_ref()
        .context("network device requires guest network configuration")?;
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // Only the runner inherits this endpoint of the owner's socket pair.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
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
