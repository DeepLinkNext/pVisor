//! Built-in daemon commands. Long-lived services re-exec pvisor in separate processes.
#[cfg(test)]
#[path = "../../tests/daemon/api_contract.rs"]
mod api_contract;
mod cache_component;
mod contracts;
mod image_maintenance;
mod memory_pool;
mod native;
mod pressure;
mod runtime;
mod sandbox;
mod user_service;

use self::contracts::{Config, Daemon, NativeRuntime, NativeRuntimeConfig};
use anyhow::Context;
use axum::serve::ListenerExt;
use clap::Subcommand;
use std::{net::SocketAddr, path::PathBuf};

use crate::cli::COMMAND_HELP;

#[derive(Debug, clap::Args)]
#[command(
    version,
    about = "pVisor shared services: image cache, memory pool and VM sandboxes",
    after_help = "Select services together at startup. Check their endpoints with status.
Stop and restart to change services. Detached memory pools and live VMs survive stop."
)]
pub(crate) struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
#[command(
    next_display_order = None,
    subcommand_help_heading = "Available Commands",
    help_template = COMMAND_HELP
)]
enum Command {
    /// Start or reuse a background service instance for this user.
    Start {
        #[command(flatten)]
        options: Box<user_service::StartOptions>,
    },
    /// Show the running instance and enabled services as JSON.
    Status {
        #[command(flatten)]
        location: user_service::Location,
    },
    /// Stop the instance and its servers, retaining the memory pool and live VMs.
    Stop {
        #[command(flatten)]
        location: user_service::Location,
    },
    #[command(hide = true)]
    UserService,
    #[command(hide = true)]
    ResolveMemoryPool {
        #[command(flatten)]
        location: user_service::Location,
    },
    #[command(hide = true)]
    CacheWorker {
        #[arg(long)]
        listen: String,
        #[arg(long)]
        image_store: Option<PathBuf>,
    },
    #[command(hide = true)]
    MemoryPool {
        #[arg(long)]
        directory: PathBuf,
    },
    #[command(hide = true)]
    NativeSupervisor {
        #[arg(long)]
        sandbox_dir: PathBuf,
    },
}

