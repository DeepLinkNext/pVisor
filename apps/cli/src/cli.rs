//! Unix command parsing and dispatch to built-in commands and installed companions.
use crate::container_args::HOST_ROOT_SELECTOR;
use crate::host::{SessionCommand, frontend::Frontend};
use crate::session::{apply, args, checkpoint, export, fork, live_vm, review, status};
use crate::{companions, docker, host};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::ffi::OsString;

pub(crate) const COMMAND_HELP: &str =
    "{about-with-newline}\n{usage-heading}\n  {usage}\n\n{all-args}{after-help}";

#[derive(Debug, Parser)]
#[command(
    name = "pvisor",
    version,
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
    /// Choose a coding agent.
    #[command(subcommand)]
    Agent(crate::agent::Provider),
    /// Open native Codex in a VM, or give host Codex a staged task.
    Codex(crate::codex::Args),
    #[command(flatten)]
    Container(docker::DockerCommand),
    /// Manage optional node-local services and serve VM sandboxes.
    Daemon(Box<crate::daemon::Args>),
    #[command(
        about = args::RUN_COMMAND_ABOUT,
        long_about = args::RUN_COMMAND_LONG_ABOUT,
        before_help = SPAWN_INTRO
    )]
    Spawn(Box<args::TaskArgs>),
    /// Preview or apply selected staged changes.
    #[command(
        long_about = "Apply selected staged changes. SOURCE is required: a container name or ID, task ID, stage directory, or workspace selector (including last). Use --mount to select among staged binds. Upper directories and internal stage paths are not apply sources.\n\nExplicit --path, --include or --all executes without prompting. --all permits --exclude, but not --path or --include. Exclusions alone require --interactive. With no selection, a picker opens only when both stdin and stdout are terminals; otherwise selection is required.\n\nUse --dry-run for a read-only plan, optionally with --diff for bounded text diffs. --json requires an explicit positive selection and never opens a picker. --interactive conflicts with --dry-run and --json.\n\nOrdinary apply is project-scoped. --rootfs explicitly requests privileged system changes; it is not an atomic system upgrade. Exit codes: 0 success, 1 execution/service error, 2 invalid arguments, 3 blocked, 125 unknown option, 130 quit."
    )]
    Apply(apply::ApplyArgs),
    /// Discard pending changes without removing the container.
    #[command(
        long_about = "Discard all remaining changes in the selected stage, including environment changes outside the project. Terminal input prompts by default; Enter cancels. Use -i to require a terminal. Scripts should use --reviewed ID: without it, non-terminal input or --json discards immediately. Use --mount for a specific staged bind. Drop cannot restore discarded files, undo accepted writes or reverse external effects. To confirm discard and release one stopped @host or @root name together, use pvisor rm -i NAME."
    )]
    Drop(status::SelectArgs),
    /// Show task status and execution evidence.
    Status(status::StatusCommandArgs),
    /// Review staged changes and execution evidence.
    Review(review::ReviewArgs),
    /// Export a stopped container as tar or selected project results.
    #[command(long_about = export::EXPORT_LONG_ABOUT)]
    Export(export::ExportArgs),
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
const SPAWN_INTRO: &str = "Prefer pvisor run for containers. On Apple Silicon, use spawn --vm to review edits in a VM workspace.
Try this in a fresh empty directory, one command at a time:
  mkdir agent-demo && cd agent-demo && pwd
  pvisor spawn --vm --rootfs image=alpine:3.20 --stage ../stage-vm --overlaynet off -- sh -ec 'echo useful > result.txt; echo temporary > scratch.txt'
  pvisor review ../stage-vm --diff
  pvisor apply ../stage-vm -i --path result.txt
Press d to preview. Check the directory and result.txt before y, or quit with q.
  cat result.txt
  pvisor drop -i ../stage-vm
Confirm only if the remaining list contains just scratch.txt. Enter cancels.

Planned for retirement: spawn. Keep --vm here. Plain spawn writes directly to the host.";

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
const SPAWN_INTRO: &str = "Planned for retirement. Existing experiments can keep using spawn. Prefer pvisor run for new workloads.";

