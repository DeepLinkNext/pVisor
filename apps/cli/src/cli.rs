//! Unix command parsing and dispatch to built-in commands and installed companions.
use crate::host::{SessionCommand, frontend::Frontend};
use crate::session::{apply, args, checkpoint, export, fork, live_vm, review, stage, status};
use crate::{companions, docker, host, terminal::unix, vm_check};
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
pub(crate) enum Command {
    /// Check VM access and firmware availability.
    VmCheck {
        /// Emit bounded structured preflight evidence.
        #[arg(long)]
        json: bool,
    },
    #[command(flatten)]
    Container(docker::DockerCommand),
    /// List runtime experiments.
    Feature(crate::features::FeatureArgs),
    #[command(about = args::RUN_COMMAND_ABOUT, long_about = args::RUN_COMMAND_LONG_ABOUT)]
    Spawn(Box<args::RunArgs>),
    /// Stage changes to the host filesystem for review (Linux only).
    #[command(long_about = stage::STAGE_LONG_ABOUT)]
    Stage(stage::StageArgs),

    /// Preview or apply selected staged changes.
    #[command(
        long_about = "Apply selected staged changes. SOURCE is required: a Session id, stage directory, or workspace selector (including last). Upper directories and internal stage paths are not apply sources.\n\nExplicit --path, --include or --all executes without prompting. --all permits --exclude, but not --path or --include. Exclusions alone require --interactive. With no selection, a picker opens only when both stdin and stdout are terminals; otherwise selection is required.\n\nUse --dry-run for a read-only plan, optionally with --diff for bounded text diffs. --json requires an explicit positive selection and never opens a picker. --interactive conflicts with --dry-run and --json.\n\nOrdinary apply is project-scoped. --rootfs explicitly requests privileged system changes; it is not an atomic system upgrade. Exit codes: 0 success, 1 execution/service error, 2 invalid arguments, 3 blocked, 125 unknown option, 130 quit."
    )]
    Apply(apply::ApplyArgs),
    /// Discard staged changes.
    Drop(status::SelectArgs),
    /// Show Session status and execution evidence.
    Status(status::StatusCommandArgs),
    /// Review staged changes and execution evidence.
    Review(review::ReviewArgs),
    /// Export a stopped container as tar or selected project results.
    #[command(long_about = export::EXPORT_LONG_ABOUT)]
    Export(export::ExportArgs),
    /// Manage Session checkpoints.
    Checkpoint(checkpoint::CheckpointArgs),
    /// Suspend a Session or pause a live VM.
    Suspend(checkpoint::SuspendCommandArgs),
    /// Resume a suspended Session or live VM.
    Resume(checkpoint::ResumeCommandArgs),
    /// Branch a Session from staged files or a checkpoint.
    Fork(fork::ForkArgs),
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

// Consume only the root prefix. Neither a workload nor a companion's arguments
// participate in feature validation.
fn command_offset(args: &[OsString]) -> anyhow::Result<usize> {
    let mut index = 1;
    while let Some(arg) = args.get(index) {
        let value = if arg == "--feature" {
            let Some(value) = args.get(index + 1) else {
                break; // Let clap report the missing value.
            };
            index += 2;
            value
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("feature name must be UTF-8"))?
        } else if let Some(value) = arg.to_str().and_then(|arg| arg.strip_prefix("--feature=")) {
            index += 1;
            value
        } else {
            break;
        };
        for name in value.split(',') {
            name.parse::<pvisor::features::Feature>()
                .map_err(anyhow::Error::msg)?;
        }
    }
    Ok(index)
}

fn reject_retired_command(args: &[OsString]) -> anyhow::Result<()> {
    let target = match args.first().and_then(|arg| arg.to_str()) {
        Some("help") => args.get(1).and_then(|arg| arg.to_str()),
        name => name,
    };
    match target {
        Some("ctrl") => anyhow::bail!(
            "`pvisor ctrl` has been retired; use status SESSION, suspend SESSION --vm-pause/--vm-offload, or resume SESSION"
        ),
        Some("service") => anyhow::bail!(
            "`pvisor service` has been retired; invoke pvisor-daemon directly; the daemon manages shared services and the memory pool"
        ),
        _ => {}
    }
    Ok(())
}

fn implicit_spawn(args: &[OsString], command: &clap::Command) -> bool {
    let Some(first) = args.first() else {
        return false;
    };
    if first == "--" {
        return true;
    }
    if !first.to_str().is_some_and(|arg| arg.starts_with('-')) {
        return false;
    }
    // Ask spawn's parser about the prefix, without interpreting a positional
    // Docker command or an unknown subcommand as an executable.
    let prefix = crate::help::options(args);
    command.find_subcommand("spawn").is_some_and(|spawn| {
        spawn
            .clone()
            .try_get_matches_from(
                std::iter::once(OsString::from("spawn")).chain(prefix.iter().cloned()),
            )
            .is_ok_and(|matches| {
                !matches.contains_id("command")
                    && (prefix.len() < args.len()
                        || matches.contains_id("config")
                        || matches.contains_id("spec"))
            })
    })
}

