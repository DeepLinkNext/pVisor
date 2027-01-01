//! Foreground live-VM controls, independent of durable Session lifecycle requests.
use anyhow::Context;
use clap::Args;
use pvisor::host_transport::{InstanceCommand, LiveControlRecord};
use pvisor_core::host_protocol::{
    HostVmCommand, SESSION_CONTROL_VERSION, SessionControlRequest, SessionTarget,
};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Args)]
#[command(next_help_heading = "Live VM")]
pub(crate) struct VmOptions {
    /// Host-only live VM endpoint (requires explicit task and execution IDs).
    #[arg(long, hide = true, requires_all = ["vm_session_id", "vm_execution_id"], conflicts_with = "output_dir")]
    pub vm_socket: Option<PathBuf>,
    /// Explicit task ID served by the live VM endpoint.
    #[arg(long, hide = true, requires = "vm_socket")]
    pub vm_session_id: Option<String>,
    /// Explicit Execution identity for the debug socket override.
    #[arg(long, hide = true, requires = "vm_socket")]
    pub vm_execution_id: Option<String>,
}

#[derive(Debug, Default, Args)]
#[command(next_help_heading = "Live VM")]
pub(crate) struct SuspendVmOptions {
    #[command(flatten)]
    pub identity: VmOptions,
    /// Pause vCPUs without offloading RAM or creating a checkpoint.
    #[arg(long, conflicts_with = "vm_offload")]
    pub vm_pause: bool,
    /// Pause the VM and offload RAM without creating a durable checkpoint.
    #[arg(long)]
    pub vm_offload: bool,
    /// Write offloaded RAM to this host file (requires --vm-offload).
    #[arg(long, requires = "vm_offload")]
    pub vm_ram_file: Option<PathBuf>,
}

#[derive(Debug, Default, Args)]
#[command(next_help_heading = "Live VM")]
pub(crate) struct ResumeVmOptions {
    #[command(flatten)]
    pub identity: VmOptions,
    /// Reload offloaded RAM or unpause the same live VM without restoring a checkpoint.
    #[arg(long)]
    pub vm_load: bool,
}

#[derive(Debug)]
enum Endpoint {
    Recorded(LiveControlRecord),
    Debug(PathBuf),
}

/// Not a bootstrap DTO: live controls never launch or restore a Session owner.
#[derive(Debug)]
pub(crate) struct VmRequest {
    endpoint: Endpoint,
    target: SessionTarget,
    pub(crate) command: HostVmCommand,
}

impl VmRequest {
    pub(crate) fn target(&self) -> anyhow::Result<SessionTarget> {
        self.target.validate()?;
        Ok(self.target.clone())
    }

    pub(crate) fn validate_target(&self, target: Option<&SessionTarget>) -> anyhow::Result<()> {
        pvisor::host_transport::validate_host_target(
            target,
            &self.target.session_id,
            self.target
                .execution_id
                .as_deref()
                .context("VM target has no Execution")?,
        )?;
        Ok(())
    }

    pub(crate) fn execute(
        &self,
        rt: &tokio::runtime::Runtime,
        check_cancelled: &(dyn Fn() -> anyhow::Result<()> + Send + Sync),
    ) -> anyhow::Result<i32> {
        check_cancelled()?;
        match &self.endpoint {
            Endpoint::Recorded(endpoint) => print_result(
                &endpoint.exchange_checked(
                    &self.target.session_id,
                    self.target
                        .execution_id
                        .as_deref()
                        .context("VM target has no Execution")?,
                    match &self.command {
                        HostVmCommand::Status {} => InstanceCommand::Status {},
                        HostVmCommand::Pause {} => InstanceCommand::Pause {},
                        HostVmCommand::Resume {} => InstanceCommand::Resume {},
                        HostVmCommand::Offload { file } => {
                            InstanceCommand::Offload { file: file.clone() }
                        }
                    },
                    Some(check_cancelled),
                )?,
            ),
            Endpoint::Debug(socket) => {
                let response = rt.block_on(pvisor::host_vm_exchange(
                    socket,
                    &SessionControlRequest {
                        version: SESSION_CONTROL_VERSION,
                        request_id: uuid::Uuid::new_v4().to_string(),
                        target: Some(self.target.clone()),
                        command: self.command.clone(),
                    },
                ))?;
                print_result(&response.result?)
            }
        }
    }
}