#[cfg(target_os = "linux")]
const ROOT_EXAMPLES: &str = "Examples:
  pvisor doctor
  pvisor onboard
  pvisor agent codex
  pvisor run --network none --name edit @host sh -c 'echo hello > hello.txt'
  pvisor review edit --diff
  pvisor apply edit --path hello.txt --dry-run
  pvisor run --rm alpine:3.20 echo hello
  pvisor run -it --name experiment @root /bin/sh
  pvisor review experiment --diff
  pvisor apply experiment --path src --dry-run

Use pvisor help COMMAND for command details.";

#[cfg(not(target_os = "linux"))]
const ROOT_EXAMPLES: &str = "Examples:
  pvisor doctor
  pvisor onboard
  pvisor agent codex
  pvisor run --rm alpine:3.20 echo hello
  pvisor run -it --rm alpine:3.20 sh

Use pvisor help COMMAND for command details.";

fn root_command_groups(command: &clap::Command) -> String {
    let mut docker = Vec::new();
    let mut changes = Vec::new();
    let mut state = Vec::new();
    let mut integrations = Vec::new();
    let mut infrastructure = Vec::new();
    let mut agents = Vec::new();
    let mut legacy = Vec::new();
    for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        let group = match sub.get_name() {
            "apply" | "drop" | "review" => &mut changes,
            "checkpoint" | "fork" | "resume" | "status" | "suspend" => &mut state,
            "daemon" | "doctor" => &mut infrastructure,
            "codex" | "onboard" | "agent" => &mut agents,
            "spawn" => &mut legacy,
            "export" | "help" => &mut docker,
            name if docker::DockerCommand::has_subcommand(name) => &mut docker,
            _ => &mut integrations,
        };
        group.push(sub);
    }
    let groups = [
        ("Docker-compatible Commands", docker),
        ("Coding agents", agents),
        ("Core changes", changes),
        ("State management", state),
        ("Optional integrations", integrations),
        ("Infrastructure", infrastructure),
        ("Legacy entry points", legacy),
    ]
    .into_iter()
    .filter(|(_, commands)| !commands.is_empty())
    .map(|(heading, commands)| crate::help::command_list(heading, commands))
    .collect::<Vec<_>>()
    .join("\n\n");
    let launch = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "Use run IMAGE for a VM, or run @host to stage edits without a VM.\n\
         pvisor -- COMMAND runs as pvisor run @root COMMAND (KVM, network off).\n\
         @root stages writes but can read host files, including credentials."
    } else if cfg!(target_os = "linux") {
        "Use run IMAGE for a VM, or run @host to stage edits without a VM."
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "Use run IMAGE to start a container in a VM. For a staged VM workspace, see pvisor help spawn."
    } else {
        "Use run IMAGE to start a container in a VM."
    };
    format!(
        "Get started:\n  pvisor onboard\n  pvisor agent codex\n  pvisor codex \"Fix the failing tests\"\n\n{launch}\nUse ps -a to find a container by name or ID, including after exit.\nBy default, spawn runs on the host and writes directly to the workspace.\n\n{groups}"
    )
}

fn root_command(mut command: clap::Command) -> anyhow::Result<clap::Command> {
    for (_, manifest) in companions::discover()? {
        command = command.subcommand(clap::Command::new(manifest.name).about(manifest.description));
    }
    command.build();
    let groups = root_command_groups(&command);
    Ok(command
        .help_template("{about-with-newline}\n{usage-heading}\n  {usage}\n\n{before-help}Options:\n{options}{after-help}")
        .before_help(groups)
        .after_help(ROOT_EXAMPLES))
}

fn task_selector(args: &[OsString]) -> bool {
    matches!(args, [command, selector, ..] if command == "run"
        && selector.to_str().is_some_and(|flag| flag == "--session"
            || matches!(flag.split('=').next(), Some("--config" | "--spec"))))
}

