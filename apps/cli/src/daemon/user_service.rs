//! Same-user discovery and detached manager bootstrap. Pool ownership remains in
//! the existing pool component; removing a manager endpoint never removes RAM.
use super::{Services, cache_component, contracts::PoolConfig, pressure, runtime};
use anyhow::{Context, Result, ensure};
use clap::Parser;
use fs2::FileExt;
use pvisor::host_transport::{authorize_host_peer, read_host_frame, write_host_frame};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const PROTOCOL: u32 = 1;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const START_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, clap::Args)]
pub(super) struct Location {
    /// Absolute private manager directory; defaults to PVISOR_DAEMON_HOME or /tmp/pvisor-daemon-UID.
    #[arg(long)]
    pub(super) state: Option<PathBuf>,
}

#[derive(Clone, Debug, clap::Parser)]
pub(super) struct StartOptions {
    #[command(flatten)]
    pub(super) location: Location,
    /// Process-owned lifecycle for SDK restart and benchmark fixtures.
    #[arg(long, hide = true, conflicts_with = "pressure_server")]
    pub(super) foreground: bool,
    #[command(flatten)]
    pub(super) services: Services,
    /// Enable pressure scheduling for explicitly enrolled Linux OCI executions.
    #[arg(long, requires = "pressure_config", help_heading = "Services")]
    pressure_server: bool,
    /// Pressure policy JSON with a delegated cgroup v2 root and memory budget.
    #[arg(
        long,
        requires = "pressure_server",
        value_name = "FILE",
        help_heading = "Pressure server"
    )]
    pressure_config: Option<PathBuf>,
}

impl StartOptions {
    pub(super) fn pool(location: Location) -> Result<Self> {
        let mut options = Self::try_parse_from(["start", "--memory-pool"])?;
        options.location = location;
        Ok(options)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Launch {
    state: PathBuf,
    services: Services,
    pressure: Option<pressure::contracts::PressureConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct PoolCapability {
    pub(super) socket: PathBuf,
    pub(super) config: PoolConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PressureCapability {
    socket: PathBuf,
    instance: String,
    config: pressure::contracts::PressureConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct ServiceStatus {
    protocol: u32,
    instance_id: uuid::Uuid,
    pub(super) memory_pool: Option<PoolCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_image_store: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sandbox_server: Option<std::net::SocketAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sandbox_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pressure_server: Option<PressureCapability>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    protocol: u32,
    operation: Operation,
    // Mutations are bound to the instance observed by the caller.
    instance_id: Option<uuid::Uuid>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Status,
    Stop,
}

type Response = std::result::Result<ServiceStatus, String>;

pub(super) fn print(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn private_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o700,
        "daemon directory must be an owned, non-symlink 0700 directory: {}",
        path.display()
    );
    Ok(())
}

impl Location {
    fn path(&self, create: bool) -> Result<PathBuf> {
        let path = match self
            .state
            .clone()
            .or_else(|| std::env::var_os("PVISOR_DAEMON_HOME").map(PathBuf::from))
        {
            Some(path) => path,
            None => Path::new("/tmp")
                .canonicalize()?
                .join(format!("pvisor-daemon-{}", unsafe { libc::geteuid() })),
        };
        ensure!(path.is_absolute(), "daemon state must be absolute");
        // Check each non-symlink ancestor. Shared /tmp is allowed only with its
        // sticky bit; all other writable ancestors must belong to this user.
        for parent in path.ancestors().skip(1) {
            let metadata = fs::symlink_metadata(parent)?;
            ensure!(
                metadata.is_dir(),
                "daemon ancestor must be a non-symlink directory"
            );
            ensure!(
                metadata.mode() & 0o022 == 0
                    || metadata.uid() == unsafe { libc::geteuid() }
                    || (metadata.uid() == 0 && metadata.mode() & 0o1000 != 0),
                "unsafe daemon state ancestor: {}",
                parent.display()
            );
        }
        if create {
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        private_directory(&path)?;
        let path = path.canonicalize()?;
        ensure!(
            path.join("control.sock").as_os_str().len() < 104,
            "daemon socket path is too long"
        );
        Ok(path)
    }
}

fn lock_file(state: &Path, name: &str) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(state.join(name))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600
            && metadata.nlink() == 1,
        "unsafe daemon lock"
    );
    Ok(file)
}

fn socket_metadata(path: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.file_type().is_socket()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600,
        "unsafe daemon socket"
    );
    Ok(metadata)
}

fn call(state: &Path, request: Request) -> Result<ServiceStatus> {
    let path = state.join("control.sock");
    let before = socket_metadata(&path)?;
    // These commands run before main creates its service runtime. One deadline
    // bounds connect (including a full accept queue), write and the whole frame.
    let response: Response = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::time::timeout(IO_TIMEOUT, async {
                let mut stream = tokio::net::UnixStream::connect(&path).await?;
                ensure!(
                    authorize_host_peer(&stream).is_ok(),
                    "unauthorized daemon peer"
                );
                let after = socket_metadata(&path)?;
                ensure!(
                    (before.dev(), before.ino()) == (after.dev(), after.ino()),
                    "daemon socket changed during connection"
                );
                write_host_frame(&mut stream, &request).await?;
                read_host_frame::<Response>(&mut stream).await
            })
            .await
            .context("daemon response timed out; refusing another startup")?
        })?;
    let status = response.map_err(anyhow::Error::msg)?;
    ensure!(
        status.protocol == PROTOCOL,
        "incompatible daemon protocol {}",
        status.protocol
    );
    Ok(status)
}