#[derive(Clone, Debug, clap::Args, serde::Serialize, serde::Deserialize)]
struct Services {
    /// Serve the image cache on a Unix socket or authenticated loopback TCP.
    #[arg(long = "cache-server", help_heading = "Services")]
    cache: bool,
    /// Cache endpoint; defaults to PVISOR_CACHE_LOCATION / PVISOR_CACHE_SERVER.
    #[arg(long, requires = "cache", help_heading = "Cache server")]
    cache_listen: Option<String>,
    /// Cache OCI staging directory; defaults to PVISOR_IMAGE_STORE.
    #[arg(long, requires = "cache", help_heading = "Cache server")]
    cache_image_store: Option<PathBuf>,
    /// Serve the OpenSandbox/E2B API (Linux x86-64, KVM and delegated cgroup v2).
    #[arg(
        long = "sandbox-server",
        requires = "cgroup_root",
        help_heading = "Services"
    )]
    sandbox: bool,
    #[arg(
        long,
        default_value = "127.0.0.1:8080",
        requires = "sandbox",
        help_heading = "Sandbox server"
    )]
    listen: SocketAddr,
    /// Explicitly allow plaintext non-loopback serving; prefer a TLS proxy on loopback.
    #[arg(long, requires = "sandbox", help_heading = "Sandbox server")]
    allow_insecure_listen: bool,
    /// Externally reachable host:port, without scheme/path. Required behind a proxy.
    #[arg(long, requires = "sandbox", help_heading = "Sandbox server")]
    public_endpoint: Option<String>,
    /// Required for new sandbox deployments. Repeat for more images. Use NAME=IMAGE
    /// for registry paths or aliases. No registry pull or implicit host access.
    #[arg(
        long,
        requires = "sandbox",
        value_name = "[NAME=]IMAGE",
        help_heading = "Sandbox server"
    )]
    sandbox_image: Vec<String>,
    /// Per-sandbox E2B CPU quota for allowed images (default 1000 millicores).
    #[arg(long, requires = "sandbox_image", help_heading = "Sandbox server")]
    e2b_cpu_millis: Option<u64>,
    /// Per-sandbox E2B memory for allowed images (default 512 MiB).
    #[arg(long, requires = "sandbox_image", help_heading = "Sandbox server")]
    e2b_memory_mib: Option<u64>,
    /// Read existing native manifests only, never an implicit host catalog.
    #[arg(
        long,
        hide = true,
        requires = "sandbox",
        conflicts_with = "sandbox_image"
    )]
    images_dir: Option<PathBuf>,
    /// Opt in to periodic shared image pruning with this soft storage target.
    #[arg(long, requires = "sandbox", help_heading = "Sandbox server")]
    images_max_bytes: Option<u64>,
    /// Existing delegated cgroup v2 subtree for per-sandbox process-tree limits.
    #[arg(long, requires = "sandbox", help_heading = "Sandbox server")]
    cgroup_root: Option<PathBuf>,
    #[arg(
        long,
        default_value_t = 32,
        requires = "sandbox",
        help_heading = "Sandbox server"
    )]
    max_sandboxes: usize,
    /// Total admitted CPU quota, in thousandths of one CPU. No implicit overcommit.
    #[arg(
        long,
        default_value_t = 4000,
        requires = "sandbox",
        help_heading = "Sandbox server"
    )]
    cpu_millis: u64,
    /// Admitted hard limits include each sandbox's supervisor and VM process tree.
    #[arg(long, default_value_t = 8 * 1024 * 1024 * 1024, requires = "sandbox", help_heading = "Sandbox server")]
    memory_bytes: u64,
    #[arg(
        long,
        default_value_t = 86400,
        requires = "sandbox",
        help_heading = "Sandbox server"
    )]
    max_timeout_seconds: u64,
    /// Enable the daemon-owned experimental shared cold-page pool.
    #[arg(long, help_heading = "Services")]
    memory_pool: bool,
    /// Require this mode. Omit to reuse saved settings or use platform defaults for a new pool.
    #[arg(
        long,
        value_enum,
        requires = "memory_pool",
        help_heading = "Memory pool"
    )]
    memory_pool_mode: Option<contracts::PoolMode>,
    /// Internal startup benchmark and SDK restart fixture.
    #[arg(long, hide = true, requires = "sandbox", value_parser = warm_profile)]
    warm_pool: Vec<contracts::WarmPoolProfile>,
}

pub(crate) fn dispatch(args: Args) -> anyhow::Result<()> {
    use tokio::runtime::Builder;
    match args.command {
        Command::Start { options } if options.foreground => {
            let state = options
                .location
                .state
                .unwrap_or_else(|| ".pvisor/daemon".into());
            Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(serve(options.services, state, None))
        }
        Command::Start { options } => user_service::print(&user_service::start(*options)?),
        Command::Status { location } => user_service::print(&user_service::status(&location)?),
        Command::Stop { location } => user_service::print(&user_service::stop(&location)?),
        Command::ResolveMemoryPool { location } => {
            let status = user_service::start(user_service::StartOptions::pool(location)?)?;
            let pool = status
                .memory_pool
                .context("daemon did not provide a memory pool")?;
            user_service::print(&pool.socket)
        }
        Command::CacheWorker {
            listen,
            image_store,
        } => cache_component::worker(listen, image_store),
        Command::MemoryPool { directory } => contracts::PoolConfig::run(&directory),
        Command::NativeSupervisor { sandbox_dir } => {
            // Prepare descriptor capacity before Tokio or image workers share the table.
            let _ = pvisor::VmExecutor::prepare_process();
            Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(NativeRuntime::run_supervisor(&sandbox_dir))
        }
        Command::UserService => {
            let options = serde_json::from_reader(std::io::stdin().lock())?;
            Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(user_service::serve(options))
        }
    }
}