fn normalize_builtin(
    args: &mut Vec<OsString>,
    command: &mut clap::Command,
) -> Option<clap::ArgMatches> {
    // Select the task grammar only at the command boundary. Everything
    // following an image, @host or @root belongs to the workload.
    if task_selector(&args[1..]) {
        if args[2] == "--session" {
            args.remove(2);
        }
        args[1] = "spawn".into();
        return None;
    }
    if args.get(1).is_some_and(|arg| arg == "--") {
        // Keep everything after the separator literal, including target-like names.
        args[1] = HOST_ROOT_SELECTOR.into();
        args.insert(1, "run".into());
        return None;
    }
    let first = args.get(1)?.to_str()?;
    if !first.starts_with('-') || matches!(first, "-h" | "--help" | "-V" | "--version") {
        return None;
    }

    // An implicit spawn may only consume a workload after the explicit separator.
    args.insert(1, "spawn".into());
    let matches = command
        .try_get_matches_from_mut(args.iter())
        .ok()
        .filter(|root| {
            let Some(spawn) = root.subcommand_matches("spawn") else {
                return false;
            };
            let separator = args.iter().position(|arg| arg == "--");
            let workload = separator.map_or(&[][..], |i| &args[i + 1..]);
            (separator.is_some() || spawn.contains_id("config") || spawn.contains_id("spec"))
                && spawn
                    .get_raw("command")
                    .into_iter()
                    .flatten()
                    .eq(workload.iter().map(OsString::as_os_str))
        });
    if matches.is_none() {
        args.remove(1);
    }
    matches
}

#[cfg(test)]
pub(crate) fn normalize_command(mut args: Vec<OsString>, command: &clap::Command) -> Vec<OsString> {
    normalize_builtin(&mut args, &mut command.clone());
    args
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
    let core = Cli::command();
    if matches!(&args[1..], [flag] if flag == "--session-contract") {
        println!("{}", serde_json::to_string(&session_contract(&core))?);
        return Ok(());
    }
    if args.len() <= 1 {
        root_command(core)?.print_help()?;
        return Ok(());
    }
    anyhow::ensure!(
        !matches!(&args[1..], [separator] if separator == "--"),
        "pvisor -- requires a command; use pvisor run -it @root for a VM shell"
    );
    crate::help::normalize(&core, &mut args);
    companions::dispatch_if_installed(&args[1..])?;

    let mut command = parser_for(core, &args[1..])?;
    let matches = match normalize_builtin(&mut args, &mut command) {
        Some(matches) => matches,
        None => match command.try_get_matches_from_mut(args.iter()) {
            Ok(matches) => matches,
            Err(error) => return report_parse_error(error, &args[1..]),
        },
    };
    let parsed = Cli::from_arg_matches(&matches)?;
    if let Command::Spawn(run) = &parsed.command {
        run.validate_spec_options(&command, &matches)?;
    }
    dispatch(parsed, startup_entry)
}

// Parser support, not a claim about the host's isolation or VM readiness.
#[derive(serde::Serialize)]
struct SessionContract {
    schema_version: u32,
    operation: &'static str,
    task: Vec<String>,
    run: Vec<String>,
    apply: Vec<String>,
    status: Vec<String>,
    exec: Vec<String>,
}

fn session_contract(core: &clap::Command) -> SessionContract {
    let flags = |name: &str| {
        core.find_subcommand(name)
            .into_iter()
            .flat_map(|command| command.get_arguments())
            .filter_map(|arg| arg.get_long())
            .map(|flag| format!("--{flag}"))
            .collect::<Vec<_>>()
    };
    SessionContract {
        schema_version: 1,
        operation: "session_contract",
        task: flags("spawn"),
        run: flags("run"),
        apply: flags("apply"),
        status: flags("status"),
        exec: flags("exec"),
    }
}

