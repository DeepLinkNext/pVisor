use crate::managed::run_managed;
use pvisor_replay::api::{ReplayConfiguration, ReplayErrorClassification, ReplayRequest};
use std::path::PathBuf;

use clap::Args;
use pvisor_replay::api::{
    AgentProfile, OverlayFsConfig as ReplayOverlayFsConfig,
    OverlayNetConfig as ReplayOverlayNetConfig, PlaybackRequest, RESULT_SCHEMA_VERSION,
    ReplayConfig, ReplayError, ReplayMode, ReplayTaskConfig, ReplayToml,
};
use serde_json::json;

#[derive(Debug, Default, PartialEq, Args)]
struct ReplayArgs {
    /// Complete replay TOML containing `[replay]` and optional runtime sections.
    #[arg(long, value_name = "FILE", conflicts_with = "request")]
    config: Option<PathBuf>,

    /// Versioned sandbox-playback JSON request.
    #[arg(long, value_name = "FILE", conflicts_with = "config")]
    request: Option<PathBuf>,

    /// Agent-native trajectory format.
    #[arg(long)]
    agent: Option<String>,

    /// Native trajectory file to replay.
    #[arg(long, value_name = "FILE")]
    trajectory: Option<PathBuf>,

    /// Complete tool batch ordinal after which live execution resumes.
    #[arg(long)]
    after_step: Option<usize>,

    /// Exact version-pinned Agent executable.
    #[arg(long, value_name = "PATH")]
    agent_entrypoint: Option<PathBuf>,

    /// Versioned Agent runtime directory with sandbox-playback-agent.json.
    #[arg(long, value_name = "DIR")]
    agent_runtime: Option<PathBuf>,

    /// Disable a Claude Code tool during the live continuation; repeat as needed.
    #[arg(long = "agent-disallowed-tool", value_name = "TOOL")]
    disallowed_tools: Vec<String>,

    /// Read-only trajectory assets root, primarily for SWE-agent problem files.
    #[arg(long, value_name = "DIR")]
    trajectory_assets: Option<PathBuf>,

    /// Existing fresh-sandbox workspace; defaults to the current directory.
    #[arg(long, value_name = "DIR")]
    workspace: Option<PathBuf>,

    /// Temporary replay state root; defaults to /tmp/pvisor-sandbox-replay/state.
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,

    /// Temporary replay output root; defaults to /tmp/pvisor-sandbox-replay/output.
    #[arg(long, value_name = "DIR")]
    output_dir: Option<PathBuf>,

    /// Model-router/run session key. Codex native continuation identity is
    /// derived from the trajectory and is never taken from this field.
    #[arg(long)]
    session_id: Option<String>,

    /// Total Agent action budget including the replayed prefix and any live continuation.
    #[arg(long)]
    max_steps: Option<usize>,

    /// Parse and construct the selected prefix without executing tools or starting an Agent.
    #[arg(long)]
    prepare_only: bool,

    /// Execute the selected tool prefix and stop before the next model request.
    #[arg(long)]
    replay_only: bool,

    /// Permit replay to reuse source observations that cannot be freshly reproduced.
    #[arg(long)]
    allow_stale_observations: bool,

    /// Force live continuation model requests to disable thinking.
    #[arg(long)]
    disable_thinking: bool,

    /// Append one user message after the replayed boundary observation and keep it in each live model request.
    #[arg(long, value_name = "TEXT")]
    boundary_user_prompt: Option<String>,

    #[arg(long = "run-id")]
    playback_id: Option<String>,

    /// Use an outer pVisor Run with the platform safe profile.
    #[arg(long)]
    safe: bool,

    /// Optional outer execution provider: host, container, or vm.
    #[arg(long, value_name = "KIND")]
    executor: Option<String>,

    /// Timeout for the outer managed pVisor Run.
    #[arg(long, value_name = "MILLISECONDS")]
    timeout_ms: Option<u64>,

    /// Outer pVisor capability policy: observe or enforce.
    #[arg(long, value_name = "MODE")]
    policy: Option<String>,

    /// Let the outer managed Run inherit the complete host environment.
    #[arg(long)]
    inherit_env: bool,

    /// Project one host environment variable into the outer Run; repeat as needed.
    #[arg(long, value_name = "NAME")]
    pass_env: Vec<String>,

