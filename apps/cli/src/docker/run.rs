use super::*;
use crate::host::{SessionCommand, frontend::Frontend};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

// An exact match can save a pull or owner launch. The locked reservation
// still decides admission, including concurrent requests and lookup errors.
fn check_name(name: Option<&str>) -> anyhow::Result<()> {
    let Some(name) = name else { return Ok(()) };
    if let Ok(Some(existing)) = Store::find_existing_container(name)
        && (existing.name() == name || existing.id() == name)
    {
        let (status, mounts) = match &existing {
            docker::Container::Image(i) => (i.state.as_str(), i.config.mounts.as_slice()),
            docker::Container::Staged(s) => {
                (s.observe().map(|s| s.state).unwrap_or("unknown"), &[][..])
            }
        };
        let staged =
            matches!(existing, docker::Container::Staged(_)) || mounts.iter().any(|m| m.staged);
        let review = if staged && status == "exited" {
            let selector =
                crate::session::stage_source::container_argument(existing.name(), existing.id());
            format!(
                "\nReview before cleanup:\n  {}",
                container::review_commands(selector, mounts)
            )
        } else {
            String::new()
        };
        bail!(
            "container name already in use: {name} ({status}). Choose a new --name or inspect the existing container:\n  pvisor ps -a --no-trunc --filter id={}{review}",
            existing.id()
        );
    }
    Ok(())
}

pub(super) fn start(args: ContainerArgs) -> anyhow::Result<i32> {
    ensure!(
        !args.versioned
            || !matches!(
                args.invocation.first().map(String::as_str),
                Some(HOST_PROCESS_SELECTOR | HOST_ROOT_SELECTOR)
            ),
        "--versioned requires an OCI image and one :stage bind"
    );
    if let Some(stage) = args.workspace_stage.as_ref() {
        args.validate_session_options()?;
        ensure!(
            !args.interactive
                && !args.tty
                && args.name.is_none()
                && args.cpus.is_none()
                && args.memory.is_none()
                && args.env.is_empty()
                && args.env_files.is_empty()
                && args.volumes.is_empty()
                && args.cwd.is_none()
                && matches!(args.network.as_deref(), None | Some("none")),
            "--workspace-stage requires a foreground, non-interactive image with no mounts, overrides or networking"
        );
        let mut invocation = args.invocation.into_iter();
        let image = invocation.next().context("missing workspace image")?;
        let command: Vec<_> = invocation.collect();
        ensure!(
            !stage.as_os_str().is_empty()
                && !image.is_empty()
                && !image.starts_with('@')
                && command.first().is_some_and(|cmd| !cmd.is_empty()),
            "use run --workspace-stage DIR IMAGE COMMAND [ARG...]"
        );
        let mut run =
            crate::session::args::TaskArgs::image_workspace(image, command, stage.clone());
        run.workspace_from = args.workspace_from;
        return Frontend::new()?.call(SessionCommand::Run(Box::new(args.foreground.apply(run))));
    }
    match args.invocation[0].as_str() {
        HOST_PROCESS_SELECTOR | HOST_ROOT_SELECTOR => {
            let container = crate::session::args::ContainerLaunch {
                name: args.name.clone(),
                logs: !args.interactive && !args.tty && args.invocation.len() > 1,
            };
            let mut run = if args.invocation[0] == HOST_PROCESS_SELECTOR {
                args.into_host_run()?
            } else {
                args.into_root_run()?
            };
            check_name(container.name.as_deref())?;
            run.container_launch = Some(container);
            Frontend::new()?.call(SessionCommand::Run(Box::new(run)))
        }
        _ => start_image(args),
    }
}

