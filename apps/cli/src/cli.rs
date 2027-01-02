//! Unix command parsing and dispatch to built-in commands and installed companions.
use crate::container_args::HOST_ROOT_SELECTOR;
use crate::host::{SessionCommand, frontend::Frontend};
use crate::session::{apply, args, checkpoint, fork, live_vm, review, status};
use crate::{companions, docker, host};
use anyhow::Context;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::ffi::OsString;

pub(crate) const COMMAND_HELP: &str =
    "{about-with-newline}\n{usage-heading}\n  {usage}\n\n{all-args}{after-help}";

#[derive(Debug, Parser)]
#[command(
    name = "pvisor",
    version,
    disable_version_flag = true,
    arg(clap::Arg::new("version").short('v').long("version").action(clap::ArgAction::Version).help("Print version information and quit")),
    arg(clap::Arg::new("capabilities").long("capabilities").action(clap::ArgAction::SetTrue).exclusive(true).help("Print CLI capabilities as JSON and quit (use alone)")),
    override_usage = "pvisor [OPTIONS] COMMAND",
    about = "Run containers and agents in independent environments"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Check local Host and VM prerequisites without running a workload.
    #[command(long_about = crate::doctor::HELP)]
    Doctor(crate::doctor::Args),
    /// Try isolation and writeback in a temporary demo. May download the project toolchain.
    Onboard {
        /// Use Alpine without detecting a project or preparing an agent image.
        #[arg(long)]
        demo: bool,
    },
    #[command(flatten)]
    Container(docker::DockerCommand),
    #[command(name = "spawn", hide = true)]
    Task(Box<args::TaskArgs>),
    /// Manage optional node-local services and serve VM sandboxes.
    Daemon(Box<crate::daemon::Args>),
    /// Preview or apply selected staged changes.
    #[command(
        long_about = "Apply selected staged changes. SOURCE is required: a container name or ID, task ID, stage directory, or workspace selector (including last). Use --mount to select among staged binds. Upper directories and internal stage paths are not apply sources.\n\nExplicit --path, --include or --all executes without prompting. --all permits --exclude, but not --path or --include. Exclusions alone require --interactive. With no selection, a picker opens only when both stdin and stdout are terminals; otherwise selection is required.\n\nUse --dry-run for a read-only plan, optionally with --diff for bounded text diffs. --json requires an explicit positive selection and never opens a picker. --interactive conflicts with --dry-run and --json.\n\nOrdinary apply is project-scoped. --rootfs explicitly requests privileged system changes; it is not an atomic system upgrade. Exit codes: 0 success, 1 execution/service error, 2 invalid arguments, 3 blocked, 125 unknown option, 130 quit."
    )]
    Apply(apply::ApplyArgs),
    /// Discard pending changes without removing the container.
    #[command(
        long_about = "Discard all remaining changes in the selected stage, including environment changes outside the project. Terminal input prompts by default; Enter cancels. Use -i to require a terminal. Scripts and --json require --reviewed ID from review --json (review_context.review_id). Use --mount for a specific staged bind. Drop cannot restore discarded files, undo accepted writes or reverse external effects. To confirm discard and release one stopped @host or @root name together, use pvisor rm -i NAME."
    )]
    Drop(status::SelectArgs),
    /// Show task status and execution evidence.
    Status(status::StatusCommandArgs),
    /// Review staged changes and execution evidence.
    Review(review::ReviewArgs),
    /// List, pin or unpin workspace versions; use --applied for writeback batches.
    History(review::HistoryArgs),
    /// Manage task checkpoints.
    Checkpoint(checkpoint::CheckpointArgs),
    /// Suspend a task or pause a live VM.
    Suspend(checkpoint::SuspendCommandArgs),
    /// Resume a suspended task or live VM.
    Resume(checkpoint::ResumeCommandArgs),
    /// Branch a task from staged files or a checkpoint.
    Fork(fork::ForkArgs),
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) const TASK_INTRO: &str = "On Apple Silicon, use --workspace-stage to review edits in a VM workspace.
Try this in a fresh empty directory, one command at a time:
  mkdir agent-demo && cd agent-demo && pwd
  pvisor run --workspace-stage ../stage-vm --network none alpine:3.20 sh -ec 'echo useful > result.txt; echo temporary > scratch.txt'
  pvisor review ../stage-vm --diff
  pvisor apply ../stage-vm -i --path result.txt
Press d to preview. Check the directory and result.txt before y, or quit with q.
  cat result.txt
  pvisor drop -i ../stage-vm
Confirm only if the remaining list contains just scratch.txt. Enter cancels.
Plain Host tasks write directly to the host.";

#[cfg(target_os = "linux")]
const ROOT_EXAMPLES: &str = "Examples:
  pvisor doctor --check-vm
  pvisor run --rm --network none alpine:3.20 echo hello
  pvisor onboard --demo
  pvisor run --network none --name edit @host sh -c 'echo hello > hello.txt'
  pvisor review edit --diff
  pvisor apply edit --path hello.txt --dry-run
  pvisor run -it --name experiment @root /bin/sh
  pvisor review experiment --diff
  pvisor apply experiment --path src --dry-run