fn normalize_builtin(args: &mut Vec<OsString>, command: &clap::Command, offset: usize) -> usize {
    if implicit_spawn(&args[offset..], command) {
        args.insert(offset, "spawn".into());
    }
    // Clap replaces globals across levels. Move the command ahead of the
    // leading enables so repeated features accumulate at a single level.
    if offset > 1
        && args
            .get(offset)
            .and_then(|arg| arg.to_str())
            .is_some_and(|name| name != "help" && command.find_subcommand(name).is_some())
    {
        args[1..=offset].rotate_right(1);
        return 1;
    }
    offset
}

#[cfg(test)]
pub(crate) fn normalize_default_spawn(
    mut args: Vec<OsString>,
    command: &clap::Command,
) -> Vec<OsString> {
    let offset = command_offset(&args).unwrap();
    normalize_builtin(&mut args, command, offset);
    args
}

pub(crate) fn main() -> anyhow::Result<()> {
    let startup_entry = (std::env::var("PVISOR_STARTUP_PROFILE").as_deref() == Ok("1"))
        .then(std::time::Instant::now);
    if pvisor::docker::internal_if_requested()? {
        return Ok(());
    }
    if host::owner::internal_if_requested()? {
        return Ok(());
    }
    pvisor::diagnostics::init_inherited();
    unix::init_output();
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
    let mut args: Vec<_> = std::env::args_os().collect();
    let core = Cli::command();
    if args.len() <= 1 {
        root_command(core)?.print_help()?;
        return Ok(());
    }
    let offset = command_offset(&args)?;
    reject_retired_command(&args[offset..])?;
    crate::help::normalize(&core, &mut args, offset);
    companions::dispatch_if_installed(&args[offset..], offset > 1)?;

    let offset = normalize_builtin(&mut args, &core, offset);
    let invocation = &args[offset..];
    let mut command = parser_for(core, invocation)?;
    let matches = match command.try_get_matches_from_mut(args.iter()) {
        Ok(matches) => matches,
        Err(error) => return report_parse_error(error, invocation),
    };
    let parsed = Cli::from_arg_matches(&matches)?;
    if let Command::Spawn(run) = &parsed.command {
        run.validate_spec_options(&command, &matches)?;
    }
    dispatch(parsed, startup_entry)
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

fn report_parse_error(error: clap::Error, args: &[OsString]) -> anyhow::Result<()> {
    if !error.use_stderr() {
        error.exit();
    }
    let unknown = crate::help::unknown_option(&error);
    let options = crate::help::options(args);
    if options.first().is_some_and(|name| name == "apply")
        && options.iter().any(|arg| arg == "--json")
    {
        apply::render_error(
            true,
            options.iter().any(|arg| arg == "--dry-run"),
            &error.to_string(),
        );
        finish(if unknown { 125 } else { 2 });
        return Ok(());
    }
    let docker_run = matches!(options, [name, ..] if name == "run")
        || matches!(options, [group, name, ..] if group == "container" && name == "run");
    if unknown || docker_run {
        error.print()?;
        finish(125);
        return Ok(());
    }
    error.exit()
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

fn dispatch(
    Cli { command, features }: Cli,
    startup_entry: Option<std::time::Instant>,
) -> anyhow::Result<()> {
    if !matches!(
        command,
        Command::Feature(_) | Command::VmCheck { .. } | Command::Container(_)
    ) {
        mark_session_start(startup_entry);
    }
    if !features.is_empty() {
        anyhow::ensure!(
            !matches!(command, Command::VmCheck { .. }),
            "vm-check does not accept runtime experiments"
        );
        anyhow::ensure!(
            matches!(
                command,
                Command::Spawn(_) | Command::Stage(_) | Command::Feature(_)
            ),
            "--feature enables apply only to spawn, stage or feature queries"
        );
    }
    if let Some(live) = live_vm::vm_request(&command)? {
        finish(Frontend::new()?.call_vm(live)?);
        return Ok(());
    }
    let request = match command {
        Command::VmCheck { json } => return vm_check::print(json),
        Command::Feature(query) => return query.print(&features),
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
        Command::Spawn(mut run) => {
            run.features = features;
            SessionCommand::Run(run)
        }
        Command::Stage(args) => {
            let mut run = args.into_run()?;
            run.features = features;
            SessionCommand::Run(Box::new(run))
        }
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
        let help = root_command(Cli::command())
            .unwrap()
            .render_help()
            .to_string();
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
        for (offset, args) in [
            (3, vec!["pvisor", "--feature", "vm-vcpu-observe", "feature"]),
            (
                1,
                vec!["pvisor", "spawn", "--feature=vm-vcpu-observe", "--", "true"],
            ),
            (
                3,
                vec!["pvisor", "--feature", "vm-vcpu-observe", "--", "true"],
            ),
        ] {
            let mut words: Vec<_> = args.iter().map(OsString::from).collect();
            if offset > 1 {
                assert!(
                    command_offset(&words)
                        .unwrap_err()
                        .to_string()
                        .contains("unknown feature 'vm-vcpu-observe'")
                );
            }
            normalize_builtin(&mut words, &command, offset);
            let error = command.clone().try_get_matches_from(words).unwrap_err();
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
