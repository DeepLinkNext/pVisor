use crate::{
    api::{GUEST_INIT_PATH, VmmHandle},
    backend::{Architecture, Backend, NativeBackend},
    firmware::KernelOwner,
    polly::event_manager::EventManager,
    vmm::{
        resources::{ReclaimPolicy, TsiFlags, VmResources},
        vmm_config::{
            kernel_cmdline::{DEFAULT_KERNEL_CMDLINE, KernelCmdlineConfig},
            machine_config::VmConfig,
            vsock::VsockDeviceConfig,
        },
    },
};
#[cfg(not(any(feature = "tee", feature = "aws-nitro")))]
use crate::{
    devices::virtio::fs::{
        OverlayConfig,
        passthrough::PermissionSemantics,
        virtual_entry::{VirtualDirEntry, VirtualEntry, VirtualEntryContent},
    },
    vmm::vmm_config::fs::{FsDeviceConfig, OverlaySource},
};
use std::{
    collections::HashMap,
    fs::File,
    io,
    marker::PhantomData,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootWalPolicy {
    Disabled,
    Preferred,
    Required,
}

// Resolve both inputs together before choosing which device owns the memory window.
struct DirectInet {
    route: std::ffi::OsString,
    ring: Option<PathBuf>,
}

impl DirectInet {
    fn resolve(mut get: impl FnMut(&str) -> Option<std::ffi::OsString>) -> Option<Self> {
        Some(Self {
            route: get("PVISOR_DIAG_NATIVE_DIRECT_INET")?,
            ring: get("PVISOR_DIAG_NATIVE_DIRECT_RING").map(PathBuf::from),
        })
    }
}

/// Single-use, owned configuration. `run` consumes it and keeps firmware and
/// synthetic file payloads alive through the event loop. One runner owns one VM.
pub(crate) struct Builder<B: Backend = NativeBackend> {
    resources: VmResources,
    kernel: KernelOwner,
    firmware_path: Option<PathBuf>,
    implicit_init: bool,
    deferred_root: bool,
    root_wal_policy: RootWalPolicy,
    guest_idle: bool,
    disable_proactive_compaction: bool,
    idle_offload_minimum: std::time::Duration,
    guest_cmdline: Option<KernelCmdlineConfig>,
    vsock_ports: HashMap<u32, (PathBuf, bool)>,
    direct_inet: Option<DirectInet>,
    exit_hook: Option<Box<dyn FnOnce(bool) + Send + 'static>>,
    backend: PhantomData<B>,
}
impl<B: Backend> Builder<B> {
    pub fn new(config: crate::api::VmConfig) -> io::Result<Self> {
        let crate::api::VmShape { cpus, memory_mib } = config.shape;
        let kernel = crate::experimental_kernel::validate(config.kernel)?;
        kernel.validate_shape(config.shape)?;
        let mut resources = VmResources::default();
        resources.rust_native_kernel = kernel == crate::experimental_kernel::Selection::RustNative;
        resources
            .set_vm_config(&VmConfig {
                vcpu_count: Some(cpus),
                mem_size_mib: Some(memory_mib as usize),
                ht_enabled: Some(false),
                cpu_template: None,
            })
            .map_err(io::Error::other)?;
        Ok(Self {
            direct_inet: if resources.rust_native_kernel {
                DirectInet::resolve(|key| std::env::var_os(key))
            } else {
                None
            },
            resources,
            kernel: KernelOwner::default(),
            firmware_path: None,
            implicit_init: cfg!(feature = "init-blob"),
            deferred_root: false,
            root_wal_policy: RootWalPolicy::Disabled,
            guest_idle: false,
            disable_proactive_compaction: false,
            idle_offload_minimum: std::time::Duration::from_secs(1),
            guest_cmdline: None,
            vsock_ports: HashMap::new(),
            exit_hook: None,
            backend: PhantomData,
        })
    }
    pub(crate) fn guest_idle_handoff(&mut self) -> io::Result<()> {
        self.guest_idle_handoff_with_policy(false, std::time::Duration::from_secs(1))
    }
    pub(crate) fn guest_idle_handoff_with_policy(
        &mut self,
        disable_proactive_compaction: bool,
        offload_minimum: std::time::Duration,
    ) -> io::Result<()> {
        if self.resources.rust_native_kernel
            && (self.resources.vcpu_config().vcpu_count != 1 || disable_proactive_compaction)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Rust native idle handoff requires one vCPU and no Linux compaction policy",
            ));
        }
        if offload_minimum <= std::time::Duration::from_millis(2)
            || offload_minimum > std::time::Duration::from_secs(86400)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "idle offload minimum must be >2 ms and <=24 hours",
            ));
        }
        if !cfg!(all(target_os = "linux", target_arch = "x86_64"))
            || cfg!(any(feature = "tee", feature = "efi", feature = "aws-nitro"))
            || !(1..=2).contains(&self.resources.vcpu_config().vcpu_count)
            || self.resources.snapshot_profile
            || self.deferred_root
            || !self.vsock_ports.is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "guest idle requires fresh one/two-vCPU Linux/KVM without unguarded devices",
            ));
        }
        self.guest_idle = true;
        self.disable_proactive_compaction = disable_proactive_compaction;
        self.idle_offload_minimum = offload_minimum;
        Ok(())
    }
    pub fn set_firmware_path(&mut self, path: PathBuf) -> io::Result<()> {
        if self.resources.rust_native_kernel {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Rust native kernel uses the embedded payload, not an external firmware path",
            ));
        }
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "firmware path must be absolute",
            ));
        }
        let path = crate::firmware_store::canonical_file(&path)?;
        self.firmware_path = Some(path);
        Ok(())
    }
    fn install_default_kernel(
        &mut self,
        embedded: Option<crate::api::KernelImage>,
    ) -> io::Result<()> {
        if self.resources.rust_native_kernel {
            let image = embedded.ok_or_else(|| {
                io::Error::new(
                io::ErrorKind::Unsupported,
                "this executable has no embedded Rust native kernel; rebuild with mise run build",
            )
            })?;
            let memory = self.resources.vm_config().mem_size_mib.unwrap() as u64 * 1024 * 1024;
            #[cfg(target_arch = "aarch64")]
            let (ram_start, reserved) = (
                crate::arch::aarch64::layout::DRAM_MEM_START_KERNEL,
                crate::arch::aarch64::layout::FDT_MAX_SIZE as u64,
            );
            #[cfg(not(target_arch = "aarch64"))]
            let (ram_start, reserved) = (0, 0);
            if !crate::experimental_kernel::fits_memory(
                image.guest_address,
                image.bytes.len() as u64,
                ram_start,
                memory,
                reserved,
            ) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Rust native kernel does not fit the requested guest RAM",
                ));
            }
            return self.embedded_kernel(&image.bytes, image.guest_address, image.entry_address);
        }
        if let Some(image) = embedded {
            return self.embedded_kernel(&image.bytes, image.guest_address, image.entry_address);
        }
        let path = match &self.firmware_path {
            Some(path) => path.clone(),
            None => crate::firmware_store::resolve_linux(None)?,
        };
        self.resources
            .set_kernel_bundle(self.kernel.load(&path)?)
            .map_err(io::Error::other)
    }
    pub fn ram_backing(&mut self, file: File) -> io::Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "RAM backing must be an empty regular file",
            ));
        }
        self.resources.ram_backing = Some(Arc::new(file));
        Ok(())
    }
    pub(crate) fn shared_kernel_base(&mut self, directory: PathBuf) -> io::Result<()> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64"))
            || cfg!(any(feature = "tee", feature = "aws-nitro", feature = "efi"))
            || self.resources.snapshot_profile
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "shared kernel baseline requires fresh plain Apple Silicon HVF",
            ));
        }
        crate::shared_kernel::validate_directory(&directory)?;
        self.resources.shared_kernel_base = Some(directory.canonicalize()?);
        Ok(())
    }
    pub fn embedded_kernel(
        &mut self,
        bytes: &[u8],
        guest_addr: u64,
        entry_addr: u64,
    ) -> io::Result<()> {
        // Validate before replacing the owner's mapping: a rejected update must
        // not leave the previous bundle pointing into a freed allocation.
        let mut owner = KernelOwner::default();
        let bundle = owner.embedded(bytes, guest_addr, entry_addr)?;
        self.resources
            .set_kernel_bundle(bundle)
            .map_err(io::Error::other)?;
        self.kernel = owner;
        Ok(())
    }
    pub fn disable_implicit_init(&mut self) -> io::Result<()> {
        #[cfg(not(any(feature = "tee", feature = "aws-nitro")))]
        if self.resources.fs.iter().any(|fs| fs.fs_id == "/dev/root") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "configure init before rootfs",
            ));
        }
        self.implicit_init = false;
        Ok(())
    }
    pub fn guest_command(&mut self, command: crate::api::GuestCommand) -> io::Result<()> {
        if self.implicit_init {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "custom command requires a caller-supplied init",
            ));
        }
        let cmdline = command_line::<B::Arch>(&command)?;
        self.guest_cmdline = Some(cmdline);
        Ok(())
    }
    /// Route the task-stdio console ports to explicit descriptors instead of
    /// this process's stdio. See `VmConfiguration::task_stdio` for the
    /// contract; this replaces the implicit console configuration.
    pub fn task_stdio(&mut self, stdin: i32, stdout: i32, stderr: i32) -> io::Result<()> {
        use std::os::fd::RawFd;
        if self.resources.virtio_consoles.iter().any(|console| {
            matches!(
                console,
                crate::vmm::resources::VirtioConsoleConfigMode::Autoconfigure(_)
            )
        }) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "task stdio is already configured",
            ));
        }
        if stdin < 0 && stdout < 0 && stderr < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "task stdio needs at least one descriptor",
            ));
        }
        self.resources.disable_implicit_console = true;
        self.resources.virtio_consoles.push(
            crate::vmm::resources::VirtioConsoleConfigMode::Autoconfigure(
                crate::vmm::resources::DefaultVirtioConsoleConfig {
                    input_fd: stdin as RawFd,
                    output_fd: stdout as RawFd,
                    err_fd: stderr as RawFd,
                },
            ),
        );
        Ok(())
    }

    pub(crate) fn workload_signal_port(
        &mut self,
        stream: crate::transport::Stream,
    ) -> io::Result<()> {
        if !cfg!(target_os = "linux") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "workload signals require Linux",
            ));
        }
        if self.resources.workload_signals.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "workload signal port already attached",
            ));
        }
        self.resources.workload_signals = Some(stream);
        Ok(())
    }

    pub(crate) fn on_exit(
        &mut self,
        hook: Box<dyn FnOnce(bool) + Send + 'static>,
    ) -> io::Result<()> {
        if self.exit_hook.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "exit callback already registered",
            ));
        }
        self.exit_hook = Some(hook);
        Ok(())
    }
    /// Explicit zero-feature vsock: no implicit host-network TSI fallback.
    pub fn vsock_port(
        &mut self,
        guest_port: u32,
        host_path: PathBuf,
        listen: bool,
    ) -> io::Result<()> {
        if self.guest_idle {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "idle handoff cannot publish auxiliary vsock ports",
            ));
        }
        if self.vsock_ports.contains_key(&guest_port) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "duplicate vsock port",
            ));
        }
        self.vsock_ports.insert(guest_port, (host_path, listen));
        Ok(())
    }
    #[cfg(feature = "net")]
    pub fn network(
        &mut self,
        stream: std::os::unix::net::UnixStream,
        mac: [u8; 6],
        options: crate::api::NetworkOptions,
    ) -> io::Result<()> {
        use crate::{
            devices::virtio::net::device::VirtioNetBackend,
            vmm::vmm_config::net::NetworkInterfaceConfig,
        };
        // Configuration and workers share a valid owned descriptor; each worker
        // duplicates it, so boot failures and retries cannot leak or double-close.
        self.resources
            .net
            .insert(NetworkInterfaceConfig {
                iface_id: format!("eth{}", self.resources.net.list.len()),
                backend: VirtioNetBackend::UnixstreamFd(Arc::new(stream.into())),
                mac,
                features: 0,
            })
            .map_err(io::Error::other)?;
        self.resources.dhcp_client |= options.guest_dhcp;
        Ok(())
    }
    #[cfg(all(
        not(any(feature = "tee", feature = "efi", feature = "aws-nitro")),
        any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "macos", target_arch = "aarch64")
        )
    ))]
    pub(crate) fn prefer_root_stage(&mut self) {
        if self.root_wal_policy == RootWalPolicy::Disabled {
            self.root_wal_policy = RootWalPolicy::Preferred;
        }
    }

    pub(crate) fn request_readonly_flush_elision(&mut self) -> io::Result<()> {
        if !cfg!(all(
            target_os = "linux",
            target_arch = "x86_64",
            not(any(feature = "tee", feature = "aws-nitro"))
        )) || self.resources.rust_native_kernel
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "read-only FLUSH elision requires Linux x86-64 firmware",
            ));
        }
        self.resources.readonly_flush_elision = true;
        Ok(())
    }

    pub(crate) fn require_root_wal(&mut self) -> io::Result<()> {
        if self.root_wal_policy == RootWalPolicy::Disabled
            || !self.resources.rust_native_kernel
            || !self.implicit_init
            || !cfg!(pvisor_root_stage_wal_compatible)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "root WAL requires a staged RNGK root and compatible kernel",
            ));
        }
        self.root_wal_policy = RootWalPolicy::Required;
        Ok(())
    }

    #[cfg(all(
        not(any(feature = "tee", feature = "efi", feature = "aws-nitro")),
        any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "macos", target_arch = "aarch64")
        )
    ))]
    fn prepare_root_stage(&mut self) -> io::Result<()> {
        use crate::vmm::resources::{RootWal, WAL_LOWER_TAG, WAL_STAGE_TAG};
        use rand::TryRngCore;
        use std::{
            fs,
            os::unix::fs::{FileExt, MetadataExt, PermissionsExt},
            path::Path,
        };
        let branch = self.resources.snapshot_profile && self.resources.rust_native_kernel;
        let restoring = branch && self.resources.machine_restore.is_some();
        if !cfg!(pvisor_root_stage_wal_compatible)
            || self.root_wal_policy == RootWalPolicy::Disabled
            || !self.implicit_init
            || !self.resources.rust_native_kernel
            || (!branch
                && (self.resources.snapshot_profile
                    || self.resources.machine_restore.is_some()
                    || self.resources.ram_backing.is_some()))
            || self.resources.shared_kernel_base.is_some()
            || self.resources.fs.iter().any(|fs| fs.shm_size.is_some())
            || self.direct_ring_requested()
            || self
                .resources
                .fs
                .iter()
                .any(|f| matches!(f.fs_id.as_str(), WAL_STAGE_TAG | WAL_LOWER_TAG))
        {
            return Ok(());
        }
        let Some(index) = self
            .resources
            .fs
            .iter()
            .position(|f| f.fs_id == "/dev/root")
        else {
            return Ok(());
        };
        let device = &self.resources.fs[index];
        let Some(OverlaySource::Config(cfg)) = &device.overlay else {
            return Ok(());
        };
        if cfg.preimage_dir.is_some()
            || cfg.baseline_lower.is_some()
            || cfg.apply_target.is_some()
            || !cfg.access_policy.same_rules(&Default::default())
            || device.virtual_entries.iter().any(|entry| {
                ![GUEST_INIT_PATH, pvisor_init::api::CONFIG_PATH]
                    .iter()
                    .any(|s| s.trim_start_matches('/').as_bytes() == entry.name.as_bytes())
            })
        {
            return Ok(());
        }
        let mask = if cfg.excluded_paths.is_empty() {
            None
        } else {
            if !cfg.excluded_paths.iter().all(|p| {
                p.split('/').all(|c| {
                    !c.is_empty() && c != "." && c != ".." && c.len() <= 255 && !c.contains('\0')
                })
            }) {
                return Ok(());
            }
            let mode = if cfg!(target_os = "macos") {
                "fold"
            } else {
                "exact"
            };
            let spec = format!("{mode}:{}", cfg.excluded_paths.join("\0"));
            if spec.len() > crate::root_stage::RootStage::MASK_CAPACITY {
                return Ok(());
            }
            Some(spec)
        };
        let Some(work) = cfg.work_dir.as_deref() else {
            return Ok(());
        };
        let original_work = Path::new(work);
        if !original_work.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        let original_work = original_work.canonicalize()?;
        let target = Path::new(&cfg.upper_dir);
        if !target.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        let target = target.canonicalize()?;
        if fs::read_dir(&target)?.next().transpose()?.is_some() {
            return Ok(());
        }
        let Some(parent) = target.parent() else {
            return Ok(());
        };
        let dev = fs::metadata(&target)?.dev();
        if dev != fs::metadata(&original_work)?.dev() || dev != fs::metadata(parent)?.dev() {
            return Ok(());
        }
        let overlaps = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
        let backing = |p: &Path| overlaps(p, &target) || overlaps(p, &original_work);
        let lowers = cfg
            .lower_dirs
            .iter()
            .map(fs::canonicalize)
            .collect::<io::Result<Vec<_>>>()?;
        if overlaps(&target, &original_work) || lowers.iter().any(|p| backing(p)) {
            return Ok(());
        }
        for share in self.resources.fs.iter().filter(|f| f.fs_id != "/dev/root") {
            if let Some(dir) = &share.shared_dir {
                let dir = fs::canonicalize(dir)?;
                if backing(&dir) || (!share.read_only && lowers.iter().any(|l| overlaps(l, &dir))) {
                    return Ok(());
                }
            }
            if let Some(source) = &share.overlay {
                let OverlaySource::Config(config) = source else {
                    return Ok(());
                };
                for path in config
                    .lower_dirs
                    .iter()
                    .chain([&config.upper_dir])
                    .chain(config.work_dir.iter())
                    .chain(config.preimage_dir.iter())
                    .chain(config.apply_target.iter())
                {
                    let Ok(dir) = fs::canonicalize(path) else {
                        return Ok(());
                    };
                    if backing(&dir) || lowers.iter().any(|l| overlaps(l, &dir)) {
                        return Ok(());
                    }
                }
            }
        }
        let image = if cfg!(pvisor_mapped_image_lower)
            && lowers.len() == 1
            && cfg.excluded_paths.is_empty()
        {
            use pvisor_overlay_core::backend;
            if let Some(lease) = backend::stable_namespace(&lowers[0])? {
                lease.mapped_image()?
            } else if branch
                && matches!(
                    cfg.lower_mutability.as_slice(),
                    [pvisor_overlay_core::LayerMutability::Immutable]
                )
            {
                backend::native_image(&lowers[0])?
            } else {
                None
            }
        } else {
            None
        };
        let scratch = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .prefix(".pvisor-root-wal-")
            .tempdir_in(&original_work)?;
        if !crate::root_stage::RootStage::supports_replay(scratch.path())? {
            return Ok(());
        }
        let fork_root = branch.then(|| original_work.join("branch-wal"));
        let mount = fork_root.as_deref().unwrap_or(scratch.path());
        let baseline = mount.join("wal");
        let upper = mount.join("lower-upper");
        let work = mount.join("lower-work");
        if !restoring {
            if branch {
                fs::create_dir(mount)?;
            }
            fs::create_dir(&baseline)?;
            fs::create_dir(baseline.join("work"))?;
            drop(pvisor_overlay_core::OverlayCore::new(
                lowers,
                baseline.join("upper"),
                None,
            )?);
            fs::create_dir(&upper)?;
            fs::create_dir(&work)?;
        } else {
            for path in [mount, &baseline, &upper, &work] {
                if !path.symlink_metadata()?.is_dir() {
                    return Err(io::Error::other("invalid WAL fork mount"));
                }
            }
        }
        let mut lower = self.resources.fs[index].clone();
        lower.fs_id = WAL_LOWER_TAG.into();
        lower.read_only = true;
        lower.virtual_entries.clear();
        let Some(OverlaySource::Config(cfg)) = &mut lower.overlay else {
            unreachable!()
        };
        let utf8 = |path: &Path| {
            path.to_str().map(str::to_owned).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "root WAL backing path is not UTF-8",
                )
            })
        };
        cfg.upper_dir = utf8(&upper)?;
        cfg.work_dir = Some(utf8(&work)?);

        let window = Arc::new(crate::vmm::ram::root_wal_window()?);
        window.write_all_at(&crate::root_stage::wal_abi_version().to_le_bytes(), 8)?;
        let mut rng = rand::rngs::OsRng;
        let (baseline_id, generation) = if restoring {
            crate::root_stage::load_fork_window(mount, &window)?
        } else {
            (
                rng.try_next_u64().map_err(io::Error::other)?,
                rng.try_next_u64().map_err(io::Error::other)?,
            )
        };
        let mut stage = crate::root_stage::RootStage::new(
            scratch,
            target,
            baseline_id,
            generation,
            mask,
            fork_root,
        );
        if let Some(image) = image.as_ref().filter(|_| branch) {
            stage.bind_image_index(&image.index, image.len)?;
        }
        if !restoring {
            stage.write_masks(&window)?;
        }

        self.read_only_filesystem(WAL_STAGE_TAG, &baseline, true)?;
        self.resources.add_fs_device(lower);
        let boot = &mut self.resources.fs[index];
        boot.overlay = None;
        for name in ["dev", "wal", "lower", "merged"] {
            boot.virtual_entries.push(VirtualDirEntry {
                name: std::ffi::CString::new(name).unwrap(),
                entry: VirtualEntry {
                    mode: 0o755,
                    one_shot: false,
                    content: VirtualEntryContent::Dir {
                        children: Vec::new(),
                    },
                },
            });
        }
        self.resources.root_wal = Some(RootWal {
            window,
            stage: Arc::new(stage),
            image,
        });
        Ok(())
    }

    /// Build, invoke the ready callback, then enter the runner's event loop.
    /// Guest shutdown exits this isolated runner process.
    pub fn run(mut self, on_ready: impl FnOnce(VmmHandle) -> io::Result<()>) -> io::Result<()> {
        let mut startup = crate::startup_profile::Span::new("vm.runtime_configure", "runner");
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "linux", target_arch = "x86_64")
        ))]
        let restoring = self.resources.machine_restore.is_some();
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "linux", target_arch = "x86_64")
        )))]
        let restoring = false;
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "linux", target_arch = "x86_64")
        ))]
        let snapshot_kernel = self
            .resources
            .machine_restore
            .as_ref()
            .is_some_and(|restore| restore.state.kernel_layout.is_some());
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "linux", target_arch = "x86_64")
        )))]
        let snapshot_kernel = false;
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if self.resources.rust_native_kernel
            && self.resources.snapshot_profile
            && !restoring
            && self.resources.ram_backing.is_none()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Rust native live fork requires RAM backing or a matching restore",
            ));
        }
        if self.resources.rust_native_kernel
            && ((snapshot_kernel && !self.resources.snapshot_profile)
                || self.resources.kernel_bundle.is_some()
                || self.resources.external_kernel.is_some()
                || self.resources.firmware_config.is_some())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Rust native kernel selection conflicts with an explicitly configured kernel or restore",
            ));
        }
        if !snapshot_kernel
            && self.resources.kernel_bundle.is_none()
            && self.resources.external_kernel.is_none()
            && self.resources.firmware_config.is_none()
            && !cfg!(feature = "efi")
        {
            self.install_default_kernel(crate::firmware::embedded_kernel(
                self.resources.rust_native_kernel,
            ))?;
        }
        let native_policy = self
            .resources
            .rust_native_kernel
            .then(|| {
                NativePolicy::resolve(self.resources.vcpu_config().vcpu_count, |key| {
                    std::env::var_os(key)
                })
            })
            .transpose()?;
        let uses_default_cmdline = self.guest_cmdline.is_none();
        #[cfg(not(any(feature = "tee", feature = "aws-nitro")))]
        if self.resources.stage_image.is_some() {
            self.check_stage_profile(restoring)?;
        }
        let mut command = self
            .guest_cmdline
            .take()
            .unwrap_or_else(|| KernelCmdlineConfig {
                prolog: Some(format!("{DEFAULT_KERNEL_CMDLINE} init={GUEST_INIT_PATH}")),
                krun_env: Some("     ".into()),
                epilog: Some(" -- ".into()),
            });
        if self.deferred_root {
            use std::fmt::Write as _;
            write!(
                command.prolog.get_or_insert_with(String::new),
                " {}=1",
                pvisor_init::api::DEFERRED_ROOT_ENV
            )
            .expect("writing to String");
        }
        #[cfg(all(
            not(any(feature = "tee", feature = "efi", feature = "aws-nitro")),
            any(
                all(target_os = "linux", target_arch = "x86_64"),
                all(target_os = "macos", target_arch = "aarch64")
            )
        ))]
        if uses_default_cmdline {
            self.prepare_root_stage()?;
        }
        #[cfg(not(any(feature = "tee", feature = "aws-nitro")))]
        if ((self.resources.snapshot_profile && self.resources.rust_native_kernel)
            || self.root_wal_policy == RootWalPolicy::Required)
            && self.resources.root_wal.is_none()
        {
            let reason = if cfg!(pvisor_root_stage_wal_compatible) {
                "the selected VM or root filesystem is not eligible"
            } else {
                "the embedded kernel does not advertise the host WAL ABI"
            };
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("root WAL required: {reason}"),
            ));
        }
        #[cfg(not(any(feature = "tee", feature = "aws-nitro")))]
        if let Some(wal) = &self.resources.root_wal {
            use std::fmt::Write as _;
            let prolog = command.prolog.get_or_insert_with(String::new);
            let (baseline, generation) = wal.stage.session_ids();
            let role = if self.resources.stage_image.is_some() {
                "PVISOR_STAGE_WAL"
            } else {
                "PVISOR_ROOT_WAL"
            };
            write!(
                prolog,
                " {role}=1 pvisor_wal_window=1 pvisor_wal_stream=1 pvisor_wal_stage={baseline},{generation},checkpoint"
            )
            .unwrap();
            if self.resources.snapshot_profile {
                prolog.push_str(" pvisor_wal_fork=1");
            }
            if let Some(image) = &wal.image {
                write!(prolog, " pvisor_image_index={}", image.len).unwrap();
            }
        }
        if let Some(policy) = native_policy {
            use std::fmt::Write as _;
            self.resources.reclaim = policy.reclaim;
            let prolog = command.prolog.get_or_insert_with(String::new);
            // RNGK has no physical RTC, including on non-WAL Dockerfile RUN boots.
            let epoch = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?;
            write!(prolog, " pvisor_epoch_ns={}", epoch.as_nanos()).unwrap();
            prolog.push_str(" root=/dev/root earlycon");
            if uses_default_cmdline {
                prolog.push_str(" loglevel=warn");
            }
            policy.append_to(prolog);
            if std::env::var_os("PVISOR_RNGK_FS_TRACE").is_some_and(|v| v == "1") {
                prolog.push_str(" pvisor_fs_trace=1");
            }
            if std::env::var_os("PVISOR_RNGK_SYSCALL_PROFILE").is_some_and(|v| v == "1") {
                prolog.push_str(" pvisor_syscall_profile=1");
            }
            if let Some(direct) = &self.direct_inet {
                use std::net::SocketAddrV4;
                let invalid = || {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid native direct IPv4 route",
                    )
                };
                let value = direct.route.to_str().ok_or_else(invalid)?;
                let (role, endpoints) = value.split_once(',').ok_or_else(invalid)?;
                let (local, remote) = endpoints.split_once(',').ok_or_else(invalid)?;
                let local = local.parse::<SocketAddrV4>().map_err(|_| invalid())?;
                let remote = remote.parse::<SocketAddrV4>().map_err(|_| invalid())?;
                let listen = match role {
                    "listen" => true,
                    "connect" => false,
                    _ => return Err(invalid()),
                };
                use crate::devices::virtio::vsock::DIRECT_INET_PORT;
                if [local, remote]
                    .iter()
                    .any(|endpoint| endpoint.port() == 0 || !endpoint.ip().is_private())
                    || !self
                        .vsock_ports
                        .get(&DIRECT_INET_PORT)
                        .is_some_and(|(_, is_listener)| *is_listener == listen)
                {
                    return Err(invalid());
                }
                write!(prolog, " pvisor_direct_inet={role},{local},{remote}").unwrap();
                if let Some(path) = &direct.ring {
                    if !cfg!(all(target_os = "linux", target_arch = "x86_64"))
                        || self.resources.ram_backing.is_some()
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "native direct ring requires Linux x86_64 with private guest RAM",
                        ));
                    }
                    let ring = crate::vmm::ram::open_direct_ring(path)?;
                    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
                    {
                        if self.resources.split_irqchip
                            || self.resources.fs.iter().any(|fs| fs.shm_size.is_some())
                        {
                            return Err(io::Error::new(
                                io::ErrorKind::Unsupported,
                                "shared ring requires the KVM irqchip and no device memory windows",
                            ));
                        }
                        self.resources.direct_ring_bells = Some(
                            crate::vmm::direct_ring_bells::DirectRingBells::pair(&ring, listen)?,
                        );
                    }
                    self.resources.direct_ring = Some(ring);
                    prolog.push_str(" pvisor_direct_ring=1");
                }
            }
            if cfg!(all(target_os = "linux", target_arch = "x86_64"))
                && std::env::var_os("PVISOR_DIAG_NATIVE_TIMER_STATS").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
            {
                prolog.push_str(" pvisor_timer_stats=1");
            }
        }
        if self.guest_idle {
            command
                .prolog
                .get_or_insert_with(String::new)
                .push_str(" pvisor_idle=1");
            if self.disable_proactive_compaction {
                command
                    .prolog
                    .as_mut()
                    .unwrap()
                    .push_str(" sysctl.vm.compaction_proactiveness=0");
            }
        }
        let linux_idle_maintenance = self.guest_idle
            && !self.resources.rust_native_kernel
            && self.resources.vcpu_config().vcpu_count == 1;
        if linux_idle_maintenance {
            // Host profile enables the single-CPU PSI idle fix. Override only for A/B.
            let quiesce = match std::env::var("PVISOR_DIAG_PSI_IDLE_QUIESCE") {
                Ok(value) => value,
                Err(std::env::VarError::NotPresent) => "1".into(),
                Err(_) => return Err(io::Error::other("invalid PSI idle selector encoding")),
            };
            if !matches!(quiesce.as_str(), "0" | "1") {
                return Err(io::Error::other(
                    "PVISOR_DIAG_PSI_IDLE_QUIESCE must be 0 or 1",
                ));
            }
            command
                .prolog
                .get_or_insert_with(String::new)
                .push_str(&format!(" psi_idle_quiesce={quiesce}"));
        }
        if linux_idle_maintenance {
            let defer = match std::env::var("PVISOR_DIAG_PSI_IDLE_DEFER") {
                Ok(value) => value,
                Err(std::env::VarError::NotPresent) => "1".into(),
                Err(_) => return Err(io::Error::other("invalid PSI defer selector encoding")),
            };
            if !matches!(defer.as_str(), "0" | "1") {
                return Err(io::Error::other(
                    "PVISOR_DIAG_PSI_IDLE_DEFER must be 0 or 1",
                ));
            }
            command
                .prolog
                .get_or_insert_with(String::new)
                .push_str(&format!(" psi_idle_defer={defer}"));
        }
        if linux_idle_maintenance {
            // Only the authenticated single-vCPU handoff can park an empty check.
            let defer = match std::env::var("PVISOR_DIAG_WATCHDOG_IDLE_DEFER") {
                Ok(value) => value,
                Err(std::env::VarError::NotPresent) => "1".into(),
                Err(_) => return Err(io::Error::other("invalid watchdog defer selector encoding")),
            };
            if !matches!(defer.as_str(), "0" | "1") {
                return Err(io::Error::other(
                    "PVISOR_DIAG_WATCHDOG_IDLE_DEFER must be 0 or 1",
                ));
            }
            command
                .prolog
                .get_or_insert_with(String::new)
                .push_str(&format!(" pvisor_watchdog_defer={defer}"));
        }
        // Engineering-only Host selector; never inferred from guest/model input.
        if let Some(psi) =
            std::env::var_os("PVISOR_DIAG_GUEST_PSI").filter(|_| linux_idle_maintenance)
        {
            let psi = psi
                .to_str()
                .filter(|s| matches!(*s, "0" | "1"))
                .ok_or_else(|| io::Error::other("PVISOR_DIAG_GUEST_PSI must be 0 or 1"))?;
            command
                .prolog
                .get_or_insert_with(String::new)
                .push_str(&format!(" psi={psi}"));
        }
        self.resources
            .set_kernel_cmdline(command)
            .map_err(io::Error::other)?;
        self.resources
            .set_vsock_device(VsockDeviceConfig {
                direct_ring: self.resources.direct_ring.is_some(),
                vsock_id: "vsock0".into(),
                guest_cid: 3,
                host_port_map: None,
                unix_ipc_port_map: if self.vsock_ports.is_empty() {
                    None
                } else {
                    Some(self.vsock_ports)
                },
                tsi_flags: TsiFlags::empty(),
            })
            .map_err(io::Error::other)?;
        let mut events =
            EventManager::new().map_err(|e| io::Error::other(format!("event manager: {e:?}")))?;
        let (sender, receiver) = crossbeam_channel::unbounded();
        startup = startup.next("vm.build");
        let vm = B::build(&self.resources, &mut events, None, sender).map_err(|e| {
            io::Error::other(format!("build {} {} VM: {e}", B::NAME, B::Arch::NAME))
        })?;
        if let Some(hook) = self.exit_hook.take() {
            vm.lock()
                .map_err(|_| io::Error::other("VMM lock poisoned"))?
                .set_exit_hook(hook);
        }
        startup = startup.next("vm.ready_callback");
        let idle = vm.lock().unwrap().device_memory_gate().idle.clone();
        if self.guest_idle {
            idle.configure_cpus(self.resources.vcpu_config().vcpu_count);
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            if self.resources.rust_native_kernel && vm.lock().unwrap().supports_native_idle_wake() {
                idle.enable_native_wake();
            }
        }
        idle.set_offload_minimum(self.idle_offload_minimum);
        idle.enable(self.guest_idle);
        let handle = VmmHandle {
            idle,
            vmm: Arc::downgrade(&vm),
            transition: Arc::new(Mutex::new(())),
            cold_pager_started: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let balloon_reports = vm.lock().unwrap().device_memory_gate().free_reports();
        on_ready(handle.clone())?;
        startup = startup.next("vm.start_worker");
        B::start_worker(&self.resources, vm.clone(), receiver)?;
        if !restoring {
            vm.lock()
                .map_err(|_| io::Error::other("VMM lock poisoned"))?
                .resume()
                .map_err(|error| io::Error::other(format!("initial CPU resume: {error:?}")))?;
        }
        startup.complete(None);
        drop(startup);
        loop {
            events
                .run()
                .map_err(|e| io::Error::other(format!("VM event loop: {e:?}")))?;
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if let Some(reports) = &balloon_reports {
                crate::balloon_reclaim::process(&handle, reports)?;
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn test_builder() -> Builder<NativeBackend> {
    Builder::new(crate::api::VmConfig {
        shape: crate::api::VmShape {
            cpus: 1,
            memory_mib: 128,
        },
        kernel: crate::api::GuestKernel::Linux,
    })
    .unwrap()
}

#[cfg(test)]
mod firmware_tests {
    use super::*;

    #[test]
    fn task_stdio_replaces_implicit_console_and_validates() {
        let mut builder = test_builder();
        builder
            .task_stdio(0, 1, 2)
            .expect("explicit task stdio is accepted");
        assert!(builder.resources.disable_implicit_console);
        assert_eq!(builder.resources.virtio_consoles.len(), 1);
        assert!(matches!(
            builder.resources.virtio_consoles[0],
            crate::vmm::resources::VirtioConsoleConfigMode::Autoconfigure(_)
        ));
        // A second configuration fails without disturbing the first.
        assert!(builder.task_stdio(0, 1, 2).is_err());
        assert_eq!(builder.resources.virtio_consoles.len(), 1);
        // Omitting every stream is rejected.
        let mut empty = test_builder();
        assert!(empty.task_stdio(-1, -1, -1).is_err());
        assert!(!empty.resources.disable_implicit_console);
    }

    #[test]
    fn firmware_selection_validates_before_replacing_previous_path() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("selected-firmware");
        std::fs::write(&file, b"not a library").unwrap();
        let mut builder = test_builder();
        builder.set_firmware_path(file.clone()).unwrap();
        let selected = file.canonicalize().unwrap();
        assert_eq!(builder.firmware_path.as_ref(), Some(&selected));
        for invalid in [
            PathBuf::from("libkrunfw.so.5"),
            directory.path().to_path_buf(),
            directory.path().join("missing"),
        ] {
            assert!(builder.set_firmware_path(invalid).is_err());
            assert_eq!(builder.firmware_path.as_ref(), Some(&selected));
        }
    }

    #[test]
    fn default_embedded_kernel_precedes_selected_firmware() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("selected-firmware");
        std::fs::write(&file, b"not a library").unwrap();
        let mut builder = test_builder();
        builder.set_firmware_path(file.clone()).unwrap();
        std::fs::remove_file(file).unwrap();
        builder
            .install_default_kernel(Some(crate::api::KernelImage {
                bytes: Arc::from([1_u8, 2, 3, 4]),
                guest_address: 0x200000,
                entry_address: 0x200000,
            }))
            .unwrap();
        assert!(builder.resources.kernel_bundle.is_some());
    }

    #[test]
    fn selected_firmware_failure_does_not_fall_back() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("selected-firmware");
        std::fs::write(&file, b"not a library").unwrap();
        let mut builder = test_builder();
        builder.set_firmware_path(file.clone()).unwrap();
        let error = builder.install_default_kernel(None).unwrap_err();
        #[cfg(not(target_env = "musl"))]
        assert!(error.to_string().contains(&file.display().to_string()));
        #[cfg(target_env = "musl")]
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(builder.resources.kernel_bundle.is_none());
    }
}

