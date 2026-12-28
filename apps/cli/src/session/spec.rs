//! Execute a prepared JSON request without applying configurable launch defaults.
use super::{args::RunArgs, config::load_spec, execution, layout};
use anyhow::Context;
use pvisor::{
    FilesystemMode, OverlayFsSettings, OverlayHint, ProcessExecutor, RunConfig,
    session_service::SessionService,
};
use pvisor_core::RunInvocation;
use std::{path::PathBuf, sync::Arc};

const STAGE_OWNER_FILE: &str = ".pvisor-stage-owner";

pub(super) async fn run(args: RunArgs) -> anyhow::Result<i32> {
    anyhow::ensure!(
        args.vm.vm_control_socket.is_none(),
        "vm.control_socket requires a VM executor; JSON --spec supports only host"
    );
    let spec_path = args.spec.context("missing --spec JSON file")?;
    let result_path = args
        .result_file
        .context("JSON --spec requires --result-file")?;
    let spec = load_spec(&spec_path)?;
    let (storage, stage_guard) = match &args.stage {
        Some(path) => (layout::resolve_run_storage(path)?, None),
        None => {
            let guard = TemporaryStageGuard::create(spec.run_id.as_str())?;
            (guard.path.canonicalize()?, Some(guard))
        }
    };
    layout::validate_result_file_destination(&result_path, &storage)?;
    let mut config = RunConfig::default();
    config.run.agent = spec.agent.name.clone();
    let RunInvocation::Process(process) = &spec.invocation;
    config.run.command = std::iter::once(process.program.clone())
        .chain(process.args.iter().cloned())
        .collect();
    config.run.workspace = process.cwd.as_deref().map(PathBuf::from);
    if let Some(stage) = args.stage {
        config.filesystem = FilesystemMode::Sandbox;
        config.overlayfs = Some(OverlayFsSettings {
            stage: Some(stage),
            ..Default::default()
        });
    }
    let pvisor = execution::builder(&config, &storage, OverlayHint::default(), false)?
        .executor(Arc::new(ProcessExecutor::default()))
        .build();
    let managed = SessionService::start_managed(&pvisor, spec, config).await?;
    execution::announce(managed.handle());
    let agentctl = managed.handle().agentctl();
    let result = execution::wait(managed).await?;
    let output = pvisor::DelegatedRunOutput {
        agentctl: agentctl.snapshot(),
        result,
    };
    let write_result = layout::publish_result_file(&result_path, &output).with_context(|| {
        format!(
            "write delegated RunResult to --result-file {}",
            result_path.display()
        )
    });
    if let Some(guard) = stage_guard {
        guard.finish(output.result.run_id.as_str())?;
    }
    write_result?;
    Ok(super::exit_code(
        output.result.state,
        output.result.exit_code,
    ))
}

struct TemporaryStageGuard {
    path: PathBuf,
    run_id: String,
    armed: bool,
}

impl TemporaryStageGuard {
    fn create(run_id: &str) -> anyhow::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("pvisor-stage-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()?;
        std::fs::write(dir.path().join(STAGE_OWNER_FILE), run_id)?;
        // Once exposed to the workload, cleanup must check the ownership marker.
        Ok(Self {
            path: dir.keep(),
            run_id: run_id.to_owned(),
            armed: true,
        })
    }

    fn finish(mut self, completed_id: &str) -> anyhow::Result<()> {
        self.armed = false;
        anyhow::ensure!(
            completed_id == self.run_id,
            "temporary stage Run ID mismatch"
        );
        self.remove()
    }

    fn remove(&self) -> anyhow::Result<()> {
        let owner = std::fs::read(self.path.join(STAGE_OWNER_FILE)).ok();
        anyhow::ensure!(
            owner.as_deref() == Some(self.run_id.as_bytes()),
            "temporary stage ownership marker is missing or does not match: {}",
            self.path.display()
        );
        std::fs::remove_dir_all(&self.path)
            .with_context(|| format!("remove temporary stage {}", self.path.display()))
    }
}

impl Drop for TemporaryStageGuard {
    fn drop(&mut self) {
        if self.armed
            && let Err(error) = self.remove()
        {
            run_log!("pVisor warning: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::test_support::preset_args;
    use pvisor_core::RunSpec;
    #[tokio::test]
    async fn prepared_host_spec_rejects_control_socket_before_launch() {
        let directory = tempfile::tempdir().unwrap();
        let spec_path = directory.path().join("spec.json");
        let spec = RunSpec::process("run-prepared", "test", "true");
        std::fs::write(&spec_path, serde_json::to_vec(&spec).unwrap()).unwrap();
        let args = preset_args(&[
            "--executor",
            "host",
            "--vm-control-socket",
            "/private/control.sock",
            "--spec",
            spec_path.to_str().unwrap(),
            "--result-file",
            directory.path().join("result.json").to_str().unwrap(),
        ]);
        assert!(
            run(args)
                .await
                .unwrap_err()
                .to_string()
                .contains("control_socket")
        );
    }

    #[test]
    fn temporary_stage_cleanup_requires_matching_run_and_marker() {
        use std::os::unix::fs::PermissionsExt;
        for (completed, marker, removed) in [
            ("run", "run", true),
            ("other", "run", false),
            ("run", "other", false),
        ] {
            let guard = TemporaryStageGuard::create("run").unwrap();
            let path = guard.path.clone();
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            std::fs::write(path.join(STAGE_OWNER_FILE), marker).unwrap();
            let result = guard.finish(completed);
            assert_eq!(result.is_ok(), removed);
            assert_eq!(!path.exists(), removed);
            if !removed {
                std::fs::remove_dir_all(path).unwrap();
            }
        }
        let guard = TemporaryStageGuard::create("run").unwrap();
        let path = guard.path.clone();
        drop(guard);
        assert!(!path.exists());
    }
}