fn print_result(result: &impl serde::Serialize) -> anyhow::Result<i32> {
    println!("{}", serde_json::to_string(result)?);
    Ok(0)
}

pub(crate) fn resume_record(
    rt: &tokio::runtime::Runtime,
    record: &pvisor::ExecutionRecord,
    check_cancelled: &(dyn Fn() -> anyhow::Result<()> + Send + Sync),
) -> anyhow::Result<i32> {
    request_for_record(HostVmCommand::Resume {}, record)?.execute(rt, check_cancelled)
}

impl VmOptions {
    fn request(
        &self,
        command: HostVmCommand,
        selector: Option<&Path>,
    ) -> anyhow::Result<Option<VmRequest>> {
        let Some(socket) = &self.vm_socket else {
            return Ok(None);
        };
        let session_id = self
            .vm_session_id
            .as_ref()
            .context("--vm-session-id is required")?;
        let execution_id = self
            .vm_execution_id
            .as_ref()
            .context("--vm-execution-id is required")?;
        anyhow::ensure!(
            selector.is_none_or(|selector| selector == Path::new(session_id)),
            "live VM command selector must match the explicit --vm-session-id"
        );
        anyhow::ensure!(
            !session_id.trim().is_empty() && !execution_id.trim().is_empty(),
            "VM identities must not be empty"
        );
        Ok(Some(VmRequest {
            endpoint: Endpoint::Debug(socket.clone()),
            target: SessionTarget {
                session_id: session_id.clone(),
                execution_id: Some(execution_id.clone()),
                generation: None,
            },
            command,
        }))
    }
}

fn recorded_vm(
    command: HostVmCommand,
    selector: &Path,
    storage: &Path,
) -> anyhow::Result<Option<VmRequest>> {
    let record = super::checkpoint::resolve_source(selector, storage)?;
    request_for_record(command, &record).map(Some)
}

fn request_for_record(
    command: HostVmCommand,
    record: &pvisor::ExecutionRecord,
) -> anyhow::Result<VmRequest> {
    let endpoint = record
        .live_control
        .as_ref()
        .filter(|endpoint| endpoint.is_available())
        .context("Session has no valid recorded owner")?;
    Ok(VmRequest {
        endpoint: Endpoint::Recorded(endpoint.clone()),
        target: SessionTarget {
            session_id: record.session_id.clone(),
            execution_id: Some(
                record
                    .execution_id
                    .clone()
                    .context("Session has no Execution identity")?,
            ),
            generation: None,
        },
        command,
    })
}