fn query(state: &Path) -> Result<ServiceStatus> {
    call(
        state,
        Request {
            protocol: PROTOCOL,
            operation: Operation::Status,
            instance_id: None,
        },
    )
}

pub(super) fn status(location: &Location) -> Result<ServiceStatus> {
    query(&location.path(false)?)
        .context("same-user daemon unavailable (status never starts a daemon)")
}

fn satisfies(status: ServiceStatus, launch: &Launch) -> Result<ServiceStatus> {
    let options = &launch.services;
    if options.memory_pool {
        let pool = status.memory_pool.as_ref().context("running daemon lacks memory-pool capability; stop its manager and restart with --memory-pool")?;
        pool.config.check_mode(options.memory_pool_mode)?;
    }
    if options.cache {
        ensure!(
            status.cache_server == options.cache_listen
                && status.cache_image_store == options.cache_image_store,
            "running daemon lacks the requested cache server or uses different settings; stop and restart"
        );
    }
    if options.sandbox {
        ensure!(
            status.sandbox_server.is_some()
                && status.sandbox_profile == launch.sandbox_profile()?,
            "running daemon lacks the requested sandbox server or uses different settings; stop and restart"
        );
    }
    if let Some(requested) = &launch.pressure {
        ensure!(
            status
                .pressure_server
                .as_ref()
                .is_some_and(|active| &active.config == requested),
            "running daemon lacks the requested pressure server or uses a different policy; stop and restart"
        );
    }
    Ok(status)
}

impl Launch {
    fn sandbox_profile(&self) -> Result<Option<String>> {
        if !self.services.sandbox {
            return Ok(None);
        }
        let mut profile = self.services.clone();
        profile.cache = false;
        profile.cache_listen = None;
        profile.cache_image_store = None;
        profile.memory_pool = false;
        profile.memory_pool_mode = None;
        Ok(Some(
            blake3::hash(&serde_json::to_vec(&profile)?)
                .to_hex()
                .to_string(),
        ))
    }
}

// Only absence or refused connections allow bootstrap. Authentication, malformed
// replies, incompatible protocols and timeouts must never start a second owner.
fn absent(error: &anyhow::Error) -> bool {
    error.downcast_ref::<std::io::Error>().is_some_and(|error| {
        matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
        )
    })
}