fn parser_for(core: clap::Command, args: &[OsString]) -> anyhow::Result<clap::Command> {
    let core = if task_selector(args) {
        core.mut_subcommand("spawn", |task| {
            task.bin_name("pvisor run --session")
                .override_usage("pvisor run --session [OPTIONS] [COMMAND]...")
                .before_help(None)
        })
    } else {
        core
    };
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

fn report_parse_error(error: clap::Error, args: &[OsString]) -> anyhow::Result<()> {
    if !error.use_stderr() {
        error.exit();
    }
    let options = crate::help::options(args);
    if options.first().is_some_and(|name| name == "apply")
        && options.iter().any(|arg| arg == "--json")
    {
        let mut message = error.to_string();
        if error.kind() == clap::error::ErrorKind::ArgumentConflict
            && options.iter().any(|arg| arg == "--diff")
        {
            message.push_str("\nFor a JSON preview with text diffs use --dry-run --json --json-diff instead of --diff.");
        }
        apply::render_error(true, options.iter().any(|arg| arg == "--dry-run"), &message);
        finish(if crate::options::unknown_option(&error) {
            125
        } else {
            2
        });
        return Ok(());
    }
    let docker_run = matches!(options, [name, ..] if name == "run")
        || matches!(options, [group, name, ..] if group == "container" && name == "run");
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

fn dispatch(Cli { command }: Cli, startup_entry: Option<std::time::Instant>) -> anyhow::Result<()> {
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
        Command::Agent(provider) => return crate::agent::launch(provider),
        Command::Codex(args) if args.interactive() => {
            return crate::agent::launch(crate::agent::Provider::Codex { args: Vec::new() });
        }
        Command::Codex(args) => {
            finish(crate::codex::run(args)?);
            return Ok(());
        }
        Command::Onboard { demo } => {
            let profile = if demo {
                None
            } else {
                crate::codex::project_image()?
            };
            return crate::doctor::onboard(profile);
        }
        Command::Doctor(args) => return crate::doctor::print(args),
        Command::Daemon(args) => return crate::daemon::dispatch(*args),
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
        Command::Export(args) => return export::export(args),
        Command::Spawn(run) => SessionCommand::Run(run),
        Command::Fork(args) => SessionCommand::Fork(args),
        Command::Drop(args) => SessionCommand::Drop(args),
        Command::Status(args) => SessionCommand::Status(args.args),
        Command::Review(args) => SessionCommand::Review(args),
        Command::Checkpoint(args) => SessionCommand::Checkpoint(args),
        Command::Suspend(args) => SessionCommand::Suspend(args.args),
        Command::Resume(args) => SessionCommand::Resume(args.args),
    };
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
    fn session_contract_reports_parser_support_without_running_doctor() {
        let schema = serde_json::to_value(session_contract(&Cli::command())).unwrap();
        assert_eq!(schema["schema_version"], 1);
        assert_eq!(schema["operation"], "session_contract");
        for (name, flag) in [
            ("task", "--overlaynet-deny-all"),
            ("run", "--workspace-from"),
            ("status", "--lifecycle"),
            ("apply", "--approved"),
            ("apply", "--json-diff"),
            ("exec", "--session"),
        ] {
            assert!(
                schema[name]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item == flag)
            );
        }
    }

    #[test]
    fn run_selects_session_arguments_only_before_the_target() {
        let normalize = |args: &str| {
            normalize_command(
                args.split_whitespace().map(OsString::from).collect(),
                &Cli::command(),
            )
        };
        for (run, task) in [
            (
                "run --session --safe -- echo hello",
                "spawn --safe -- echo hello",
            ),
            (
                "run --spec task.json --result-file output",
                "spawn --spec task.json --result-file output",
            ),
            ("run --config=demo.toml", "spawn --config=demo.toml"),
        ] {
            assert_eq!(
                normalize(&format!("pvisor {run}")),
                normalize(&format!("pvisor {task}"))
            );
        }
        for args in [
            "pvisor run alpine --spec data",
            "pvisor run @host --config=x",
            "pvisor run @root --session",
        ] {
            assert_eq!(normalize(args), args.split_whitespace().collect::<Vec<_>>());
        }
    }

    #[test]
    fn only_bare_codex_launches_the_native_session() {
        for input in [
            "",
            "task",
            "--review",
            "--resume",
            "--history",
            "--image alpine task",
        ] {
            let cli = Cli::try_parse_from(
                ["pvisor", "codex"]
                    .into_iter()
                    .chain(input.split_whitespace()),
            )
            .unwrap();
            let Command::Codex(args) = cli.command else {
                panic!("expected codex")
            };
            assert_eq!(args.interactive(), input.is_empty(), "{input}");
        }
        for input in ["--image alpine", "task --review", "--history --resume"] {
            assert!(
                Cli::try_parse_from(
                    ["pvisor", "codex"]
                        .into_iter()
                        .chain(input.split_whitespace())
                )
                .is_err()
            );
        }
    }

    #[test]
    fn onboarding_and_agent_entry_points() {
        assert!(Cli::try_parse_from(["pvisor", "hello"]).is_err());
        for args in [
            "onboard",
            "onboard --demo",
            "agent codex task",
            "agent codex",
            "agent codex login --device-auth",
            "agent codex resume --last",
            "codex --history",
        ] {
            Cli::try_parse_from(std::iter::once("pvisor").chain(args.split_whitespace())).unwrap();
        }
        for args in [
            "agent",
            "agent task",
            "agent unknown task",
            "agent --review",
            "agent --resume",
            "agent --history",
            "agent --image alpine codex task",
        ] {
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
        let args = normalize_command(args.iter().map(OsString::from).collect(), &command);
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
            let args = normalize_command(args.into_iter().map(OsString::from).collect(), &command);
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
            let normalized =
                normalize_command(args.into_iter().map(OsString::from).collect(), &command);
            assert_ne!(normalized[1], "spawn");
            assert!(command.clone().try_get_matches_from(normalized).is_err());
        }
        assert!(matches!(
            parse(&["pvisor", "spawn", "--", "vm-run"]).command,
            Command::Spawn(_)
        ));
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
        assert!(matches!(
            parse(&["pvisor", "spawn", "--", "pull"]).command,
            Command::Spawn(_)
        ));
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
            let normalize = |args: &[&str]| {
                normalize_command(args.iter().map(OsString::from).collect(), &Cli::command())
            };
            assert_eq!(normalize(&short), normalize(&full));
            assert!(matches!(
                parse(&short).command,
                Command::Container(docker::DockerCommand::Run(_))
            ));
        }
    }

    #[rstest::rstest]
    #[case::explicit(&["pvisor", "spawn"])]
    #[case::implicit(&["pvisor"])]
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
            let mut args = [entry, &spec, options]
                .concat()
                .into_iter()
                .map(OsString::from)
                .collect();
            let mut command = Cli::command();
            let matches = normalize_builtin(&mut args, &mut command)
                .unwrap_or_else(|| command.try_get_matches_from_mut(&args).unwrap());
            let Command::Spawn(task) = Cli::from_arg_matches(&matches).unwrap().command else {
                panic!("expected spawn for {args:?}");
            };
            let error = task
                .validate_spec_options(&command, &matches)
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
            &["--executor", "vm"],
            &["--vm-ram-dedup=false"],
            &["--container-network", "none"],
            &["--access", "secret:deny"],
            &["--overlaynet", "off"],
            &["--gateway-debug", "false"],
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
    fn implicit_spawn_reuses_literal_workload_and_explicit_spec_conflicts() {
        let mut command = Cli::command();
        let mut args = ["pvisor", "--spec", "run.json", "--", "run", "--", "--help"]
            .map(OsString::from)
            .to_vec();
        let matches = normalize_builtin(&mut args, &mut command).unwrap();
        let Command::Spawn(run) = Cli::from_arg_matches(&matches).unwrap().command else {
            panic!()
        };
        assert!(
            run.validate_spec_options(&command, &matches)
                .unwrap_err()
                .to_string()
                .contains("a command")
        );
        assert_eq!(
            matches
                .subcommand_matches("spawn")
                .unwrap()
                .get_many::<String>("command")
                .unwrap()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["run", "--", "--help"]
        );
    }

    #[test]
    fn root_session_options_require_a_boundary_or_file_backed_invocation() {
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
        ] {
            assert!(
                matches!(parse(&args).command, Command::Spawn(_)),
                "{args:?}"
            );
        }
        let command = Cli::command();
        for args in [
            vec!["pvisor", "unknown-command", "--", "true"],
            vec!["pvisor", "--config", "./docker", "images"],
            vec![
                "pvisor", "--config", "./docker", "run", "image", "--", "true",
            ],
            vec!["pvisor", "--name", "smoke", "unknown-command"],
            vec!["pvisor", "--unknown-option", "--", "true"],
        ] {
            let normalized = normalize_command(args.iter().map(OsString::from).collect(), &command);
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
        assert!(help.contains("By default, spawn runs on the host and writes directly"));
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

    #[test]
    fn spawn_preserves_literal_workload_options() {
        for args in [
            &["--", "stage"][..],
            &["echo", "stage"],
            &["--", "echo", "--feature", "guest-only"],
        ] {
            let parsed = parse(&[&["pvisor", "spawn"][..], args].concat());
            let Command::Spawn(run) = parsed.command else {
                panic!("expected spawn for {args:?}")
            };
            let value = serde_json::to_value(host::SessionCommand::Run(run)).unwrap();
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
            normalize_command(
                vec!["pvisor".into(), "replay".into(), "--help".into()],
                &Cli::command()
            )[1],
            "replay"
        );
    }
}