async fn serve(
    options: Services,
    state: PathBuf,
    mut manager: Option<user_service::Manager>,
) -> anyhow::Result<()> {
    let Services {
        cache,
        cache_listen,
        cache_image_store,
        sandbox,
        listen,
        allow_insecure_listen,
        public_endpoint,
        sandbox_image,
        e2b_cpu_millis,
        e2b_memory_mib,
        images_dir,
        images_max_bytes,
        cgroup_root,
        max_sandboxes,
        cpu_millis,
        memory_bytes,
        max_timeout_seconds,
        memory_pool,
        memory_pool_mode,
        warm_pool,
    } = options;
    anyhow::ensure!(
        manager.is_some() || cache || sandbox || memory_pool,
        "select at least one service: --cache-server, --memory-pool or --sandbox-server"
    );
    // Install handlers before publishing readiness or starting workers.
    // A manager stopped immediately after readiness must drain normally.
    let stop = shutdown()?;
    tokio::pin!(stop);
    // Prepare sandbox resources before starting optional components.
    let mut image_maintenance_images = None;
    let mut pool = None;
    let sandbox_service = if sandbox {
        validate_listen(listen, allow_insecure_listen)?;
        anyhow::ensure!(
            cfg!(all(target_os = "linux", target_arch = "x86_64")),
            "sandbox service requires Linux x86-64, KVM and delegated cgroup v2"
        );
        anyhow::ensure!(
            (60..=365 * 24 * 60 * 60).contains(&max_timeout_seconds),
            "timeout limit must be between 60 seconds and one year"
        );
        anyhow::ensure!(
            !listen.ip().is_unspecified() || public_endpoint.is_some(),
            "wildcard listen requires an explicit public endpoint"
        );
        let images_dir = if sandbox_image.is_empty() {
            Some(
                images_dir
                    .context("select at least one local image with --sandbox-image")?
                    .canonicalize()?,
            )
        } else {
            None
        };
        let cgroup_root = cgroup_root
            .ok_or_else(|| anyhow::anyhow!("sandbox requires --cgroup-root"))?
            .canonicalize()?;
        let executable = std::env::current_exe()?.canonicalize()?;
        // Store::open creates and locks this directory before constructing the runtime.
        let runtime_state = if state.is_absolute() {
            state.clone()
        } else {
            std::env::current_dir()?.join(&state)
        };
        // Bind first: local port-zero instances publish their actual
        // authority and a bind failure never starts detached services.
        let listener = tokio::net::TcpListener::bind(listen).await?;
        let config = Config {
            e2b: if let Some(dir) = &images_dir {
                sandbox::E2bAdmission::Legacy(dir.clone())
            } else {
                let cpu_millis = e2b_cpu_millis.unwrap_or(1000);
                let memory_bytes = e2b_memory_mib
                    .unwrap_or(512)
                    .checked_mul(1024 * 1024)
                    .context("E2B memory overflow")?;
                crate::sandbox_validation::validate_resources(cpu_millis, memory_bytes)?;
                sandbox::E2bAdmission::Local {
                    cpu_millis,
                    memory_bytes,
                }
            },
            state_dir: state.clone(),
            api_key: std::env::var("OPEN_SANDBOX_API_KEY")
                .ok()
                .or_else(|| std::env::var("E2B_API_KEY").ok())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "sandbox requires OPEN_SANDBOX_API_KEY or E2B_API_KEY in the environment"
                    )
                })?,
            public_endpoint: public_endpoint.unwrap_or(listener.local_addr()?.to_string()),
            max_sandboxes,
            cpu_millis,
            memory_bytes,
            max_timeout_seconds,
        };
        let daemon = Daemon::open_native(config, warm_pool, |owner| {
            let mut runtime = NativeRuntime::new(NativeRuntimeConfig {
                state_dir: runtime_state.canonicalize()?,
                owner,
                cgroup_root,
                legacy_dir: images_dir.clone(),
                executable: executable.clone(),
            })?;
            if !sandbox_image.is_empty() {
                let store = pvisor::docker::Store::discover()?;
                runtime.allow_images(&store, &sandbox_image)?;
                image_maintenance_images = Some((store, None));
            } else if let Some(dir) = images_dir {
                image_maintenance_images =
                    Some((pvisor::docker::Store::open(dir.join("store"))?, Some(dir)));
            }
            if memory_pool {
                let (config, socket) = contracts::PoolConfig::ensure_mode(
                    &runtime_state.canonicalize()?,
                    &executable,
                    memory_pool_mode,
                )?;
                pool = Some(user_service::PoolCapability { config, socket });
            }
            Ok(runtime.with_memory_pool(pool.as_ref().map(|p| p.socket.clone())))
        })
        .await?;
        Some((daemon, listener))
    } else {
        None
    };
    let mut cache = if cache {
        Some(cache_component::start(cache_listen, cache_image_store).await?)
    } else {
        None
    };
    // A cache failure must not publish readiness or start a standalone RAM owner.
    if memory_pool && !sandbox {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&state)?;
        let (config, socket) = contracts::PoolConfig::ensure_mode(
            &state,
            &std::env::current_exe()?.canonicalize()?,
            memory_pool_mode,
        )?;
        if manager.is_none() {
            println!(
                "{}",
                serde_json::json!({"ready": true, "memory_pool": socket,
                    "shared_kernel_base": cfg!(all(target_os = "macos", target_arch = "aarch64"))
                        .then(|| socket.with_file_name("shared-kernel"))})
            );
        }
        pool = Some(user_service::PoolCapability { config, socket });
    }
    let pool_socket = pool.as_ref().map(|p| p.socket.clone());
    if let Some(manager) = manager.as_mut() {
        manager.status.memory_pool = pool;
        manager.status.sandbox_server = sandbox_service
            .as_ref()
            .map(|(_, listener)| listener.local_addr())
            .transpose()?;
    }
    let cache_endpoint = cache.as_ref().map(|cache| cache.endpoint().to_owned());
    let image_maintenance = if let (Some((daemon, _)), Some((store, legacy_dir))) =
        (sandbox_service.as_ref(), image_maintenance_images)
    {
        Some(daemon.start_image_maintenance(store, legacy_dir, images_max_bytes, cache_endpoint)?)
    } else {
        None
    };
    let mut maintenance = sandbox_service
        .as_ref()
        .map(|(daemon, _)| daemon.start_maintenance());
    let warm_owner = sandbox_service.as_ref().map(|(daemon, _)| daemon.clone());
    let (api_stop, api_stopped) = tokio::sync::oneshot::channel::<()>();
    let api_enabled = sandbox_service.is_some();
    let api = async {
        if let Some((daemon, listener)) = sandbox_service {
            eprintln!(
                "pVisor sandbox service listening on {}",
                listener.local_addr()?
            );
            let router = daemon.router();
            axum::serve(
                listener.tap_io(|stream| {
                    let _ = stream.set_nodelay(true);
                }),
                router,
            )
            .with_graceful_shutdown(async {
                let _ = api_stopped.await;
            })
            .await?;
            return Ok(());
        }
        std::future::pending::<anyhow::Result<()>>().await
    };
    tokio::pin!(api);
    let (result, api_finished) = tokio::select! {
        _ = &mut stop => (Ok(()), false),
        result = user_service::control(manager.as_ref()) => (result, false),
        result = &mut api => (result.and_then(|_| Err(anyhow::anyhow!("sandbox service exited unexpectedly"))), true),
        result = wait_maintenance(&mut maintenance) => (result, false),
        result = cache_component::wait(&mut cache) => (result, false),
        result = wait_pool(pool_socket) => (result, false),
    };
    let _ = api_stop.send(());
    let drained = if api_enabled && !api_finished {
        tokio::time::timeout(std::time::Duration::from_secs(10), api)
            .await
            .map_err(|_| anyhow::anyhow!("sandbox service shutdown timed out"))
            .and_then(|result| result)
    } else {
        Ok(())
    };
    if let Some(task) = maintenance {
        task.abort();
        let _ = task.await;
    }
    if let Some(task) = image_maintenance {
        task.abort();
        let _ = task.await;
    }
    let warm_stopped = if let Some(daemon) = warm_owner {
        tokio::time::timeout(std::time::Duration::from_secs(35), daemon.stop_warm_pool())
            .await
            .map_err(|_| anyhow::anyhow!("warm pool shutdown timed out"))
            .and_then(|result| result)
    } else {
        Ok(())
    };
    let cache_stopped = if let Some(mut child) = cache {
        cache_component::stop(&mut child).await
    } else {
        Ok(())
    };
    result?;
    drained?;
    warm_stopped?;
    cache_stopped
}

