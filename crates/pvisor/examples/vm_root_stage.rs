//! Hardware driver for the RNGK root stage checkpoint and fresh-session remount.
use anyhow::{Context, ensure};
use pvisor::{
    NetworkDriverConfig, OverlayHint, OverlayNetMode, PVisor, PreparedRootfs, VmExecutor,
    VmSettings,
};
use pvisor_core::{RunInvocation, RunSpec, StdioMode};
use serde_json::json;
use std::{env, fs, path::PathBuf, sync::Arc};

fn main() -> anyhow::Result<()> {
    // Session teardown owns the temporary root stage. Reattach the test's saved
    // upper to the second runner before it opens any backing directories.
    if let (Some(seed), Some(spec)) = (
        env::var_os("TEST_RETAINED_UPPER"),
        env::var_os("PVISOR_KRUN_RUNNER_SPEC"),
    ) {
        let spec: serde_json::Value = serde_json::from_slice(&fs::read(spec)?)?;
        let upper = spec["root"]["upper"]
            .as_str()
            .context("missing root upper")?;
        ensure!(
            fs::read_dir(upper)?.next().is_none(),
            "expected a fresh Session"
        );
        fs::rename(seed, upper)?;
    }
    if pvisor::run_krun_internal_if_requested()? {
        return Ok(());
    }
    tokio::runtime::Runtime::new()?.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let dir = PathBuf::from(
        env::args_os()
            .nth(1)
            .context("expected fixture directory")?,
    )
    .canonicalize()?;
    let store = dir.join("base-store");
    let base = pvisor::environment_snapshot::SnapshotStore::new(&store)?
        .prepare_rootfs(&dir.join("context/tree"))?;
    let settings = VmSettings {
        prepared_rootfs: Some(PreparedRootfs {
            store,
            base: base.reference().clone(),
        }),
        cpus: 1,
        memory_mib: 256,
        ..Default::default()
    };
    let generation = if dir.join("repo/restart").exists() {
        "restart"
    } else {
        "first"
    };
    let runtime = PVisor::builder()
        .executors(vec![Arc::new(
            VmExecutor::new(settings)?.with_private_ram()?,
        )])
        .storage(dir.join("records"))
        .network(NetworkDriverConfig {
            mode: OverlayNetMode::Off,
            ..Default::default()
        })
        .overlay(OverlayHint {
            lower_dirs: vec![dir.join("repo")],
            stage_dir: Some(dir.join(generation)),
            ..Default::default()
        })
        .build();
    let mut spec = RunSpec::process(generation, "root-stage", "/probe");
    spec.runtime.timeout_ms = Some(60000);
    let RunInvocation::Process(process) = &mut spec.invocation;
    process.cwd = Some("/".into());
    process.inherit_env = false;
    process.stdout = StdioMode::Inherit;
    process.stderr = StdioMode::Inherit;
    spec.metadata
        .insert("pvisor.workspace".into(), json!(dir.join("repo")));
    spec.metadata
        .insert("pvisor.vm.overlay_target".into(), json!("/work"));
    spec.metadata
        .insert("pvisor.vm.guest_cwd".into(), json!("/"));
    let result = runtime.run(spec).await?.wait().await?;
    ensure!(result.exit_code == Some(0), "guest failed: {result:?}");
    Ok(())
}
