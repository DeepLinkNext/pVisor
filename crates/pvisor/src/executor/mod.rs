//! Executor contract, concrete backends, and their isolation helpers.

#[cfg(target_os = "linux")]
pub(crate) mod host_exec;
pub(crate) mod logs;
pub(crate) mod process;
pub use crate::execution_context::lifecycle::ExecutorOutput;
pub(crate) use crate::execution_context::lifecycle::{SessionEnd, exit_outcome};
pub mod sandbox;
pub(crate) mod vm;

use async_trait::async_trait;
use pvisor_core::{ExecutorPlan, ProcessOutput, StdioMode};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt};

#[derive(Clone, Default)]
pub(crate) struct ExecutionAttachments {
    pub workspace_overlay: Option<crate::GuestOverlay>,
    pub filesystem: Option<pvisor_core::FileAccessPolicy>,
    pub vm_network: Option<Arc<std::sync::Mutex<Option<crate::runtime::VmNetworkAttachment>>>>,
    pub workspace_base: Option<Arc<crate::runtime::owned_workspace::OwnedWorkspace>>,
}

pub(crate) use crate::execution_context::ExecutionContext;

/// The production execution boundary: consumes the resolved SessionSpec and controls.
/// Operation is an audit projection, not an arbitrary-expression dispatch API.
// async_trait adds #[must_use] to the already must-use boxed future.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait Executor: Send + Sync {
    fn descriptor(&self) -> ExecutorPlan;
    /// Plan controls this backend will install for the resolved request.
    /// The default uses the descriptor unchanged. Wrappers must delegate to retain
    /// request-dependent controls; isolation labels alone grant no capabilities.
    /// This is admission intent, not evidence of successful installation.
    fn capability_plan(
        &self,
        _spec: &pvisor_core::SessionSpec,
        _proxy_network_configured: bool,
    ) -> pvisor_core::CapabilityEnforcementPlan {
        self.descriptor().capability_plan
    }
    /// Capture this executor's actual VM settings for durable
    /// continuation. None means no native Session continuation contract. Managed VM
    /// startup rejects None before starting drivers; bare Execution startup remains
    /// available. Wrappers must delegate this method to preserve continuation.
    fn continuation_settings(&self) -> Option<crate::VmSettings> {
        None
    }
    /// Whether this executor consumes pVisor's VM network attachment.
    ///
    /// A virtual-machine descriptor alone is not sufficient to claim that the
    /// Execution network is non-bypassable: pluggable executors must explicitly
    /// opt into the transport handoff contract. On true, consume the owner through
    /// `ExecutionContext::take_vm_network`, install its transport as the guest's
    /// network path and retain it through guest teardown. Backend policy alone is
    /// not installation evidence; report actual controls in ExecutorOutput.
    fn supports_vm_network_attachment(&self) -> bool {
        false
    }
    /// Consumes the guest workspace overlay instead of a host-mounted merged view.
    /// Executor names and VM isolation alone do not imply this handoff contract.
    /// On true, use `ExecutionContext::workspace_overlay` to install the prepared
    /// layers, exclusions, preimage journal and file policy. None means no workspace
    /// was requested. Stop all adapter/guest writes before execute returns; pVisor
    /// retains stage ownership and performs sealing and review/apply lifecycle.
    fn supports_guest_workspace_overlay(&self) -> bool {
        false
    }
    /// Explicit opt-in to native CPU QoS installation and executor observations.
    fn supports_cpu_qos(&self) -> bool {
        false
    }
    /// Execute the admitted request and join/stop owned workload and adapter IO
    /// before returning. Do not allocate a Session identity or publish completion.
    /// Driver attachments do not add native checkpoint/live-control support to a
    /// custom backend. Return observed controls, errors and cleanup warnings;
    /// ExecutionContext retains terminal publication and driver teardown ownership.
    async fn execute(&self, session: &crate::ExecutionContext) -> ExecutorOutput;
}

#[derive(Debug)]
struct Captured {
    text: String,
    truncated: bool,
}

pub(crate) fn stdio(mode: StdioMode) -> Stdio {
    match mode {
        StdioMode::Inherit => Stdio::inherit(),
        StdioMode::Capture => Stdio::piped(),
        StdioMode::Null => Stdio::null(),
    }
}

