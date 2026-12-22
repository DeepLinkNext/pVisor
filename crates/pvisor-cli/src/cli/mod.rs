//! Session lifecycle commands and dispatch to first-party companions.
mod agent;
mod apply;
mod checkpoint;
mod daemon;
mod diff;
mod docker;
mod features;
mod handoff;
#[cfg(unix)]
pub(crate) mod host;
#[cfg(any(target_os = "macos", test))]
mod host_image;
#[cfg(unix)]
mod host_process;
#[cfg(unix)]
mod host_service;
mod live_vm;
mod values;
mod vm_check;
use crate::companions;
mod product;
mod run;
mod runtime;
mod session_exec;
mod shell;
mod stage;
mod stage_source;
#[cfg(unix)]
pub(crate) mod terminal;
mod trajectory;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::ffi::OsString;

const COMMAND_HELP: &str =
    "{about-with-newline}\n{usage-heading}\n  {usage}\n\n{all-args}{after-help}";

#[derive(Debug, Parser)]
#[command(
    name = "pvisor",
    version,
    about = "Run containers and agents in independent environments"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// Enable a runtime experiment (repeatable, comma-separated).
    #[arg(
        long = "feature",
        global = true,
        value_name = "NAME",
        value_delimiter = ','
    )]
    features: Vec<pvisor::features::Feature>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check VM access and firmware availability.
    VmCheck {
        /// Emit bounded structured preflight evidence.
        #[arg(long)]
        json: bool,
    },
    #[command(flatten)]
    Container(docker::DockerCommand),
    /// List runtime experiments.
    Feature(crate::cli::features::FeatureArgs),
    #[command(about = run::RUN_COMMAND_ABOUT, long_about = run::RUN_COMMAND_LONG_ABOUT)]
    Spawn(Box<run::RunArgs>),
    /// Stage changes to the host filesystem for review (Linux only).
    #[command(long_about = stage::STAGE_LONG_ABOUT)]
    Stage(stage::StageArgs),

    /// Preview or apply selected staged changes.
    #[command(
        long_about = "Apply selected staged changes. SOURCE is required: a Session id, stage directory, or workspace selector (including last). Upper directories and internal stage paths are not apply sources.\n\nExplicit --path, --include or --all executes without prompting. --all permits --exclude, but not --path or --include. Exclusions alone require --interactive. With no selection, a picker opens only when both stdin and stdout are terminals; otherwise selection is required.\n\nUse --dry-run for a read-only plan, optionally with --diff for bounded text diffs. --json requires an explicit positive selection and never opens a picker. --interactive conflicts with --dry-run and --json.\n\nOrdinary apply is project-scoped. --rootfs explicitly requests privileged system changes; it is not an atomic system upgrade. Exit codes: 0 success, 1 execution/service error, 2 invalid arguments, 3 blocked, 125 unknown option, 130 quit."
    )]
    Apply(runtime::ApplyArgs),
    /// Discard staged changes.
    Drop(runtime::SelectArgs),
    /// Show Session status and execution evidence.
    Status(runtime::StatusCommandArgs),
    /// Review staged changes and execution evidence.
    Review(product::ReviewArgs),
    /// Export a stopped container as tar or selected project results.
    #[command(long_about = handoff::EXPORT_LONG_ABOUT)]
    Export(handoff::ExportArgs),
    /// Manage Session checkpoints.
    Checkpoint(checkpoint::CheckpointArgs),
    /// Suspend a Session or pause a live VM.
    Suspend(checkpoint::SuspendCommandArgs),
    /// Resume a suspended Session or live VM.
    Resume(checkpoint::ResumeCommandArgs),
    /// Branch a Session from staged files or a checkpoint.
    Fork(run::ForkArgs),
}

const ROOT_EXAMPLES: &str = "Examples:
  pvisor run --rm alpine:3.20 echo hello
  pvisor run -it -v ../stage-review:/:stage @root /bin/sh
  pvisor review ../stage-review --diff
  pvisor apply ../stage-review --path src --dry-run
  pvisor spawn --safe --stage ../stage-review -- claude

