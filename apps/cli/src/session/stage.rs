//! Docker-style arguments for staged host-root Sessions, without an image selector.
use super::args::{ByteSize, OverlayNetOverrides, RunArgs, RunOverrides, VmOverrides};
use crate::docker;
use clap::Args;
use pvisor::{
    OverlayFsCommit, OverlayFsSettings, OverlayNetMode, RunConfig, RunExecutorKind,
    default_run_home, session_service::StageLaunch,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(crate) const STAGE_LONG_ABOUT: &str = "Run a staged agent task in a Linux VM using host / as a live, read-only lower filesystem, without an image. All rootfs changes are retained for review; workload filesystem writes do not change host files. Use --stage PATH for persistent storage. Review project results, then use pvisor export SESSION --output NEWDIR --path src (or --all) for non-root project artifact handoff. Inspect manifest.json and its deletions before accepting results; export does not apply changes or include the experimental environment automatically. It is not a complete patch or dependency closure.\n\nNetworked Agent: --network bridge (the compatible default) enables the existing controlled IPv4 TCP/DNS egress, not a model-API-only allowlist. Host files, HOME, project .env and readable credentials remain visible; review credential sources and explicit -e/--env-file inputs. Sensitive reads can leave in model requests. Choose --cpus and --memory for guest resources; staging does not bound external API cost.\n\nOffline script: --network none disables guest networking, but host files and readable credentials remain visible. Review the same reads, environment inputs and resource limits (--cpus/--memory); offline networking is not a confidentiality boundary. The host lower is live, not a point-in-time snapshot.\n\nAPI calls, database writes and sent messages are external side effects that review/drop cannot undo. Staging does not automatically change the Agent's own approval settings; this help does not claim validation of a real Agent workflow.\n\nAdvanced only: rootfs apply is an explicit, separate operation requiring a root-owned stage and effective root. It is not an atomic upgrade or a multi-file transaction. Linux only: macOS is rejected, with no fallback.";

#[derive(Clone, Serialize, Deserialize, Args, Debug)]
pub(crate) struct StageArgs {
    /// Keep stdin open for the workload.
    #[arg(short, long)]
    pub(crate) interactive: bool,
    /// Allocate a pseudo-terminal.
    #[arg(short = 't', long)]
    pub(crate) tty: bool,
    /// Set KEY=VALUE, or inherit/unset KEY using Docker environment semantics.
    #[arg(short = 'e', long = "env", action = clap::ArgAction::Append)]
    pub(crate) env: Vec<String>,
    /// Read environment entries from a file; explicit --env entries take precedence.
    #[arg(long = "env-file", value_name = "PATH")]
    pub(crate) env_files: Vec<PathBuf>,
    /// Working directory inside the staged root filesystem.
    #[arg(short = 'w', long = "workdir", value_name = "PATH")]
    pub(crate) cwd: Option<PathBuf>,
    /// Name the Session.
    #[arg(long, value_name = "NAME")]
    pub(crate) name: Option<String>,
    /// Native vCPU count (1 through 8); fractional quotas are unsupported.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=8))]
    pub(crate) cpus: u8,
    /// Guest memory in Docker units, stored as MiB (minimum 16 MiB).
    #[arg(short = 'm', long, default_value = "512m", value_parser = docker::memory)]
    pub(crate) memory: u32,
    /// Connect to the bridge, or disable network access.
    #[arg(long, default_value = "bridge", value_parser = ["bridge", "none"])]
    pub(crate) network: String,
    /// Retain changes in the selected persistent stage directory.
    #[arg(long, value_name = "PATH")]
    pub(crate) stage: Option<PathBuf>,
    /// Optional executable followed by its literal arguments; no image is needed.
    #[arg(num_args = 0.., trailing_var_arg = true, value_names = ["COMMAND", "ARG"])]
    pub(crate) command: Vec<String>,
}

impl StageArgs {
    pub(crate) fn into_run(self) -> anyhow::Result<RunArgs> {
        anyhow::ensure!(
            cfg!(target_os = "linux"),
            "stage requires Linux host-root VM support; macOS is unsupported (no fallback)"
        );
        anyhow::ensure!(
            !self.tty || crate::terminal::unix::available(),
            "stage -t requires an interactive terminal"
        );
        let cwd = match self.cwd {
            Some(path) => path,
            None => std::env::current_dir()?,
        };
        anyhow::ensure!(cwd.is_absolute(), "--workdir must be an absolute path");
        let (env, unset_env) = crate::container_args::environment(&self.env, &self.env_files)?;
        let interactive = self.interactive || self.command.is_empty();
        let tty = (self.tty || (self.command.is_empty() && crate::terminal::unix::available()))
            .then(|| {
                crate::terminal::unix::winsize(libc::STDOUT_FILENO)
                    .map(|size| [size.ws_row.max(1), size.ws_col.max(1)])
                    .unwrap_or([24, 80])
            });
        let command = if self.command.is_empty() {
            vec![std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())]
        } else {
            self.command
        };
        Ok(RunArgs {
            stage_launch: Some(StageLaunch {
                cwd,
                interactive,
                tty,
                env,
                unset_env,
            }),
            no_agent_defaults: true,
            stage: self.stage,
            run: RunOverrides {
                name: self.name,
                executor: Some(RunExecutorKind::Vm),
                memory: Some(ByteSize(u64::from(self.memory) * 1024 * 1024)),
                cpu: Some(u16::from(self.cpus)),
                ..Default::default()
            },
            vm: VmOverrides {
                rootfs: Some("host".into()),
                ..Default::default()
            },
            overlaynet: OverlayNetOverrides {
                overlaynet: Some(if self.network == "none" {
                    OverlayNetMode::Off
                } else {
                    OverlayNetMode::Auto
                }),
                ..Default::default()
            },
            command,
            ..Default::default()
        })
    }
}

