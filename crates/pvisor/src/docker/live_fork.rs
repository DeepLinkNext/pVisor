//! Same-host fork of a quiescent OCI container, using a sealed shared RAM file.
use super::*;
use crate::environment_snapshot::{TreeInventory, copy_live_tree};
use crate::image::cache::RetainedImage;
use pvisor_journal::api::{DurableFiles, Persistence};
use pvisor_vm::api::{
    MachineRestore, MachineSnapshot, RamRestoreExtent, SnapshotCapture, SnapshotControl,
    SnapshotState, VmmHandle,
};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixListener;
use std::sync::Arc;

const RAM_FD: &str = "PVISOR_INTERNAL_COW_RAM_FD";
const SEALS: i32 = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;

fn check_disjoint_cgroup(group: &Path, previous: &[PathBuf]) -> anyhow::Result<()> {
    ensure!(
        previous
            .iter()
            .all(|other| !group.starts_with(other) && !other.starts_with(group)),
        "overlapping child cgroups"
    );
    Ok(())
}

pub(super) fn validate(config: &Create) -> anyhow::Result<()> {
    ensure!(
        config.branchable
            && !config.network
            && config.ports.is_empty()
            && config.mounts.is_empty()
            && config.peers.is_none()
            && !config.interactive
            && config.tty.is_none()
            && config.healthcheck.is_none()
            && !config.auto_remove
            && config.restart == RestartPolicy::No
            && config.memory_pool.is_none()
            && config.shared_kernel_base.is_none(),
        "live fork requires an isolated detached VM without mounts, networking, restart policy, health checks or memory pool"
    );
    Ok(())
}

