use super::{
    FINALIZATION_GRACE, GRACE, INTERNAL, INTERNAL_FD,
    executable::running_digest,
    execute,
    protocol::{Completion, OwnerEvent, OwnerInstruction, PoolReply, Request},
    signals::{install, unblock_owner_signals},
};
use anyhow::{Context, ensure};
use pvisor::host_transport::{
    read_host_frame_sync as read_frame, write_host_frame_sync as write_frame,
};
use pvisor_core::host_protocol::{
    SESSION_CONTROL_VERSION, SessionControlError, SessionControlErrorCode, SessionControlResponse,
};
use std::{
    os::{
        fd::FromRawFd,
        unix::{ffi::OsStringExt, net::UnixStream},
    },
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

// Only the self-executed owner installs this state. Its executor callbacks,
// control reader and watchdog all belong to the same execution.
static OWNER: OnceLock<Owner> = OnceLock::new();

pub(crate) struct Owner {
    events: Mutex<UnixStream>,
    ready: AtomicBool,
    signal: AtomicI32,
    cancellation: CancellationToken,
    pool_reply: Mutex<Option<std::sync::mpsc::SyncSender<PoolReply>>>,
    source_lock: Mutex<Option<pvisor::SessionDirectoryLock>>,
    run: OnceLock<pvisor::Execution>,
    finalizing: AtomicBool,
    executor_finished: AtomicBool,
}

pub(crate) fn current() -> Option<&'static Owner> {
    OWNER.get()
}

impl Owner {
    fn new(channel: UnixStream) -> Self {
        Self {
            events: Mutex::new(channel),
            ready: AtomicBool::new(false),
            signal: AtomicI32::new(0),
            cancellation: CancellationToken::new(),
            pool_reply: Mutex::new(None),
            source_lock: Mutex::new(None),
            run: OnceLock::new(),
            finalizing: AtomicBool::new(false),
            executor_finished: AtomicBool::new(false),
        }
    }

    fn install(channel: UnixStream) -> anyhow::Result<&'static Self> {
        OWNER
            .set(Self::new(channel))
            .map_err(|_| anyhow::anyhow!("duplicate Session owner"))?;
        OWNER.get().context("missing Session owner")
    }

    fn send(&self, event: &OwnerEvent) -> anyhow::Result<()> {
        write_frame(
            &mut self.events.lock().unwrap_or_else(|e| e.into_inner()),
            event,
        )
    }

    pub(crate) fn cancel(&self, signal: i32) {
        if self
            .signal
            .compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        self.cancellation.cancel();
        if self.ready.load(Ordering::SeqCst) {
            let _ = self.send(&OwnerEvent::Cancelled { signal });
        }
    }

    pub(crate) async fn cancelled(&self) {
        self.cancellation.cancelled().await;
    }

    fn check_cancelled(&self) -> anyhow::Result<()> {
        ensure!(
            !self.cancellation.is_cancelled(),
            "Session operation cancelled; effects may be uncertain; not retried"
        );
        Ok(())
    }

    fn release_source_lock(&self) {
        self.source_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    pub(crate) fn observe_execution(&self, handle: &pvisor::ExecutionHandle) {
        let _ = self.run.set(handle.execution().clone());
        self.release_source_lock();
    }

    // Executor completion precedes filesystem capture and the durable receipt.
    pub(crate) fn executor_finished(&self) {
        self.executor_finished.store(true, Ordering::SeqCst);
    }

    pub(crate) fn begin_cleanup(&self) {
        self.finalizing.store(true, Ordering::SeqCst);
    }

    pub(super) fn resolve_memory_pool(&self) -> anyhow::Result<PathBuf> {
        self.check_cancelled()?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        {
            let mut reply = self.pool_reply.lock().unwrap_or_else(|e| e.into_inner());
            ensure!(reply.is_none(), "memory-pool resolution already pending");
            *reply = Some(tx);
        }
        let result = (|| {
            self.send(&OwnerEvent::ResolveMemoryPool)?;
            loop {
                self.check_cancelled()?;
                match rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(result) => return result.map_err(anyhow::Error::msg),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(error) => return Err(error).context("frontend memory-pool response lost"),
                }
            }
        })();
        self.pool_reply
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        result
    }
}