Run 'pvisor COMMAND --help' for more information on a command.";

#[cfg(not(target_os = "linux"))]
const ROOT_EXAMPLES: &str = "Examples:
  pvisor doctor --check-vm
  pvisor run --rm --network none alpine:3.20 echo hello
  pvisor onboard --demo
  pvisor run -it --rm alpine:3.20 sh

Run 'pvisor COMMAND --help' for more information on a command.";

fn root_command_groups(command: &clap::Command) -> String {
    const COMMON: &[&str] = &[
        "run", "exec", "ps", "build", "pull", "images", "version", "info",
    ];
    let mut management = Vec::new();
    let mut docker = Vec::new();
    let mut changes = Vec::new();
    let mut state = Vec::new();
    let mut integrations = Vec::new();
    let mut infrastructure = Vec::new();
    let mut agents = Vec::new();
    for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        let group = match sub.get_name() {
            name if COMMON.contains(&name) => continue,
            "apply" | "drop" | "review" | "history" => &mut changes,
            "checkpoint" | "fork" | "resume" | "status" | "suspend" => &mut state,
            "daemon" | "doctor" => &mut infrastructure,
            "onboard" | "agent" => &mut agents,
            "help" => &mut docker,
            name if docker::DockerCommand::has_subcommand(name) => {
                if sub.has_subcommands() {
                    &mut management
                } else {
                    &mut docker
                }
            }
            _ => &mut integrations,
        };
        group.push(sub);
    }
    let common = COMMON
        .iter()
        .filter_map(|name| command.find_subcommand(*name))
        .filter(|sub| !sub.is_hide_set())
        .collect();
    let mut groups = vec![crate::help::command_list("Common Commands", common)];
    for (heading, mut commands) in [
        ("Management Commands", management),
        ("Commands", docker),
        ("Coding agents", agents),
        ("Core changes", changes),
        ("State management", state),
        ("Optional integrations", integrations),
        ("Infrastructure", infrastructure),
    ] {
        if !commands.is_empty() {
            commands.sort_by_key(|command| command.get_name());
            groups.push(crate::help::command_list(heading, commands));
        }
    }
    let groups = groups.join("\n\n");
    let launch = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "Use run IMAGE for a VM, or run @host to stage edits without a VM.\n\
         pvisor -- COMMAND runs as pvisor run @root COMMAND (KVM, network off).\n\
         @root stages writes but can read host files, including credentials."
    } else if cfg!(target_os = "linux") {
        "Use run IMAGE for a VM, or run @host to stage edits without a VM."
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "Use run IMAGE to start a container in a VM. For a staged VM workspace, see pvisor run --help."
    } else {
        "Use run IMAGE to start a container in a VM."
    };
    format!(
        "First run: pvisor doctor --check-vm (no image download or guest boot)\n\
         From Docker: no Docker daemon required. Check supported flags with pvisor COMMAND --help.\n\n\
         {groups}\n\n{launch}\nUse ps -a to find a container by name or ID, including after exit.\nBy default, run --config FILE runs on the host and writes directly to the workspace."
    )
}

fn root_command(mut command: clap::Command) -> anyhow::Result<clap::Command> {
    for (_, manifest) in companions::discover()? {
        command = command.subcommand(clap::Command::new(manifest.name).about(manifest.description));
    }
    command.build();
    let groups = root_command_groups(&command);
    Ok(command
        .help_template("{usage-heading}  {usage}\n\n{about-with-newline}\n{before-help}Global Options:\n{options}{after-help}")
        .before_help(groups)
        .after_help(ROOT_EXAMPLES))
}

pub(crate) fn normalize_command(mut args: Vec<OsString>) -> Vec<OsString> {
    if args.get(1).is_some_and(|arg| arg == "--") {
        // Keep everything after the separator literal, including target-like names.
        args[1] = HOST_ROOT_SELECTOR.into();
        args.insert(1, "run".into());
    }
    args
}

fn task_config_hint(error: &clap::Error) -> Option<&'static str> {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    if error.kind() != ErrorKind::UnknownArgument {
        return None;
    }
    let ContextValue::String(arg) = error.get(ContextKind::InvalidArg)? else {
        return None;
    };
    match arg.split('=').next()? {
        "--session" | "--executor" => Some("run.executor ('host' or 'vm')"),
        "--gateway-route" => Some("[[gateway.routes]] with gateway.mode = 'route'"),
        "--gateway-level" | "--gateway-debug" => {
            Some("gateway.mode = 'route' for routing without recording model conversations")
        }
        "--overlaynet-rule" | "--overlaynet-policy" => {
            Some("[overlaynet] and [[overlaynet.rules]]")
        }
        "--vm-ram-compression"
        | "--vm-cold-ram-compression"
        | "--vm-ram-dedup"
        | "--vm-node-socket"
        | "--vm-snapshot-filesystem-pool" => Some("[vm] with run.executor = 'vm'"),
        "--container-mount"
        | "--container-image"
        | "--container-rootfs"
        | "--container-runtime"
        | "--container-network"
        | "--container-platform"
        | "--container-user"
        | "--container-workdir"
        | "--container-read-only-rootfs" => Some(
            "run.executor = 'vm' for a VM or use pvisor run IMAGE; native OCI execution is retired",
        ),
        _ => None,
    }
}