#[cfg(not(any(feature = "tee", feature = "aws-nitro")))]
impl<B: Backend> Builder<B> {
    fn direct_ring_requested(&self) -> bool {
        self.direct_inet
            .as_ref()
            .is_some_and(|route| route.ring.is_some())
    }

    pub(crate) fn check_stage_profile(&self, restoring: bool) -> io::Result<()> {
        if !self.resources.rust_native_kernel
            || restoring
            || self.resources.snapshot_profile
            || self.root_wal_policy != RootWalPolicy::Disabled
            || self.guest_cmdline.is_some()
            || self.resources.fs.iter().any(|fs| fs.shm_size.is_some())
            || self.direct_ring_requested()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "stage index requires fresh RNGK without root WAL, snapshots, custom commands, DAX or direct ring",
            ));
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64", not(feature = "efi")))]
    pub(crate) fn stage_filesystem(
        &mut self,
        index: Arc<File>,
        objects: Arc<dyn pvisor_overlay_core::backend::ImageObjects>,
        commit: Option<crate::api::StageCommit>,
    ) -> io::Result<()> {
        if !cfg!(pvisor_mapped_stage) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "embedded RNGK lacks mapped stage support",
            ));
        }
        let Some(commit) = commit else {
            return self.install_stage(index, objects);
        };
        self.check_stage_profile(self.resources.machine_restore.is_some())?;
        use crate::vmm::resources::{RootWal, WAL_STAGE_TAG};
        use rand::TryRngCore;
        use std::os::unix::fs::FileExt;
        if !cfg!(pvisor_stage_wal) || self.resources.fs.iter().any(|fs| fs.fs_id == WAL_STAGE_TAG) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "requires a dedicated compatible RNGK workspace WAL",
            ));
        }
        let scratch = tempfile::Builder::new().prefix("pvisor-stage-").tempdir()?;
        let seed = scratch.path().canonicalize()?.join("wal");
        std::fs::create_dir(&seed)?;
        std::fs::create_dir(seed.join("upper"))?;
        std::fs::create_dir(seed.join("work"))?;
        let window = Arc::new(crate::vmm::ram::root_wal_window()?);
        window.write_all_at(&crate::root_stage::wal_abi_version().to_le_bytes(), 8)?;
        let mut rng = rand::rngs::OsRng;
        let mut stage = crate::root_stage::RootStage::new(
            scratch,
            seed.clone(),
            rng.try_next_u64().map_err(io::Error::other)?,
            rng.try_next_u64().map_err(io::Error::other)?,
            None,
            None,
        );
        stage.bind_workspace(commit)?;
        self.install_stage(index, objects)?;
        if let Err(error) = self.read_only_filesystem(WAL_STAGE_TAG, &seed, true) {
            self.resources.stage_image = None;
            self.resources.fs.pop();
            return Err(error);
        }
        self.resources.root_wal = Some(RootWal {
            window,
            stage: Arc::new(stage),
            image: None,
        });
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64", not(feature = "efi")))]
    fn install_stage(
        &mut self,
        index: Arc<File>,
        objects: Arc<dyn pvisor_overlay_core::backend::ImageObjects>,
    ) -> io::Result<()> {
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        use std::os::unix::fs::{FileExt, MetadataExt};
        self.check_stage_profile(self.resources.machine_restore.is_some())?;
        let meta = index.metadata()?;
        let flags = OFlag::from_bits_retain(fcntl(&*index, FcntlArg::F_GETFL)?);
        if !meta.is_file()
            || meta.mode() & 0o222 != 0
            || flags.intersects(OFlag::O_WRONLY | OFlag::O_RDWR)
            || !(4096..=64 << 20).contains(&meta.len())
            || !meta.len().is_multiple_of(4096)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid read-only stage index",
            ));
        }
        let mut header = [0; 16];
        index.read_exact_at(&mut header, 0)?;
        let nodes = u32::from_le_bytes(header[8..12].try_into().unwrap()) as u64;
        let entries = u32::from_le_bytes(header[12..16].try_into().unwrap()) as u64;
        if &header[..8] == b"PVSTGIM1" && !cfg!(pvisor_stage_inodes) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "embedded RNGK lacks stage inode support",
            ));
        }
        if !matches!(&header[..8], b"PVIOCIM1" | b"PVSTGIM1")
            || nodes == 0
            || 16 + nodes * 64 + entries * 12 > meta.len()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid stage namespace header",
            ));
        }
        self.attach_fs(FsDeviceConfig {
            fs_id: crate::api::STAGE_TAG.into(),
            shared_dir: None,
            semantics: PermissionSemantics::LinuxComplete,
            shm_size: None,
            read_only: true,
            managed: false,
            keep_file_pages: false,
            metadata_ttl: Duration::ZERO,
            overlay: None,
            virtual_entries: Vec::new(),
        })?;
        self.resources.stage_image = Some(pvisor_overlay_core::backend::MappedImage {
            index,
            len: meta.len() as usize,
            objects,
        });
        Ok(())
    }

    fn attach_fs(&mut self, mut config: FsDeviceConfig) -> io::Result<()> {
        if config.fs_id.is_empty() || self.resources.fs.iter().any(|fs| fs.fs_id == config.fs_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty or duplicate filesystem tag",
            ));
        }
        #[cfg(feature = "init-blob")]
        if config.fs_id == "/dev/root" && self.implicit_init {
            config.virtual_entries.push(VirtualDirEntry {
                name: std::ffi::CString::new(GUEST_INIT_PATH.trim_start_matches('/'))
                    .expect("guest init basename"),
                entry: VirtualEntry {
                    mode: 0o755,
                    one_shot: true,
                    content: VirtualEntryContent::File {
                        data: Arc::from(include_bytes!(env!("PVISOR_GUEST_BINARY")).as_slice()),
                    },
                },
            });
        }
        self.resources.add_fs_device(config);
        Ok(())
    }
    pub fn filesystem(
        &mut self,
        tag: &str,
        path: &std::path::Path,
        shm_size: usize,
    ) -> io::Result<()> {
        self.filesystem_with_metadata_ttl(tag, path, shm_size, Duration::ZERO)
    }

    pub(crate) fn filesystem_with_metadata_ttl(
        &mut self,
        tag: &str,
        path: &std::path::Path,
        shm_size: usize,
        metadata_ttl: Duration,
    ) -> io::Result<()> {
        if shm_size != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "writable DAX requires an explicit lifecycle contract; use immutable_filesystem",
            ));
        }
        self.attach_fs(FsDeviceConfig {
            fs_id: tag.into(),
            shared_dir: Some(
                path.to_str()
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "filesystem path is not UTF-8")
                    })?
                    .into(),
            ),
            semantics: PermissionSemantics::LinuxComplete,
            shm_size: (shm_size != 0).then_some(shm_size),
            read_only: false,
            managed: false,
            keep_file_pages: false,
            metadata_ttl,
            overlay: None,
            virtual_entries: Vec::new(),
        })
    }
    pub(crate) fn read_only_filesystem(
        &mut self,
        tag: &str,
        path: &std::path::Path,
        keep_file_pages: bool,
    ) -> io::Result<()> {
        if !path.is_absolute() || !path.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "read-only share requires an absolute existing directory",
            ));
        }
        self.attach_fs(FsDeviceConfig {
            fs_id: tag.into(),
            shared_dir: Some(
                path.to_str()
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "filesystem path is not UTF-8")
                    })?
                    .into(),
            ),
            semantics: PermissionSemantics::LinuxComplete,
            shm_size: None,
            read_only: true,
            managed: false,
            keep_file_pages,
            metadata_ttl: if keep_file_pages {
                Duration::from_secs(60)
            } else {
                Duration::ZERO
            },
            overlay: None,
            virtual_entries: Vec::new(),
        })
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn managed_filesystem(
        &mut self,
        tag: &str,
        path: &std::path::Path,
        read_only: bool,
    ) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(path)?;
        if !path.is_absolute() || !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() }
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "managed share requires an absolute owned nonsymlink directory",
            ));
        }
        #[cfg(target_arch = "x86_64")]
        if self.resources.snapshot_profile || self.resources.machine_restore.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "managed shares cannot use snapshot/restore profiles",
            ));
        }
        self.attach_fs(FsDeviceConfig {
            fs_id: tag.into(),
            shared_dir: Some(
                path.to_str()
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "filesystem path is not UTF-8")
                    })?
                    .into(),
            ),
            semantics: PermissionSemantics::LinuxComplete,
            shm_size: None,
            read_only,
            managed: true,
            keep_file_pages: false,
            metadata_ttl: Duration::ZERO,
            overlay: None,
            virtual_entries: Vec::new(),
        })
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) fn immutable_filesystem(
        &mut self,
        tag: &str,
        path: &std::path::Path,
        window: usize,
    ) -> io::Result<()> {
        const UNIT: usize = 2 << 20;
        if !(UNIT..=1 << 30).contains(&window)
            || !window.is_multiple_of(UNIT)
            || !path.is_absolute()
            || !path.is_dir()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "DAX requires an absolute directory and a 2 MiB-aligned window between 2 MiB and 1 GiB",
            ));
        }
        if self.resources.snapshot_profile || self.resources.machine_restore.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "DAX cannot be attached to a snapshot/restore profile",
            ));
        }
        let shared_dir = path
            .to_str()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "filesystem path is not UTF-8")
            })?
            .to_owned();
        self.attach_fs(FsDeviceConfig {
            fs_id: tag.into(),
            shared_dir: Some(shared_dir),
            semantics: PermissionSemantics::LinuxComplete,
            shm_size: Some(window),
            read_only: true,
            managed: false,
            keep_file_pages: false,
            metadata_ttl: Duration::ZERO,
            overlay: None,
            virtual_entries: Vec::new(),
        })
    }
    pub fn overlay(
        &mut self,
        tag: &str,
        overlay: OverlayConfig,
        shm_size: usize,
    ) -> io::Result<()> {
        if shm_size != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "DAX is not supported for writable merged overlays",
            ));
        }
        if overlay.lower_dirs.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "overlay requires a lower directory",
            ));
        }
        self.attach_fs(FsDeviceConfig {
            fs_id: tag.into(),
            shared_dir: None,
            semantics: overlay.semantics,
            shm_size: (shm_size != 0).then_some(shm_size),
            read_only: false,
            managed: false,
            keep_file_pages: false,
            metadata_ttl: Duration::ZERO,
            overlay: Some(OverlaySource::Config(Box::new(overlay))),
            virtual_entries: Vec::new(),
        })
    }

    #[cfg(all(
        target_os = "linux",
        target_arch = "x86_64",
        feature = "init-blob",
        not(feature = "efi")
    ))]
    pub(crate) fn deferred_root(
        &mut self,
        prepare: crate::vmm::vmm_config::fs::PrepareOverlay,
    ) -> io::Result<()> {
        use pvisor_init::api::{DEFERRED_ROOT_MOUNTPOINT, DEFERRED_ROOT_TAG};
        if !self.implicit_init
            || self.resources.rust_native_kernel
            || self.resources.snapshot_profile
            || self.guest_idle
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "deferred root requires fresh Linux firmware and built-in init",
            ));
        }
        if self
            .resources
            .fs
            .iter()
            .any(|fs| matches!(fs.fs_id.as_str(), "/dev/root" | DEFERRED_ROOT_TAG))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "deferred root conflicts with an existing filesystem",
            ));
        }
        let attachment = |tag: &str, overlay, virtual_entries| FsDeviceConfig {
            fs_id: tag.into(),
            shared_dir: None,
            semantics: PermissionSemantics::LinuxComplete,
            shm_size: None,
            read_only: false,
            managed: false,
            keep_file_pages: false,
            metadata_ttl: Duration::ZERO,
            overlay,
            virtual_entries,
        };
        let mountpoint = |name: &str| VirtualDirEntry {
            name: std::ffi::CString::new(name.trim_start_matches('/')).expect("mountpoint literal"),
            entry: VirtualEntry {
                mode: 0o755,
                one_shot: false,
                content: VirtualEntryContent::Dir {
                    children: Vec::new(),
                },
            },
        };
        self.attach_fs(attachment(
            "/dev/root",
            None,
            vec![mountpoint("/dev"), mountpoint(DEFERRED_ROOT_MOUNTPOINT)],
        ))?;
        self.resources.add_fs_device(attachment(
            DEFERRED_ROOT_TAG,
            Some(OverlaySource::Deferred(Arc::new(Mutex::new(Some(prepare))))),
            Vec::new(),
        ));
        self.deferred_root = true;
        Ok(())
    }

    pub fn virtual_file(
        &mut self,
        tag: &str,
        path: &str,
        data: impl Into<Arc<[u8]>>,
        mode: u32,
        one_shot: bool,
    ) -> io::Result<()> {
        if matches!(
            tag,
            crate::api::STAGE_TAG | crate::vmm::resources::WAL_STAGE_TAG
        ) && self.resources.stage_image.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "stage index owns the complete namespace",
            ));
        }
        if self.deferred_root && matches!(tag, "/dev/root" | pvisor_init::api::DEFERRED_ROOT_TAG) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "deferred root owns its virtual entries",
            ));
        }
        let fs = self
            .resources
            .fs
            .iter_mut()
            .find(|fs| fs.fs_id == tag)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown filesystem tag"))?;
        let components: Vec<_> = path.strip_prefix('/').unwrap_or(path).split('/').collect();
        if components
            .iter()
            .any(|c| c.is_empty() || *c == "." || *c == ".." || c.contains('\0'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid virtual file path",
            ));
        }
        let (leaf, parents) = components
            .split_last()
            .expect("split always has a component");
        let mut entries = &mut fs.virtual_entries;
        for component in parents {
            let dir = entries
                .iter_mut()
                .find(|e| e.name.as_bytes() == component.as_bytes())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "virtual parent does not exist")
                })?;
            match &mut dir.entry.content {
                VirtualEntryContent::Dir { children } => entries = children,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::NotADirectory,
                        "virtual parent is a file",
                    ));
                }
            }
        }
        if entries.iter().any(|e| e.name.as_bytes() == leaf.as_bytes()) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "duplicate virtual entry",
            ));
        }
        entries.push(VirtualDirEntry {
            name: std::ffi::CString::new(*leaf).map_err(io::Error::other)?,
            entry: VirtualEntry {
                mode,
                one_shot,
                content: VirtualEntryContent::File { data: data.into() },
            },
        });
        Ok(())
    }
}
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
impl<B: crate::backend::SnapshotBackend> Builder<B> {
    pub fn snapshot_profile(&mut self) -> io::Result<()> {
        self.configure_snapshot_profile(self.resources.machine_restore.is_some())
    }