Use pvisor -- COMMAND for default Session execution (spawn).
Use pvisor help COMMAND for command details.";

fn root_command_groups(command: &clap::Command) -> String {
    let mut commands: Vec<_> = command
        .get_subcommands()
        .filter(|sub| !sub.is_hide_set())
        .collect();
    commands.sort_unstable_by_key(|sub| sub.get_name());
    let width = commands
        .iter()
        .map(|sub| sub.get_name().len())
        .max()
        .unwrap_or(0);
    let mut docker = String::from("Docker-compatible Commands:");
    let mut agent = String::from("Agent Commands:");
    for sub in commands {
        let name = sub.get_name();
        let group =
            if docker::DockerCommand::has_subcommand(name) || matches!(name, "export" | "help") {
                &mut docker
            } else {
                &mut agent
            };
        let about = if name == "help" {
            "Show help for a command".to_owned()
        } else {
            sub.get_about().map(ToString::to_string).unwrap_or_default()
        };
        group.push_str(&format!("\n  {name:width$}  {about}"));
    }
    format!("{docker}\n\n{agent}")
}

fn root_command() -> anyhow::Result<clap::Command> {
    let mut command = Cli::command();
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

// Only consume leading root feature options. Never scan guest/extension arguments.
fn command_offset(args: &[OsString]) -> usize {
    let mut index = 1;
    while let Some(arg) = args.get(index).and_then(|arg| arg.to_str()) {
        if arg == "--feature" {
            if args.get(index + 1).is_none() {
                break;
            }
            index += 2;
        } else if arg.starts_with("--feature=") {
            index += 1;
        } else {
            break;
        }
    }
    index
}

fn normalize_default_spawn(mut args: Vec<OsString>, command: &clap::Command) -> Vec<OsString> {
    let offset = command_offset(&args);
    // Native shorthand must be explicit: a workload separator, or a file-backed
    // invocation with no positional command. Parse only the option prefix using
    // spawn's own declarations; never scan a Docker/extension command's arguments
    // or reinterpret an unsupported command (even after --config) as a host task.
    let explicit_session = args.get(offset).is_some_and(|arg| {
        if arg == "--" {
            return true;
        }
        if !arg.to_str().is_some_and(|arg| arg.starts_with('-')) {
            return false;
        }
        let end = args[offset..]
            .iter()
            .position(|arg| arg == "--")
            .map_or(args.len(), |index| offset + index);
        command.find_subcommand("spawn").is_some_and(|spawn| {
            spawn
                .clone()
                .try_get_matches_from(
                    std::iter::once(OsString::from("spawn"))
                        .chain(args[offset..end].iter().cloned()),
                )
                .is_ok_and(|matches| {
                    !matches.contains_id("command")
                        && (end < args.len()
                            || matches.contains_id("config")
                            || matches.contains_id("spec"))
                })
        })
    });
    if explicit_session {
        args.insert(offset, "spawn".into());
    }
    // clap replaces globals across parser levels; collect leading enables at command level to accumulate repetitions.
    if offset > 1
        && args
            .get(offset)
            .and_then(|arg| arg.to_str())
            .is_some_and(|name| name != "help" && command.find_subcommand(name).is_some())
    {
        let enables: Vec<_> = args.drain(1..offset).collect();
        args.splice(2..2, enables);
    }
    args
}

pub(crate) fn main() -> anyhow::Result<()> {
    let startup_entry = (std::env::var("PVISOR_STARTUP_PROFILE").as_deref() == Ok("1"))
        .then(std::time::Instant::now);
    if pvisor::docker::internal_if_requested()? {
        return Ok(());
    }
    if host_service::internal_if_requested()? {
        return Ok(());
    }
    pvisor::diagnostics::init_inherited();
    terminal::init_output();
    match pvisor::sandbox::run_internal_if_requested() {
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
    let mut args: Vec<OsString> = std::env::args_os().collect();
    anyhow::ensure!(
        !args.get(1).is_some_and(|arg| arg == "ctrl")
            && !(args.get(1).is_some_and(|arg| arg == "help")
                && args.get(2).is_some_and(|arg| arg == "ctrl")),
        "`pvisor ctrl` has been retired; use status SESSION, suspend SESSION --vm-pause/--vm-offload, or resume SESSION"
    );
    let core_command = Cli::command();
    let offset = command_offset(&args);
    anyhow::ensure!(
        !args.get(offset).is_some_and(|arg| arg == "service")
            && !(args.get(offset).is_some_and(|arg| arg == "help")
                && args.get(offset + 1).is_some_and(|arg| arg == "service")),
        "`pvisor service` has been retired; invoke pvisor-daemon directly; the daemon manages shared services and the memory pool"
    );
    crate::help::normalize(&core_command, &mut args, offset);
    let mut routing_args = vec![args[0].clone()];
    routing_args.extend_from_slice(&args[offset..]);
    if offset > 1 {
        // Validate root enables before bypassing clap for companion dispatch.
        let mut index = 1;
        while index < offset {
            let value = if args[index] == "--feature" {
                index += 1;
                args[index]
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("feature name must be UTF-8"))?
            } else {
                args[index]
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("feature name must be UTF-8"))?
                    .strip_prefix("--feature=")
                    .ok_or_else(|| anyhow::anyhow!("expected a leading feature option"))?
            };
            for name in value.split(',') {
                name.parse::<pvisor::features::Feature>()
                    .map_err(anyhow::Error::msg)?;
            }
            index += 1;
        }
    }
    if let Some(name) = routing_args.get(1).and_then(|arg| arg.to_str()) {
        let args = &routing_args;
        anyhow::ensure!(
            offset == 1
                || name == "help"
                || args[2..]
                    .iter()
                    .take_while(|arg| *arg != "--")
                    .any(|arg| arg == "--help" || arg == "-h")
                || !companions::is_root_command(name),
            "--feature enables apply to spawn, not extensions; use pvisor help COMMAND for help"
        );
        if companions::is_root_command(name)
            && let Some((path, _)) = companions::find(name)?
        {
            return companions::execute(path, &args[2..]);
        }
        if name == "help"
            && let Some(target) = args.get(2).and_then(|arg| arg.to_str())
            && companions::is_root_command(target)
        {
            if args.len() == 3 {
                return companions::dispatch(target, &["--help".into()]);
            }
            if target == "daemon" {
                // Keep mutating subcommands in clap's help-only lookup.
                let mut path = vec![OsString::from("help")];
                path.extend_from_slice(&args[3..]);
                return companions::dispatch(target, &path);
            }
        }
    }
    let args = normalize_default_spawn(args, &core_command);
    if args.len() == 1 {
        root_command()?.print_help()?;
        return Ok(());
    }
    let offset = command_offset(&args);
    let command = if args
        .get(offset)
        .is_some_and(|arg| arg == "--help" || arg == "-h" || arg == "help")
    {
        root_command()?
    } else {
        core_command
    };
    let bare_group = args.len() == offset + 1
        && command
            .find_subcommand(&args[offset])
            .is_some_and(clap::Command::has_subcommands);
    let command = if bare_group
        || args[offset..]
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--help" || arg == "-h" || arg == "help")
    {
        crate::help::prepare(command)
    } else {
        command
    };
    let matches = match command.try_get_matches_from(args.clone()) {
        Ok(matches) => matches,
        Err(error) => {
            let unknown = crate::help::unknown_option(&error);
            if error.use_stderr()
                && args.get(offset).is_some_and(|arg| arg == "apply")
                && args[offset + 1..].iter().any(|arg| arg == "--json")
            {
                apply::render_error(
                    true,
                    args[offset + 1..].iter().any(|arg| arg == "--dry-run"),
                    &error.to_string(),
                );
                finish(if unknown { 125 } else { 2 });
                return Ok(());
            }
            if error.use_stderr()
                && (unknown
                    || args.get(offset).is_some_and(|arg| arg == "run")
                    || (args.get(offset).is_some_and(|arg| arg == "container")
                        && args.get(offset + 1).is_some_and(|arg| arg == "run")))
            {
                error.print()?;
                finish(125);
                return Ok(());
            }
            error.exit();
        }
    };
    let mut parsed = Cli::from_arg_matches(&matches)?;
    if let Command::VmCheck { json } = parsed.command {
        anyhow::ensure!(
            parsed.features.is_empty(),
            "vm-check does not accept runtime experiments"
        );
        return vm_check::print(json);
    }
    parsed.command = match parsed.command {
        Command::Stage(args) => Command::Spawn(Box::new(args.into_run()?)),
        command => command,
    };
    if let Command::Feature(query) = &parsed.command {
        return query.print(&parsed.features);
    }
    if let Command::Container(command) = parsed.command {
        anyhow::ensure!(
            parsed.features.is_empty(),
            "--feature enables apply only to spawn, stage or feature queries"
        );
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
    // Informational invocations return without emitting execution diagnostics.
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
    if let Command::Spawn(run) = &mut parsed.command {
        run.features = parsed.features.clone();
    } else {
        anyhow::ensure!(
            parsed.features.is_empty(),
            "--feature enables apply only to spawn, stage or feature queries"
        );
    }
    if let Some(command) = live_vm::vm_request(&parsed.command)? {
        finish(host_service::call_vm(command)?);
        return Ok(());
    }
    match parsed.command {
        Command::VmCheck { .. } => unreachable!("VM preflight precedes Session startup"),
        Command::Container(_) => {
            unreachable!("container commands dispatch before Session startup")
        }
        Command::Feature(_) => unreachable!("feature queries return without contacting Host"),
        Command::Stage(_) => {
            unreachable!("stage converts to spawn before feature and owner dispatch")
        }
        Command::Spawn(run) => {
            finish(host_service::call(host::SessionCommand::Run(run))?);
        }
        Command::Fork(args) => finish(host_service::call(host::SessionCommand::Fork(args))?),
        Command::Apply(args) => finish(apply::run(args)),
        Command::Drop(args) => finish(host_service::call(host::SessionCommand::Drop(args))?),
        Command::Status(args) => {
            finish(host_service::call(host::SessionCommand::Status(args.args))?)
        }
        Command::Review(args) => finish(host_service::call(host::SessionCommand::Review(args))?),
        Command::Export(args) => handoff::export(args)?,
        Command::Checkpoint(args) => {
            finish(host_service::call(host::SessionCommand::Checkpoint(args))?)
        }
        Command::Suspend(args) => finish(host_service::call(host::SessionCommand::Suspend(
            args.args,
        ))?),
        Command::Resume(resume) => {
            let resume = resume.args;
            finish(host_service::call(host::SessionCommand::Resume(resume))?);
        }
    }
    Ok(())
}

fn finish(code: i32) {
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod feature_parser_tests {
    use super::*;
    #[test]
    fn help_normalization_stops_at_the_workload_boundary() {
        let command = Cli::command();
        for words in [
            "pvisor run alpine help --help",
            "pvisor container exec web help -h",
            "pvisor spawn -- help --help",
            "pvisor -- help --help",
        ] {
            let mut args: Vec<_> = words.split_whitespace().map(OsString::from).collect();
            let original = args.clone();
            crate::help::normalize(&command, &mut args, 1);
            assert_eq!(args, original);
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
        let args = normalize_default_spawn(args.iter().map(OsString::from).collect(), &command);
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
            let args =
                normalize_default_spawn(args.into_iter().map(OsString::from).collect(), &command);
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
            !root_command()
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
                normalize_default_spawn(args.into_iter().map(OsString::from).collect(), &command);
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
            assert!(parsed.features.is_empty(), "{args:?}");
        }
        for args in [
            vec!["pvisor", "--", "/bin/echo", "--rm"],
            vec!["pvisor", "--", "run"],
            vec!["pvisor", "spawn", "--", "pull"],
        ] {
            assert!(
                matches!(parse(&args).command, Command::Spawn(_)),
                "{args:?}"
            );
        }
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
            vec!["pvisor", "vm-run", "--rootfs", "root", "--", "/probe"],
            vec!["pvisor", "--config", "./docker", "images"],
            vec![
                "pvisor", "--config", "./docker", "run", "image", "--", "true",
            ],
            vec!["pvisor", "--name", "smoke", "unknown-command"],
            vec!["pvisor", "--unknown-option", "--", "true"],
        ] {
            let normalized =
                normalize_default_spawn(args.iter().map(OsString::from).collect(), &command);
            assert_ne!(normalized[1], "spawn", "{args:?}");
            assert!(
                command.clone().try_get_matches_from(normalized).is_err(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn root_help_includes_the_host_root_example() {
        let help = root_command().unwrap().render_help().to_string();
        assert!(help.contains("pvisor run -it -v ../stage-review:/:stage @root /bin/sh"));
    }

    #[test]
    fn stage_is_recognized_and_workloads_require_an_explicit_boundary() {
        for args in [
            vec!["pvisor", "stage"],
            vec!["pvisor", "stage", "-it", "sh", "-c", "true"],
        ] {
            assert!(
                matches!(parse(&args).command, Command::Stage(_)),
                "{args:?}"
            );
        }
        for args in [
            vec!["pvisor", "--", "stage", "--rm"],
            vec!["pvisor", "spawn", "--", "stage"],
            vec!["pvisor", "spawn", "echo", "stage"],
        ] {
            assert!(
                matches!(parse(&args).command, Command::Spawn(_)),
                "{args:?}"
            );
        }
    }

    #[test]
    fn stage_features_stop_at_the_workload_boundary() {
        for args in [
            vec![
                "pvisor",
                "--feature",
                "workload-aware-memory-offloading",
                "stage",
                "echo",
                "--feature",
                "guest-only",
            ],
            vec![
                "pvisor",
                "stage",
                "--feature=workload-aware-memory-offloading",
                "echo",
                "--feature",
                "guest-only",
            ],
            vec![
                "pvisor",
                "--feature",
                "workload-aware-memory-offloading",
                "stage",
                "--",
                "echo",
                "--feature",
                "guest-only",
            ],
        ] {
            let parsed = parse(&args);
            assert_eq!(
                parsed.features,
                [pvisor::features::Feature::WorkloadAwareMemoryOffloading]
            );
            let Command::Stage(stage) = parsed.command else {
                panic!("stage")
            };
            assert_eq!(stage.command, ["echo", "--feature", "guest-only"]);
        }
        let parsed = parse(&["pvisor", "stage", "echo", "--feature", "guest-only"]);
        assert!(parsed.features.is_empty());
        let Command::Stage(stage) = parsed.command else {
            panic!("stage")
        };
        assert_eq!(stage.command, ["echo", "--feature", "guest-only"]);
        let parsed = parse(&[
            "pvisor",
            "--feature",
            "workload-aware-memory-offloading",
            "stage",
            "--feature",
            "workload-aware-memory-offloading",
            "--",
            "true",
        ]);
        assert_eq!(parsed.features.len(), 2);
        assert!(matches!(parsed.command, Command::Stage(_)));
    }

    #[test]
    fn root_enables_work_before_after_and_with_explicit_spawn() {
        for args in [
            vec![
                "pvisor",
                "--feature",
                "workload-aware-memory-offloading",
                "spawn",
                "--executor",
                "vm",
                "--",
                "true",
            ],
            vec![
                "pvisor",
                "spawn",
                "--feature=workload-aware-memory-offloading",
                "--executor",
                "vm",
                "--",
                "true",
            ],
            vec![
                "pvisor",
                "--feature",
                "workload-aware-memory-offloading",
                "spawn",
                "--executor",
                "vm",
                "--",
                "true",
            ],
            vec![
                "pvisor",
                "--feature",
                "workload-aware-memory-offloading",
                "--",
                "true",
            ],
        ] {
            let parsed = parse(&args);
            assert!(matches!(parsed.command, Command::Spawn(_)));
            assert_eq!(
                parsed.features,
                [pvisor::features::Feature::WorkloadAwareMemoryOffloading]
            );
        }
    }
    #[test]
    fn old_feature_name_is_rejected_without_an_alias() {
        let command = Cli::command();
        for args in [
            vec!["pvisor", "--feature", "vm-vcpu-observe", "feature"],
            vec!["pvisor", "spawn", "--feature=vm-vcpu-observe", "--", "true"],
            vec!["pvisor", "--feature", "vm-vcpu-observe", "--", "true"],
        ] {
            let normalized =
                normalize_default_spawn(args.iter().map(OsString::from).collect(), &command);
            let error = command
                .clone()
                .try_get_matches_from(normalized)
                .unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
            assert!(
                error
                    .to_string()
                    .contains("unknown feature 'vm-vcpu-observe'")
            );
        }
    }

    #[test]
    fn repeated_comma_values_and_guest_boundary() {
        let mut parsed = parse(&[
            "pvisor",
            "--feature",
            "workload-aware-memory-offloading,workload-aware-memory-offloading",
            "spawn",
            "--feature",
            "workload-aware-memory-offloading",
            "--",
            "echo",
            "--feature",
            "guest-only",
        ]);
        assert_eq!(parsed.features.len(), 3);
        let Command::Spawn(run) = &mut parsed.command else {
            panic!("spawn")
        };
        run.features = parsed.features;
        let value = serde_json::to_value(host::SessionCommand::Run(run.clone())).unwrap();
        assert_eq!(
            value["args"]["features"][0],
            "workload-aware-memory-offloading"
        );
        assert_eq!(
            value["args"]["command"],
            serde_json::json!(["echo", "--feature", "guest-only"])
        );
        let roundtrip: host::SessionCommand = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(roundtrip).unwrap(), value);
    }
    #[test]
    fn query_synonyms_json_help_and_extensions_remain_commands() {
        for args in [
            vec!["pvisor", "feature"],
            vec!["pvisor", "feature", "list", "--json"],
            vec![
                "pvisor",
                "--feature",
                "workload-aware-memory-offloading",
                "feature",
                "--json",
            ],
        ] {
            assert!(matches!(parse(&args).command, Command::Feature(_)));
        }
        let command = Cli::command();
        for args in [
            vec![
                "pvisor",
                "--feature",
                "workload-aware-memory-offloading",
                "help",
                "spawn",
            ],
            vec![
                "pvisor",
                "spawn",
                "--feature",
                "workload-aware-memory-offloading",
                "--help",
            ],
        ] {
            let normalized =
                normalize_default_spawn(args.iter().map(OsString::from).collect(), &command);
            assert_eq!(
                command
                    .clone()
                    .try_get_matches_from(normalized)
                    .unwrap_err()
                    .kind(),
                clap::error::ErrorKind::DisplayHelp
            );
        }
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
            normalize_default_spawn(
                vec!["pvisor".into(), "replay".into(), "--help".into()],
                &command
            )[1],
            "replay"
        );
        assert!(
            command
                .try_get_matches_from(["pvisor", "spawn", "--feature", "unknown", "--", "true"])
                .unwrap_err()
                .to_string()
                .contains("unknown feature 'unknown'")
        );
    }
}