pub(crate) fn vm_request(command: &crate::cli::Command) -> anyhow::Result<Option<VmRequest>> {
    match command {
        crate::cli::Command::Status(args) => args
            .vm
            .request(HostVmCommand::Status {}, args.args.selector.as_deref()),
        crate::cli::Command::Suspend(args) => {
            if args.vm.identity.vm_socket.is_none() && !args.vm.vm_pause && !args.vm.vm_offload {
                return Ok(None);
            }
            let command = if args.vm.vm_pause {
                HostVmCommand::Pause {}
            } else if args.vm.vm_offload {
                HostVmCommand::Offload {
                    file: args.vm.vm_ram_file.clone(),
                }
            } else {
                anyhow::bail!("live VM suspend requires --vm-pause or --vm-offload");
            };
            if args.vm.identity.vm_socket.is_none() {
                return recorded_vm(
                    command,
                    args.args.session_selector(),
                    &args.args.selection().output_dir,
                );
            }
            args.vm
                .identity
                .request(command, Some(args.args.session_selector()))
        }
        crate::cli::Command::Resume(args) => {
            if args.vm.identity.vm_socket.is_none() {
                if args.vm.vm_load {
                    return recorded_vm(
                        HostVmCommand::Resume {},
                        args.args.session_selector(),
                        &args.args.selection().output_dir,
                    );
                }
                return Ok(None);
            }
            anyhow::ensure!(args.vm.vm_load, "live VM resume requires --vm-load");
            args.vm
                .identity
                .request(HostVmCommand::Resume {}, Some(args.args.session_selector()))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pvisor::host_transport::{read_host_frame_sync, write_host_frame_sync};
    use pvisor_core::host_protocol::{
        SessionControlError, SessionControlErrorCode, SessionControlResponse,
    };
    use std::os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    };
    use std::time::{Duration, Instant};

    fn accept_request(listener: &UnixListener) -> UnixStream {
        let timeout = Duration::from_secs(2);
        let deadline = Instant::now() + timeout;
        listener.set_nonblocking(true).unwrap();
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no live VM control connection");
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept live VM control connection: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(timeout)).unwrap();
        stream.set_write_timeout(Some(timeout)).unwrap();
        stream
    }

    fn listener() -> (tempfile::TempDir, LiveControlRecord, UnixListener) {
        let root = pvisor::host_transport::host_authority_root().unwrap();
        let directory = tempfile::Builder::new()
            .prefix("vm-test-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(root)
            .unwrap();
        let path = directory.path().join("control.sock");
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        let endpoint = LiveControlRecord {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
            protocol: pvisor::host_transport::INSTANCE_CONTROL_PROTOCOL.into(),
            binary: std::env::current_exe().unwrap(),
            binary_digest: String::new(),
            pid: std::process::id(),
        };
        (directory, endpoint, listener)
    }

    fn target() -> SessionTarget {
        SessionTarget {
            session_id: "session-one".into(),
            execution_id: Some("execution-one".into()),
            generation: None,
        }
    }

    #[test]
    fn recorded_controls_send_one_exactly_targeted_request_without_session_bootstrap() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for (command, expected) in [
            (
                HostVmCommand::Status {},
                serde_json::json!({"operation": "status"}),
            ),
            (
                HostVmCommand::Pause {},
                serde_json::json!({"operation": "pause"}),
            ),
            (
                HostVmCommand::Resume {},
                serde_json::json!({"operation": "resume"}),
            ),
            (
                HostVmCommand::Offload {
                    file: Some("/private/ram".into()),
                },
                serde_json::json!({"operation": "offload", "file": "/private/ram"}),
            ),
        ] {
            let (_directory, endpoint, listener) = listener();
            let server = std::thread::spawn(move || {
                let mut stream = accept_request(&listener);
                let request: SessionControlRequest<InstanceCommand> =
                    read_host_frame_sync(&mut stream).unwrap();
                request.validate().unwrap();
                assert_eq!(request.target, Some(target()));
                assert_eq!(serde_json::to_value(&request.command).unwrap(), expected);
                write_host_frame_sync(
                    &mut stream,
                    &SessionControlResponse {
                        version: SESSION_CONTROL_VERSION,
                        request_id: request.request_id,
                        result: Ok(serde_json::json!({"status": "fixture", "value": null})),
                    },
                )
                .unwrap();
            });
            let request = VmRequest {
                endpoint: Endpoint::Recorded(endpoint),
                target: target(),
                command,
            };
            assert_eq!(request.execute(&rt, &|| Ok(())).unwrap(), 0);
            server.join().unwrap();
        }
    }

    #[test]
    fn debug_controls_preserve_the_typed_wire_and_endpoint_errors() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (_directory, endpoint, listener) = listener();
        let server = std::thread::spawn(move || {
            let mut stream = accept_request(&listener);
            let request: SessionControlRequest<HostVmCommand> =
                read_host_frame_sync(&mut stream).unwrap();
            request.validate().unwrap();
            assert_eq!(request.target, Some(target()));
            assert!(matches!(request.command, HostVmCommand::Pause {}));
            write_host_frame_sync(
                &mut stream,
                &SessionControlResponse::<serde_json::Value> {
                    version: SESSION_CONTROL_VERSION,
                    request_id: request.request_id,
                    result: Err(SessionControlError::new(
                        SessionControlErrorCode::Unsupported,
                        "not a VM",
                    )),
                },
            )
            .unwrap();
        });
        let request = VmRequest {
            endpoint: Endpoint::Debug(endpoint.path),
            target: target(),
            command: HostVmCommand::Pause {},
        };
        let error = request.execute(&rt, &|| Ok(())).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<SessionControlError>()
                .unwrap_or_else(|| panic!("{error:#}"))
                .code,
            SessionControlErrorCode::Unsupported
        );
        server.join().unwrap();
    }
}