    fn configure_snapshot_profile(&mut self, restoring: bool) -> io::Result<()> {
        if self.deferred_root {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "deferred root cannot use snapshot profiles",
            ));
        }
        if self.resources.rust_native_kernel
            && !(cfg!(all(
                target_os = "linux",
                target_arch = "x86_64",
                pvisor_root_stage_wal_compatible
            )) && self.resources.vcpu_config().vcpu_count <= 2
                && (restoring || self.resources.ram_backing.is_some()))
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Rust native snapshot requires Linux x86_64 root WAL, 1–2 vCPUs and live-fork RAM backing or restore",
            ));
        }
        #[cfg(not(any(feature = "tee", feature = "aws-nitro")))]
        if self.resources.fs.iter().any(|fs| fs.managed) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "managed shares cannot use snapshot profiles",
            ));
        }
        if self.resources.shared_kernel_base.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "shared boot kernel baseline cannot use snapshot profiles",
            ));
        }
        if self.guest_idle {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "idle handoff cannot snapshot",
            ));
        }
        #[cfg(not(feature = "tee"))]
        if self.resources.fs.iter().any(|fs| fs.shm_size.is_some()) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "snapshot profiles do not support DAX windows",
            ));
        }
        if self.resources.nested_enabled {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "snapshot does not support nested virtualization",
            ));
        }
        self.resources.snapshot_profile = true;
        Ok(())
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) fn set_branch_delta(&mut self, delta: File) {
        self.resources.branch_delta = Some(Arc::new(delta));
    }
    pub fn machine_restore(
        &mut self,
        restore: crate::vmm::snapshot::MachineRestore,
    ) -> io::Result<()> {
        if cfg!(any(feature = "tee", feature = "aws-nitro", feature = "efi")) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "restore requires a plain bundled-kernel VM",
            ));
        }
        restore
            .validate(self.resources.vcpu_config().vcpu_count as usize)
            .map_err(io::Error::other)?;
        if self.resources.ram_backing.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "machine restore cannot use writable RAM backing",
            ));
        }
        self.configure_snapshot_profile(true)?;
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            self.resources.branch_delta = None;
        }
        self.resources.machine_restore = Some(Arc::new(restore));
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TimerPolicy {
    Periodic,
    Deadline,
    ExecutionClock,
}