async fn wait_maintenance(task: &mut Option<tokio::task::JoinHandle<()>>) -> anyhow::Result<()> {
    let Some(running) = task.as_mut() else {
        return std::future::pending().await;
    };
    let result = running.await;
    *task = None;
    match result {
        Ok(()) => anyhow::bail!("sandbox maintenance exited unexpectedly"),
        Err(error) => anyhow::bail!("sandbox maintenance failed: {error}"),
    }
}

fn warm_profile(value: &str) -> Result<contracts::WarmPoolProfile, String> {
    let invalid = || "expected CPU cores and memory in MiB, for example 4cx256M".to_owned();
    let (cpu, memory) = value.split_once("cx").ok_or_else(invalid)?;
    let memory = memory.strip_suffix('M').ok_or_else(invalid)?;
    let number = |s: &str, min: u64, max: u64| {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        s.parse::<u64>()
            .ok()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(invalid)
    };
    Ok(contracts::WarmPoolProfile {
        cpu_millis: number(cpu, 1, 8)? * 1000,
        memory_bytes: number(memory, 6, u64::from(u32::MAX))? * 1024 * 1024,
    })
}

fn validate_listen(listen: SocketAddr, allow_insecure: bool) -> anyhow::Result<()> {
    let loopback = match listen.ip() {
        std::net::IpAddr::V4(ip) => ip.is_loopback(),
        std::net::IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .map_or_else(|| ip.is_loopback(), |ip| ip.is_loopback()),
    };
    anyhow::ensure!(
        loopback || allow_insecure,
        "non-loopback plaintext listening requires --allow-insecure-listen; prefer a trusted TLS proxy with a loopback backend"
    );
    Ok(())
}