    /// Absolute path visible to the replay Agent after the overlay is mounted.
    #[arg(long = "overlayfs-path", value_name = "PATH")]
    overlayfs_path: Option<PathBuf>,

    /// Host directory layered into the replay view; repeat in order.
    #[arg(long, value_name = "DIR")]
    overlayfs_compose: Vec<PathBuf>,

    /// Outer OverlayFS commit behavior: manual, apply, or drop.
    #[arg(long, value_name = "MODE")]
    overlayfs_commit: Option<String>,

    /// Outer OverlayNet mode: auto, off, or proxy.
    #[arg(
        long,
        value_name = "MODE",
        num_args = 0..=1,
        default_missing_value = "proxy"
    )]
    overlaynet: Option<String>,

    /// Outer OverlayNet policy: public, deny, or allowlist.
    #[arg(long, value_name = "POLICY")]
    overlaynet_policy: Option<String>,
}

fn run(args: ReplayArgs) -> i32 {
    match launch(args) {
        Ok(code) => code,
        Err(error) => {
            print_error(&error);
            error.kind.exit_code()
        }
    }
}

fn launch(mut args: ReplayArgs) -> Result<i32, ReplayError> {
    let config = args.config.take();
    let request = args.request.take();
    if (config.is_some() || request.is_some()) && args != ReplayArgs::default() {
        return Err(configuration_error(
            "--config/--request cannot be combined with direct replay options",
        ));
    }
    let request = if let Some(path) = request {
        PlaybackRequest::from_json(&path)?
    } else {
        let config = match config {
            Some(path) => ReplayToml::from_file(&path)?,
            None => direct_config(args)?,
        };
        let cwd = std::env::current_dir().map_err(|error| {
            configuration_error(format!("cannot read current directory: {error}"))
        })?;
        if needs_managed_run(&config) {
            let request = config.clone().into_request(&cwd)?;
            return run_managed(&config, &request);
        }
        config.into_request(&cwd)?
    };
    let report = request.execute()?;
    Ok(match serde_json::to_string(&report.result) {
        Ok(result) => {
            println!("{result}");
            report.exit_code
        }
        Err(error) => {
            print_error(&configuration_error(format!(
                "cannot serialize replay result: {error}"
            )));
            1
        }
    })
}

fn needs_managed_run(config: &ReplayToml) -> bool {
    config.task.safe
        || config.task.executor.is_some()
        || config.task.timeout_ms.is_some()
        || config.task.policy.is_some()
        || config.task.inherit_env
        || !config.task.pass_env.is_empty()
        || config.overlayfs.path.is_some()
        || !config.overlayfs.compose.is_empty()
        || config.overlayfs.commit.is_some()
        || config.overlaynet.mode.is_some()
        || config.overlaynet.policy.is_some()
}

fn direct_config(args: ReplayArgs) -> Result<ReplayToml, ReplayError> {
    let agent = args
        .agent
        .ok_or_else(|| configuration_error("direct CLI mode requires --agent"))?;
    let trajectory = args
        .trajectory
        .ok_or_else(|| configuration_error("direct CLI mode requires --trajectory"))?;
    let after_step = args
        .after_step
        .ok_or_else(|| configuration_error("direct CLI mode requires --after-step"))?;
    Ok(ReplayToml {
        replay: ReplayConfig {
            agent,
            trajectory,
            after_step,
            agent_entrypoint: args.agent_entrypoint,
            agent_runtime: args.agent_runtime,
            disallowed_tools: args.disallowed_tools,
            trajectory_assets: args.trajectory_assets,
            max_steps: args.max_steps,
            session_id: args.session_id,
            replay_only: args.replay_only,
            prepare_only: args.prepare_only,
            allow_stale_observations: args.allow_stale_observations,
            disable_thinking: args.disable_thinking,
            boundary_user_prompt: args.boundary_user_prompt,
            playback_id: args.playback_id,
            workspace: args.workspace,
            state_dir: args.state_dir,
            output_dir: args.output_dir,
        },
        task: ReplayTaskConfig {
            safe: args.safe,
            executor: args.executor,
            timeout_ms: args.timeout_ms,
            policy: args.policy,
            inherit_env: args.inherit_env,
            pass_env: args.pass_env,
        },
        overlayfs: ReplayOverlayFsConfig {
            path: args.overlayfs_path,
            compose: args.overlayfs_compose,
            commit: args.overlayfs_commit,
        },
        overlaynet: ReplayOverlayNetConfig {
            mode: args.overlaynet,
            policy: args.overlaynet_policy,
        },
    })
}