fn start_image(mut args: ContainerArgs) -> anyhow::Result<i32> {
    args.foreground.reject_for_image()?;
    if args.memory.as_deref() == Some("0") {
        args.memory = None;
    }
    let VmShape { cpus, memory_mib } = args.vm_resources()?;
    let labels = query::labels(&args.labels)?;
    let stop_signal = args
        .stop_signal
        .as_deref()
        .map(pvisor_init::api::GuestSignal::parse_signal)
        .transpose()?;
    ensure!(
        args.stop_timeout.is_none_or(|timeout| timeout <= 86_400),
        "stop timeout exceeds one day"
    );
    ensure!(
        args.restart == docker::RestartPolicy::No || !args.rm,
        "restart policies conflict with auto-removal"
    );
    ensure!(
        !(args.tty && args.interactive && !args.detach) || unsafe { libc::isatty(0) } == 1,
        "the input device is not a TTY; for piped input use -i instead of -it"
    );
    let network = args.network.as_deref().unwrap_or("bridge");
    ensure!(
        !network.starts_with("container:") && network != "host",
        "network mode is unsupported: {network}"
    );
    let ports = args
        .ports
        .iter()
        .map(|p| docker::parse_port_mapping(p))
        .collect::<anyhow::Result<_>>()?;
    check_name(args.name.as_deref())?;
    let store = Store::discover()?;
    let selected_network = store.inspect_network(network)?;
    ensure!(
        !selected_network.builtin || args.ip.is_none(),
        "--ip requires a user-defined network"
    );
    let (env, unset_env) = environment(&args.env, &args.env_files)?;
    let config = docker::Create {
        name: args.name,
        image: args.invocation[0].clone(),
        platform: args.platform,
        command: args.invocation[1..].to_vec(),
        entrypoint: args.entrypoint,
        env,
        unset_env,
        cwd: args.cwd,
        user: args.user,
        mounts: args
            .volumes
            .iter()
            .map(|v| store.resolve_mount(v))
            .collect::<anyhow::Result<_>>()?,
        ports,
        cpus,
        memory_mib,
        memory_pool: args
            .memory_pool
            .or_else(|| {
                args.file
                    .shared_memory_pool()
                    .then(|| PathBuf::from("auto"))
            })
            .map(crate::host::daemon::resolve_pool)
            .transpose()?,
        managed_memory: args.managed_memory,
        shared_kernel_base: args.shared_kernel_base,
        auto_remove: args.rm,
        interactive: args.interactive,
        tty: args.tty.then(terminal_size),
        network: selected_network.name != "none",
        linux: Default::default(),
        network_name: Some(selected_network.id),
        ipv4_address: args.ip,
        peers: None,
        labels,
        restart: args.restart,
        stop_signal,
        stop_timeout_ms: args.stop_timeout.unwrap_or(10) * 1000,
        healthcheck: None,
        no_healthcheck: args.no_healthcheck,
        branchable: args.branchable,
        versioned: args.versioned,
    };
    if config.versioned {
        ensure!(
            matches!(config.mounts.as_slice(), [m] if m.staged),
            "--versioned requires exactly one :stage bind"
        );
        pvisor::session_service::WorkspaceStorage::check_source(&config.mounts[0].source)
            .context("--versioned source check failed")?;
    }
    let instance = {
        let mut display = progress::PullDisplay::new(&config.image);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let create = Store::create_for_session;
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        let create = Store::create_with_progress;
        create(&store, config, &mut |event| display.update(event))?
    };
    launch(store, instance, args.detach, args.connection)
}

pub(super) fn launch(
    store: Store,
    instance: docker::Instance,
    detach: bool,
    connection: Connection,
) -> anyhow::Result<i32> {
    let output = store.output(&instance)?;
    let started = store.start(&instance.id)?;
    if detach {
        println!("{}", instance.id);
    } else {
        let input = instance
            .config
            .interactive
            .then_some(if instance.config.tty.is_some() {
                GuestRequest::AttachInput {}
            } else {
                GuestRequest::Input {}
            });
        let Some(code) = follow(store, &started, output, input, connection)? else {
            return Ok(0);
        };
        use std::io::IsTerminal;
        if io::stderr().is_terminal() && instance.config.mounts.iter().any(|m| m.staged) {
            let selector =
                crate::session::stage_source::container_argument(&instance.name, &instance.id);
            eprintln!(
                "Review staged changes:\n  {}",
                container::review_commands(selector, &started.config.mounts)
            );
            if started.config.mounts.len() == 1 {
                eprintln!(
                    "Check workspace versions before apply/drop:\n  pvisor history {selector}"
                );
            }
        }
        return Ok(code);
    }
    Ok(0)
}

pub(super) fn attach(args: Attach) -> anyhow::Result<i32> {
    let store = Store::discover()?;
    let instance = store.resolve(&args.container)?;
    ensure!(
        instance.state == "running",
        "cannot attach to a stopped container, start it first"
    );
    let output = store.output(&instance)?;
    follow(
        store,
        &instance,
        output,
        (!args.no_stdin && instance.config.interactive).then_some(GuestRequest::AttachInput {}),
        args.connection,
    )?
    .context("read escape sequence")
}