async fn wait_pool(socket: Option<PathBuf>) -> anyhow::Result<()> {
    let Some(socket) = socket else {
        return std::future::pending().await;
    };
    let mut client = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let stream = std::os::unix::net::UnixStream::connect(socket)?;
        pvisor::host_transport::authorize_host_peer_sync(&stream)?;
        Ok(pvisor::ram_backing::ipc::PoolClient::new(
            stream,
            std::time::Duration::from_secs(2),
        )?)
    })
    .await??;
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        tick.tick().await;
        client = tokio::task::spawn_blocking(move || client.stats().map(|_| client))
            .await?
            .map_err(|error| anyhow::anyhow!("memory-pool service unavailable: {error}"))?;
    }
}

fn shutdown() -> std::io::Result<impl std::future::Future<Output = ()>> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut interrupt =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        Ok(async move {
            tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
        })
    }
    #[cfg(not(unix))]
    {
        Ok(async {
            let _ = tokio::signal::ctrl_c().await;
        })
    }
    // Detached native supervisors and durable ownership survive daemon-only restart.
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use contracts::PoolMode;
    #[derive(Parser)]
    #[command(name = "pvisor daemon")]
    struct ParserArgs {
        #[command(flatten)]
        args: Args,
    }
    impl Args {
        fn services(self) -> Services {
            let Command::Start { options } = self.command else {
                panic!("expected start")
            };
            options.services
        }

        fn try_parse_from<I, T>(args: I) -> Result<Self, clap::Error>
        where
            I: IntoIterator<Item = T>,
            T: Into<std::ffi::OsString> + Clone,
        {
            ParserArgs::try_parse_from(args).map(|parsed| parsed.args)
        }
    }

    #[tokio::test]
    async fn maintenance_completion_is_a_service_failure() {
        let mut maintenance = Some(tokio::spawn(async {}));
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            wait_maintenance(&mut maintenance),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(error.to_string(), "sandbox maintenance exited unexpectedly");
        assert!(maintenance.is_none());
    }

    #[test]
    fn warm_pool_accepts_repeatable_resource_classes_only_for_sandboxes() {
        let args = Args::try_parse_from([
            "pvisor daemon",
            "start",
            "--sandbox-server",
            "--cgroup-root",
            "/cg",
            "--warm-pool",
            "4cx256M",
            "--warm-pool",
            "1cx64M",
        ])
        .unwrap();
        let Services { warm_pool, .. } = args.services();
        assert_eq!(
            warm_pool,
            [
                contracts::WarmPoolProfile {
                    cpu_millis: 4000,
                    memory_bytes: 256 * 1024 * 1024,
                },
                contracts::WarmPoolProfile {
                    cpu_millis: 1000,
                    memory_bytes: 64 * 1024 * 1024,
                },
            ]
        );
        for input in [
            "0cx256M", "9cx256M", "4cx0M", "ubuntu", "4cx256", "4cx+256M", "4cx256Mi",
        ] {
            assert!(warm_profile(input).is_err(), "{input}");
        }
        assert!(
            Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--cache-server",
                "--warm-pool",
                "4cx256M",
            ])
            .is_err()
        );
        assert!(
            Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--sandbox-server",
                "--cgroup-root",
                "/cg",
                "--deferred-root",
            ])
            .is_err()
        );
    }

    #[test]
    fn cluster_credentials_are_not_accepted_in_argv() {
        for flag in ["--cluster-secret", "--cluster-key"] {
            let error = Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--cache-server",
                flag,
                "canary-cluster-secret",
            ])
            .err()
            .unwrap()
            .to_string();
            assert!(error.contains(flag));
            assert!(!error.contains("canary-cluster-secret"));
        }
        for command in ["start", "user-service"] {
            assert!(
                Args::try_parse_from([
                    "pvisor daemon",
                    command,
                    "--cluster-listen",
                    "127.0.0.1:9000"
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn retired_cluster_flags_are_rejected() {
        for options in [
            vec!["--cluster-listen", "127.0.0.1:9000"],
            vec!["--cluster-seed", "127.0.0.1:9001"],
            vec!["--cluster-image", "ubuntu"],
            vec!["--allow-insecure-peer-http"],
        ] {
            let mut args = vec![
                "pvisor daemon",
                "start",
                "--sandbox-server",
                "--cgroup-root",
                "/groups",
            ];
            args.extend(options);
            let error = Args::try_parse_from(args).err().unwrap().to_string();
            assert!(error.contains("unexpected argument"), "{error}");
        }
    }

    #[test]
    fn non_loopback_plaintext_requires_explicit_opt_in() {
        for address in ["127.0.0.1:8080", "[::1]:8080", "[::ffff:127.0.0.1]:8080"] {
            assert!(validate_listen(address.parse().unwrap(), false).is_ok());
        }
        for address in [
            "0.0.0.0:8080",
            "[::]:8080",
            "192.0.2.1:8080",
            "[2001:db8::1]:8080",
            "[::ffff:192.0.2.1]:8080",
        ] {
            assert!(validate_listen(address.parse().unwrap(), false).is_err());
            assert!(validate_listen(address.parse().unwrap(), true).is_ok());
        }
        assert!(
            Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--cache-server",
                "--allow-insecure-listen"
            ])
            .is_err()
        );
    }

    #[test]
    fn lifecycle_credentials_are_not_accepted_in_argv() {
        let error = Args::try_parse_from([
            "pvisor daemon",
            "start",
            "--sandbox-server",
            "--images-dir",
            "/images",
            "--cgroup-root",
            "/groups",
            "--api-key",
            "canary-lifecycle-secret",
        ])
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains("--api-key"));
        assert!(!error.contains("canary-lifecycle-secret"));
        let help = Args::try_parse_from(["pvisor daemon", "start", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(!help.contains("--api-key"));
    }

    #[test]
    fn help_lists_only_public_commands_in_alphabetical_order() {
        let registry = crate::cli::Cli::try_parse_from(["pvisor", "image", "registry", "--help"])
            .err()
            .unwrap()
            .to_string();
        let commands = registry.split_once("Available Commands:\n").unwrap().1;
        let names: Vec<_> = commands
            .lines()
            .take_while(|line| !line.is_empty())
            .map(|line| line.split_whitespace().next().unwrap())
            .collect();
        assert_eq!(names, ["add", "help", "list", "move", "remove"]);
        let args = ["pvisor daemon", "--help"];
        let expected = "help start status stop";
        let error = Args::try_parse_from(args).err().unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
        let help = error.to_string();
        let (_, commands) = help.split_once("Available Commands:\n").unwrap();
        let names = commands
            .lines()
            .take_while(|line| !line.is_empty())
            .map(|line| line.split_whitespace().next().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(names.join(" "), expected);
    }

    #[test]
    fn registry_configuration_operations_parse() {
        for args in [
            vec!["registry"],
            vec!["registry", "list"],
            vec![
                "registry",
                "add",
                "cdn",
                "https://mirror.example/pvisor",
                "--download-only",
            ],
            vec!["registry", "move", "cdn", "1"],
            vec!["registry", "remove", "cdn"],
        ] {
            let mut command = vec!["pvisor", "image"];
            command.extend(args);
            assert!(crate::cli::Cli::try_parse_from(command).is_ok());
        }
    }

    #[test]
    fn retired_image_subcommand_is_rejected_and_services_still_parse() {
        for options in [
            vec![],
            vec!["--public", "--to", "s3://images/releases"],
            vec!["--private"],
            vec!["--pull"],
            vec!["--from", "https://mirror.example/releases/revision"],
            vec!["--from", &"b".repeat(59)],
        ] {
            let mut command = vec!["pvisor daemon", "image", "python"];
            command.extend(options);
            assert_eq!(
                Args::try_parse_from(command).err().unwrap().kind(),
                clap::error::ErrorKind::InvalidSubcommand,
            );
        }
        assert_eq!(
            Args::try_parse_from(["pvisor daemon", "image-manage", "--help"])
                .err()
                .unwrap()
                .kind(),
            clap::error::ErrorKind::InvalidSubcommand,
        );
        for option in ["--ipfs", "--ipfs-repo"] {
            let error = Args::try_parse_from(["pvisor daemon", "start", "--cache-server", option])
                .err()
                .unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        }
        assert!(
            Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--sandbox-server",
                "--cgroup-root",
                "/groups"
            ])
            .is_ok()
        );
        assert!(
            Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--sandbox-server",
                "--cgroup-root",
                "/groups",
                "--images-max-bytes",
                "1048576"
            ])
            .is_ok()
        );
        assert!(
            Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--cache-server",
                "--images-max-bytes",
                "1048576"
            ])
            .is_err()
        );
    }

    #[test]
    fn local_sandbox_images_require_explicit_service_selection() {
        for option in ["--sandbox-image", "--e2b-cpu-millis", "--e2b-memory-mib"] {
            assert!(Args::try_parse_from(["pvisor daemon", "start", option, "512"]).is_err());
        }
        let services = Args::try_parse_from([
            "pvisor daemon",
            "start",
            "--sandbox-server",
            "--cgroup-root",
            "/group",
            "--sandbox-image",
            "agent:v1",
            "--sandbox-image",
            "python=team/python:3",
            "--e2b-cpu-millis",
            "1500",
            "--e2b-memory-mib",
            "768",
        ])
        .unwrap()
        .services();
        assert_eq!(services.sandbox_image, ["agent:v1", "python=team/python:3"]);
        assert_eq!(services.e2b_cpu_millis, Some(1500));
        assert_eq!(services.e2b_memory_mib, Some(768));
    }

    #[test]
    fn composite_service_selection_and_component_options() {
        assert!(matches!(
            Args::try_parse_from(["pvisor daemon", "start", "--cache-server"])
                .unwrap()
                .services(),
            Services {
                cache: true,
                sandbox: false,
                images_dir: None,
                ..
            }
        ));
        assert!(Args::try_parse_from(["pvisor daemon", "cache"]).is_err());
        assert!(Args::try_parse_from(["pvisor daemon", "start", "--sandbox-server"]).is_err());
        assert!(
            Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--cache-listen",
                "unix:///tmp/cache.sock"
            ])
            .is_err()
        );
        assert!(
            Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--cache-server",
                "--sandbox-server",
                "--images-dir",
                "/images",
                "--cgroup-root",
                "/groups"
            ])
            .is_ok()
        );
    }

    #[test]
    fn sandbox_options_cannot_implicitly_select_or_configure_a_disabled_component() {
        for options in [
            vec!["--images-dir", "/images", "--cgroup-root", "/groups"],
            vec!["--listen", "127.0.0.1:8081"],
            vec!["--public-endpoint", "example.test:8080"],
            vec!["--max-sandboxes", "2"],
            vec!["--cpu-millis", "1000"],
            vec!["--memory-bytes", "1073741824"],
            vec!["--max-timeout-seconds", "60"],
        ] {
            let mut args = vec!["pvisor daemon", "start", "--cache-server"];
            args.extend(options);
            assert!(Args::try_parse_from(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn memory_pool_can_run_without_linux_sandbox_services() {
        assert!(matches!(
            Args::try_parse_from([
                "pvisor daemon",
                "start",
                "--memory-pool",
                "--state",
                "/private/pool",
                "--memory-pool-mode",
                "compressed"
            ])
            .unwrap()
            .services(),
            Services {
                memory_pool: true,
                sandbox: false,
                cache: false,
                memory_pool_mode: Some(PoolMode::Compressed),
                ..
            }
        ));
        assert!(
            Args::try_parse_from(["pvisor daemon", "start", "--memory-pool-mode", "compressed"])
                .is_err()
        );
    }

    #[test]
    fn compressed_pool_selection_requires_explicit_pool_enablement() {
        let base = [
            "pvisor daemon",
            "start",
            "--sandbox-server",
            "--images-dir",
            "/images",
            "--cgroup-root",
            "/groups",
        ];
        let mut args = base.to_vec();
        args.extend(["--memory-pool-mode", "compressed"]);
        assert!(Args::try_parse_from(&args).is_err());
        args.push("--memory-pool");
        assert!(matches!(
            Args::try_parse_from(&args).unwrap().services(),
            Services {
                memory_pool: true,
                memory_pool_mode: Some(PoolMode::Compressed),
                ..
            }
        ));
        assert!(matches!(
            Args::try_parse_from(base).unwrap().services(),
            Services {
                memory_pool: false,
                memory_pool_mode: None,
                ..
            }
        ));
    }
}