pub(crate) fn inner_replay_command(
    replay: &PlaybackRequest,
    executable: &std::path::Path,
) -> Result<Vec<String>, ReplayError> {
    let mut command = vec![
        path_string(executable)?,
        "replay".into(),
        "--agent".into(),
        replay.agent.as_str().into(),
        "--trajectory".into(),
        path_string(&replay.trajectory)?,
        "--after-step".into(),
        replay.after_step.to_string(),
        "--workspace".into(),
        ".".into(),
        "--state-dir".into(),
        path_string(&replay.state_dir)?,
        "--output-dir".into(),
        path_string(&replay.output_dir)?,
    ];
    if let Some(entrypoint) = &replay.agent_entrypoint {
        command.extend(["--agent-entrypoint".into(), path_string(entrypoint)?]);
    }
    if let Some(runtime) = &replay.agent_runtime {
        command.extend(["--agent-runtime".into(), path_string(runtime)?]);
    }
    for tool in &replay.disallowed_tools {
        command.extend(["--agent-disallowed-tool".into(), tool.clone()]);
    }
    if let Some(assets) = &replay.trajectory_assets {
        command.extend(["--trajectory-assets".into(), path_string(assets)?]);
    }
    if let Some(session_id) = &replay.session_id {
        command.extend(["--session-id".into(), session_id.clone()]);
    }
    if let Some(max_steps) = replay.max_steps {
        command.extend(["--max-steps".into(), max_steps.to_string()]);
    }
    match replay.mode {
        ReplayMode::ReplayOnly => command.push("--replay-only".into()),
        ReplayMode::PrepareOnly => command.push("--prepare-only".into()),
        ReplayMode::ReplayAndContinue => {}
    }
    if replay.allow_stale_observations {
        command.push("--allow-stale-observations".into());
    }
    if replay.disable_thinking {
        command.push("--disable-thinking".into());
    }
    if let Some(prompt) = &replay.boundary_user_prompt {
        command.extend(["--boundary-user-prompt".into(), prompt.clone()]);
    }
    if let Some(playback_id) = &replay.playback_id {
        command.extend(["--run-id".into(), playback_id.clone()]);
    }
    Ok(command)
}

fn path_string(path: &std::path::Path) -> Result<String, ReplayError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| configuration_error(format!("path is not UTF-8: {}", path.display())))
}

pub(crate) fn configuration_error(message: impl Into<String>) -> ReplayError {
    ReplayError {
        kind: pvisor_replay::api::ReplayErrorKind::Configuration,
        message: message.into(),
        locations: None,
    }
}

fn print_error(error: &ReplayError) {
    println!("{}", failure_json(error));
}

fn failure_json(error: &ReplayError) -> serde_json::Value {
    let (playback_id, state_dir, output_dir) = error
        .locations
        .as_ref()
        .map(|locations| {
            (
                json!(locations.playback_id),
                json!(locations.state_dir),
                json!(locations.output_dir),
            )
        })
        .unwrap_or((
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
        ));
    json!({
        "schema_version": RESULT_SCHEMA_VERSION,
        "phase": null,
        "quality": null,
        "agent_status": "not_started",
        "run_id": playback_id,
        "state_dir": state_dir,
        "output_dir": output_dir,
        "artifacts": [],
        "failure": {
            "category": error.kind.category(),
            "message": error.to_string(),
        },
        "retryable": error.kind.retryable(),
    })
}