#[derive(Debug, PartialEq, Eq)]
enum SyscallPolicy {
    Standard,
    Gateway,
}

struct NativePolicy {
    timer: TimerPolicy,
    syscall: SyscallPolicy,
    reclaim: ReclaimPolicy,
}

impl NativePolicy {
    fn resolve(vcpus: u8, get: impl Fn(&str) -> Option<std::ffi::OsString>) -> io::Result<Self> {
        use std::os::unix::ffi::OsStrExt;

        let kvm = cfg!(all(target_os = "linux", target_arch = "x86_64"));
        let single = vcpus == 1;
        let timer = match get("PVISOR_DIAG_NATIVE_TIMER")
            .as_deref()
            .map(OsStrExt::as_bytes)
        {
            None | Some(b"auto") => {
                if single && (kvm || cfg!(target_arch = "aarch64")) {
                    TimerPolicy::ExecutionClock
                } else if kvm {
                    TimerPolicy::Deadline
                } else {
                    TimerPolicy::Periodic
                }
            }
            Some(b"periodic") => TimerPolicy::Periodic,
            Some(b"deadline") if kvm => TimerPolicy::Deadline,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "PVISOR_DIAG_NATIVE_TIMER requires auto, periodic or deadline (Linux x86-64 only)",
                ));
            }
        };
        // An override can opt out, but never grant an SMP continuation.
        let gateway = kvm && single;
        #[cfg(any(test, feature = "test_utils"))]
        let gateway = gateway && get("PVISOR_RNGK_VDSO_REDIRECT").is_none_or(|v| v == "1");
        let syscall = if gateway {
            SyscallPolicy::Gateway
        } else {
            SyscallPolicy::Standard
        };
        let reclaim = if kvm {
            match get("PVISOR_DIAG_NATIVE_FREE_PAGE_REPORTING")
                .as_deref()
                .map(OsStrExt::as_bytes)
            {
                None | Some(b"1") => ReclaimPolicy::AllowWalSource,
                Some(b"anonymous") => ReclaimPolicy::Anonymous,
                Some(b"0") => ReclaimPolicy::Disabled,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "PVISOR_DIAG_NATIVE_FREE_PAGE_REPORTING requires 0, 1 or anonymous",
                    ));
                }
            }
        } else {
            ReclaimPolicy::Disabled
        };
        Ok(Self {
            timer,
            syscall,
            reclaim,
        })
    }

    fn append_to(self, prolog: &mut String) {
        prolog.push_str(match self.timer {
            TimerPolicy::Periodic => "",
            TimerPolicy::Deadline => " pvisor_wall_deadline=1",
            TimerPolicy::ExecutionClock if cfg!(target_arch = "aarch64") => " pvisor_cpu_runtime=1",
            TimerPolicy::ExecutionClock => " pvisor_wall_deadline=1 pvisor_cpu_runtime=1",
        });
        if self.syscall == SyscallPolicy::Gateway {
            prolog.push_str(" pvisor_vdso_redirect=1");
        }
        if self.reclaim != ReclaimPolicy::Disabled {
            prolog.push_str(" pvisor_free_page_reporting=1");
        }
    }
}