pub(super) fn start(options: StartOptions) -> Result<ServiceStatus> {
    let state = options.location.path(true)?;
    let mut services = options.services;
    if services.cache {
        let config = pvisor::cache::CacheConfig::from_options(
            Some(pvisor::cache::CacheBackend::Server),
            services.cache_listen.take(),
            Some(false),
            services.cache_image_store.take(),
        )?;
        ensure!(
            config.location.starts_with("unix://") || config.location.starts_with("tcp://"),
            "cache server requires a unix:// or tcp:// endpoint"
        );
        if let Some(address) = config.location.strip_prefix("tcp://") {
            ensure!(
                address.parse::<std::net::SocketAddr>()?.port() != 0,
                "cache server requires a fixed TCP port"
            );
        }
        if let Some(path) = config.location.strip_prefix("unix://") {
            let path = Path::new(path);
            ensure!(path.is_absolute(), "cache socket must be absolute");
            if path
                .file_name()
                .is_some_and(|name| name == "control.sock" || name == "pressure.sock")
                && path
                    .parent()
                    .and_then(|dir| dir.canonicalize().ok())
                    .as_ref()
                    == Some(&state)
            {
                anyhow::bail!("cache socket conflicts with daemon control or pressure socket");
            }
        }
        services.cache_listen = Some(config.location);
        services.cache_image_store = config.image_store.map(std::path::absolute).transpose()?;
    }
    if services.sandbox {
        ensure!(
            !services.sandbox_image.is_empty() || services.images_dir.is_some(),
            "select at least one local image with --sandbox-image"
        );
        services.images_dir = services.images_dir.map(std::path::absolute).transpose()?;
        services.cgroup_root = services.cgroup_root.map(std::path::absolute).transpose()?;
    }
    let pressure = options
        .pressure_config
        .map(|path| -> Result<_> {
            Ok(serde_json::from_reader(File::open(&path).with_context(
                || format!("open pressure policy {}", path.display()),
            )?)?)
        })
        .transpose()?;
    let launch = Launch {
        state: state.clone(),
        services,
        pressure,
    };
    // Join bootstrap before endpoint inspection: a concurrent starter may not yet have secured control.sock.
    let startup = lock_file(&state, "startup.lock")?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match startup.try_lock_exclusive() {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.into()),
        }
        ensure!(Instant::now() < deadline, "daemon startup lock timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
    match query(&state) {
        Ok(status) => return satisfies(status, &launch),
        Err(error) if absent(&error) => {}
        Err(error) => return Err(error),
    }
    // A missing socket is insufficient proof of manager death.
    let owner = lock_file(&state, "manager.lock")?;
    owner
        .try_lock_exclusive()
        .context("daemon manager exists but is not ready; refusing another startup")?;
    drop(owner);
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(state.join("manager.log"))?;
    let metadata = log.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600
            && metadata.nlink() == 1,
        "unsafe daemon log"
    );
    let mut command = Command::new(std::env::current_exe()?.canonicalize()?);
    command
        .args(["daemon", "user-service"])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(log.try_clone()?)
        .stderr(log);
    if launch.services.cache {
        command.envs(cache_component::worker_environment(std::env::vars_os()));
    }
    if launch.services.sandbox {
        command.envs(runtime::supervisor_environment(std::env::vars_os()));
        for key in ["PVISOR_DOCKER_HOME", "PVISOR_IMAGE_STORE", "XDG_DATA_HOME"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        for key in ["OPEN_SANDBOX_API_KEY", "E2B_API_KEY"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
    }
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let body = serde_json::to_vec(&launch)?;
    let mut child = command.spawn()?;
    std::io::Write::write_all(
        &mut child
            .stdin
            .take()
            .context("missing manager bootstrap pipe")?,
        &body,
    )?;
    loop {
        if let Some(exit) = child.try_wait()? {
            anyhow::bail!(
                "daemon startup exited {exit}; see {}",
                state.join("manager.log").display()
            );
        }
        match query(&state) {
            Ok(status) => {
                // Reap if the parent remains alive; the daemon itself has no
                // parent-lifetime pipe and survives CLI exit.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return satisfies(status, &launch);
            }
            Err(error) if absent(&error) => {}
            Err(error) => return Err(error),
        }
        ensure!(
            Instant::now() < deadline,
            "daemon startup timed out; child retained, inspect manager.log before retrying"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn stop(location: &Location) -> Result<ServiceStatus> {
    let state = location.path(false)?;
    let startup = lock_file(&state, "startup.lock")?;
    // Stop does not queue behind an uncertain bootstrap.
    startup
        .try_lock_exclusive()
        .context("daemon startup/stop in progress")?;
    let observed = query(&state)?;
    let stopped = call(
        &state,
        Request {
            protocol: PROTOCOL,
            operation: Operation::Stop,
            instance_id: Some(observed.instance_id),
        },
    )?;
    let deadline = Instant::now() + Duration::from_secs(50);
    let owner = lock_file(&state, "manager.lock")?;
    loop {
        match owner.try_lock_exclusive() {
            Ok(()) => return Ok(stopped),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.into()),
        }
        ensure!(
            Instant::now() < deadline,
            "manager stop unconfirmed; inspect manager.log before retrying"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Endpoint(PathBuf);
impl Endpoint {
    fn prepare(socket: &Path) -> Result<(tokio::net::UnixListener, Self)> {
        // Keep the temporary basename shorter than control.sock for sockaddr_un.
        let pending = socket.with_file_name(format!(
            ".{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let listener = tokio::net::UnixListener::bind(&pending)?;
        let endpoint = Self(pending);
        fs::set_permissions(&endpoint.0, fs::Permissions::from_mode(0o600))?;
        Ok((listener, endpoint))
    }
    fn publish(mut self, socket: PathBuf) -> Result<Self> {
        fs::rename(&self.0, &socket)?;
        self.0 = socket;
        Ok(self)
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) struct Manager {
    socket: PathBuf,
    pressure: Option<std::sync::Arc<pressure::service::Server>>,
    pub(super) status: ServiceStatus,
}

pub(super) async fn serve(launch: Launch) -> Result<()> {
    let state = Location {
        state: Some(launch.state.clone()),
    }
    .path(false)?;
    let owner = lock_file(&state, "manager.lock")?;
    owner
        .try_lock_exclusive()
        .context("same-user daemon already running")?;
    let socket = state.join("control.sock");
    match socket_metadata(&socket) {
        Ok(_) => {
            fs::remove_file(&socket)?;
        } // manager lock proves no manager owns it
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
        Err(error) => return Err(error),
    }
    let sandbox_profile = launch.sandbox_profile()?;
    let pressure = launch
        .pressure
        .as_ref()
        .map(|config| pressure::service::open(state.clone(), config.clone()))
        .transpose()?
        .map(std::sync::Arc::new);
    let status = ServiceStatus {
        protocol: PROTOCOL,
        instance_id: uuid::Uuid::new_v4(),
        memory_pool: None,
        cache_server: launch.services.cache_listen.clone(),
        cache_image_store: launch.services.cache_image_store.clone(),
        sandbox_server: None,
        sandbox_profile,
        pressure_server: pressure
            .as_ref()
            .zip(launch.pressure)
            .map(|(server, config)| PressureCapability {
                socket: server.socket.clone(),
                instance: server.instance.clone(),
                config,
            }),
    };
    // Retain manager.lock through the full shutdown of all selected services.
    super::serve(
        launch.services,
        state,
        Some(Manager {
            socket,
            pressure,
            status,
        }),
    )
    .await
}

pub(super) async fn control(manager: Option<&Manager>) -> Result<()> {
    let Some(manager) = manager else {
        return std::future::pending().await;
    };
    let (listener, endpoint) = Endpoint::prepare(&manager.socket)?;
    let _endpoint = endpoint.publish(manager.socket.clone())?;
    let scheduler = async {
        match &manager.pressure {
            Some(server) => pressure::service::run(server).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(scheduler);
    let (stop_tx, mut stop_rx) = tokio::sync::mpsc::channel(1);
    let mut sessions = tokio::task::JoinSet::new();
    let result = loop {
        tokio::select! {
            _ = stop_rx.recv() => break Ok(()),
            result = &mut scheduler => break result,
            Some(_) = sessions.join_next(), if !sessions.is_empty() => {},
            accepted = listener.accept(), if sessions.len() < 16 => {
                let (mut stream, _) = accepted?;
                if authorize_host_peer(&stream).is_err() { continue; }
                let status = manager.status.clone();
                let pressure = manager.pressure.clone();
                let stop = stop_tx.clone();
                sessions.spawn(async move {
                    let Ok(Ok(request)) = tokio::time::timeout(IO_TIMEOUT,
                        read_host_frame::<Request>(&mut stream)).await else { return; };
                    let stopping = matches!(request.operation, Operation::Stop);
                    let response: Response = if request.protocol != PROTOCOL {
                        Err("incompatible daemon protocol".into())
                    } else if stopping && request.instance_id != Some(status.instance_id) {
                        Err("daemon instance changed; stop not applied".into())
                    } else if stopping && let Some(server) = pressure {
                        server.begin_stop().map(|_| status).map_err(|error| error.to_string())
                    } else { Ok(status) };
                    let apply_stop = stopping && response.is_ok();
                    // An accepted stop survives failed/timed-out acknowledgement delivery.
                    let _ = tokio::time::timeout(IO_TIMEOUT,
                        write_host_frame(&mut stream, &response)).await;
                    if apply_stop {
                        let _ = stop.send(()).await;
                    };
                });
            }
        }
    };
    sessions.abort_all();
    while sessions.join_next().await.is_some() {}
    result
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[tokio::test]
    async fn startup_observes_absence_until_private_endpoint_is_published() {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("control.sock");
        let (listener, pending) = Endpoint::prepare(&socket).unwrap();
        let identity = fs::symlink_metadata(&pending.0).unwrap();
        assert_eq!(identity.mode() & 0o777, 0o600);
        // Deterministically pause publication while the current starter queries.
        assert!(absent(&query(root.path()).unwrap_err()));
        let endpoint = pending.publish(socket.clone()).unwrap();
        let published = socket_metadata(&socket).unwrap();
        assert_eq!(
            (published.dev(), published.ino()),
            (identity.dev(), identity.ino())
        );
        let client = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        drop((client, server, listener, endpoint));
        assert!(!socket.exists());
    }

    #[tokio::test]
    async fn failed_publication_removes_only_the_unpublished_socket() {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("control.sock");
        let (listener, pending) = Endpoint::prepare(&socket).unwrap();
        let path = pending.0.clone();
        fs::create_dir(&socket).unwrap();
        assert!(pending.publish(socket.clone()).is_err());
        assert!(!path.exists());
        assert!(socket.is_dir());
        drop(listener);
    }
}