fn reject_mixed_capabilities() -> anyhow::Result<()> {
    eprintln!("error: --capabilities must be used alone");
    finish(125);
    Ok(())
}

pub(crate) fn main() -> anyhow::Result<()> {
    let startup_entry = (std::env::var("PVISOR_STARTUP_PROFILE").as_deref() == Ok("1"))
        .then(std::time::Instant::now);
    let mut args: Vec<_> = std::env::args_os().collect();
    if pvisor::docker::internal_if_requested(&args)? {
        return Ok(());
    }
    if host::owner::internal_if_requested(&args)? {
        return Ok(());
    }
    pvisor::diagnostics::init_inherited();
    crate::options::init_output();
    match pvisor::sandbox::run_internal_if_requested(&args) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(error) => {
            eprintln!("pVisor local sandbox setup failed: {error:#}");
            std::process::exit(pvisor::sandbox::SANDBOX_SETUP_EXIT_CODE);
        }
    }

    if pvisor::run_krun_internal_if_requested()? {
        return Ok(());
    }
    let core = Cli::command().subcommand_required(false);
    if args.len() > 2 && args[1] == "--capabilities" {
        return reject_mixed_capabilities();
    }
    if args.len() <= 1 {
        crate::help::prepare(root_command(core)?).print_help()?;
        return Ok(());
    }
    anyhow::ensure!(
        !matches!(&args[1..], [separator] if separator == "--"),
        "pvisor -- requires a command; use pvisor run -it @root for a VM shell"
    );
    crate::help::normalize(&core, &mut args);
    companions::dispatch_if_installed(&args[1..])?;

    let args = normalize_command(args);
    let mut command = parser_for(core, &args[1..])?;
    if let [group] = &args[1..]
        && let Some(group) = command.find_subcommand_mut(group)
        && group.has_subcommands()
        && docker::DockerCommand::has_subcommand(group.get_name())
    {
        eprint!("{}", group.render_help());
        return Ok(());
    }
    let matches = match command.try_get_matches_from_mut(args.iter()) {
        Ok(matches) => matches,
        Err(error) => return report_parse_error(error, &command, &args[1..]),
    };
    if matches.get_flag("capabilities") {
        println!("{}", serde_json::to_string(&capabilities(&command))?);
        return Ok(());
    }
    let parsed = Cli::from_arg_matches(&matches)?.command;
    let target_run = matches!(&parsed, Command::Container(cmd) if cmd.failure_exit_code() == 125);
    match resolve_inputs(parsed, &command, &matches, &args) {
        Err(error) if target_run => {
            eprintln!("pvisor: {error:#}");
            finish(125);
            Ok(())
        }
        result => dispatch(result?, startup_entry),
    }
}

fn resolve_inputs(
    parsed: Command,
    mut command: &clap::Command,
    mut matches: &clap::ArgMatches,
    argv: &[OsString],
) -> anyhow::Result<Command> {
    while let Some((name, child)) = matches.subcommand() {
        command = command
            .find_subcommand(name)
            .context("missing command definition")?;
        matches = child;
    }
    match parsed {
        Command::Task(_) => {
            args::TaskArgs::validate_spec_options(command, matches)?;
            Ok(parsed)
        }
        Command::Container(docker::DockerCommand::Run(run)) => {
            run.resolve_input(command, matches, argv, false)
        }
        Command::Container(docker::DockerCommand::Container {
            command: docker::ContainerCommand::Run(run),
        }) => run.resolve_input(command, matches, argv, true),
        _ => Ok(parsed),
    }
}

// Parser support, not a claim about the host's isolation or VM readiness.
#[derive(serde::Serialize)]
struct CliCapabilities {
    schema_version: u32,
    operation: &'static str,
    task: Vec<String>,
    run: Vec<String>,
    run_config_only: Vec<String>,
    review: Vec<String>,
    history: Vec<String>,
    inspect: Vec<String>,
    drop: Vec<String>,
    apply: Vec<String>,
    // Earlier schema-1 parsers accept both flags, but not in combination.
    apply_diff_json: bool,
    status: Vec<String>,
    exec: Vec<String>,
    exec_stage_path: bool,
}

fn capabilities(core: &clap::Command) -> CliCapabilities {
    fn flags<'a>(args: impl Iterator<Item = &'a clap::Arg>) -> Vec<String> {
        args.filter(|arg| !arg.is_hide_set() && arg.get_long() != Some("help"))
            .flat_map(|arg| {
                arg.get_long()
                    .into_iter()
                    .chain(arg.get_visible_aliases().unwrap_or_default())
            })
            .map(|flag| format!("--{flag}"))
            .collect()
    }
    let options = |name: &str| {
        core.find_subcommand(name)
            .into_iter()
            .flat_map(clap::Command::get_arguments)
    };
    let overrides = core
        .find_subcommand("run")
        .into_iter()
        .flat_map(args::FileOptions::override_ids)
        .collect::<Vec<_>>();
    CliCapabilities {
        schema_version: 1,
        operation: "capabilities",
        task: flags(options("spawn")),
        run: flags(options("run")),
        run_config_only: flags(options("run").filter(|arg| overrides.contains(&arg.get_id()))),
        review: flags(options("review")),
        history: flags(options("history")),
        inspect: flags(options("inspect")),
        drop: flags(options("drop")),
        apply: flags(options("apply")),
        apply_diff_json: true,
        status: flags(options("status")),
        exec: flags(options("exec")),
        exec_stage_path: true,
    }
}