/// Custom init has a narrow, validated command contract instead of exposing a
/// raw kernel-command-line setter or inheriting arbitrary host environment.
fn command_line<A: Architecture>(
    command: &crate::api::GuestCommand,
) -> io::Result<KernelCmdlineConfig> {
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidInput, message);
    fn printable(value: &str) -> bool {
        value
            .bytes()
            .all(|b| (b' '..=b'~').contains(&b) && b != b'"')
    }
    for path in [&command.executable, &command.working_directory] {
        if !path.starts_with('/') || !printable(path) || path.contains(' ') {
            return Err(invalid(
                "custom init paths must be absolute printable paths without spaces or quotes",
            ));
        }
    }
    if command.arguments.iter().any(|value| !printable(value)) {
        return Err(invalid("unsupported custom init argument quoting"));
    }
    let mut env = Vec::with_capacity(command.environment.len());
    for (key, value) in &command.environment {
        if key.is_empty()
            || key.starts_with("KRUN_")
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !printable(value)
        {
            return Err(invalid("invalid custom init environment entry"));
        }
        env.push(format!("\"{key}={value}\""));
    }
    let config = KernelCmdlineConfig {
        prolog: Some(format!("{DEFAULT_KERNEL_CMDLINE} init={GUEST_INIT_PATH}")),
        krun_env: Some(format!(
            " KRUN_INIT={} KRUN_WORKDIR={}   {}",
            command.executable,
            command.working_directory,
            env.join(" ")
        )),
        epilog: Some(format!(
            " -- {}",
            command
                .arguments
                .iter()
                .map(|arg| format!("\"{arg}\""))
                .collect::<Vec<_>>()
                .join(" ")
        )),
    };
    let mut checked = crate::kernel::cmdline::Cmdline::new(A::CMDLINE_MAX_SIZE);
    for part in [&config.prolog, &config.krun_env, &config.epilog]
        .into_iter()
        .flatten()
    {
        checked
            .insert_str(part)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    }
    Ok(config)
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    use crate::api::GuestCommand;

    #[cfg(not(any(feature = "tee", feature = "aws-nitro")))]
    #[rstest::rstest]
    #[case::ordinary(false, None, false)]
    #[case::orphan_zero(false, Some("0"), false)]
    #[case::orphan_path(false, Some("/missing"), false)]
    #[case::stream_only(true, None, false)]
    #[case::ring(true, Some("/proc/self/fd/9"), true)]
    #[case::zero_is_a_path_not_a_switch(true, Some("0"), true)]
    fn direct_ring_needs_a_route_and_path(
        #[case] route: bool,
        #[case] path: Option<&str>,
        #[case] blocked: bool,
    ) {
        let mut vm = test_builder();
        vm.resources.rust_native_kernel = true;
        vm.direct_inet = DirectInet::resolve(|key| match key {
            "PVISOR_DIAG_NATIVE_DIRECT_INET" => {
                route.then(|| "listen,10.0.0.1:1,10.0.0.2:2".into())
            }
            "PVISOR_DIAG_NATIVE_DIRECT_RING" => path.map(Into::into),
            _ => unreachable!(),
        });
        assert_eq!(vm.direct_ring_requested(), blocked);
        assert_eq!(vm.check_stage_profile(false).is_err(), blocked);
    }

    #[cfg(all(
        target_os = "linux",
        target_arch = "x86_64",
        not(any(feature = "tee", feature = "aws-nitro", feature = "efi"))
    ))]
    #[test]
    fn stage_device_has_no_host_directory_or_mutable_fallback() -> io::Result<()> {
        use std::{io::Write, os::unix::fs::PermissionsExt};
        struct Objects;
        impl pvisor_overlay_core::backend::ImageObjects for Objects {
            fn read(&self, _: u64, _: u64, _: u32, _: &mut dyn Write) -> io::Result<usize> {
                panic!("unexpected read")
            }
        }
        let mut builder = test_builder();
        builder.resources.rust_native_kernel = true;
        let mut tmp = tempfile::NamedTempFile::new()?;
        tmp.write_all(b"PVIOCIM1\x01\0\0\0\0\0\0\0")?;
        tmp.as_file().set_len(4096)?;
        let open = || File::open(tmp.path()).map(Arc::new);
        assert!(builder.install_stage(open()?, Arc::new(Objects)).is_err());
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o400))?;
        assert!(
            builder
                .install_stage(Arc::new(tmp.as_file().try_clone()?), Arc::new(Objects))
                .is_err()
        );
        assert!(builder.resources.fs.is_empty());
        builder.install_stage(open()?, Arc::new(Objects))?;
        assert!(builder.install_stage(open()?, Arc::new(Objects)).is_err());
        assert!(
            builder
                .virtual_file(crate::api::STAGE_TAG, "x", vec![], 0o444, false)
                .is_err()
        );
        let [fs] = &builder.resources.fs[..] else {
            panic!("expected one device")
        };
        assert_eq!(fs.fs_id, crate::api::STAGE_TAG);
        assert!(
            fs.read_only
                && fs.shared_dir.is_none()
                && fs.overlay.is_none()
                && fs.shm_size.is_none()
        );
        builder.resources.snapshot_profile = true;
        assert!(builder.check_stage_profile(false).is_err());
        Ok(())
    }

    fn command() -> GuestCommand {
        GuestCommand {
            executable: "/payload".into(),
            arguments: vec![],
            environment: Default::default(),
            working_directory: "/".into(),
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn native_reclaim_rejects_unknown_authority() {
        let policy = NativePolicy::resolve(1, |key| {
            (key == "PVISOR_DIAG_NATIVE_FREE_PAGE_REPORTING").then(|| "typo".into())
        });
        assert!(matches!(policy, Err(e) if e.kind() == io::ErrorKind::InvalidInput));
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[rstest::rstest]
    #[case::ordinary(None, ReclaimPolicy::AllowWalSource)]
    #[case::explicit(Some("1"), ReclaimPolicy::AllowWalSource)]
    #[case::no_file_backing(Some("anonymous"), ReclaimPolicy::Anonymous)]
    #[case::off(Some("0"), ReclaimPolicy::Disabled)]
    fn native_reclaim_policy(#[case] setting: Option<&str>, #[case] expected: ReclaimPolicy) {
        let policy = NativePolicy::resolve(1, |key| match key {
            "PVISOR_DIAG_NATIVE_FREE_PAGE_REPORTING" => setting.map(Into::into),
            _ => None,
        })
        .unwrap();
        assert_eq!(policy.reclaim, expected);
        let mut args = String::new();
        policy.append_to(&mut args);
        assert_eq!(
            args.contains("pvisor_free_page_reporting=1"),
            expected != ReclaimPolicy::Disabled
        );
    }

    #[rstest::rstest]
    #[case::single_default(1, None, true)]
    #[case::single_opt_out(1, Some("0"), false)]
    #[case::single_opt_in(1, Some("1"), true)]
    #[case::invalid_override(1, Some("invalid"), false)]
    #[case::smp_default(2, None, false)]
    #[case::smp_cannot_force_gateway(4, Some("1"), false)]
    #[case::smp_opt_out(4, Some("0"), false)]
    fn rust_native_vdso_redirect(
        #[case] vcpus: u8,
        #[case] setting: Option<&str>,
        #[case] expected: bool,
    ) {
        let policy = NativePolicy::resolve(vcpus, |key| match key {
            "PVISOR_RNGK_VDSO_REDIRECT" => setting.map(Into::into),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            policy.syscall == SyscallPolicy::Gateway,
            cfg!(all(target_os = "linux", target_arch = "x86_64")) && expected
        );
    }

    #[rstest::rstest]
    #[case::single_default(1, None, true, " pvisor_wall_deadline=1 pvisor_cpu_runtime=1")]
    #[case::single_auto(1, Some("auto"), false, " pvisor_wall_deadline=1 pvisor_cpu_runtime=1")]
    #[case::single_deadline(1, Some("deadline"), true, " pvisor_wall_deadline=1")]
    #[case::single_periodic(1, Some("periodic"), false, "")]
    #[case::smp_default(2, None, false, " pvisor_wall_deadline=1")]
    #[case::smp_auto(64, Some("auto"), true, " pvisor_wall_deadline=1")]
    #[case::smp_deadline(4, Some("deadline"), false, " pvisor_wall_deadline=1")]
    #[case::smp_periodic(4, Some("periodic"), true, "")]
    #[case::invalid(1, Some("typo"), true, "")]
    fn rust_native_timer_mode(
        #[case] vcpus: u8,
        #[case] timer: Option<&str>,
        #[case] reporting: bool,
        #[case] expected: &str,
    ) {
        let kvm = cfg!(all(target_os = "linux", target_arch = "x86_64"));
        let policy = NativePolicy::resolve(vcpus, |key| match key {
            "PVISOR_DIAG_NATIVE_TIMER" => timer.map(Into::into),
            "PVISOR_DIAG_NATIVE_FREE_PAGE_REPORTING" if !reporting => Some("0".into()),
            _ => None,
        });
        if timer == Some("typo") || (!kvm && timer == Some("deadline")) {
            assert!(matches!(policy, Err(e) if e.kind() == io::ErrorKind::InvalidInput));
            return;
        }
        let expected = if kvm {
            expected
        } else if cfg!(target_arch = "aarch64") && vcpus == 1 && timer != Some("periodic") {
            " pvisor_cpu_runtime=1"
        } else {
            ""
        };
        let mut args = String::new();
        policy.unwrap().append_to(&mut args);
        let mut expected = expected.to_owned();
        if kvm && vcpus == 1 {
            expected.push_str(" pvisor_vdso_redirect=1");
        }
        if kvm && reporting {
            expected.push_str(" pvisor_free_page_reporting=1");
        }
        assert_eq!(args, expected);
    }

    #[cfg(not(any(feature = "tee", feature = "aws-nitro")))]
    #[test]
    fn public_overlay_defaults_to_immutable_and_preserves_explicit_mutable() {
        use crate::api::{OverlayConfig, PermissionSemantics, VmBuilder, VmConfiguration};
        use pvisor_overlay_core::LayerMutability::{Immutable, Mutable};
        let root = tempfile::tempdir().unwrap();
        for (declarations, expected) in [(vec![], Immutable), (vec![Mutable], Mutable)] {
            let mut vm = VmBuilder::new(1, 128).unwrap();
            vm.overlay(
                "root",
                OverlayConfig {
                    lower_dirs: vec![root.path().to_owned()],
                    lower_mutability: declarations,
                    upper_dir: root.path().join("upper"),
                    work_dir: None,
                    preimage_dir: None,
                    apply_target: None,
                    baseline_lower: None,
                    baseline_content_index: None,
                    excluded_paths: vec![],
                    access_policy: Default::default(),
                    semantics: PermissionSemantics::LinuxComplete,
                },
                0,
            )
            .unwrap();
            let Some(OverlaySource::Config(config)) = &vm.inner.resources.fs[0].overlay else {
                panic!("eager overlay config missing");
            };
            assert_eq!(config.lower_mutability, [expected]);
        }
    }

    #[test]
    fn custom_init_preserves_the_explicit_empty_legacy_command_contract() {
        let result = command_line::<<NativeBackend as Backend>::Arch>(&command()).unwrap();
        assert!(
            result
                .prolog
                .as_deref()
                .unwrap()
                .ends_with(" init=/init.pvisor")
        );
        assert_eq!(
            result.krun_env.as_deref(),
            Some(" KRUN_INIT=/payload KRUN_WORKDIR=/   ")
        );
        assert_eq!(result.epilog.as_deref(), Some(" -- "));
    }

    #[test]
    fn invalid_custom_commands_preserve_the_previous_configuration() {
        let mut builder = test_builder();
        assert!(builder.guest_command(command()).is_err());
        builder.disable_implicit_init().unwrap();
        builder.guest_command(command()).unwrap();
        let saved = builder.guest_cmdline.clone();
        let mut bad = command();
        bad.arguments.push("injected\" argument".into());
        assert!(builder.guest_command(bad).is_err());
        assert_eq!(builder.guest_cmdline, saved);
        let mut bad = command();
        bad.environment.insert("KRUN_INIT".into(), "/other".into());
        assert!(builder.guest_command(bad).is_err());
        assert_eq!(builder.guest_cmdline, saved);
        let mut bad = command();
        bad.arguments
            .push("x".repeat(<NativeBackend as Backend>::Arch::CMDLINE_MAX_SIZE));
        assert!(builder.guest_command(bad).is_err());
        assert_eq!(builder.guest_cmdline, saved);
    }

    #[cfg(feature = "net")]
    #[test]
    fn dhcp_is_explicit_and_the_runtime_owns_the_network_descriptor() {
        use std::io::Read;
        let mut builder = test_builder();
        let (stream, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        builder
            .network(
                stream,
                [2, 0, 0, 0, 0, 1],
                crate::api::NetworkOptions::default(),
            )
            .unwrap();
        assert!(!builder.resources.dhcp_client);
        drop(builder);
        // Dropping unbooted configuration closes its owned transport, without a worker leak.
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        let mut builder = test_builder();
        let (stream, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        builder
            .network(
                stream,
                [2, 0, 0, 0, 0, 1],
                crate::api::NetworkOptions { guest_dhcp: true },
            )
            .unwrap();
        assert!(builder.resources.dhcp_client);
    }
}
