use anyhow::ensure;

pub(super) fn install(
    rt: &tokio::runtime::Runtime,
    on_signal: impl FnOnce(i32) + Send + 'static,
) -> anyhow::Result<()> {
    let _enter = rt.enter();
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    rt.spawn(async move {
        let sig = tokio::select! {
            _ = interrupt.recv() => libc::SIGINT,
            _ = terminate.recv() => libc::SIGTERM,
            _ = hangup.recv() => libc::SIGHUP,
        };
        on_signal(sig);
    });
    Ok(())
}

pub(super) fn unblock_owner_signals() -> anyhow::Result<()> {
    unsafe {
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaddset(&mut mask, sig);
        }
        ensure!(
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &mask, std::ptr::null_mut()) == 0,
            "unblock owner signals"
        );
    }
    Ok(())
}