fn parser_for(core: clap::Command, args: &[OsString]) -> anyhow::Result<clap::Command> {
    let help = |arg: &OsString| arg == "--help" || arg == "-h" || arg == "help";
    if args.first().is_some_and(help) {
        return Ok(crate::help::prepare(root_command(core)?));
    }
    let bare_group = matches!(args, [name] if core.find_subcommand(name).is_some_and(clap::Command::has_subcommands));
    if bare_group || crate::help::options(args).iter().any(help) {
        Ok(crate::help::prepare(core))
    } else {
        Ok(core)
    }
}

fn report_parse_error(
    error: clap::Error,
    command: &clap::Command,
    args: &[OsString],
) -> anyhow::Result<()> {
    if !error.use_stderr() {
        error.exit();
    }
    let options = crate::help::options(args);
    if let Some(flag) = options.first().and_then(|arg| arg.to_str())
        && let Some(name) = flag
            .strip_prefix("--")
            .and_then(|flag| flag.split('=').next())
        && (task_config_hint(&error).is_some()
            || command.find_subcommand("spawn").is_some_and(|task| {
                task.get_arguments().any(|arg| {
                    arg.get_long() == Some(name)
                        || arg
                            .get_all_aliases()
                            .is_some_and(|aliases| aliases.contains(&name))
                })
            }))
    {
        eprintln!(
            "Use pvisor run --config FILE or pvisor run --spec FILE --result-file FILE. Plain Host tasks write directly."
        );
    }
    if options.first().is_some_and(|name| name == "apply")
        && options.iter().any(|arg| arg == "--json")
    {
        apply::render_error(
            true,
            options.iter().any(|arg| arg == "--dry-run"),
            &error.to_string(),
        );
        finish(if crate::options::unknown_option(&error) {
            125
        } else {
            2
        });
        return Ok(());
    }
    if matches!(error.get(clap::error::ContextKind::InvalidArg),
        Some(clap::error::ContextValue::String(flag)) if flag == "--capabilities")
    {
        return reject_mixed_capabilities();
    }
    let docker_run = matches!(options, [name, ..] if name == "run")
        || matches!(options, [group, name, ..] if group == "container" && name == "run");
    if (docker_run || options.first().is_some_and(|name| name == "spawn"))
        && let Some(section) = task_config_hint(&error)
    {
        eprintln!("Use pvisor run --config FILE. In TOML, configure {section}.");
    }
    if crate::help::docker_diagnostic(&error, command, options) {
        finish(if docker_run || crate::options::unknown_option(&error) {
            125
        } else {
            2
        });
        return Ok(());
    }
    if docker_run {
        error.print()?;
        finish(125);
        return Ok(());
    }
    crate::options::exit(error)
}

fn mark_session_start(startup_entry: Option<std::time::Instant>) {
    if let Some(entry) = startup_entry {
        let duration = entry.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        let record = serde_json::json!({
            "schema": 1, "pid": std::process::id(), "role": "frontend",
            "clock": "host_monotonic_process_relative", "epoch": "cli-entry",
            "stage": "cli.entry_to_parsed", "start_ns": 0, "end_ns": duration,
            "duration_ns": duration, "outcome": "ok",
        });
        pvisor::diagnostics::diagnostic(format_args!("pvisor-startup-profile {record}"));
    }
    pvisor::startup_mark("process.entry");
    pvisor::startup_mark("cli.parsed");
}

