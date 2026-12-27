//! Unix test-only process boundary for durable state transitions.
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

thread_local! {
    static STEP: std::cell::OnceCell<String> = const { std::cell::OnceCell::new() };
}

pub fn interrupt(step: &str) {
    if STEP.with(|s| s.get().is_some_and(|value| value == step)) {
        // SAFETY: signal only this test child. No unwinding or cleanup may run.
        unsafe { libc::raise(libc::SIGKILL) };
        unreachable!("SIGKILL returned");
    }
}

/// Re-enter the same test in a fresh process with only the fixture on disk.
pub fn child() -> Option<String> {
    let step = std::env::var("PVISOR_TEST_CRASH_STEP").ok()?;
    STEP.with(|s| s.set(step.clone()).unwrap());
    Some(step)
}

pub fn run(root: &Path, step: &str, expect_kill: bool) {
    use std::os::unix::process::ExitStatusExt;
    let current = std::thread::current();
    let test = current.name().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .current_dir(root)
        .env("PVISOR_TEST_CRASH_STEP", step)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("{test} timed out at {step}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if expect_kill {
        assert_eq!(
            status.signal(),
            Some(libc::SIGKILL),
            "{test}: {step}: {status}"
        );
    } else {
        assert!(status.success(), "{test}: {step}: {status}");
    }
}