pub(super) fn memory_file() -> io::Result<File> {
    let fd = unsafe {
        libc::memfd_create(
            c"pvisor-live-fork".as_ptr(),
            libc::MFD_ALLOW_SEALING | libc::MFD_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn pass_ram(command: &mut Command, ram: Option<&File>) {
    command.env_remove(RAM_FD);
    if let Some(ram) = ram {
        let fd = ram.as_raw_fd();
        command.env(RAM_FD, fd.to_string());
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

pub(super) fn inherited_ram(directory: &Path) -> anyhow::Result<Option<File>> {
    if !directory.join("fork.json").try_exists()? {
        return Ok(None);
    }
    let fd = std::env::var(RAM_FD)
        .context("live fork RAM handle missing")?
        .parse::<i32>()?;
    ensure!(fd > 2, "invalid inherited RAM descriptor");
    let seals = unsafe { libc::fcntl(fd, libc::F_GET_SEALS) };
    ensure!(
        seals >= 0 && seals & SEALS == SEALS,
        "live fork RAM must be sealed"
    );
    let file = File::open(format!("/proc/self/fd/{fd}"))?;
    ensure!(
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
        "could not isolate RAM descriptor"
    );
    Ok(Some(file))
}

#[derive(Serialize, Deserialize)]
pub(super) struct ForkState {
    #[serde(default)]
    root_wal: bool,
    machine: MachineSnapshot,
    frozen_root: PathBuf,
    extents: Vec<RamRestoreExtent>,
    image: ForkLower,
    ram_identity: (u64, u64),
    source_control: PathBuf,
    upper: TreeInventory,
    work: TreeInventory,
}

pub(super) fn load(directory: &Path) -> anyhow::Result<Option<ForkState>> {
    match File::open(directory.join("fork.json")) {
        Ok(file) => Ok(Some(serde_json::from_reader(io::BufReader::new(file))?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum ForkLower {
    Published(RetainedImage),
    Extracted { root: PathBuf },
}
impl ForkLower {
    fn root(&self) -> &Path {
        match self {
            Self::Published(image) => image.root(),
            Self::Extracted { root } => root,
        }
    }
}

fn verify_redo_dir(dir: &Path, image: &Path, path: &Path) -> anyhow::Result<()> {
    let lower = image.canonicalize()?;
    let m = path.symlink_metadata()?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        !path.starts_with(&lower)
            && !lower.starts_with(path)
            && m.is_dir()
            && m.uid() == uid
            && m.mode() & 0o077 == 0
            && m.dev() == dir.metadata()?.dev(),
        "fork redo archive must be private, separate from the image and on the branch filesystem"
    );
    Ok(())
}

// A bare path is the original, retained format. Unix paths cannot contain NUL.
const LIVE_MARKER: &[u8] = b"live-v1\0";
const PARTIAL_MARKER: &[u8] = b"partial-v1\0";

fn partial_copy_up(setting: Option<&std::ffi::OsStr>, retain: bool) -> anyhow::Result<bool> {
    match setting.map(|value| value.as_encoded_bytes()) {
        None | Some(b"0") => Ok(false),
        Some(b"1") if !retain => Ok(true),
        Some(b"1") => anyhow::bail!("partial copy-up requires temporary fork redo"),
        _ => anyhow::bail!("PVISOR_FORK_PARTIAL_COPY_UP must be 0 or 1"),
    }
}

fn retain_redo(value: Option<&std::ffi::OsStr>, enabled: bool) -> anyhow::Result<bool> {
    match value.map(|s| s.as_encoded_bytes()) {
        None | Some(b"1") => Ok(true),
        Some(b"0") if enabled => Ok(false),
        Some(b"0") => anyhow::bail!("temporary redo requires PVISOR_EXPERIMENTAL_FORK_REDO_DIR"),
        _ => anyhow::bail!("PVISOR_FORK_REDO_RETAIN must be 0 or 1"),
    }
}

// Landlock is installed before device activation. A host-supplied directory
// only belongs to a restore if the private fork marker names that exact path.
pub(super) fn redo_access(
    dir: &Path,
    store: &Path,
    image: &Path,
    requested: Option<PathBuf>,
) -> anyhow::Result<Option<PathBuf>> {
    let marker = dir.join("fork-redo");
    let Some(path) = requested else {
        ensure!(!marker.try_exists()?, "missing fork redo directory");
        return Ok(None);
    };
    let store = store.canonicalize()?;
    ensure!(
        marker.symlink_metadata()?.is_file()
            && path.is_absolute()
            && path.canonicalize()? == path
            && !path.starts_with(&store)
            && !store.starts_with(&path),
        "invalid fork redo directory"
    );
    let bytes = fs::read(marker)?;
    ensure!(
        bytes
            .strip_prefix(LIVE_MARKER)
            .or_else(|| bytes.strip_prefix(PARTIAL_MARKER))
            .unwrap_or(&bytes)
            == path.as_os_str().as_encoded_bytes(),
        "fork redo marker mismatch"
    );
    verify_redo_dir(dir, image, &path)?;
    Ok(Some(path))
}

impl ForkState {
    pub(super) fn open_image(&self, store: &Store, image: &Image) -> anyhow::Result<ImageRoot> {
        match &self.image {
            ForkLower::Published(image) => {
                let owner = image.open()?;
                Ok(ImageRoot {
                    root: owner.root().to_owned(),
                    _owner: Some(owner),
                    _import_lease: None,
                    native_lower_immutable: false,
                })
            }
            ForkLower::Extracted { root } => {
                let opened = super::early_image::open(store, image)?;
                ensure!(opened.rootfs() == root, "fork image root changed");
                Ok(opened)
            }
        }
    }
    pub(super) fn restore(
        mut self,
        dir: &Path,
        control: &Path,
        kernel: GuestKernel,
    ) -> anyhow::Result<MachineRestore> {
        let ram = inherited_ram(dir)?.context("missing fork RAM")?;
        let stat = ram.metadata()?;
        ensure!(
            self.ram_identity == (stat.dev(), stat.ino()),
            "foreign RAM handle"
        );
        ensure!(
            self.root_wal == (kernel == GuestKernel::RustNative),
            "fork guest kernel selection changed"
        );
        rebind(
            &mut self.machine,
            &self.frozen_root,
            dir,
            &self.image,
            self.root_wal,
        )?;
        self.machine
            .rebind_vsock_listener(control::CONTROL_PORT, &self.source_control, control)?;
        Ok(MachineRestore {
            state: self.machine,
            ram_file: Arc::new(ram),
            ram_extents: self.extents,
        })
    }
}

pub(super) fn reseed_linux(store: &Store, instance: &Instance) -> anyhow::Result<()> {
    if GuestKernel::selected()? == GuestKernel::RustNative {
        return Ok(());
    }
    let mut seed = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut seed)?;
    let mut guest = store.connect(instance)?;
    guest.write_frame(&Request::ReseedLinux {})?;
    guest.write_frame(&seed)?;
    seed.fill(0);
    let reply: Reply = guest.read_frame().context("reseed Linux fork child")?;
    ensure!(
        matches!(reply, Reply::Ready),
        "Linux fork reseed failed: {reply:?}"
    );
    Ok(())
}

pub(super) struct RunningRecord(std::thread::JoinHandle<anyhow::Result<tempfile::NamedTempFile>>);

impl RunningRecord {
    pub(super) fn prepare(store: &Store, instance: &Instance) -> anyhow::Result<Self> {
        let dir = store.directory(&instance.id);
        let mut copy = instance.clone();
        copy.state = "running".into();
        let session = store.session_record(&copy)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        let worker = std::thread::Builder::new()
            .name("fork-running-record".into())
            .spawn(move || {
                temp.write_all(&session.record_bytes()?)?;
                temp.as_file().sync_all()?;
                Ok(temp)
            })?;
        Ok(Self(worker))
    }
    pub(super) fn publish(self, store: &Store, dir: &Path) -> anyhow::Result<()> {
        let temp = self
            .0
            .join()
            .map_err(|_| anyhow::anyhow!("Session record preparation panicked"))??;
        let guard = store.lock()?;
        temp.persist(dir.join(crate::runtime::session_execution::STATE))?;
        drop(guard);
        File::open(dir)?.sync_all()?;
        Ok(())
    }
}

pub(super) struct Source {
    root_wal: bool,
    listener: UnixListener,
    dir: PathBuf,
    control: PathBuf,
    retained: ForkLower,
    image: Option<ImageRoot>,
}
impl Source {
    pub(super) fn new<B>(
        store: &Store,
        instance: &Instance<B>,
        image: &mut ImageRoot,
        kernel: GuestKernel,
    ) -> anyhow::Result<Self> {
        let control = socket(instance)?;
        let listener = UnixListener::bind(control.with_extension("fork"))?;
        let retained = match image._owner.as_mut() {
            Some(owner) => ForkLower::Published(owner.retain_for_branch()?),
            None if image._import_lease.is_some() => ForkLower::Extracted {
                root: image.root.clone(),
            },
            None => bail!("missing OCI image owner"),
        };
        let dir = store.directory(&instance.id);
        private_directory(&dir.join("fork-staging"))?;
        register_image(&dir, &retained)?;
        Ok(Self {
            root_wal: kernel == GuestKernel::RustNative,
            listener,
            dir,
            control,
            retained,
            image: None,
        })
    }
    pub(super) fn keep_image(&mut self, image: ImageRoot) {
        self.image = Some(image);
    }
    pub(super) fn serve(self, handle: VmmHandle) -> io::Result<()> {
        std::thread::Builder::new()
            .name("oci-live-fork".into())
            .spawn(move || {
                let _backend = self.image;
                for stream in self.listener.incoming() {
                    let Ok(mut stream) = stream else {
                        break;
                    };
                    if crate::host_transport::authorize_host_peer_sync(&stream).is_err() {
                        continue;
                    }
                    let outcome = (|| -> anyhow::Result<File> {
                        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                        let mut id = [0; 32];
                        stream.read_exact(&mut id)?;
                        ensure!(id.iter().all(u8::is_ascii_hexdigit), "invalid fork request");
                        let stage = self
                            .dir
                            .join("fork-staging")
                            .join(format!("fork-{}", std::str::from_utf8(&id)?));
                        ensure!(
                            stage.canonicalize()? == stage && stage.is_dir(),
                            "invalid staging directory"
                        );
                        crate::util::startup_mark("oci-fork.source.request.received");
                        if self.root_wal {
                            crate::util::startup_mark("oci-fork.source.sync.begin");
                            let mut guest = UnixStream::connect(&self.control)?;
                            guest.set_write_timeout(Some(Duration::from_secs(5)))?;
                            guest.set_read_timeout(Some(Duration::from_secs(30)))?;
                            guest.write_frame(&Request::SyncRoot {})?;
                            crate::util::startup_mark("oci-fork.source.sync.sent");
                            let reply: Reply =
                                guest.read_frame().context("sync root before fork")?;
                            ensure!(
                                matches!(reply, Reply::Ready),
                                "guest root sync failed: {reply:?}"
                            );
                            crate::util::startup_mark("oci-fork.source.sync.ready");
                        }
                        crate::util::startup_mark("oci-fork.source.capture.begin");
                        let ram = memory_file()?;
                        let (machine, extents, upper, work) = handle
                            .with_snapshot_quiesced(Duration::from_secs(30), |frozen| {
                                let op = (|| -> anyhow::Result<_> {
                                    crate::util::startup_mark("oci-fork.source.quiesced");
                                    let (mut state, extents) = frozen
                                        .capture_branch_state(&ram)
                                        .map_err(anyhow::Error::msg)?;
                                    crate::util::startup_mark("oci-fork.source.ram.captured");
                                    let (upper, work) =
                                        copy_fork_trees(&self.dir, &stage, self.root_wal)?;
                                    rebind(
                                        &mut state,
                                        &self.dir,
                                        &stage,
                                        &self.retained,
                                        self.root_wal,
                                    )?;
                                    Ok((state, extents.unwrap_or_default(), upper, work))
                                })();
                                op.map_err(|e| format!("{e:#}"))
                            })
                            .map_err(anyhow::Error::msg)?;
                        crate::util::startup_mark("oci-fork.source.thawed");
                        ensure!(
                            unsafe { libc::fcntl(ram.as_raw_fd(), libc::F_ADD_SEALS, SEALS) } == 0,
                            "seal captured RAM: {}",
                            io::Error::last_os_error()
                        );
                        let m = ram.metadata()?;
                        let saved = ForkState {
                            root_wal: self.root_wal,
                            machine,
                            frozen_root: stage.clone(),
                            extents,
                            image: self.retained.clone(),
                            ram_identity: (m.dev(), m.ino()),
                            source_control: self.control.clone(),
                            upper,
                            work,
                        };
                        let mut writer =
                            io::BufWriter::new(File::create_new(stage.join("fork.json"))?);
                        serde_json::to_writer(&mut writer, &saved)?;
                        writer.flush()?;
                        Ok(ram)
                    })();
                    match outcome {
                        Ok(file) => {
                            if stream.write_all(&[1]).is_ok() {
                                let _ = crate::ram_backing::ipc::send_mapping_fd(
                                    &stream,
                                    file.as_raw_fd(),
                                );
                            }
                        }
                        Err(e) => {
                            let _ = stream.write_all(&[0]);
                            let _ = write!(stream, "{e:#}");
                        }
                    }
                }
            })?;
        Ok(())
    }
}

fn copy_fork_trees(
    dir: &Path,
    stage: &Path,
    root_wal: bool,
) -> anyhow::Result<(TreeInventory, TreeInventory)> {
    let upper = stage.join("upper");
    let work = stage.join("work");
    if !root_wal {
        return Ok((
            copy_live_tree(&dir.join("upper"), &upper)?,
            copy_live_tree(&dir.join("work"), &work)?,
        ));
    }
    // Restoring the checkpoint publishes the upper. Scratch replicas stay with the source.
    fs::create_dir(&upper)?;
    fs::create_dir(&work)?;
    // Keep the immutable history outside the per-child tree inventory.
    fs::rename(
        dir.join("work/branch-wal/window"),
        stage.join("wal-history"),
    )?;
    fs::rename(
        dir.join("work/branch-wal/checkpoint"),
        stage.join("wal-checkpoint"),
    )?;
    fs::rename(
        dir.join("work/branch-wal/objects"),
        stage.join("wal-objects"),
    )?;
    copy_live_tree(&dir.join("work/branch-wal"), &work.join("branch-wal"))?;
    Ok((
        crate::environment_snapshot::inventory(&upper)?,
        crate::environment_snapshot::inventory(&work)?,
    ))
}

fn rebind(
    state: &mut MachineSnapshot,
    old: &Path,
    new: &Path,
    image: &ForkLower,
    root_wal: bool,
) -> anyhow::Result<()> {
    if root_wal {
        let source = old.join("work/branch-wal");
        let destination = new.join("work/branch-wal");
        ensure!(
            state.rebind_filesystem_copy(
                "pvisor-wal-stage",
                &source.join("wal"),
                &destination.join("wal")
            )? == 1,
            "missing WAL stage"
        );
        let copies =
            ["lower-upper", "lower-work"].map(|part| (source.join(part), destination.join(part)));
        ensure!(
            state.rebind_filesystem_stage(
                "pvisor-root-lower",
                &copies,
                &[image.root().to_owned()]
            )? == 1,
            "missing WAL lower"
        );
        return Ok(());
    }
    let copies = ["upper", "work"].map(|part| (old.join(part), new.join(part)));
    ensure!(
        state.rebind_filesystem_stage("/dev/root", &copies, &[image.root().to_owned()])? == 1,
        "expected one OCI root"
    );
    Ok(())
}

fn register_image(dir: &Path, image: &ForkLower) -> anyhow::Result<()> {
    let ForkLower::Published(image) = image else {
        // Extracted images are pinned by the Session's own immutable image binding.
        return Ok(());
    };
    let lease = dir.join("fork-images");
    private_directory(&lease)?;
    let file = File::create_new(lease.join(uuid()))?;
    serde_json::to_writer(file, image)?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(super) struct ProjectionRemoval {
    owner: PathBuf,
    device: u64,
    inode: u64,
}

fn read_image_refs(dir: &Path) -> anyhow::Result<Vec<RetainedImage>> {
    let refs = dir.join("fork-images");
    if !refs.try_exists()? {
        return Ok(Vec::new());
    }
    fs::read_dir(refs)?
        .map(|entry| Ok(serde_json::from_reader(File::open(entry?.path())?)?))
        .collect()
}

fn referenced_image_roots(
    store: &Store,
    exclude: Option<&Path>,
) -> anyhow::Result<std::collections::BTreeSet<PathBuf>> {
    let mut roots = std::collections::BTreeSet::new();
    for entry in fs::read_dir(store.root.join("instances"))? {
        let directory = entry?.path();
        if exclude != Some(directory.as_path()) {
            for image in read_image_refs(&directory)? {
                roots.insert(image.root().to_path_buf());
            }
        }
    }
    Ok(roots)
}

fn projection_owner_pool<'a>(store: &Store, owner: &'a Path) -> anyhow::Result<&'a Path> {
    let pool = owner.parent().context("missing projection pool")?;
    ensure!(
        pool == store.images.projections() || pool == store.root.join("images/projections"),
        "projection outside container image store"
    );
    ensure!(
        crate::image::cache::direct_image_owner(&owner.join("lower")) == Some(owner),
        "invalid retained projection"
    );
    Ok(pool)
}

// Record the verified owner identity while holding the catalog lock. Retry may
// no longer find the descriptor if an earlier removal deleted it.
pub(super) fn unreferenced_projection_removals(
    store: &Store,
    directory: &Path,
) -> anyhow::Result<Vec<ProjectionRemoval>> {
    let candidates = read_image_refs(directory)?;
    let mut owners = std::collections::BTreeSet::new();
    if !candidates.is_empty() {
        let referenced = referenced_image_roots(store, Some(directory))?;
        for image in candidates {
            if referenced.contains(image.root()) {
                continue;
            }
            image.verify()?;
            let owner = crate::image::cache::direct_image_owner(image.root())
                .context("invalid retained projection")?;
            projection_owner_pool(store, owner)?;
            owners.insert(owner.to_path_buf());
        }
    }

    owners
        .into_iter()
        .map(|owner| {
            let metadata = owner.symlink_metadata()?;
            Ok(ProjectionRemoval {
                owner,
                device: metadata.dev(),
                inode: metadata.ino(),
            })
        })
        .collect()
}

pub(super) fn reap_projections(store: &Store, plan: Vec<ProjectionRemoval>) -> anyhow::Result<()> {
    if plan.is_empty() {
        return Ok(());
    }
    let referenced = referenced_image_roots(store, None)?;
    for entry in plan {
        let pool = projection_owner_pool(store, &entry.owner)?;
        if referenced.contains(&entry.owner.join("lower")) {
            continue;
        }
        let metadata = match entry.owner.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if pool.try_exists()? {
                    Persistence::sync_directory(pool)?;
                }
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o077 == 0
                && (metadata.dev(), metadata.ino()) == (entry.device, entry.inode)
                && entry.owner.canonicalize()? == entry.owner,
            "retained projection owner changed during removal"
        );
        fs::remove_dir_all(&entry.owner)
            .with_context(|| format!("remove projection {}", entry.owner.display()))?;
        Persistence::sync_directory(pool)?;
    }
    Ok(())
}

struct StartingRecord {
    dir: PathBuf,
    file: tempfile::NamedTempFile,
}

impl StartingRecord {
    fn prepare(store: &Store, instance: &Instance) -> anyhow::Result<Self> {
        let dir = store.directory(&instance.id);
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        let session = store.session_record(instance)?;
        file.write_all(&session.record_bytes()?)?;
        file.as_file().sync_all()?;
        Ok(Self { dir, file })
    }

    // The caller holds the catalog lock from revalidation through directory sync.
    fn publish(self) -> anyhow::Result<()> {
        ensure!(
            !self.dir.join("instance.json").try_exists()?,
            "legacy container record is not writable"
        );
        self.file
            .persist_noclobber(self.dir.join(crate::runtime::session_execution::STATE))?;
        Persistence::sync_directory(&self.dir)?;
        Ok(())
    }
}

struct NewDirectory(Option<PathBuf>);
impl NewDirectory {
    fn create(path: PathBuf) -> io::Result<Self> {
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(Some(path)))
    }
    fn path(&self) -> &Path {
        self.0.as_deref().expect("owned directory")
    }
    fn keep(mut self) {
        self.0.take();
    }
}
impl Drop for NewDirectory {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// Serve control on the child generation's host-only socket.
pub(super) fn serve_memory(listener: UnixListener, handle: VmmHandle) -> io::Result<()> {
    use pvisor_vm::api::{OffloadOutcome, VmControl, VmOffload};
    std::thread::Builder::new()
        .name("fork-memory".into())
        .spawn(move || {
            let mut offloaded = false;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                if crate::host_transport::authorize_host_peer_sync(&stream).is_err()
                    || stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .is_err()
                    || stream
                        .set_write_timeout(Some(Duration::from_secs(5)))
                        .is_err()
                {
                    continue;
                }
                let mut op = [0];
                if stream.read_exact(&mut op).is_err() {
                    continue;
                }
                let result = match op[0] {
                    b'O' if !offloaded => {
                        let refusal = match handle.try_offload_ram() {
                            Ok(OffloadOutcome::Offloaded(_)) => {
                                offloaded = true;
                                Ok(None)
                            }
                            Ok(OffloadOutcome::DeviceBusy) => Ok(Some("device busy")),
                            Ok(OffloadOutcome::BranchDeltaBudget) => {
                                Ok(Some("branch delta budget exceeded"))
                            }
                            Err(error) => Err(error),
                        };
                        match refusal {
                            Ok(Some(message)) => {
                                let reply: Result<(), String> =
                                    Err(format!("{message}; child remains running"));
                                let _ = serde_json::to_writer(&mut stream, &reply);
                                continue;
                            }
                            other => other.map(|_| ()),
                        }
                    }
                    b'R' if offloaded => handle.resume().map(|_| {
                        offloaded = false;
                    }),
                    b'O' if offloaded => Ok(()),
                    b'R' if !offloaded => Ok(()),
                    _ => Err("invalid branch memory request".into()),
                };
                let failed_transition = result.is_err() && matches!(op[0], b'O' | b'R');
                let _ = serde_json::to_writer(&mut stream, &result);
                if failed_transition {
                    // A partial writeback/remap must never be followed by a resume.
                    std::process::exit(1);
                }
            }
        })?;
    Ok(())
}

impl Store {
    /// Reclaim a running fork child's RAM or resume it from its private delta.
    pub fn set_branch_offloaded(&self, selector: &str, offload: bool) -> anyhow::Result<()> {
        let child = self.resolve(selector)?;
        ensure!(
            self.directory(&child.id).join("offload-enabled").is_file() && self.active(&child)?,
            "expected an active fork child created with --offload"
        );
        let mut stream = UnixStream::connect(socket(&child)?.with_extension("ram"))?;
        stream.write_all(if offload { b"O" } else { b"R" })?;
        let response: Result<(), String> = serde_json::from_reader(stream)?;
        response.map_err(anyhow::Error::msg)
    }

    /// Fork a quiescent branchable Linux OCI VM and wait for every child to answer Ping.
    /// Children retain private CPU/device state and disk writes, and map one sealed
    /// RAM object privately. This live generation cannot be restarted after it exits.
    pub fn fork_running(&self, selector: &str, names: &[String]) -> anyhow::Result<Vec<Instance>> {
        self.fork_running_with_offload(selector, names, false)
    }

    /// Fork children with optional host-controlled private delta offload.
    pub fn fork_running_with_offload(
        &self,
        selector: &str,
        names: &[String],
        offload: bool,
    ) -> anyhow::Result<Vec<Instance>> {
        self.fork_configured(selector, names, offload, &[], None)
    }

    /// Fork into distinct empty cgroup v2 subtrees reserved by the replay owner.
    /// The owner must bind each child's generation before issuing guest work.
    pub fn fork_running_with_pressure(
        &self,
        selector: &str,
        names: &[String],
        groups: &[PathBuf],
        pool: Option<&Path>,
    ) -> anyhow::Result<Vec<Instance>> {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            !groups.is_empty() && names.len() == groups.len(),
            "supply one pressure cgroup per child"
        );
        let mut placements = Vec::with_capacity(groups.len());
        let mut seen = std::collections::BTreeSet::new();
        let mut paths = Vec::with_capacity(groups.len());
        for group in groups {
            let group = group.canonicalize()?;
            ensure!(
                group.starts_with("/sys/fs/cgroup") && group != Path::new("/sys/fs/cgroup"),
                "expected a delegated cgroup v2 subtree"
            );
            check_disjoint_cgroup(&group, &paths)?;
            let procs = fs::OpenOptions::new()
                .write(true)
                .open(group.join("cgroup.procs"))?;
            let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
            if unsafe { libc::fstatfs(procs.as_raw_fd(), info.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error().into());
            }
            ensure!(
                i128::from(unsafe { info.assume_init() }.f_type)
                    == i128::from(libc::CGROUP2_SUPER_MAGIC),
                "expected cgroup v2"
            );
            let meta = procs.metadata()?;
            ensure!(
                seen.insert((meta.dev(), meta.ino())),
                "duplicate child cgroup"
            );
            ensure!(
                fs::read_to_string(group.join("cgroup.events"))?
                    .lines()
                    .any(|line| line == "populated 0"),
                "child cgroup is populated"
            );
            paths.push(group);
            placements.push(procs);
        }
        let pool = pool.map(fs::canonicalize).transpose()?;
        self.fork_configured(selector, names, false, &placements, pool.as_deref())
    }

    fn fork_configured(
        &self,
        selector: &str,
        names: &[String],
        offload: bool,
        placements: &[File],
        pool: Option<&Path>,
    ) -> anyhow::Result<Vec<Instance>> {
        for name in names {
            check_new_container_name(name)?;
        }
        ensure!(
            !names.is_empty()
                && names
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == names.len(),
            "invalid or duplicate child names"
        );
        let deadline = StartupDeadline::from_env()?;
        let source = self.resolve(selector)?;
        validate(&source.config)?;
        let kernel = GuestKernel::selected()?;
        let redo_store = std::env::var_os("PVISOR_EXPERIMENTAL_FORK_REDO_DIR").map(PathBuf::from);
        let retain = retain_redo(
            std::env::var_os("PVISOR_FORK_REDO_RETAIN").as_deref(),
            redo_store.is_some(),
        )?;
        let partial = partial_copy_up(
            std::env::var_os("PVISOR_FORK_PARTIAL_COPY_UP").as_deref(),
            retain,
        )?;
        if let Some(path) = &redo_store {
            ensure!(
                cfg!(all(target_os = "linux", target_arch = "x86_64"))
                    && kernel == GuestKernel::RustNative
                    && std::env::var_os("PVISOR_REQUIRE_ROOT_WAL").is_some_and(|v| v == "1")
                    && std::env::var_os("PVISOR_WAL_SYNC").is_some_and(|v| v == "tree")
                    && path.is_absolute()
                    && path.canonicalize()? == *path
                    && !path.starts_with(self.root.canonicalize()?)
                    && !self.root.canonicalize()?.starts_with(path),
                "fork redo requires Linux x86-64, Rust root WAL, tree sync and a canonical archive outside the store"
            );
        }
        ensure!(
            source.state == "running" && self.active(&source)?,
            "source must be running"
        );
        let id = uuid();
        let stage = self
            .directory(&source.id)
            .join("fork-staging")
            .join(format!("fork-{id}"));
        let stage = NewDirectory::create(stage)?;
        ensure!(
            !self.directory(&source.id).join("fork.json").try_exists()?,
            "nested OCI fork is unsupported"
        );
        let mut stream = UnixStream::connect(socket(&source)?.with_extension("fork"))?;
        stream.set_read_timeout(Some(deadline.limit(Duration::from_secs(120))?))?;
        crate::util::startup_mark("oci-fork.client.request.begin");
        stream.write_all(id.as_bytes())?;
        let mut ok = [0];
        stream.read_exact(&mut ok)?;
        stream.set_read_timeout(Some(deadline.limit(Duration::from_secs(120))?))?;
        if ok != [1] {
            let mut error = String::new();
            stream.take(8192).read_to_string(&mut error)?;
            bail!("source capture failed: {error}");
        }
        crate::util::startup_mark("oci-fork.client.capture.received");
        let ram = File::from(crate::ram_backing::ipc::receive_fork_fd(&mut stream)?);
        let saved = load(stage.path())?.context("missing captured machine")?;
        ensure!(
            saved.root_wal == (kernel == GuestKernel::RustNative),
            "fork guest kernel selection changed"
        );
        if let Some(path) = &redo_store {
            ensure!(
                !partial || matches!(&saved.image, ForkLower::Extracted { .. }),
                "partial copy-up requires an extracted OCI import"
            );
            verify_redo_dir(stage.path(), saved.image.root(), path)?;
        }
        let mut children = Vec::new();
        let mut staged = Vec::new();
        for name in names {
            deadline.check()?;
            let mut child = source.clone();
            child.id = format!("{}{}", uuid(), uuid());
            child.name = name.clone();
            child.config.name = Some(name.clone());
            child.generation = uuid();
            child.owner_epoch = child.generation.clone();
            child.state = "starting".into();
            child.exit_code = None;
            child.created_ms = crate::unix_now_ms();
            child.started_ms = crate::unix_now_ms();
            child.restart_count = 0;
            let dir = self.directory(&child.id);
            let guard = NewDirectory::create(dir.clone())?;
            for (part, inventory) in [("upper", &saved.upper), ("work", &saved.work)] {
                ensure!(
                    &copy_live_tree(&stage.path().join(part), &dir.join(part))? == inventory,
                    "fork filesystem changed"
                );
            }
            if saved.root_wal {
                fs::hard_link(
                    stage.path().join("wal-history"),
                    dir.join("work/branch-wal/window"),
                )?;
                fs::hard_link(
                    stage.path().join("wal-checkpoint"),
                    dir.join("work/branch-wal/checkpoint"),
                )?;
                // Keep one pin per child so the source, staging directory and
                // any sibling can disappear independently.
                let objects = dir.join("work/branch-wal/objects");
                fs::create_dir(&objects)?;
                for entry in fs::read_dir(stage.path().join("wal-objects"))? {
                    let entry = entry?;
                    ensure!(
                        entry.file_type()?.is_file()
                            && entry.file_name().to_string_lossy().parse::<u64>().is_ok(),
                        "invalid WAL checkpoint object"
                    );
                    fs::hard_link(entry.path(), objects.join(entry.file_name()))?;
                }
            }
            fs::hard_link(stage.path().join("fork.json"), dir.join("fork.json"))?;
            if let Some(path) = &redo_store {
                let mut mode = File::create_new(dir.join("fork-redo"))?;
                if partial {
                    mode.write_all(PARTIAL_MARKER)?;
                } else if !retain {
                    mode.write_all(LIVE_MARKER)?;
                }
                mode.write_all(path.as_os_str().as_encoded_bytes())?;
                mode.sync_all()?;
                File::open(&dir)?.sync_all()?;
            }
            if !placements.is_empty() {
                fs::write(dir.join("pressure-managed"), serde_json::to_vec(&pool)?)?;
            } else if offload {
                File::create_new(dir.join("offload-enabled"))?;
            }
            register_image(&dir, &saved.image)?;
            staged.push(guard);
            children.push(child);
        }
        crate::util::startup_mark("oci-fork.client.children.prepared");
        let leases = children
            .iter()
            .map(|child| acquire_lease(&self.directory(&child.id).join("owner.lock")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        // Keep the new records invisible while their data is flushed. Only
        // final publication needs the catalog's name and generation fence.
        let records = std::thread::scope(|scope| {
            let workers: Vec<_> = children
                .iter()
                .map(|child| scope.spawn(|| StartingRecord::prepare(self, child)))
                .collect();
            workers
                .into_iter()
                .map(|worker| {
                    worker
                        .join()
                        .map_err(|_| anyhow::anyhow!("Session preparation panicked"))?
                })
                .collect::<anyhow::Result<Vec<_>>>()
        })?;
        deadline.check()?;
        {
            let _guard = self.lock_for_start(deadline)?;
            let current = self.resolve(&source.id)?;
            ensure!(
                current.generation == source.generation && current.state == "running",
                "source generation changed"
            );
            let existing = self.all()?;
            let _names = self.check_staged_names(names, deadline)?;
            containers::check_new_identities(
                &existing,
                children
                    .iter()
                    .map(|child| (child.id.as_str(), child.name.as_str())),
            )?;
            deadline.check()?;
            std::thread::scope(|scope| {
                let writes: Vec<_> = records
                    .into_iter()
                    .map(|record| scope.spawn(move || record.publish()))
                    .collect();
                for w in writes {
                    w.join()
                        .map_err(|_| anyhow::anyhow!("Session publication panicked"))??;
                }
                Ok::<_, anyhow::Error>(())
            })?;
            for guard in staged {
                guard.keep();
            }
        }
        crate::util::startup_mark("oci-fork.client.children.registered");
        let result = std::thread::scope(|s| {
            let workers: Vec<_> = children
                .iter()
                .zip(leases)
                .enumerate()
                .map(|(index, (c, lease))| {
                    let placement = placements.get(index);
                    let ram = &ram;
                    s.spawn(move || {
                        let spawn = deadline
                            .check()
                            .and_then(|()| self.spawn_owner(c, lease, Some(ram), placement));
                        if let Err(error) = spawn {
                            let _guard = self.lock()?;
                            finish_instance(self, &mut c.clone(), 125, Some(format!("{error:#}")))?;
                            return Err(error);
                        }
                        let child = self.wait_for_start(c.clone(), deadline)?;
                        ensure!(
                            child.state == "running",
                            "fork child exited before readiness"
                        );
                        Ok(child)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|w| {
                    w.join()
                        .map_err(|_| anyhow::anyhow!("child startup panicked"))?
                })
                .collect::<anyhow::Result<Vec<_>>>()
        });
        crate::util::startup_mark("oci-fork.client.children.started");
        if result.is_err() {
            for c in &children {
                let _ = self.stop(&c.id, Duration::from_secs(2), None);
                let _ = self.remove(&c.id, false);
            }
        }
        result
    }
}
use std::os::unix::fs::DirBuilderExt;

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    fn fork_redo_partial_requires_temporary_mode() -> anyhow::Result<()> {
        assert!(!partial_copy_up(None, false)?);
        assert!(!partial_copy_up(Some("0".as_ref()), true)?);
        assert!(partial_copy_up(Some("1".as_ref()), false)?);
        assert!(partial_copy_up(Some("1".as_ref()), true).is_err());
        assert!(partial_copy_up(Some("yes".as_ref()), false).is_err());
        Ok(())
    }

    #[rstest::rstest]
    fn fork_redo_retention_is_explicit() -> anyhow::Result<()> {
        assert!(retain_redo(None, true)?);
        assert!(retain_redo(Some("1".as_ref()), true)?);
        assert!(!retain_redo(Some("0".as_ref()), true)?);
        assert!(retain_redo(Some("0".as_ref()), false).is_err());
        assert!(retain_redo(Some("yes".as_ref()), true).is_err());
        Ok(())
    }

    #[rstest::rstest]
    fn fork_redo_access_requires_exact_private_marker() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let store = root.join("store");
        let dir = store.join("child");
        let image = root.join("image");
        let redo = root.join("redo");
        fs::create_dir_all(&dir)?;
        fs::create_dir(&image)?;
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700).create(&redo)?;
        let marker = dir.join("fork-redo");
        let check = |p: &Path| redo_access(&dir, &store, &image, Some(p.to_owned()));
        assert!(redo_access(&dir, &store, &image, None)?.is_none());
        assert!(check(&redo).is_err());
        fs::write(&marker, b"/other")?;
        assert!(check(&redo).is_err());
        for path in [&dir, &image, &store] {
            fs::write(&marker, path.as_os_str().as_encoded_bytes())?;
            assert!(check(path).is_err());
        }
        fs::write(&marker, redo.as_os_str().as_encoded_bytes())?;
        assert!(redo_access(&dir, &store, &image, None).is_err());
        assert_eq!(check(&redo)?, Some(redo.clone()));
        fs::write(
            &marker,
            [LIVE_MARKER, redo.as_os_str().as_encoded_bytes()].concat(),
        )?;
        assert_eq!(check(&redo)?, Some(redo.clone()));
        fs::write(
            &marker,
            [PARTIAL_MARKER, redo.as_os_str().as_encoded_bytes()].concat(),
        )?;
        assert_eq!(check(&redo)?, Some(redo.clone()));
        fs::write(&marker, b"partial-v1\0/other")?;
        assert!(check(&redo).is_err());
        fs::write(&marker, b"live-v1\0/other")?;
        assert!(check(&redo).is_err());

        Ok(())
    }

    #[rstest::rstest]
    fn starting_record_is_private_until_publication() -> anyhow::Result<()> {
        let (_tmp, store, _) = super::super::tests::fixture();
        let mut instance = store.create(super::super::tests::request())?;
        instance.id = format!("{}{}", uuid(), uuid());
        instance.name = "fork-record".into();
        instance.generation = uuid();
        instance.owner_epoch = instance.generation.clone();
        instance.state = "starting".into();
        let dir = NewDirectory::create(store.directory(&instance.id))?;
        let state = dir.path().join(crate::runtime::session_execution::STATE);
        let abandoned = StartingRecord::prepare(&store, &instance)?;
        let path = abandoned.file.path().to_owned();
        assert!(!state.exists());
        assert!(!store.all()?.iter().any(|v| v.id == instance.id));
        drop(abandoned);
        assert!(!path.exists());
        let first = StartingRecord::prepare(&store, &instance)?;
        let stale = StartingRecord::prepare(&store, &instance)?;
        let _guard = store.lock()?;
        first.publish()?;
        let inode = state.metadata()?.ino();
        assert!(stale.publish().is_err());
        assert_eq!(state.metadata()?.ino(), inode);
        let saved = store.load_instance::<CachedImage>(&instance.id)?.unwrap();
        assert_eq!(saved.generation, instance.generation);
        assert_eq!(saved.state, "starting");
        Ok(())
    }

    #[test]
    fn projection_removal_survives_reopen_and_rejects_a_replaced_owner() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("catalog");
        let store = Store::open(root.clone()).unwrap();
        let pool = store.images.projections();
        let owner = pool.join(".pvisor-direct-image-fixture");
        private_directory(&owner).unwrap();
        let metadata = owner.symlink_metadata().unwrap();
        let id = "a".repeat(64);
        let retired = store.retired_directory(&id);
        private_directory(&retired).unwrap();
        let plan = RetiredImages {
            collect_cold_imports: false,
            projections: vec![ProjectionRemoval {
                owner: owner.clone(),
                device: metadata.dev(),
                inode: metadata.ino(),
            }],
        };
        fs::write(
            retired.join(RETIRED_IMAGES),
            serde_json::to_vec(&plan).unwrap(),
        )
        .unwrap();
        drop(store);

        let original = pool.join("original");
        fs::rename(&owner, &original).unwrap();
        private_directory(&owner).unwrap();
        fs::write(owner.join("keep"), b"replacement").unwrap();
        let store = Store::open(root).unwrap();
        let error = store.remove_retired(&id).unwrap_err();
        assert!(format!("{error:#}").contains("retained projection owner changed"));
        assert!(retired.is_dir());
        assert_eq!(fs::read(owner.join("keep")).unwrap(), b"replacement");

        let replacement = pool.join("replacement");
        fs::rename(&owner, &replacement).unwrap();
        fs::rename(&original, &owner).unwrap();
        store.remove_retired(&id).unwrap();
        store.remove_retired(&id).unwrap();
        assert!(!retired.exists() && !owner.exists());
        assert_eq!(fs::read(replacement.join("keep")).unwrap(), b"replacement");
    }

    #[test]
    fn pressure_children_require_disjoint_cgroups_in_either_order() {
        let previous = [PathBuf::from("/group/vm")];
        for path in ["/group/vm", "/group", "/group/vm/nested"] {
            assert!(check_disjoint_cgroup(Path::new(path), &previous).is_err());
        }
        assert!(check_disjoint_cgroup(Path::new("/group/vm2"), &previous).is_ok());
    }

    #[test]
    fn live_fork_mapping_is_read_only_and_independent_of_the_source_handle() {
        use std::os::unix::fs::FileExt;
        let file = memory_file().unwrap();
        file.write_all_at(b"fork", 0).unwrap();
        assert_eq!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, SEALS) },
            0
        );
        let (tx, mut rx) = UnixStream::pair().unwrap();
        crate::ram_backing::ipc::send_mapping_fd(&tx, file.as_raw_fd()).unwrap();
        drop(file);
        let received = File::from(crate::ram_backing::ipc::receive_fork_fd(&mut rx).unwrap());
        assert!(received.write_all_at(b"x", 0).is_err());
        let mut bytes = [0; 4];
        received.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(&bytes, b"fork");
    }
}
