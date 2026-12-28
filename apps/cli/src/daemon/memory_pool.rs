//! Daemon-owned cold-page pool. Its detached service outlives API restarts.
//! Physical sharing and macOS compression require a live owner. Linux compressed
//! clients retain sealed backing for local restore after service loss. No mode
//! silently replaces state or reconnects a running VM.
use serde::{Deserialize, Serialize};
/// Storage selection, fixed for the lifetime of this pool state directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PoolMode {
    /// Linux raw 4 KiB pages shared by private mappings and kernel COW;
    /// no userfaultfd. Old macOS records use this label for legacy compression.
    #[default]
    Physical,
    /// Deduplicated compressed blocks. Linux retains sealed client backing;
    /// macOS HVF restores through the live pool and requires it to stay alive.
    Compressed,
    /// Raw host pages with private COW mappings: 16 KiB on Apple Silicon,
    /// 4 KiB on Linux. Separate from the legacy macOS `physical` record label.
    PhysicalPages,
}

/// Immutable pool budgets, all positive. Default mode is compressed on macOS,
/// physical elsewhere; persisted missing mode retains the legacy physical label.
/// Default budgets: 512 MiB payload, 32768 objects/references and 32 connections.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PoolConfig {
    /// Missing in older persisted configurations means physical sharing.
    #[serde(default)]
    pub mode: PoolMode,
    /// Positive encoded/page-storage byte budget; excludes indexes, threads and client RAM.
    pub max_bytes: usize,
    /// Positive number of distinct retained objects.
    pub max_objects: usize,
    /// Positive maximum simultaneous clients.
    pub max_connections: usize,
    /// Positive maximum pinned references per client.
    pub max_references: usize,
}

use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use pvisor::ram_backing::ipc::PoolClient;
#[cfg(not(target_os = "linux"))]
use pvisor::ram_backing::{ipc::serve, resident::CompressedPool};
use pvisor::ram_backing::{ipc::serve_shared, shared::SharedPool};
#[cfg(target_os = "linux")]
use pvisor::ram_backing::{
    ipc::{SealedClient, serve_sealed},
    sealed::SealedPool,
};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const ADMISSION_RETRY: Duration = Duration::from_millis(50);

fn accept_resource_exhausted(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)
    )
}

struct ConnectionSlot(Arc<AtomicUsize>);

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            mode: if cfg!(target_os = "macos") {
                PoolMode::Compressed
            } else {
                PoolMode::Physical
            },
            max_bytes: 512 * 1024 * 1024,
            max_objects: 32768,
            max_connections: 32,
            max_references: 32768,
        }
    }
}
fn private_directory(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
        "pool directory must be private and owned by this user"
    );
    Ok(())
}
fn probe(socket: &Path, mode: PoolMode) -> Result<()> {
    let stream = UnixStream::connect(socket)?;
    pvisor::host_transport::authorize_host_peer_sync(&stream)?;
    let mut client = PoolClient::new(stream, Duration::from_secs(2))?;
    client.stats()?;
    #[cfg(target_os = "linux")]
    match mode {
        PoolMode::Physical | PoolMode::PhysicalPages => client
            .enable_shared_mapping()
            .context("pool lacks physical sharing; preserve active VMs and use fresh pool state")?,
        PoolMode::Compressed => {
            SealedClient::new(client).context(
                "pool lacks sealed compression; preserve active VMs and use fresh pool state",
            )?;
        }
    }
    // On macOS only PhysicalPages requires shared mapping; Physical can name a compressed pool.
    #[cfg(target_os = "macos")]
    if mode == PoolMode::PhysicalPages {
        client
            .enable_shared_mapping()
            .context("pool lacks physical pages; use fresh state")?;
    }
    Ok(())
}

impl PoolConfig {
    pub(crate) fn check_mode(&self, requested: Option<PoolMode>) -> Result<()> {
        ensure!(
            requested.is_none_or(|mode| mode == self.mode),
            "memory-pool mode conflicts; preserve live VMs and use a different --state"
        );
        #[cfg(target_os = "macos")]
        ensure!(
            self.mode != PoolMode::Physical,
            "use --memory-pool-mode physical-pages for macOS physical sharing or compressed for cold compression"
        );
        Ok(())
    }

    /// CLI callers select a mode, not budgets. Resolve both under the pool's
    /// startup lock so concurrent starters agree on the first published config.
    pub(crate) fn ensure_mode(
        state: &Path,
        executable: &Path,
        requested: Option<PoolMode>,
    ) -> Result<(Self, PathBuf)> {
        Self::open(state, executable, |saved| {
            let mut config = saved.cloned().unwrap_or_default();
            if saved.is_none()
                && let Some(mode) = requested
            {
                config.mode = mode;
            }
            config.check_mode(requested)?;
            Ok(config)
        })
    }

    #[cfg(test)]
    pub(crate) fn ensure_service(self, state: &Path, executable: &Path) -> Result<PathBuf> {
        Self::open(state, executable, |_| Ok(self)).map(|(_, socket)| socket)
    }