type CaptureTask = tokio::task::JoinHandle<std::io::Result<Captured>>;

fn start_capture(
    child: &mut tokio::process::Child,
    limit: usize,
    stop: Option<tokio_util::sync::CancellationToken>,
    [out_log, err_log]: [Option<logs::Stream>; 2],
) -> [Option<CaptureTask>; 2] {
    let stdout = child
        .stdout
        .take()
        .map(|pipe| tokio::spawn(drain_output(pipe, limit, stop.clone(), out_log)));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| tokio::spawn(drain_output(pipe, limit, stop, err_log)));
    [stdout, stderr]
}

async fn drain_output<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
    stop: Option<tokio_util::sync::CancellationToken>,
    mut log: Option<logs::Stream>,
) -> std::io::Result<Captured> {
    let mut retained = Vec::with_capacity(limit.min(8192));
    let mut buffer = [0_u8; 8192];
    let mut truncated = false;
    loop {
        let read = if let Some(stop) = &stop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => {
                    truncated = true;
                    break;
                }
                read = reader.read(&mut buffer) => read?,
            }
        } else {
            reader.read(&mut buffer).await?
        };
        if read == 0 {
            break;
        }
        let keep = limit.saturating_sub(retained.len()).min(read);
        if let Some(log) = &mut log {
            log.forward(&buffer[..read], keep).await;
        }
        retained.extend_from_slice(&buffer[..keep]);
        truncated |= keep < read;
    }
    let mut text = String::from_utf8_lossy(&retained).into_owned();
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit));
        truncated = true;
    }
    Ok(Captured { text, truncated })
}

async fn join_capture([stdout, stderr]: [Option<CaptureTask>; 2]) -> ProcessOutput {
    async fn join(task: Option<CaptureTask>) -> Option<Captured> {
        task?.await.ok()?.ok()
    }
    captured_output(join(stdout).await, join(stderr).await)
}

fn captured_output(stdout: Option<Captured>, stderr: Option<Captured>) -> ProcessOutput {
    ProcessOutput {
        stdout_truncated: stdout.as_ref().is_some_and(|c| c.truncated),
        stderr_truncated: stderr.as_ref().is_some_and(|c| c.truncated),
        stdout: stdout.map(|c| c.text),
        stderr: stderr.map(|c| c.text),
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[cfg(unix)]
    #[rstest::rstest]
    #[case::both(StdioMode::Capture, StdioMode::Capture, Some("out"), Some("err"))]
    #[case::stdout_only(StdioMode::Capture, StdioMode::Null, Some("out"), None)]
    #[case::stderr_only(StdioMode::Null, StdioMode::Capture, None, Some("err"))]
    #[case::neither(StdioMode::Null, StdioMode::Null, None, None)]
    #[tokio::test]
    async fn child_pipes_have_independent_capture_limits(
        #[case] stdout: StdioMode,
        #[case] stderr: StdioMode,
        #[case] expected_out: Option<&str>,
        #[case] expected_err: Option<&str>,
    ) {
        let mut child = tokio::process::Command::new("/bin/sh")
            .args(["-c", "printf out; printf error >&2"])
            .stdout(stdio(stdout))
            .stderr(stdio(stderr))
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let tasks = start_capture(&mut child, 3, None, [None, None]);
        let output = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            assert!(child.wait().await.unwrap().success());
            join_capture(tasks).await
        })
        .await
        .unwrap();
        assert_eq!(output.stdout.as_deref(), expected_out);
        assert_eq!(output.stderr.as_deref(), expected_err);
        assert!(!output.stdout_truncated);
        assert_eq!(output.stderr_truncated, expected_err.is_some());
    }

    #[tokio::test]
    async fn bounded_capture_drains_output_after_the_limit() {
        let (reader, mut writer) = tokio::io::duplex(16);
        let writer = tokio::spawn(async move { writer.write_all(&[b'x'; 32768]).await.unwrap() });
        let captured = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            drain_output(reader, 8, None, None),
        )
        .await
        .unwrap()
        .unwrap();
        writer.await.unwrap();
        assert_eq!(captured.text, "xxxxxxxx");
        assert!(captured.truncated);
        let captured = drain_output(&b"ok"[..], 8, None, None).await.unwrap();
        assert_eq!(captured.text, "ok");
        assert!(!captured.truncated);
    }
}