fn follow(
    store: Store,
    started: &docker::Instance,
    output: docker::Output,
    input: Option<GuestRequest>,
    connection: Connection,
) -> anyhow::Result<Option<i32>> {
    let _signals = connection
        .sig_proxy
        .then(|| Signals::forward(store.clone(), started.clone()))
        .transpose()?;
    let _terminal = Terminal::new(started.config.tty.is_some(), input.is_some())?;
    let detached = Arc::new(AtomicBool::new(false));
    if let Some(request) = input
        && started.state != "exited"
    {
        forward_guest_stdin(
            &store,
            started,
            request,
            connection.detach_keys.unwrap_or_default(),
            detached.clone(),
        )?;
    }
    output.follow_until(
        &started.generation,
        &mut io::stdout(),
        &mut io::stderr(),
        &|| detached.load(Ordering::Acquire),
    )
}
pub(super) struct Signals(libc::sigset_t);
impl Signals {
    pub(super) fn forward(store: Store, instance: docker::Instance) -> anyhow::Result<Self> {
        let mut signals: libc::sigset_t = unsafe { std::mem::zeroed() };
        let mut previous: libc::sigset_t = unsafe { std::mem::zeroed() };
        // SAFETY: sigemptyset initializes the set before adding valid signals.
        // Both masks are live, non-overlapping locals throughout pthread_sigmask.
        unsafe {
            libc::sigemptyset(&mut signals);
            for signal in [
                libc::SIGINT,
                libc::SIGTERM,
                libc::SIGHUP,
                libc::SIGQUIT,
                libc::SIGUSR1,
                libc::SIGUSR2,
            ] {
                libc::sigaddset(&mut signals, signal);
            }
            let error = libc::pthread_sigmask(libc::SIG_BLOCK, &signals, &mut previous);
            if error != 0 {
                return Err(io::Error::from_raw_os_error(error).into());
            }
        }
        std::thread::spawn(move || {
            loop {
                let mut signal = 0;
                if unsafe { libc::sigwait(&signals, &mut signal) } != 0 {
                    break;
                }
                let result = (|| -> anyhow::Result<()> {
                    let mut stream = store.connect(&instance)?;
                    // The guest uses Linux signal numbers even on macOS.
                    let signal = match signal {
                        libc::SIGUSR1 => 10,
                        libc::SIGUSR2 => 12,
                        other => other,
                    };
                    GuestFrameWrite::write_frame(
                        &mut stream,
                        &GuestRequest::SignalMain { signal },
                    )?;
                    ensure!(
                        matches!(
                            GuestFrameRead::read_frame::<GuestReply>(&mut stream)?,
                            GuestReply::Ready
                        ),
                        "guest rejected signal"
                    );
                    Ok(())
                })();
                if let Err(error) = result {
                    eprintln!("Could not forward signal to container: {error:#}");
                }
            }
        });
        Ok(Self(previous))
    }
}
impl Drop for Signals {
    fn drop(&mut self) {
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut());
        }
    }
}

fn forward_guest_stdin(
    store: &Store,
    started: &docker::Instance,
    request: GuestRequest,
    keys: detach::Keys,
    detached: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let attach = || -> anyhow::Result<_> {
        let mut input = store.connect(started)?;
        GuestFrameWrite::write_frame(&mut input, &request)?;
        match GuestFrameRead::read_frame::<GuestReply>(&mut input)? {
            GuestReply::Ready => {}
            GuestReply::Error { message } | GuestReply::Failure { message, .. } => {
                bail!("guest stdin unavailable: {message}");
            }
            _ => bail!("guest stdin unavailable"),
        }
        input.set_read_timeout(None)?;
        input.set_write_timeout(None)?;
        Ok(input)
    };
    let mut input = match attach() {
        Ok(attachment) => attachment,
        Err(error) => {
            let disconnected = error.downcast_ref::<io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::NotConnected
                        | io::ErrorKind::NotFound
                        | io::ErrorKind::UnexpectedEof
                )
            });
            let completed = if disconnected {
                store.wait_for_completion_after_disconnect(started)?
            } else {
                store.has_completed(started)?
            };
            if completed {
                return Ok(());
            }
            return Err(error);
        }
    };
    let tty = started.config.tty.map(|_| [0, 0]);
    std::thread::spawn(move || match send_stdin(&mut input, tty, keys) {
        Ok(true) => detached.store(true, Ordering::Release),
        Ok(false) => {
            let _ = GuestFrameRead::read_frame::<GuestReply>(&mut input);
        }
        Err(error) => eprintln!("container stdin: {error}"),
    });
    Ok(())
}

pub(super) fn send_stdin(
    stream: &mut std::os::unix::net::UnixStream,
    mut tty: Option<[u16; 2]>,
    keys: detach::Keys,
) -> anyhow::Result<bool> {
    let mut buffer = [0; 16384];
    let mut pending = Vec::new();
    loop {
        if let Some(previous) = &mut tty {
            // Keep resize and keystrokes ordered on the attachment's single writer.
            let mut stdin = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut stdin, 1, 50) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            if let Some([rows, columns]) = current_terminal_size()
                && [rows, columns] != *previous
            {
                GuestFrameWrite::write_frame(stream, &GuestStdin::Resize { rows, columns })?;
                *previous = [rows, columns];
            }
            if ready == 0 {
                continue;
            }
        }
        let size = io::stdin().read(&mut buffer)?;
        let (bytes, detached) = if tty.is_some() {
            pending.extend_from_slice(&buffer[..size]);
            keys.split(&mut pending, size == 0)
        } else {
            (buffer[..size].to_vec(), false)
        };
        if !bytes.is_empty() {
            GuestFrameWrite::write_frame(stream, &GuestStdin::Data { bytes })?;
        }
        if detached {
            return Ok(true);
        }
        if size == 0 {
            GuestFrameWrite::write_frame(stream, &GuestStdin::Eof {})?;
            return Ok(false);
        }
    }
}
