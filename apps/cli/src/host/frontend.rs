//! A terminal frontend starts exactly one Session owner over an inherited socketpair.
//! Running commands address that owner's recorded socket; stopped commands run here.
use super::{
    FINALIZATION_GRACE, GRACE, INTERNAL, INTERNAL_FD, SessionCommand, daemon,
    executable::{Executable, verified_executable},
    execute,
    process::TerminalOwner,
    protocol::{ContextData, OwnerEvent, OwnerInstruction, Request},
    signals,
};
use anyhow::{Context, ensure};
use pvisor::host_transport::{
    read_host_frame_sync as read_frame, write_host_frame_sync as write_frame,
};
use pvisor::session_service::ServiceContext;
use pvisor_core::host_protocol::{AGENTCTL_HOST_VERSION, AgentCtlTarget};
use std::{
    io::{IsTerminal, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream, process::CommandExt},
    },
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};

fn spawn_owner(
    channel: &UnixStream,
    executable: &Executable,
    stdin: Stdio,
) -> anyhow::Result<std::process::Child> {
    let raw = unsafe { libc::fcntl(channel.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
    ensure!(raw >= 0, "duplicate private owner channel");
    let inherited = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut command = Command::new(&executable.path);
    command
        .arg(INTERNAL)
        .env_clear()
        .stdin(stdin)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .process_group(0);
    unsafe {
        command.pre_exec(move || {
            let mut mask: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut mask);
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                libc::sigaddset(&mut mask, signal);
            }
            let error = libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut());
            if error != 0 {
                return Err(std::io::Error::from_raw_os_error(error));
            }
            if libc::dup2(raw, INTERNAL_FD) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop(inherited);
    Ok(child)
}

struct FrontOwner {
    child: Option<std::process::Child>,
    channel: UnixStream,
    _terminal: Option<TerminalOwner>,
}
impl FrontOwner {
    fn finish(&mut self) -> anyhow::Result<()> {
        if let Some(mut child) = self.child.take() {
            child.wait()?;
        }
        Ok(())
    }
}
impl Drop for FrontOwner {
    fn drop(&mut self) {
        let _ = self.channel.shutdown(std::net::Shutdown::Both);
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + GRACE * 2 + FINALIZATION_GRACE;
            while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

fn launch(
    signal: &AtomicI32,
    command: SessionCommand,
    target: Option<AgentCtlTarget>,
) -> anyhow::Result<i32> {
    // A noninteractive @host command needs neither a controlling terminal
    // nor its foreground group. Keep redirected files and pipelines intact.
    let detach_tty = matches!(&command, SessionCommand::Run(args) if args.noninteractive_host())
        && std::io::stdin().is_terminal();
    let interactive = !detach_tty && command.inherits_terminal_input()?;
    let executable = (|| -> anyhow::Result<_> {
        if interactive {
            TerminalOwner::check_interactive()?;
        }
        pvisor::startup_mark("cli.owner_image_begin");
        verified_executable()
    })()
    .map_err(|error| {
        anyhow::anyhow!(
            "{} preflight failed before owner startup; no new workload, container record or logs were created: {error:#}",
            command.operation()
        )
    })?;
    pvisor::startup_mark("cli.owner_image_ready");
    let (mut channel, owner_channel) = UnixStream::pair()?;
    pvisor::startup_mark("cli.owner_spawn_begin");
    let stdin = if detach_tty {
        Stdio::null()
    } else {
        Stdio::inherit()
    };
    let child = spawn_owner(&owner_channel, &executable, stdin)?;
    pvisor::startup_mark("cli.owner_spawn_returned");
    drop(owner_channel);
    let request_id = uuid::Uuid::new_v4().to_string();
    let request = Request {
        version: AGENTCTL_HOST_VERSION,
        request_id: request_id.clone(),
        target,
        command: ContextData {
            client_pid: std::process::id(),
            binary_digest: executable.digest,
            cwd: std::env::current_dir()?,
            environment: std::env::vars_os()
                .map(|(key, value)| (key.as_bytes().to_vec(), value.as_bytes().to_vec()))
                .collect(),
            command,
        },
    };
    let mut owned = FrontOwner {
        child: Some(child),
        channel: channel.try_clone()?,
        _terminal: None,
    };
    channel.set_write_timeout(Some(GRACE))?;
    write_frame(&mut channel, &request)?;
    pvisor::startup_mark("cli.owner_request_sent");
    let mut reader = channel.try_clone()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        loop {
            let event = read_frame::<OwnerEvent>(&mut reader);
            let last = event.is_err() || matches!(event, Ok(OwnerEvent::Complete { .. }));
            if tx.send(event).is_err() || last {
                break;
            }
        }
    });
    let mut cancelled = None;
    let (pool_tx, pool_rx) = std::sync::mpsc::sync_channel(1);
    let mut pool_pending = false;
    loop {
        let caught = signal.load(Ordering::SeqCst);
        if caught != 0 && cancelled.is_none() {
            cancelled = Some(caught);
            write_frame(&mut channel, &OwnerInstruction::Cancel { signal: caught })?;
        }
        if pool_pending {
            match pool_rx.try_recv() {
                Ok(result) => {
                    pool_pending = false;
                    write_frame(&mut channel, &OwnerInstruction::MemoryPool { result })?;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(error) => return Err(error).context("memory-pool resolver response lost"),
            }
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(OwnerEvent::Ready { pid })) => {
                ensure!(
                    owned
                        .child
                        .as_ref()
                        .is_some_and(|child| child.id() == pid as u32),
                    "owner readiness PID mismatch"
                );
                if interactive {
                    owned._terminal = TerminalOwner::give_to(pid)?;
                }
                if cancelled.is_none() {
                    write_frame(&mut channel, &OwnerInstruction::Admit)?;
                }
            }
            Ok(Ok(OwnerEvent::Cancelled { signal })) => {
                cancelled = Some(signal);
            }
            Ok(Ok(OwnerEvent::ResolveMemoryPool)) => {
                // The user-wide daemon is a frontend child, outside the owner's
                // request tree. Keep normal descendant cleanup fully enforced.
                ensure!(!pool_pending, "memory-pool resolution already pending");
                if cancelled.is_some() {
                    write_frame(
                        &mut channel,
                        &OwnerInstruction::MemoryPool {
                            result: Err(
                                "Session cancelled before memory-pool resolution".to_owned()
                            ),
                        },
                    )?;
                } else {
                    pool_pending = true;
                    let tx = pool_tx.clone();
                    // Keep the event loop responsive to cancellation while the
                    // daemon resolver serializes startup or waits for readiness.
                    std::thread::spawn(move || {
                        let result =
                            daemon::resolve_auto_pool().map_err(|error| format!("{error:#}"));
                        let _ = tx.send(result);
                    });
                }
            }
            Ok(Ok(OwnerEvent::Complete { response })) => {
                response.validate(&request_id)?;
                owned.finish()?;
                let result = match response.result {
                    Ok(result) => result,
                    Err(error) => {
                        if let Some(signal) = cancelled {
                            eprintln!(
                                "Session cancellation outcome uncertain; not retried: {error}"
                            );
                            return Ok(128 + signal);
                        }
                        return Err(error.into());
                    }
                };
                if result.cancelled {
                    eprintln!("request cancelled");
                }
                return Ok(result.exit_code);
            }
            Ok(Err(error)) => {
                if let Some(signal) = cancelled {
                    eprintln!(
                        "Session cancellation response lost; effects may be uncertain; not retried"
                    );
                    return Ok(128 + signal);
                }
                return Err(error)
                    .context("owner response lost; effects may be uncertain; not retried");
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(error) => {
                return Err(error)
                    .context("owner response lost; effects may be uncertain; not retried");
            }
        }
    }
}

/// One signal listener per invocation, including commands with multiple selectors.
pub(crate) struct Frontend {
    rt: tokio::runtime::Runtime,
    signal: Arc<AtomicI32>,
}

impl Frontend {
    pub(crate) fn new() -> anyhow::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let signal = Arc::new(AtomicI32::new(0));
        let caught = signal.clone();
        signals::install(&rt, move |sig| caught.store(sig, Ordering::SeqCst))?;
        Ok(Self { rt, signal })
    }

    pub(crate) fn interruption(&self) -> Option<i32> {
        let signal = self.signal.load(Ordering::SeqCst);
        (signal != 0).then_some(128 + signal)
    }

    fn check_cancelled(&self) -> anyhow::Result<()> {
        ensure!(
            self.interruption().is_none(),
            "Session operation cancelled; effects may be uncertain; not retried"
        );
        Ok(())
    }

    fn confirm_discard(&self, release: Option<&str>) -> anyhow::Result<bool> {
        if let Some(name) = release {
            print!("Discard ALL listed changes and release {name:?}? ");
        } else {
            print!("Discard ALL listed changes? ");
        }
        print!("Type y then Enter to confirm, or Enter to cancel. [y/N] ");
        std::io::stdout().flush()?;
        // The frontend handles SIGINT via Tokio. Don't wait for another line
        // after the terminal driver consumes Ctrl-C.
        let mut input = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        while self.interruption().is_none() {
            // SAFETY: input is one live pollfd for the duration of this call.
            let ready = unsafe { libc::poll(&mut input, 1, 100) };
            if ready < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            if ready > 0 {
                if input.revents != libc::POLLIN {
                    return Ok(false);
                }
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                return Ok(answer.ends_with('\n') && answer.trim().eq_ignore_ascii_case("y"));
            }
        }
        Ok(false)
    }

    /// Live controls never enter owner launch or Session locking.
    pub(crate) fn call_vm(
        &self,
        command: crate::session::live_vm::VmRequest,
    ) -> anyhow::Result<i32> {
        if let Some(code) = self.interruption() {
            return Ok(code);
        }
        command.validate_target(Some(&command.target()?))?;
        command.execute(&self.rt, &|| self.check_cancelled())
    }

    pub(crate) fn call(&self, mut command: SessionCommand) -> anyhow::Result<i32> {
        if let Some(code) = self.interruption() {
            return Ok(code);
        }
        if let SessionCommand::Run(args) = &command {
            args.check_result_file()?;
        }
        let target = command.pin_target()?;
        if let Some(code) = self.interruption() {
            return Ok(code);
        }
        let check = || self.check_cancelled();
        let context = ServiceContext {
            expected_target: target.as_ref(),
            check_cancelled: Some(&check),
            ..Default::default()
        };
        let record = command.selected_record(&std::env::current_dir()?)?;
        if let Some(record) = &record {
            context.check(record)?;
        }
        let live = record
            .as_ref()
            .and_then(|record| record.live_control.as_ref())
            .is_some_and(|endpoint| endpoint.is_available());
        if matches!(&command, SessionCommand::Resume(_)) && live {
            let record = record.as_ref().context("live Session record is missing")?;
            let SessionCommand::Resume(args) = command else {
                unreachable!();
            };
            if args.has_restore_options() {
                // Durable request replay must retain the runtime's option/Execution
                // fences, not be mistaken for an ordinary live-VM unpause.
                return self
                    .rt
                    .block_on(crate::session::checkpoint::resume(&context, args));
            }
            return crate::session::live_vm::resume_record(&self.rt, record, &check);
        }
        if let Some(record) = &record {
            command.preflight(record)?;
        }
        if matches!(
            &command,
            SessionCommand::Run(_) | SessionCommand::Fork(_) | SessionCommand::Resume(_)
        ) {
            return launch(&self.signal, command, target);
        }
        if live && matches!(&command, SessionCommand::Drop(_)) {
            anyhow::bail!("Session owner still holds stage; drop refused while it is running");
        }
        if let SessionCommand::Drop(args) = &mut command
            && args.reviewed.is_none()
            && !args.json
            && std::io::stdin().is_terminal()
        {
            args.interactive = true;
        }
        if let SessionCommand::Drop(args) = &mut command
            && args.interactive
        {
            ensure!(
                std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
                "interactive discard needs terminal input and output; scripts must review and use drop --reviewed ID"
            );
            TerminalOwner::check_interactive()?;
            let id = {
                let record = record.as_ref().context("missing discard target")?;
                if let Some((expected, name)) = &args.release {
                    ensure!(
                        record.run_id == *expected,
                        "container changed before review"
                    );
                    println!(
                        "Remove container {name:?} and release its name after discarding the changes below."
                    );
                }
                let _lock = pvisor::SessionDirectoryLock::acquire(record, "review")?;
                crate::session::review::discard_preview(&context, args)?
            };
            if !self.confirm_discard(args.release.as_ref().map(|(_, name)| name.as_str()))? {
                println!("Cancelled. Nothing discarded.");
                return Ok(130);
            }
            // Keep the pinned target and recheck this exact inventory under
            // the normal mutation locks. Never refresh a stale confirmation.
            args.reviewed = Some(id);
        }
        let _lock = if !live {
            record
                .as_ref()
                .map(|record| command.lock_source(record))
                .transpose()?
                .flatten()
        } else {
            None
        };

        execute(&self.rt, &context, command)
    }
}