    fn open(
        state: &Path,
        executable: &Path,
        select: impl FnOnce(Option<&Self>) -> Result<Self>,
    ) -> Result<(Self, PathBuf)> {
        private_directory(state)?;
        let state = state.canonicalize()?;
        let directory = state.join("memory-pool");
        use std::os::unix::fs::DirBuilderExt;
        if let Err(error) = fs::DirBuilder::new().mode(0o700).create(&directory)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
        private_directory(&directory)?;
        let bases = directory.join("shared-kernel");
        if let Err(error) = fs::DirBuilder::new().mode(0o700).create(&bases)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
        private_directory(&bases)?;
        let startup = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(directory.join("startup.lock"))?;
        startup.lock_exclusive()?;
        let record = directory.join("config.json");
        let saved = match fs::read(&record) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let config = select(saved.as_ref())?;
        if let Some(saved) = saved {
            ensure!(
                config == saved,
                "existing memory-pool configuration differs; do not replace live pool"
            );
        } else {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&record)?;
            serde_json::to_writer(&mut file, &config)?;
            file.sync_all()?;
            File::open(&directory)?.sync_all()?;
        }
        let socket = directory.join("pool.sock");
        if socket.try_exists()? {
            probe(&socket, config.mode)
                .context("existing pool unavailable; refusing to replace live RAM ownership")?;
            return Ok((config, socket));
        }
        let log = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(directory.join("service.log"))?;
        let mut command = Command::new(executable);
        command
            .args(["daemon", "memory-pool"])
            .arg("--directory")
            .arg(&directory)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("memory-pool service exited: {status}");
            }
            if socket.try_exists()? && probe(&socket, config.mode).is_ok() {
                return Ok((config, socket));
            }
            ensure!(
                Instant::now() < deadline,
                "memory-pool startup timed out; retained child may still own RAM"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    #[allow(deprecated)]
    pub(crate) fn run(directory: &Path) -> Result<()> {
        private_directory(directory)?;
        let config: PoolConfig = serde_json::from_slice(&fs::read(directory.join("config.json"))?)?;
        ensure!(
            config.max_bytes > 0
                && config.max_objects > 0
                && config.max_connections > 0
                && config.max_references > 0,
            "pool budgets must be positive"
        );
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(directory.join("service.lock"))?;
        lock.try_lock_exclusive()
            .context("memory-pool already has an owner")?;
        let socket = directory.join("pool.sock");
        // An existing endpoint is never unlinked or silently adopted.
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        #[cfg(not(target_os = "linux"))]
        let compressed = (config.mode != PoolMode::PhysicalPages).then(|| {
            Arc::new(Mutex::new(CompressedPool::new(
                config.max_bytes,
                config.max_objects,
            )))
        });
        let physical = config.mode == PoolMode::PhysicalPages
            || (cfg!(target_os = "linux") && config.mode == PoolMode::Physical);
        let pool = physical
            .then(|| SharedPool::new(config.max_bytes, config.max_objects))
            .transpose()?
            .map(|pool| Arc::new(Mutex::new(pool)));
        #[cfg(target_os = "linux")]
        let sealed = (config.mode == PoolMode::Compressed).then(|| {
            Arc::new(Mutex::new(SealedPool::new(
                config.max_bytes,
                config.max_objects,
            )))
        });
        let connections = Arc::new(AtomicUsize::new(0));
        println!(
            "{}",
            serde_json::json!({"ready": true, "socket": socket, "daemon_owned": true, "mode": config.mode})
        );
        let mut accept_deferred = false;
        loop {
            let stream = match listener.accept() {
                Ok((stream, _)) => {
                    accept_deferred = false;
                    stream
                }
                Err(error) if accept_resource_exhausted(&error) => {
                    if !accept_deferred {
                        eprintln!("memory-pool accept deferred: {error}");
                        accept_deferred = true;
                    }
                    std::thread::sleep(ADMISSION_RETRY);
                    continue;
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            if pvisor::host_transport::authorize_host_peer_sync(&stream).is_err() {
                continue;
            }
            if connections
                .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    (n < config.max_connections).then_some(n + 1)
                })
                .is_err()
            {
                continue;
            }
            let owner = pool.clone();
            #[cfg(not(target_os = "linux"))]
            let compressed = compressed.clone();
            #[cfg(target_os = "linux")]
            let sealed = sealed.clone();
            let slot = ConnectionSlot(connections.clone());
            let refs = config.max_references;
            if let Err(error) = std::thread::Builder::new().spawn(move || {
                let _slot = slot;
                #[cfg(target_os = "linux")]
                let result = match owner {
                    Some(owner) => serve_shared(stream, owner, refs),
                    None => match sealed {
                        Some(pool) => serve_sealed(stream, pool, refs),
                        None => return,
                    },
                };
                #[cfg(not(target_os = "linux"))]
                let result = match owner {
                    Some(owner) => serve_shared(stream, owner, refs),
                    None => match compressed {
                        Some(pool) => serve(stream, pool, refs),
                        None => return,
                    },
                };
                if let Err(error) = result {
                    eprintln!("memory-pool session: {error}");
                }
            }) {
                eprintln!("memory-pool session admission deferred: {error}");
                std::thread::sleep(ADMISSION_RETRY);
            }
        }
    }
}