pub(super) fn configure_root(config: &mut RunConfig, run_id: &str) {
    let stage = config.overlayfs.take().and_then(|overlay| overlay.stage);
    config.overlayfs = Some(OverlayFsSettings {
        base: Some(PathBuf::from("/")),
        stage: Some(stage.unwrap_or_else(|| default_run_home().join(run_id))),
        commit: OverlayFsCommit::Manual,
        ..Default::default()
    });
    run_log!(
        "pVisor staged task — {run_id}: file changes stay staged; choose project results after review."
    );
    run_log!(
        "Read boundary: the live host-root view uses your host permissions and path exclusions; readable files may include HOME, credentials and project .env files. It is not a frozen system snapshot."
    );
    run_log!(
        "Credentials: inherited environment uses VM credential scrubbing; explicit -e values and readable credential files can still reach the agent/model."
    );
    run_log!(
        "Network: {}; resources: {} vCPUs / {} MiB guest RAM.",
        if config.overlaynet.mode == OverlayNetMode::Off {
            "offline (no guest NIC)"
        } else {
            "controlled IPv4 TCP/DNS egress; external effects cannot be undone by drop"
        },
        config.vm.cpus,
        config.vm.memory_mib
    );
    run_log!("Agent approvals remain the agent's own configuration; stage does not disable them.");
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(flatten)]
        args: StageArgs,
    }

    fn parse(args: &[&str]) -> StageArgs {
        Cli::try_parse_from(std::iter::once("stage").chain(args.iter().copied()))
            .unwrap()
            .args
    }

    #[test]
    fn defaults_need_neither_image_nor_command() {
        let args = parse(&[]);
        assert!(!args.interactive);
        assert!(!args.tty);
        assert!(args.env.is_empty());
        assert!(args.env_files.is_empty());
        assert!(args.cwd.is_none());
        assert!(args.name.is_none());
        assert_eq!(args.cpus, 2);
        assert_eq!(args.memory, 512);
        assert_eq!(args.network, "bridge");
        assert!(args.stage.is_none());
        assert!(args.command.is_empty());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn stage_conversion_keeps_guest_arguments_and_host_root_separate() {
        let args = parse(&[
            "--network",
            "none",
            "--cpus",
            "3",
            "-m",
            "1g",
            "-w",
            "/guest",
            "--stage",
            "/retained",
            "--",
            "sh",
            "--feature",
            "guest-only",
        ])
        .into_run()
        .unwrap();
        assert_eq!(args.command, ["sh", "--feature", "guest-only"]);
        assert!(args.features.is_empty());
        assert!(args.no_agent_defaults);
        assert_eq!(args.run.executor, Some(RunExecutorKind::Vm));
        assert_eq!(args.vm.rootfs.as_deref(), Some("host"));
        assert_eq!(args.run.cpu, Some(3));
        assert_eq!(args.run.memory.unwrap().0, 1 << 30);
        assert_eq!(args.overlaynet.overlaynet, Some(OverlayNetMode::Off));
        assert_eq!(args.stage, Some(PathBuf::from("/retained")));
        let launch = args.stage_launch.unwrap();
        assert_eq!(launch.cwd, PathBuf::from("/guest"));
        assert!(!launch.interactive);
        assert_eq!(launch.tty, None);
    }

    #[test]
    fn docker_style_options_repeat_and_preserve_literal_workload_flags() {
        let args = parse(&[
            "-it",
            "-e",
            "A=first",
            "--env",
            "A=last",
            "--env-file",
            "first.env",
            "--env-file",
            "last.env",
            "-w",
            "/work",
            "--name",
            "agent",
            "--cpus",
            "8",
            "-m",
            "1g",
            "--network",
            "none",
            "--stage",
            "/stages/agent",
            "sh",
            "-c",
            "echo hello",
            "--env",
            "WORKLOAD=literal",
            "--rm",
        ]);
        assert!(args.interactive && args.tty);
        assert_eq!(args.env, ["A=first", "A=last"]);
        assert_eq!(
            args.env_files,
            [PathBuf::from("first.env"), PathBuf::from("last.env")]
        );
        assert_eq!(args.cwd, Some(PathBuf::from("/work")));
        assert_eq!(args.name.as_deref(), Some("agent"));
        assert_eq!(args.cpus, 8);
        assert_eq!(args.memory, 1024);
        assert_eq!(args.network, "none");
        assert_eq!(args.stage, Some(PathBuf::from("/stages/agent")));
        assert_eq!(
            args.command,
            [
                "sh",
                "-c",
                "echo hello",
                "--env",
                "WORKLOAD=literal",
                "--rm"
            ]
        );
        let value = serde_json::to_value(args.clone()).unwrap();
        let restored: StageArgs = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(restored).unwrap(), value);
    }

    #[test]
    fn explicit_separator_preserves_workload_flags() {
        let args = parse(&["--", "echo", "--cpus", "99", "--network", "host"]);
        assert_eq!(args.command, ["echo", "--cpus", "99", "--network", "host"]);
        assert_eq!(args.cpus, 2);
        assert_eq!(args.network, "bridge");
    }

    #[test]
    fn resources_network_and_stage_breaking_options_are_rejected() {
        for args in [
            vec!["--cpus", "0"],
            vec!["--cpus", "9"],
            vec!["--cpus", "1.5"],
            vec!["-m", "15m"],
            vec!["-m", "bogus"],
            vec!["--network", "host"],
            vec!["--network", "custom"],
            vec!["-v", "/host:/guest"],
            vec!["--volume", "/host:/guest"],
            vec!["-d"],
            vec!["--detach"],
            vec!["--rm"],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("stage").chain(args.iter().copied())).is_err(),
                "{args:?}"
            );
        }
        assert_eq!(parse(&["--cpus", "1"]).cpus, 1);
        for (size, mib) in [
            ("16m", 16),
            ("512M", 512),
            ("1gb", 1024),
            ("536870912", 512),
        ] {
            assert_eq!(parse(&["--memory", size]).memory, mib, "{size}");
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn conversion_rejects_unsupported_hosts_without_fallback() {
        let error = parse(&[]).into_run().unwrap_err().to_string();
        assert!(error.contains("requires Linux"));
        assert!(error.contains("no fallback"));
    }
}
