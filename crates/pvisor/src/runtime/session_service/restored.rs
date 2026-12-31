use super::{RestoredExecution, RunningSession};
use crate::{OverlayHint, PVisor, SessionConfig, VmExecutor};
use anyhow::Context;
use pvisor_core::{Invocation, SessionSpec};
use std::{collections::BTreeMap, path::Path};

impl RestoredExecution {
    /// Project captured execution inputs before handing executor configuration to
    /// the frontend. The frontend builds the visor, not the restored SessionSpec.
    pub async fn start_with<F>(self, build: F) -> anyhow::Result<RunningSession>
    where
        F: FnOnce(&SessionConfig, &Path, VmExecutor, OverlayHint) -> anyhow::Result<PVisor>,
    {
        let Self {
            config,
            mut spec,
            stage,
            executor,
            overlay,
            checkpoint,
        } = self;
        let environment = executor
            .restored_guest_environment()
            .context("missing captured guest environment")?;
        project_spec(&mut spec, environment, serde_json::to_value(&checkpoint)?);
        let visor = build(&config, &stage, executor, overlay)?;
        super::SessionService::start_managed(&visor, spec, config).await
    }
}

fn project_spec(
    spec: &mut SessionSpec,
    environment: BTreeMap<String, String>,
    checkpoint: serde_json::Value,
) {
    spec.metadata
        .remove(crate::runtime::session_execution::STORE_KEY);
    let Invocation::Process(process) = &mut spec.invocation;
    process.inherit_env = false;
    process.env = environment;
    spec.metadata
        .insert("pvisor.orchestration.execution_restore".into(), checkpoint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_environment_and_restore_metadata_replace_frontend_inputs() {
        let mut spec = SessionSpec::process("restored-session", "sh", "/bin/sh");
        spec.metadata.insert(
            crate::runtime::session_execution::STORE_KEY.into(),
            serde_json::json!("/old/store"),
        );
        spec.metadata
            .insert("lineage-kept".into(), serde_json::json!(true));
        let Invocation::Process(process) = &mut spec.invocation;
        process.inherit_env = true;
        process.env.insert("HOST_ONLY".into(), "discard".into());
        let checkpoint = serde_json::json!({"snapshot_id":"captured"});
        project_spec(
            &mut spec,
            [("CAPTURED".into(), "saved".into())].into(),
            checkpoint.clone(),
        );
        let Invocation::Process(process) = &spec.invocation;
        assert!(!process.inherit_env);
        assert_eq!(process.env, [("CAPTURED".into(), "saved".into())].into());
        assert!(
            !spec
                .metadata
                .contains_key(crate::runtime::session_execution::STORE_KEY)
        );
        assert!(!spec.metadata.contains_key("pvisor.stage"));
        assert_eq!(
            spec.metadata["pvisor.orchestration.execution_restore"],
            checkpoint
        );
        assert!(!spec.metadata.contains_key("pvisor.environment"));
        assert_eq!(spec.metadata["lineage-kept"], true);
    }
}