pub(crate) fn main() -> anyhow::Result<()> {
    #[derive(clap::Parser)]
    #[command(
        name = "pvisor-replay",
        version,
        about = "Replay an agent-native trajectory"
    )]
    struct ReplayCli {
        #[command(flatten)]
        args: ReplayArgs,
    }
    use clap::{CommandFactory, FromArgMatches};
    crate::options::init_output();
    let mut command = ReplayCli::command();
    command.build();
    let matches = crate::options::sorted(command)
        .after_help("Examples:\n  pvisor-replay --config replay.toml\n  pvisor-replay --request request.json")
        .try_get_matches()
        .unwrap_or_else(|error| crate::options::exit(error));
    let code = run(ReplayCli::from_arg_matches(&matches)?.args);
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_runtime_toml_selects_managed_outer_run() {
        let config: ReplayToml = toml::from_str(
            r#"
[replay]
agent = "claude-code"
trajectory = "/input/session.jsonl"
after_step = 30
agent_entrypoint = "/usr/bin/claude"
max_steps = 200
session_id = "task-291-execution-1"
disallowed_tools = []
disable_thinking = true
boundary_user_prompt = "Review the fresh boundary observation."

[run]
safe = true
executor = "host"
timeout_ms = 3600000
policy = "enforce"
inherit_env = false
pass_env = ["OPENAI_BASE_URL", "OPENAI_API_KEY", "MODEL_NAME"]

[overlayfs]
path = "/workspace"
compose = ["/workspace"]
commit = "manual"

[overlaynet]
mode = "proxy"
policy = "allowlist"
"#,
        )
        .unwrap();
        assert!(needs_managed_run(&config));
        let request = config.into_request(std::path::Path::new("/work")).unwrap();
        let command =
            inner_replay_command(&request, std::path::Path::new("/usr/bin/pvisor")).unwrap();
        assert_eq!(command[0], "/usr/bin/pvisor");
        assert!(command.windows(2).any(|pair| pair == ["--workspace", "."]));
        assert!(
            command
                .windows(2)
                .any(|pair| { pair == ["--state-dir", "/tmp/pvisor-sandbox-replay/state"] })
        );
        assert!(
            command
                .windows(2)
                .any(|pair| { pair == ["--output-dir", "/tmp/pvisor-sandbox-replay/output"] })
        );
        assert!(
            command
                .windows(2)
                .any(|pair| pair == ["--agent-entrypoint", "/usr/bin/claude"])
        );
        assert!(
            command
                .iter()
                .any(|argument| argument == "--disable-thinking")
        );
        assert!(command.windows(2).any(|pair| {
            pair == [
                "--boundary-user-prompt",
                "Review the fresh boundary observation.",
            ]
        }));
    }

    #[test]
    fn minimal_toml_stays_in_current_fresh_sandbox() {
        let mut config: ReplayToml = toml::from_str(
            r#"
[replay]
agent = "claude-code"
trajectory = "/input/session.jsonl"
after_step = 30
agent_entrypoint = "/usr/bin/claude"
"#,
        )
        .unwrap();
        assert!(!needs_managed_run(&config));
        config.task.inherit_env = true;
        assert!(needs_managed_run(&config));
    }

    #[test]
    fn managed_command_propagates_prepare_and_stale_observation_flags() {
        let config: ReplayToml = toml::from_str(
            r#"
[replay]
agent = "claude-code"
trajectory = "/input/session.jsonl"
after_step = 1
prepare_only = true
allow_stale_observations = true
"#,
        )
        .unwrap();

        let request = config.into_request(std::path::Path::new("/work")).unwrap();
        let command =
            inner_replay_command(&request, std::path::Path::new("/usr/bin/pvisor")).unwrap();
        assert!(command.iter().any(|argument| argument == "--prepare-only"));
        assert!(
            command
                .iter()
                .any(|argument| argument == "--allow-stale-observations")
        );
        assert!(!command.iter().any(|argument| argument == "--replay-only"));
    }

    #[test]
    fn failure_json_keeps_run_locations() {
        let mut error = configuration_error("invalid request");
        error.locations = Some(pvisor_replay::api::ReplayLocations {
            playback_id: "replay-1".into(),
            state_dir: PathBuf::from("/state/replay-1"),
            output_dir: PathBuf::from("/output/replay-1"),
        });

        let value = failure_json(&error);

        assert_eq!(value["schema_version"], "sandbox-playback.result/v3");
        assert_eq!(value["run_id"], "replay-1");
        assert_eq!(value["state_dir"], "/state/replay-1");
        assert_eq!(value["output_dir"], "/output/replay-1");
        assert_eq!(value["failure"]["category"], "configuration_error");
    }
}