pub(crate) fn internal_if_requested(args: &[std::ffi::OsString]) -> anyhow::Result<bool> {
    if !args.get(1).is_some_and(|arg| arg == INTERNAL) {
        return Ok(false);
    }
    ensure!(
        args.len() == 2 && unsafe { libc::fcntl(INTERNAL_FD, libc::F_GETFD) } >= 0,
        "internal owner mode requires a private inherited socketpair"
    );
    let mut channel = unsafe { UnixStream::from_raw_fd(INTERNAL_FD) };
    pvisor::host_transport::authorize_host_peer_sync(&channel)?;
    channel.set_read_timeout(Some(Duration::from_secs(10)))?;
    channel.set_write_timeout(Some(GRACE))?;
    let request: Request = read_frame(&mut channel)?;
    request.validate()?;
    ensure!(
        running_digest()? == request.command.binary_digest,
        "executed owner differs from its launching frontend"
    );
    ensure!(
        unsafe { libc::fcntl(INTERNAL_FD, libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
        "close bootstrap on exec"
    );
    run_owner(channel, request)?;
    Ok(true)
}

fn run_owner(mut channel: UnixStream, request: Request) -> anyhow::Result<()> {
    crate::host::process::become_subreaper()?;
    let context = request.command;
    std::env::set_current_dir(&context.cwd)?;
    for (key, value) in context.environment {
        unsafe {
            std::env::set_var(
                std::ffi::OsString::from_vec(key),
                std::ffi::OsString::from_vec(value),
            );
        }
    }
    pvisor::diagnostics::init_inherited();
    crate::options::init_output();
    // Do this after self-exec and before Tokio shares the descriptor table.
    // It is optional: a low RLIMIT_NOFILE must not prevent ordinary host Sessions.
    let _ = pvisor::VmExecutor::prepare_process();
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let thread_gate = gate.clone();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .on_thread_start(move || {
            let (lock, wake) = &*thread_gate;
            let mut ready = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*ready {
                ready = wake.wait(ready).unwrap_or_else(|e| e.into_inner());
            }
            if let Err(error) = unblock_owner_signals() {
                eprintln!("cannot unblock owner runtime signals: {error:#}");
                std::process::exit(1);
            }
        })
        .build()?;
    struct Release(Arc<(Mutex<bool>, std::sync::Condvar)>);
    impl Drop for Release {
        fn drop(&mut self) {
            let (lock, wake) = &*self.0;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            wake.notify_all();
        }
    }
    let release = Release(gate);
    let owner = Owner::install(channel.try_clone()?)?;
    install(&rt, move |signal| owner.cancel(signal))?;
    unblock_owner_signals()?;
    drop(release);
    owner.send(&OwnerEvent::Ready {
        pid: std::process::id() as i32,
    })?;
    owner.ready.store(true, Ordering::SeqCst);
    let instruction: OwnerInstruction = read_frame(&mut channel)?;
    if let OwnerInstruction::Cancel { signal } = instruction {
        owner.cancel(signal);
    }
    channel.set_read_timeout(None)?;
    let mut controls = channel.try_clone()?;
    std::thread::spawn(move || {
        loop {
            match read_frame::<OwnerInstruction>(&mut controls) {
                Ok(OwnerInstruction::Cancel { signal })
                    if [libc::SIGINT, libc::SIGTERM, libc::SIGHUP].contains(&signal) =>
                {
                    owner.cancel(signal)
                }
                Ok(OwnerInstruction::MemoryPool { result }) => {
                    let reply = owner
                        .pool_reply
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    } else {
                        owner.cancel(libc::SIGTERM);
                        break;
                    }
                }
                _ => {
                    owner.cancel(libc::SIGTERM);
                    break;
                }
            }
        }
    });
    let finished = Arc::new(AtomicBool::new(false));
    let done = finished.clone();
    let parent = context.client_pid as i32;
    let watchdog = std::thread::spawn(move || watch_owner(owner, parent, done));

    let result = (|| {
        owner.check_cancelled()?;
        if let Some(record) = context.command.validate_target(request.target.as_ref())? {
            context.command.preflight(&record)?;
            *owner
                .source_lock
                .lock()
                .unwrap_or_else(|error| error.into_inner()) =
                context.command.lock_source(&record)?;
        }
        if std::env::var("PVISOR_STARTUP_TIMING").as_deref() == Ok("1") {
            pvisor::diagnostics::diagnostic(format_args!(
                "pvisor-owner-request level=info version={} request_id={} frontend_pid={} owner_pid={}",
                SESSION_CONTROL_VERSION,
                serde_json::to_string(&request.request_id)?,
                context.client_pid,
                std::process::id()
            ));
        }
        let service = pvisor::session_service::ServiceContext {
            expected_target: request.target.as_ref(),
            check_cancelled: Some(&|| owner.check_cancelled()),
            ..Default::default()
        };
        execute(&rt, &service, context.command)
    })();
    owner.release_source_lock();
    finished.store(true, Ordering::SeqCst);
    let cleanup = watchdog
        .join()
        .map_err(|_| anyhow::anyhow!("owner cleanup panicked"))?;
    let result = result.and_then(|code| cleanup.map(|()| code));
    let signal = owner.signal.load(Ordering::SeqCst);
    let response = SessionControlResponse {
        version: SESSION_CONTROL_VERSION,
        request_id: request.request_id,
        result: result
            .map(|exit_code| Completion {
                exit_code: if signal != 0 { 128 + signal } else { exit_code },
                cancelled: signal != 0,
            })
            .map_err(|error| {
                SessionControlError::new(SessionControlErrorCode::Internal, format!("{error:#}"))
            }),
    };
    owner.send(&OwnerEvent::Complete { response })
}

fn watch_owner(owner: &Owner, parent: i32, finished: Arc<AtomicBool>) -> anyhow::Result<()> {
    let mut tree = crate::host::process::OwnedTree::owner(parent)?;
    let mut deadline = None;
    let mut finalization = false;
    loop {
        // Linux subreaper adoption preserves live orphans until cleanup discovers them.
        // macOS needs to record descendants before they can be reparented.
        #[cfg(target_os = "macos")]
        tree.refresh()?;
        if finished.load(Ordering::SeqCst) {
            return tree.cleanup(false);
        }
        if deadline.is_none()
            && (owner.signal.load(Ordering::SeqCst) != 0 || owner.finalizing.load(Ordering::SeqCst))
        {
            deadline = Some(Instant::now() + GRACE);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            if !finalization
                && (owner.executor_finished.load(Ordering::SeqCst)
                    || owner
                        .run
                        .get()
                        .is_some_and(|run| run.status().state.is_terminal()))
            {
                finalization = true;
                deadline = Some(Instant::now() + FINALIZATION_GRACE);
                continue;
            }
            tree.cleanup(false)?;
            let signal = owner.signal.load(Ordering::SeqCst);
            std::process::exit(128 + if signal == 0 { libc::SIGTERM } else { signal });
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pvisor_core::host_protocol::SESSION_CONTROL_MAX_FRAME_BYTES;
    use pvisor_core::host_protocol::SessionControlRequest;
    use std::{io::Read, os::unix::process::CommandExt, process::Command};

    #[test]
    fn cancellation_releases_pending_pool_request_and_reports_only_the_first_signal() {
        let (events, mut frontend) = UnixStream::pair().unwrap();
        frontend.set_read_timeout(Some(GRACE)).unwrap();
        let owner = Owner::new(events);
        owner.ready.store(true, Ordering::SeqCst);
        let (done, result) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| done.send(owner.resolve_memory_pool()).unwrap());
            let request = read_frame::<OwnerEvent>(&mut frontend);
            owner.cancel(libc::SIGINT);
            owner.cancel(libc::SIGTERM);
            let response = result.recv_timeout(GRACE);
            if response.is_err() {
                owner.pool_reply.lock().unwrap().take();
            }
            assert!(matches!(request.unwrap(), OwnerEvent::ResolveMemoryPool));
            assert!(
                response
                    .unwrap()
                    .unwrap_err()
                    .to_string()
                    .contains("cancelled")
            );
        });
        assert!(owner.pool_reply.lock().unwrap().is_none());
        assert!(matches!(
            read_frame::<OwnerEvent>(&mut frontend).unwrap(),
            OwnerEvent::Cancelled {
                signal: libc::SIGINT
            }
        ));
        drop(owner);
        assert_eq!(frontend.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn terminal_run_finishes_resource_cleanup_before_owner_escalates() {
        const NAME: &str = "terminal_run_finishes_resource_cleanup_before_owner_escalates";
        if std::env::var("PVISOR_OWNER_CLEANUP_TEST").as_deref() != Ok(NAME) {
            let module = module_path!().split_once("::").unwrap().1;
            assert!(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", &format!("{module}::{NAME}"), "--test-threads=1"])
                    .env("PVISOR_OWNER_CLEANUP_TEST", NAME)
                    .process_group(0)
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        use pvisor::Executor;
        struct SlowRelease;
        impl Drop for SlowRelease {
            fn drop(&mut self) {
                std::thread::sleep(GRACE * 2);
            }
        }
        #[async_trait::async_trait]
        impl Executor for SlowRelease {
            fn descriptor(&self) -> pvisor_core::ExecutorPlan {
                pvisor::ProcessExecutor::default().descriptor()
            }
            async fn execute(&self, session: &pvisor::ExecutionContext) -> pvisor::ExecutorOutput {
                pvisor::ProcessExecutor::default().execute(session).await
            }
        }
        crate::host::process::become_subreaper().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let visor = pvisor::PVisor::builder()
                .instance_control(false)
                .executor(Arc::new(SlowRelease))
                .build();
            let mut spec = pvisor_core::SessionSpec::process("slow-release", "sh", "/bin/sh");
            let pvisor_core::Invocation::Process(process) = &mut spec.invocation;
            process.args = vec!["-c".into(), "exit 0".into()];
            let managed = pvisor::session_service::SessionService::start_managed(
                &visor,
                spec,
                pvisor::SessionConfig::default(),
            )
            .await
            .unwrap();
            let (events, _receiver) = UnixStream::pair().unwrap();
            let owner = Owner::install(events).unwrap();
            owner.observe_execution(managed.handle());
            drop(visor);
            owner.signal.store(libc::SIGTERM, Ordering::SeqCst);
            let finished = Arc::new(AtomicBool::new(false));
            let done = finished.clone();
            let parent = unsafe { libc::getppid() };
            let watcher = std::thread::spawn(move || watch_owner(owner, parent, done));
            managed.cancel();
            managed.wait().await.unwrap();
            finished.store(true, Ordering::SeqCst);
            watcher.join().unwrap().unwrap();
        });
    }

    #[test]
    fn executor_finished_gets_receipt_grace_but_running_cancel_still_escalates() {
        const NAME: &str =
            "executor_finished_gets_receipt_grace_but_running_cancel_still_escalates";
        let mode = std::env::var("PVISOR_OWNER_RECEIPT_TEST").ok();
        if mode.is_none() {
            let module = module_path!().split_once("::").unwrap().1;
            for (mode, expected) in [("finished", 0), ("running", 128 + libc::SIGTERM)] {
                let status = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", &format!("{module}::{NAME}"), "--test-threads=1"])
                    .env("PVISOR_OWNER_RECEIPT_TEST", mode)
                    .process_group(0)
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(expected), "{mode}");
            }
            return;
        }
        crate::host::process::become_subreaper().unwrap();
        // No public terminal Run exists yet: persistence has not completed.
        let (events, _receiver) = UnixStream::pair().unwrap();
        let owner = Owner::install(events).unwrap();
        assert!(owner.run.get().is_none());
        owner.signal.store(libc::SIGTERM, Ordering::SeqCst);
        owner.begin_cleanup();
        if mode.as_deref() == Some("finished") {
            owner.executor_finished();
        }
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let parent = unsafe { libc::getppid() };
        let watcher = std::thread::spawn(move || watch_owner(owner, parent, done));
        std::thread::sleep(GRACE * 2);
        finished.store(true, Ordering::SeqCst);
        watcher.join().unwrap().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_signal_is_reported_before_hung_finalization() {
        const NAME: &str = "terminal_signal_is_reported_before_hung_finalization";
        if std::env::var("PVISOR_TERMINAL_HOOK_TEST").as_deref() != Ok(NAME) {
            let module = module_path!().split_once("::").unwrap().1;
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &format!("{module}::{NAME}"), "--test-threads=1"])
                .env("PVISOR_TERMINAL_HOOK_TEST", NAME)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let (events, mut receiver) = UnixStream::pair().unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let owner = Owner::install(events).unwrap();
        owner.ready.store(true, Ordering::SeqCst);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
            let blocked = release.clone();
            let runtime = pvisor::PVisor::builder()
                .on_executor_output(move |output| {
                    crate::session::execution::notify_executor_output(output);
                    // Keep the runtime's timer driver available while the hook is blocked.
                    tokio::task::block_in_place(|| {
                        let (lock, ready) = &*blocked;
                        let (_guard, timeout) = ready
                            .wait_timeout_while(
                                lock.lock().unwrap(),
                                Duration::from_secs(3),
                                |done| !*done,
                            )
                            .unwrap();
                        assert!(!timeout.timed_out(), "finalization hook was not released");
                    });
                })
                .build();
            let mut spec = pvisor_core::SessionSpec::process("terminal-hook", "sh", "/bin/sh");
            let pvisor_core::Invocation::Process(process) = &mut spec.invocation;
            process.args = vec!["-c".into(), "kill -INT $$".into()];
            let handle = runtime.start_session(spec).await.unwrap();
            assert!(matches!(
                read_frame::<OwnerEvent>(&mut receiver).unwrap(),
                OwnerEvent::Cancelled {
                    signal: libc::SIGINT
                }
            ));
            let mut completion = std::pin::pin!(handle.wait());
            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut completion)
                    .await
                    .is_err(),
                "test finalization must remain blocked after the signal event"
            );
            *release.0.lock().unwrap() = true;
            release.1.notify_all();
            tokio::time::timeout(Duration::from_secs(3), completion)
                .await
                .expect("finalization did not resume")
                .unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ordinary_exit_codes_do_not_arm_signal_cancellation() {
        const NAME: &str = "ordinary_exit_codes_do_not_arm_signal_cancellation";
        if std::env::var("PVISOR_TERMINAL_HOOK_TEST").as_deref() != Ok(NAME) {
            let module = module_path!().split_once("::").unwrap().1;
            assert!(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", &format!("{module}::{NAME}"), "--test-threads=1"])
                    .env("PVISOR_TERMINAL_HOOK_TEST", NAME)
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        let (events, mut receiver) = UnixStream::pair().unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let owner = Owner::install(events).unwrap();
        let cancellation = &owner.cancellation;
        owner.ready.store(true, Ordering::SeqCst);
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            for code in [129, 130, 143] {
                let runtime = pvisor::PVisor::builder()
                    .on_executor_output(crate::session::execution::notify_executor_output)
                    .build();
                let mut spec = pvisor_core::SessionSpec::process(format!("exit-{code}"), "sh", "/bin/sh");
                let pvisor_core::Invocation::Process(process) = &mut spec.invocation;
                process.args = vec!["-c".into(), format!("exit {code}")];
                let result = runtime.start_session(spec).await.unwrap().wait().await.unwrap();
                assert_eq!(result.exit_code, Some(code));
                assert_eq!(result.executor_observations.termination_signal, None);
                assert!(!cancellation.is_cancelled());
                let mut byte = [0];
                let error = receiver.read(&mut byte).unwrap_err();
                assert!(matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), "unexpected owner event after exit {code}");
            }
            for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
                owner.signal.store(0, Ordering::SeqCst);
                let runtime = pvisor::PVisor::builder()
                    .on_executor_output(crate::session::execution::notify_executor_output)
                    .build();
                let mut spec = pvisor_core::SessionSpec::process(format!("signal-{signal}"), "sh", "/bin/sh");
                let pvisor_core::Invocation::Process(process) = &mut spec.invocation;
                process.args = vec!["-c".into(), format!("kill -{signal} $$")];
                let result = runtime.start_session(spec).await.unwrap().wait().await.unwrap();
                assert_eq!(result.executor_observations.termination_signal, Some(signal));
                assert!(matches!(read_frame::<OwnerEvent>(&mut receiver).unwrap(), OwnerEvent::Cancelled { signal: actual } if actual == signal));
                assert!(cancellation.is_cancelled());
            }
        });
    }

    #[test]
    fn core_identity_boundaries_and_correlation() {
        let mut request = SessionControlRequest {
            version: SESSION_CONTROL_VERSION,
            request_id: "x".repeat(256),
            target: None,
            command: (),
        };
        request.validate().unwrap();
        request.request_id.push('x');
        assert!(request.validate().is_err());
        request.request_id = "bad\nidentity".into();
        assert!(request.validate().is_err());
        let response: SessionControlResponse<()> = SessionControlResponse {
            version: SESSION_CONTROL_VERSION,
            request_id: "x".repeat(256),
            result: Err(SessionControlError::new(
                SessionControlErrorCode::Conflict,
                "stale",
            )),
        };
        response.validate(&"x".repeat(256)).unwrap();
    }
    #[test]
    fn bounded_frames_and_private_paths() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        write_frame(&mut a, &42).unwrap();
        assert_eq!(read_frame::<u32>(&mut b).unwrap(), 42);
        assert!(write_frame(&mut a, &"x".repeat(SESSION_CONTROL_MAX_FRAME_BYTES)).is_err());
    }
}