fn dispatch(command: Command, startup_entry: Option<std::time::Instant>) -> anyhow::Result<()> {
    if !matches!(
        command,
        Command::Doctor(_) | Command::Container(_) | Command::Daemon(_)
    ) {
        mark_session_start(startup_entry);
    }
    if let Some(live) = live_vm::vm_request(&command)? {
        finish(Frontend::new()?.call_vm(live)?);
        return Ok(());
    }
    let request = match command {
        Command::Onboard { demo } => return crate::doctor::onboard(demo),
        Command::Doctor(args) => {
            finish(crate::doctor::print(args)?);
            return Ok(());
        }
        Command::Daemon(args) => return crate::daemon::dispatch(*args),
        Command::Task(task) => SessionCommand::Run(task),
        Command::Container(command) => {
            let failure_code = command.failure_exit_code();
            match docker::run(command) {
                Ok(code) => finish(code),
                Err(error) => {
                    eprintln!("pvisor: {error:#}");
                    finish(failure_code);
                }
            }
            return Ok(());
        }
        Command::Apply(args) => {
            finish(apply::run(args));
            return Ok(());
        }
        Command::Fork(args) => SessionCommand::Fork(args),
        Command::Drop(args) => SessionCommand::Drop(args),
        Command::Status(args) => SessionCommand::Status(args.args),
        Command::Review(mut args) => {
            crate::session::stage_source::take_version(&mut args.selector, &mut args.at)?;
            anyhow::ensure!(
                args.at.is_none()
                    || !(args.history
                        || args.checkpoint.is_some()
                        || args.from.is_some()
                        || args.details),
                "SOURCE@VERSION conflicts with --history, --checkpoint, --from/--to and --details"
            );
            if let Some((from, to)) = args.at.as_deref().and_then(|s| s.split_once("..")) {
                args.from = Some(from.into());
                args.to = Some(to.into());
                args.at = None;
            }
            SessionCommand::Review(args)
        }
        Command::History(mut args) => {
            if let Some(action) = args.action.take() {
                return review::change_pin(action);
            }
            SessionCommand::Review(args.into())
        }
        Command::Checkpoint(args) => SessionCommand::Checkpoint(args),
        Command::Suspend(args) => SessionCommand::Suspend(args.args),
        Command::Resume(args) => SessionCommand::Resume(args.args),
    };
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    match &request {
        SessionCommand::Review(args) if review::live_versions(args)? => return Ok(()),
        SessionCommand::Status(args) if status::live_image(args)? => return Ok(()),
        _ => {}
    }
    finish(Frontend::new()?.call(request)?);
    Ok(())
}

fn finish(code: i32) {
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod parser_tests {
    use super::*;

    #[test]
    fn private_dispatch_only_inspects_the_first_argument() {
        use std::ffi::OsString;
        let marker = "--pvisor-internal-docker-vm";
        let args = ["pvisor", "run", "alpine", marker, "__pvisor-sandbox-exec"].map(OsString::from);
        assert!(!pvisor::docker::internal_if_requested(&args).unwrap());
        assert!(!pvisor::sandbox::run_internal_if_requested(&args).unwrap());
        let malformed = ["pvisor", marker].map(OsString::from);
        assert!(pvisor::docker::internal_if_requested(&malformed).is_err());
    }

    #[test]
    fn help_normalization_stops_at_the_workload_boundary() {
        let command = Cli::command();
        for words in [
            "pvisor run alpine help --help",
            "pvisor run @host help --help",
            "pvisor container exec web help -h",
            "pvisor spawn -- help --help",
            "pvisor -- help --help",
        ] {
            let mut args: Vec<_> = words.split_whitespace().map(OsString::from).collect();
            let original = args.clone();
            crate::help::normalize(&command, &mut args);
            assert_eq!(args, original);
        }
    }

    #[test]
    fn capabilities_report_parser_support_without_running_doctor() {
        let schema = serde_json::to_value(capabilities(&Cli::command())).unwrap();
        assert_eq!(schema["schema_version"], 1);
        assert_eq!(schema["operation"], "capabilities");
        assert_eq!(schema["apply_diff_json"], true);
        assert_eq!(schema["exec_stage_path"], true);
        for key in ["run", "task", "exec"] {
            assert!(
                !schema[key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item == "--session")
            );
        }
        for (name, flag) in [
            ("task", "--overlaynet-deny-all"),
            ("run", "--config"),
            ("run", "--rootfs"),
            ("run", "--memory"),
            ("run", "--stage"),
            ("run", "--mount"),
            ("inspect", "--files"),
            ("review", "--json"),
            ("drop", "--reviewed"),
            ("run", "--spec"),
            ("run", "--workspace-from"),
            ("run", "--versioned"),
            ("history", "--applied"),
            ("history", "--pinned"),
            ("run", "--overlaynet-deny-all"),
            ("run_config_only", "--overlaynet-deny-all"),
            ("run_config_only", "--rootfs"),
            ("status", "--lifecycle"),
            ("status", "--store"),
            ("apply", "--approved"),
            ("apply", "--diff"),
            ("exec", "--interactive"),
        ] {
            assert!(
                schema[name]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item == flag)
            );
        }
        for (name, flag) in [
            ("run", "--mem"),
            ("run_config_only", "--network"),
            ("run_config_only", "--workspace-stage"),
            ("task", "--gateway-session-header"),
            ("status", "--vm-socket"),
            ("status", "--review"),
            ("status", "--diff"),
            ("status", "--output-dir"),
            ("apply", "--no-hints"),
            ("apply", "--json-diff"),
        ] {
            assert!(
                !schema[name]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item == flag),
                "{name} {flag}"
            );
        }
    }

    #[test]
    fn config_input_accepts_overrides_in_any_order_without_changing_units_or_argv() {
        for options in [
            ["--config", "demo.toml", "--safe", "--timeout", "30s"],
            ["--timeout", "30s", "--safe", "--config", "demo.toml"],
        ] {
            let argv = ["pvisor", "run"]
                .into_iter()
                .chain(options)
                .chain([
                    "--memory=256MB",
                    "--cpu=3",
                    "--",
                    "sh",
                    "--session",
                    "--config=x",
                    "--",
                    "--help",
                ])
                .map(OsString::from)
                .collect::<Vec<_>>();
            let mut command = Cli::command();
            let matches = command.try_get_matches_from_mut(&argv).unwrap();
            let parsed = Cli::from_arg_matches(&matches).unwrap();
            let Command::Task(task) =
                resolve_inputs(parsed.command, &command, &matches, &argv).unwrap()
            else {
                panic!()
            };
            let task = serde_json::to_value(task).unwrap();
            assert_eq!(task["config"], "demo.toml");
            assert_eq!(task["run"]["safe"], true);
            assert_eq!(task["run"]["timeout"], 30000);
            assert_eq!(task["run"]["memory"], 256000000);
            assert_eq!(task["run"]["cpu"], 3);
            assert_eq!(
                task["command"],
                serde_json::json!(["sh", "--session", "--config=x", "--", "--help"])
            );
        }
    }

    #[test]
    fn run_uses_one_parser_and_never_consumes_workload_options() {
        for target in ["alpine", "@host", "@root"] {
            let args = [
                "pvisor",
                "run",
                target,
                "echo",
                "--config=x",
                "--session",
                "--spec",
                "--help",
            ];
            let matches = Cli::command().try_get_matches_from(args).unwrap();
            let run = matches.subcommand_matches("run").unwrap();
            assert!(!run.contains_id("config") && !run.contains_id("spec"));
            assert_eq!(
                run.get_many::<String>("invocation")
                    .unwrap()
                    .collect::<Vec<_>>(),
                args[2..]
            );
        }
        for args in [
            "run --session --safe -- echo hello",
            "run --name demo --session",
            "container run --session",
            "exec --session t true",
            "kill --session t",
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("pvisor").chain(args.split_whitespace()))
                    .is_err()
            );
        }
    }

    #[test]
    fn live_controls_reject_unrelated_durable_options() {
        for args in [
            "suspend demo --vm-pause --ram-storage compressed",
            "suspend demo --vm-offload --timeout 30s",
            "suspend demo --vm-pause --request-id r1",
            "resume demo --vm-load --eager-ram",
            "resume demo --vm-load --request-id r2",
            "status demo --vm-socket /debug --vm-session-id demo --vm-execution-id e --lifecycle --json",
            "status demo --vm-socket /debug --vm-session-id demo --vm-execution-id e --review",
            "resume demo --vm-socket /debug --vm-session-id demo --vm-execution-id e --vm-load --store /other",
        ] {
            let error =
                Cli::try_parse_from(std::iter::once("pvisor").chain(args.split_whitespace()))
                    .unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{args}: {error}"
            );
        }
    }

    #[test]
    fn task_lookup_accepts_store_and_rejects_obsolete_long_names() {
        for prefix in [
            "review demo",
            "status demo",
            "drop demo",
            "checkpoint list demo",
            "fork demo",
            "resume demo",
            "suspend demo",
            "kill demo",
            "inspect --files demo",
            "export demo --all -o out",
        ] {
            let parse = |option| {
                Cli::try_parse_from(
                    std::iter::once("pvisor")
                        .chain(prefix.split_whitespace())
                        .chain([option, "path"]),
                )
            };
            parse("--store").unwrap();
            for option in ["--output-dir", "--storage"] {
                assert_eq!(
                    parse(option).unwrap_err().kind(),
                    clap::error::ErrorKind::UnknownArgument,
                    "{prefix} {option}"
                );
            }
        }
    }

    #[test]
    fn onboarding_is_builtin_but_agent_commands_are_not() {
        assert!(Cli::try_parse_from(["pvisor", "hello"]).is_err());
        for args in ["onboard", "onboard --demo"] {
            Cli::try_parse_from(std::iter::once("pvisor").chain(args.split_whitespace())).unwrap();
        }
        for args in ["agent codex", "codex --history"] {
            assert!(
                Cli::try_parse_from(std::iter::once("pvisor").chain(args.split_whitespace()))
                    .is_err(),
                "{args}"
            );
        }
    }

    #[test]
    fn public_help_examples_parse_without_running_workloads() {
        fn check(cmd: &clap::Command) {
            for child in cmd
                .get_subcommands()
                .filter(|c| !c.is_hide_set() && c.get_name() != "help")
            {
                let help = child
                    .get_after_help()
                    .unwrap_or_else(|| panic!("missing examples for {}", child.get_name()))
                    .to_string();
                let (_, examples) = help.split_once("Examples:\n").unwrap();
                assert!(!examples.trim().is_empty());
                for example in examples.lines() {
                    let command = example
                        .trim()
                        .strip_prefix("SOURCE=$(")
                        .map(|pipeline| pipeline.strip_suffix(" | jq -r .source)").unwrap())
                        .unwrap_or(example);
                    Cli::try_parse_from(command.split_whitespace())
                        .unwrap_or_else(|err| panic!("{example}: {err}"));
                }
                check(child);
            }
        }
        check(&crate::help::prepare(Cli::command()));
    }

    fn parse(args: &[&str]) -> Cli {
        let command = Cli::command();
        let args = normalize_command(args.iter().map(OsString::from).collect());
        Cli::from_arg_matches(&command.try_get_matches_from(args).unwrap()).unwrap()
    }
    #[test]
    fn unbuilt_parser_preserves_informational_and_session_commands() {
        for (args, expected) in [
            (
                vec!["pvisor", "--help"],
                clap::error::ErrorKind::DisplayHelp,
            ),
            (
                vec!["pvisor", "help", "status"],
                clap::error::ErrorKind::DisplayHelp,
            ),
            (
                vec!["pvisor", "help", "review"],
                clap::error::ErrorKind::DisplayHelp,
            ),
            (
                vec!["pvisor", "--version"],
                clap::error::ErrorKind::DisplayVersion,
            ),
        ] {
            let command = Cli::command();
            let args = normalize_command(args.into_iter().map(OsString::from).collect());
            assert_eq!(
                command.try_get_matches_from(args).unwrap_err().kind(),
                expected
            );
        }
        assert!(matches!(
            parse(&["pvisor", "status", "last", "--json"]).command,
            Command::Status(_)
        ));
        assert!(matches!(
            parse(&["pvisor", "review", "last", "--json"]).command,
            Command::Review(_)
        ));
    }

    #[test]
    fn product_commands_do_not_expose_a_direct_vm_execution_path() {
        let command = Cli::command();
        assert!(command.find_subcommand("vm-run").is_none());
        assert!(
            !root_command(Cli::command())
                .unwrap()
                .render_help()
                .to_string()
                .contains("vm-run")
        );
        for args in [
            vec!["pvisor", "vm-run", "--rootfs", "root", "--", "/probe"],
            vec!["pvisor", "help", "vm-run"],
        ] {
            let normalized = normalize_command(args.into_iter().map(OsString::from).collect());
            assert_ne!(normalized[1], "spawn");
            assert!(command.clone().try_get_matches_from(normalized).is_err());
        }
        assert_eq!(parse_task(&["spawn", "--", "vm-run"]).command, ["vm-run"]);
    }

    #[test]
    fn container_commands_precede_default_spawn_and_keep_workload_flags_literal() {
        for args in [
            vec!["pvisor", "run", "alpine", "echo", "--feature", "guest-only"],
            vec!["pvisor", "pull", "alpine"],
            vec![
                "pvisor",
                "exec",
                "container",
                "echo",
                "--feature",
                "guest-only",
            ],
            vec!["pvisor", "images"],
            vec!["pvisor", "rmi", "alpine"],
            vec!["pvisor", "ps"],
            vec!["pvisor", "start", "container"],
            vec!["pvisor", "stop", "container"],
            vec!["pvisor", "rm", "container"],
            vec!["pvisor", "logs", "container"],
        ] {
            let parsed = parse(&args);
            assert!(matches!(parsed.command, Command::Container(_)), "{args:?}");
        }
        assert_eq!(parse_task(&["spawn", "--", "pull"]).command, ["pull"]);
    }

    #[test]
    fn bare_command_is_exactly_an_offline_root_container() {
        for workload in [
            vec!["/bin/echo", "--rm", "--", "two words"],
            vec!["run", "@host"],
            vec!["@host", "--network", "bridge"],
            vec!["stage", "--help"],
            vec!["help", "--help"],
            vec!["echo", "--feature", "guest-only"],
        ] {
            let short = [&["pvisor", "--"][..], &workload].concat();
            let full = [&["pvisor", "run", "@root"][..], &workload].concat();
            let normalize =
                |args: &[&str]| normalize_command(args.iter().map(OsString::from).collect());
            assert_eq!(normalize(&short), normalize(&full));
            assert!(matches!(
                parse(&short).command,
                Command::Container(docker::DockerCommand::Run(_))
            ));
        }
    }

    #[rstest::rstest]
    #[case::explicit(&["pvisor", "spawn"])]
    #[case::run_spec(&["pvisor", "run"])]
    fn prepared_spec_rejects_execution_overrides(#[case] entry: &[&str]) {
        let spec = [
            "--spec",
            "absent.json",
            "--result-file",
            "result.json",
            "--stage",
            "stage",
        ];
        let reject = |options: &[&str], expected: &str| {
            let args: Vec<_> = [entry, &spec, options]
                .concat()
                .into_iter()
                .map(OsString::from)
                .collect();
            let mut command = Cli::command();
            let matches = command.try_get_matches_from_mut(&args).unwrap();
            let parsed = Cli::from_arg_matches(&matches).unwrap();
            let error = resolve_inputs(parsed.command, &command, &matches, &args)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("--spec") && error.contains(expected),
                "{args:?}: {error}"
            );
            assert!(!error.contains("absent.json"), "{args:?}: {error}");
        };
        let overrides: &[&[&str]] = &[
            &["--timeout=30s"],
            &["--cpu", "2"],
            &["--max-processes", "8"],
            &["--max-cpu-time", "2s"],
            &["--max-open-files", "32"],
            &["--max-file-size", "8MiB"],
            &["--strict"],
            &["--stdio", "capture"],
            &["--name", "other"],
            &["--pass-env", "PATH"],
            &["--clear-pass-env"],
            &["--no-agent-defaults"],
            &["--safe"],
            &["--filesystem", "sandbox"],
            &["--vm"],
            &["--vm-ram-backing", "guest.ram"],
            &["--access", "secret:deny"],
            &["--overlaynet", "off"],
            &["--gateway-mode", "off"],
        ];
        for &options in overrides {
            let flag = options[0].split('=').next().unwrap();
            reject(options, &format!("cannot override {flag}"));
        }
        reject(&["--mem", "256MiB"], "cannot override --memory");
        reject(&["--config", "run.toml"], "mutually exclusive");
        reject(&["--", "true"], "a command cannot be combined");
    }

    #[test]
    fn run_spec_preserves_literal_workload_and_rejects_it() {
        let mut command = Cli::command();
        let args = [
            "pvisor", "run", "--spec", "run.json", "--", "run", "--", "--help",
        ]
        .map(OsString::from)
        .to_vec();
        let matches = command.try_get_matches_from_mut(&args).unwrap();
        let parsed = Cli::from_arg_matches(&matches).unwrap();
        assert!(
            resolve_inputs(parsed.command, &command, &matches, &args)
                .unwrap_err()
                .to_string()
                .contains("a command")
        );
        assert_eq!(
            matches
                .subcommand_matches("run")
                .unwrap()
                .get_many::<String>("invocation")
                .unwrap()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["run", "--", "--help"]
        );
    }

    #[test]
    fn root_session_options_never_select_host_execution() {
        let command = Cli::command();
        for args in [
            vec![
                "pvisor", "--name", "smoke", "--stdio", "capture", "--", "true",
            ],
            vec!["pvisor", "--timeout", "100ms", "--", "sleep", "10"],
            vec!["pvisor", "--config", "./pvisor.toml"],
            vec![
                "pvisor",
                "--spec",
                "./run-spec.json",
                "--result-file",
                "./result.json",
                "--stage",
                "./stage",
            ],
            vec!["pvisor", "unknown-command", "--", "true"],
            vec!["pvisor", "--config", "./docker", "images"],
            vec![
                "pvisor", "--config", "./docker", "run", "image", "--", "true",
            ],
            vec!["pvisor", "--name", "smoke", "unknown-command"],
            vec!["pvisor", "--unknown-option", "--", "true"],
        ] {
            let normalized = normalize_command(args.iter().map(OsString::from).collect());
            assert_ne!(normalized[1], "spawn", "{args:?}");
            assert!(
                command.clone().try_get_matches_from(normalized).is_err(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn root_help_only_offers_host_targets_on_linux() {
        let help = root_command(Cli::command())
            .unwrap()
            .render_help()
            .to_string();
        assert!(
            help.contains("By default, run --config FILE runs on the host and writes directly")
        );
        assert!(!help.contains("spawn"));
        assert_eq!(
            help.contains("pvisor -- COMMAND runs as pvisor run @root COMMAND"),
            cfg!(all(target_os = "linux", target_arch = "x86_64"))
        );
        assert_eq!(
            help.contains("run @host to stage edits"),
            cfg!(target_os = "linux")
        );
        assert!(!help.contains("Session"));
        assert!(help.contains("ps -a"));
        assert_eq!(
            help.contains(
                "pvisor review edit --diff\n  pvisor apply edit --path hello.txt --dry-run"
            ),
            cfg!(target_os = "linux")
        );
        assert_eq!(
            help.contains("pvisor run -it --name experiment @root /bin/sh"),
            cfg!(target_os = "linux")
        );
        assert_eq!(
            help.contains("pvisor run --network none --name edit @host"),
            cfg!(target_os = "linux")
        );
    }

    fn parse_task(args: &[&str]) -> args::TaskArgs {
        let Command::Task(task) =
            Cli::try_parse_from(std::iter::once("pvisor").chain(args.iter().copied()))
                .unwrap()
                .command
        else {
            panic!("expected spawn");
        };
        *task
    }

    #[test]
    fn spawn_preserves_literal_workload_options() {
        for args in [
            &["--", "stage"][..],
            &["echo", "stage"],
            &["--", "echo", "--feature", "guest-only"],
        ] {
            let run = parse_task(&[&["spawn"][..], args].concat());
            let value = serde_json::to_value(host::SessionCommand::Run(Box::new(run))).unwrap();
            assert!(value["args"].get("features").is_none());
            let expected = args.strip_prefix(&["--"]).unwrap_or(args);
            assert_eq!(value["args"]["command"], serde_json::json!(expected));
            let roundtrip: host::SessionCommand = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(roundtrip).unwrap(), value);
        }
    }

    #[test]
    fn extensions_are_not_implicit_workloads() {
        for name in [
            "custom-extension",
            "unsupported-docker-command",
            "/bin/echo",
        ] {
            assert_eq!(
                Cli::try_parse_from(["pvisor", name]).unwrap_err().kind(),
                clap::error::ErrorKind::InvalidSubcommand
            );
        }
        assert_eq!(
            normalize_command(vec!["pvisor".into(), "replay".into(), "--help".into()],)[1],
            "replay"
        );
    }
}
