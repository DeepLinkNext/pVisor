//! Help presentation for the pvisor command tree.
use clap::Command;
use std::ffi::OsString;

/// Only inspect CLI options before the literal argument separator.
#[cfg(unix)]
pub(crate) fn options(args: &[OsString]) -> &[OsString] {
    let end = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    &args[..end]
}

// Only command names can introduce help. A guest may receive literal "help --help".
pub(crate) fn normalize(command: &Command, args: &mut Vec<OsString>) {
    if args.len() > 2 && args[1] == "--help" && !args[2].as_encoded_bytes().starts_with(b"-") {
        args[1] = "help".into();
    }
    if !args
        .last()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        return;
    }
    let mut group = command;
    for index in 1..args.len() {
        if args[index] == "help" && group.has_subcommands() {
            if args.len() == index + 2 {
                args[index + 1] = "help".into();
            } else {
                args.pop();
            }
            break;
        }
        let Some(child) = group.find_subcommand(&args[index]) else {
            break;
        };
        group = child;
    }
}

pub(crate) fn prepare(mut command: Command) -> Command {
    // Clap adds global options and the help subtree during build.
    command.build();
    let aliases = docker_aliases(&command);
    decorate(command, &aliases)
}

#[cfg(unix)]
fn docker_command(name: &str) -> bool {
    use clap::Subcommand;
    crate::docker::DockerCommand::has_subcommand(name)
}

#[cfg(unix)]
pub(crate) fn docker_diagnostic(error: &clap::Error, root: &Command, args: &[OsString]) -> bool {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let mut command = root;
    let mut name = String::from("pvisor");
    let args = if args.first().is_some_and(|arg| arg == "help") {
        &args[1..]
    } else {
        args
    };
    if let Some(child) = args.first().and_then(|arg| root.find_subcommand(arg)) {
        if !docker_command(child.get_name()) {
            return false;
        }
        command = child;
        name.push(' ');
        name.push_str(command.get_name());
        // Use Clap's partial matches only for diagnostics, never for dispatch.
        // Parent options can precede the operation (compose -f FILE ps).
        if child.has_subcommands()
            && let Ok(matches) = child.clone().ignore_errors(true).try_get_matches_from(args)
        {
            let mut current = &matches;
            while let Some((sub, nested)) = current.subcommand() {
                let Some(selected) = command.find_subcommand(sub) else {
                    return false;
                };
                command = selected;
                name.push(' ');
                name.push_str(command.get_name());
                current = nested;
            }
        }
    }
    let message = match error.kind() {
        ErrorKind::UnknownArgument if crate::options::unknown_option(error) => {
            let Some(ContextValue::String(flag)) = error.get(ContextKind::InvalidArg) else {
                return false;
            };
            if flag.starts_with("--") {
                format!("unknown flag: {flag}")
            } else {
                format!(
                    "unknown shorthand flag: '{}' in {flag}",
                    flag.trim_start_matches('-')
                )
            }
        }
        ErrorKind::InvalidSubcommand => {
            let Some(ContextValue::String(sub)) = error.get(ContextKind::InvalidSubcommand) else {
                return false;
            };
            format!("unknown command: {name} {sub}")
        }
        ErrorKind::MissingRequiredArgument
        | ErrorKind::TooFewValues
        | ErrorKind::WrongNumberOfValues
        | ErrorKind::UnknownArgument
            if !command.has_subcommands() =>
        {
            let Some(message) = positional_error(command, &name, error) else {
                return false;
            };
            message
        }
        _ => return false,
    };
    eprintln!("error: {message}");
    if let Some(ContextValue::String(suggestion)) = error.get(ContextKind::SuggestedArg) {
        eprintln!("Did you mean '{suggestion}'?");
    }
    let mut command = usage(command.clone(), &name);
    eprintln!(
        "\n{}\n\nRun '{name} --help' for more information",
        command.render_usage()
    );
    true
}

#[cfg(unix)]
fn positional_error(command: &Command, name: &str, error: &clap::Error) -> Option<String> {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let extra = error.kind() == ErrorKind::UnknownArgument;
    if !extra {
        let positional = |arg: &str| arg.starts_with('<') && !arg.contains("--");
        match error.get(ContextKind::InvalidArg)? {
            ContextValue::Strings(args) if args.iter().all(|s| positional(s)) => {}
            ContextValue::String(arg) if positional(arg) => {}
            _ => return None,
        }
    }
    let mut min = 0;
    let mut max = 0usize;
    let mut positions = command
        .get_positionals()
        .filter(|arg| !arg.is_last_set())
        .peekable();
    while let Some(arg) = positions.next() {
        let range = arg.get_num_args()?;
        // A conditional requirement (e.g. run without --config) is known
        // only after Clap has selected the missing positional.
        if arg.is_required_set() || (!extra && min == 0 && positions.peek().is_none()) {
            min += range.min_values();
        }
        max = max.saturating_add(range.max_values());
    }
    let constraint = match (min, max) {
        (0, 0) if extra => return Some(format!("'{name}' accepts no arguments")),
        (0, 1) if extra => return Some(format!("'{name}' accepts at most 1 argument")),
        (0, _) => return None,
        (n, m) if n == m => "",
        (_, usize::MAX) if !extra => "at least ",
        _ => return None,
    };
    let noun = if min == 1 { "argument" } else { "arguments" };
    Some(format!("'{name}' requires {constraint}{min} {noun}"))
}

pub(crate) fn command_list(heading: &str, commands: Vec<&Command>) -> String {
    let rows: Vec<_> = commands
        .into_iter()
        .map(|sub| {
            let mut label = sub.get_name().to_owned();
            let aliases = sub.get_visible_aliases().collect::<Vec<_>>();
            if !aliases.is_empty() {
                label.push_str(&format!(" ({})", aliases.join(", ")));
            }
            let about = if sub.get_name() == "help" {
                "Show help for a command".to_owned()
            } else {
                sub.get_about().map(ToString::to_string).unwrap_or_default()
            };
            (label, about)
        })
        .collect();
    let width = rows
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or_default();
    let mut list = format!("{heading}:");
    for (name, about) in rows {
        list.push_str(&format!("\n  {name:width$}  {about}"));
    }
    list
}

type Aliases = std::collections::BTreeMap<String, String>;

// Build the help index from registered names, including aliases such as `container ps`.
fn docker_aliases(root: &Command) -> Aliases {
    let mut result = Aliases::new();
    for group in ["container", "image", "network", "volume", "system"] {
        let Some(parent) = root.find_subcommand(group) else {
            continue;
        };
        for sub in parent.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            let action = sub.get_name();
            let mut paths = std::iter::once(action)
                .chain(sub.get_visible_aliases())
                .map(|name| format!("pvisor {group} {name}"))
                .collect::<Vec<_>>();
            let short = match (group, action) {
                ("container", "ls") => Some("ps"),
                ("image", "ls") => Some("images"),
                ("image", "rm") => Some("rmi"),
                #[cfg(unix)]
                ("container" | "image" | "system", action)
                    if action != "inspect" && docker_command(action) =>
                {
                    Some(action)
                }
                _ => None,
            };
            if let Some(name) = short
                && root
                    .find_subcommand(name)
                    .is_some_and(|cmd| !cmd.is_hide_set())
            {
                paths.push(format!("pvisor {name}"));
            }
            if paths.len() > 1 {
                let list = paths.join(", ");
                for path in paths {
                    result.insert(path, list.clone());
                }
            }
        }
    }
    result
}

fn decorate(command: Command, aliases: &Aliases) -> Command {
    let name = command
        .get_bin_name()
        .unwrap_or(command.get_name())
        .to_owned();
    if command.get_name() == "help" {
        let parent = name.strip_suffix(" help").unwrap_or("pvisor");
        let example = match parent {
            "pvisor" => "container run",
            "pvisor builder" => "prune",
            "pvisor checkpoint" => "list",
            "pvisor daemon" => "start",
            "pvisor compose" => "up",
            "pvisor system" => "info",
            _ => "ls",
        };
        let text = format!(
            "Show help for a command\n\nUsage: {name} [COMMAND...]\n\nExamples:\n  {name} {example}\n"
        );
        let internal = parent == "pvisor daemon";
        return command
            .hide(internal)
            .about("Show help for a command")
            .override_help(text);
    }
    let path = name.strip_prefix("pvisor ").unwrap_or(&name);
    let grouped_inspect = matches!(path, "image inspect" | "container inspect");
    #[cfg(unix)]
    let docker = docker_command(path.split(' ').next().unwrap_or(path));
    #[cfg(windows)]
    let docker = false;
    let mut extra = command
        .get_after_help()
        .map(ToString::to_string)
        .unwrap_or_default();
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if path == "run" {
        extra = format!("{}\n\n{extra}", crate::cli::TASK_INTRO);
    }
    #[cfg(unix)]
    if matches!(path, "exec" | "kill") {
        extra = "Native tasks: use ./stage, an absolute stage path, last or a full run-UUID.\n\
                 A registered container ID keeps container semantics."
            .into();
    }
    if matches!(path, "exec" | "container exec") {
        extra.push_str("\nNAME@VERSION starts an independent offline VM from an unapplied OCI stage.\nUse pvisor history NAME first. Only the saved workspace is restored.");
    }
    if !docker {
        let names = command.get_visible_aliases().collect::<Vec<_>>();
        if !names.is_empty() {
            extra.push_str(&format!("Aliases:\n  {}", names.join(", ")));
        }
    }
    let samples = examples(path);
    if !samples.is_empty() {
        if !extra.is_empty() {
            extra.push_str("\n\n");
        }
        extra.push_str("Examples:");
        for args in samples {
            extra.push_str(format!("\n  {name} {args}").trim_end());
        }
    }
    let command = if docker {
        usage(command, &name)
    } else {
        command
    };
    #[cfg(unix)]
    let task_overrides: Vec<_> = crate::session::args::FileOptions::override_ids(&command)
        .cloned()
        .collect();
    let command = command
        .mut_args(|arg| {
            #[cfg(unix)]
            if matches!(path, "run" | "container run") {
                let id = arg.get_id().as_str();
                if matches!(
                    id,
                    "workspace_stage"
                        | "workspace_from"
                        | "versioned"
                        | "managed_memory"
                        | "memory_pool"
                        | "vm_shared_memory_pool"
                        | "shared_kernel_base"
                        | "branchable"
                        | "timeout"
                        | "result_file"
                        | "no_agent_defaults"
                ) {
                    return arg.help_heading("pVisor extensions");
                }
                if task_overrides.contains(arg.get_id()) {
                    return arg.hide(true);
                }
                if matches!(id, "config" | "spec" | "stage") {
                    return arg
                        .hide(path == "container run")
                        .help_heading("Native tasks");
                }
            }
            if grouped_inspect
                && matches!(
                    arg.get_id().as_str(),
                    "files"
                        | "checkpoint"
                        | "at"
                        | "output_dir"
                        | "after_separator"
                        | "kind"
                        | "selectors"
                )
            {
                return arg.hide(true);
            }
            if matches!(path, "kill" | "container kill") {
                if path == "container kill" && arg.get_id() == "output_dir" {
                    return arg.hide(true);
                }
                if matches!(arg.get_id().as_str(), "json" | "output_dir") {
                    return arg.help_heading("pVisor extensions");
                }
            }
            arg
        })
        .mut_subcommands(|sub| decorate(sub, aliases));
    let command = crate::options::sorted(command);
    let group = command.has_subcommands() && command.get_name() != "pvisor";
    let has_options = command
        .get_arguments()
        .any(|arg| !arg.is_hide_set() && arg.get_long() != Some("help"));
    if group && (docker || !has_options) {
        let mut children: Vec<_> = command
            .get_subcommands()
            .filter(|sub| !sub.is_hide_set())
            .collect();
        children.sort_by_key(|sub| sub.get_name());
        let list = command_list(
            if docker {
                "Commands"
            } else {
                "Available Commands"
            },
            children,
        );
        if docker {
            let template = if has_options {
                "{usage-heading}  {usage}\n\n{about-with-newline}\nOptions:\n{options}{after-help}"
            } else {
                "{usage-heading}  {usage}\n\n{about}{after-help}"
            };
            return command
                .help_template(template)
                .after_help(format!("{list}\n\nRun '{name} COMMAND --help' for more information on a command.\n\n{extra}"));
        }
        command
            .after_help(format!("{list}\n\n{extra}"))
            .help_template("{about-with-newline}\n{usage-heading}\n  {usage}{after-help}")
    } else if docker {
        let mut template = String::from("{usage-heading}  {usage}\n\n{about-with-newline}");
        if let Some(names) = aliases.get(&name) {
            template.push_str(&format!("\nAliases:\n  {names}\n"));
        }
        template.push_str("\n{all-args}{after-help}");
        command.help_template(template).after_help(extra)
    } else if extra.is_empty() {
        command
    } else {
        command.after_help(extra)
    }
}

fn usage(command: Command, name: &str) -> Command {
    let suffix = match name.strip_prefix("pvisor ").unwrap_or(name) {
        "builder" | "container" | "image" | "network" | "system" | "volume" => "COMMAND",
        "compose" => "[OPTIONS] COMMAND",
        "ps" | "container ls" | "version" | "info" | "system info" => "[OPTIONS]",
        "exec" | "container exec" => "[OPTIONS] CONTAINER COMMAND [ARG...]",
        "kill" | "container kill" | "start" | "container start" | "stop" | "container stop"
        | "restart" | "container restart" | "rm" | "container rm" => {
            "[OPTIONS] CONTAINER [CONTAINER...]"
        }
        "wait" | "container wait" => "CONTAINER [CONTAINER...]",
        "attach" | "container attach" | "logs" | "container logs" => "[OPTIONS] CONTAINER",
        "port" | "container port" => "CONTAINER [PRIVATE_PORT[/tcp]]",
        "container export" => "[OPTIONS] CONTAINER",
        "images" | "image ls" => "[OPTIONS] [REPOSITORY[:TAG]]",
        "rmi" | "image rm" => "[OPTIONS] IMAGE [IMAGE...]",
        "pull" | "image pull" => "[OPTIONS] NAME[:TAG|@DIGEST]",
        "build" | "image build" => "[OPTIONS] PATH",
        "push" | "image push" => "[OPTIONS] <IMAGE> --to <URI>",
        "image inspect" => "[OPTIONS] IMAGE [IMAGE...]",
        "container inspect" => "[OPTIONS] CONTAINER [CONTAINER...]",
        "inspect" => {
            "[OPTIONS] [--] NAME...\n  pvisor inspect --files [OPTIONS] [SOURCE] [-- COMMAND...]"
        }
        _ => return command,
    };
    command.override_usage(format!("{name} {suffix}"))
}

fn examples(path: &str) -> &'static [&'static str] {
    #[cfg(windows)]
    match path {
        "logs" | "container logs" => return &["web", "-f web"],
        "pull" | "image pull" => return &["alpine:3.20"],
        "images" | "image ls" => return &["", "-q"],
        "image" => return &["ls", "pull alpine:3.20"],
        _ => {}
    }
    match path {
        "version" => &["", "--format {{.Client.Version}}"],
        "info" | "system info" => &["", "--format json"],
        "system" => &["info"],
        "daemon" => &["start --cache-server --memory-pool", "status", "stop"],
        "daemon start" => &[
            "--cache-server --memory-pool",
            "--pressure-server --pressure-config pressure.json",
            "--sandbox-server --sandbox-image ubuntu:24.04 --cgroup-root /sys/fs/cgroup/pvd",
        ],
        "daemon stop" | "daemon status" => &[""],
        "build" | "image build" => &[
            "--check .",
            "-t myapp:dev .",
            "-f Dockerfile.prod -t myapp:prod .",
        ],
        "builder" => &["prune --filter until=24h"],
        "builder prune" => &["--filter until=24h", "--keep-storage 2GB"],
        "compose" => &["-f compose.yaml config", "--env-file dev.env up -d", "ps"],
        "compose build" => &[
            "--check",
            "--with-dependencies --build-arg VERSION=1 web",
            "--no-cache web",
        ],
        "compose config" => &["--quiet", "--services", "--images", "--format json web"],
        "compose down" => &["", "--remove-orphans"],
        "compose exec" => &["web sh", "-T web printenv PATH"],
        "compose logs" => &["", "--tail 50 --timestamps -f web"],
        "compose port" => &["web 8080"],
        "compose ps" => &["-a", "-q web"],
        "compose pull" => &["", "web db"],
        "compose restart" => &["web", "-t 30 web db"],
        "compose run" => &[
            "--rm web python manage.py migrate",
            "--rm --no-deps web env",
        ],
        "compose start" => &["", "web"],
        "compose stop" => &["web", "-t 30 web db"],
        "compose up" => &["--foreground", "-d", "--build --wait web"],
        "container" => &["ls -a", "run --rm --network none alpine:3.20 echo hello"],
        "container branch" => &["base --names worker1 worker2"],
        "container exists" => &["web"],
        "container offload" | "container resume" => &["worker1"],
        "cp" | "container cp" => &[
            "web:/etc/hosts ./hosts",
            "./app.conf web:/tmp/app.conf",
            "web:/reports -",
        ],
        "attach" | "container attach" => &["dev", "--no-stdin web"],
        "exec" | "container exec" => &[
            "-it web sh",
            "web printenv PATH",
            "--name retry edit@2 sh test.sh",
        ],
        "export" => &["-o web.tar web", "last --output ./results --path src"],
        "container export" => &["-o web.tar web"],
        "onboard" => &["--demo", ""],
        "doctor" => &["", "--check-vm", "--workspace .", "--json"],
        "image df" | "image verify" => &["", "--json"],
        "image owners" => &[
            "",
            "--migrate /srv/home-a --migrate /srv/home-b",
            "--retire 8:12345",
        ],
        "image stats" => &["--json", "--endpoint tcp://127.0.0.1:8081"],
        "image exists" => &["alpine:3.20"],
        "tag" | "image tag" => &["myapp:dev myapp:stable"],
        "untag" | "image untag" => &["myapp:dev myapp:stable"],
        "image inspect" => &["alpine:3.20", "--format '{{.Pvisor.Source}}' alpine:lazy"],
        "image prune" => &["--dry-run", "--until 24h --dry-run"],
        "image prune-staging" => &[""],
        "images" | "image ls" => &["", "-q"],
        "inspect" => &["web", "--format json web", "--files last -- ls"],
        "container inspect" => &["web", "--format json web"],
        "kill" => &["-s TERM web", "last"],
        "container kill" => &["-s TERM web"],
        "logs" | "container logs" => &[
            "web",
            "--tail 100 web",
            "-n 0 -f web",
            "--since 10m -t web",
            "--latest-run web",
        ],
        "port" | "container port" => &["web", "web 8080/tcp"],
        "network" => &["ls", "inspect dev"],
        "network create" => &["dev", "--subnet 192.168.50.0/24 dev"],
        "network inspect" | "network rm" => &["dev"],
        "network ls" | "volume ls" => &["", "-q"],
        "ps" | "container ls" => &["-a", "-aq --no-trunc"],
        "pull" | "image pull" => &[
            "alpine:3.20",
            "alpine:lazy --from \"$SOURCE\"",
            "alpine:lazy --from \"$SOURCE\" --refresh",
        ],
        "push" | "image push" => &[
            "alpine:3.20 --to file:///tmp/images",
            "myapp:dev --to s3://my-bucket/releases",
        ],
        "restart" | "container restart" => &["web", "-t 30 web db"],
        "rm" | "container rm" => &["web", "web db", "-i build"],
        "rmi" | "image rm" => &["myapp:dev"],
        #[cfg(target_os = "linux")]
        "run" | "container run" => &[
            "--rm --network none alpine:3.20 echo hello",
            "-it --rm alpine:3.20 sh",
            "--network none @host echo hello",
            "-it -v ../stage-review:/:stage @root /bin/sh",
        ],
        #[cfg(not(target_os = "linux"))]
        "run" | "container run" => &[
            "--rm --network none alpine:3.20 echo hello",
            "-it --rm alpine:3.20 sh",
        ],
        "start" | "container start" => &["web", "web db"],
        "stop" | "container stop" => &["web", "-t 30 web db"],
        "volume" => &["create app-data", "ls"],
        "volume create" | "volume inspect" | "volume rm" => &["app-data"],
        "wait" | "container wait" => &["web", "web db"],
        "apply" => &[
            "edit --interactive",
            "edit@stable --dry-run --diff --all",
            "edit --reviewed REVIEW_ID --path src --dry-run --diff --json",
            "edit --approved APPROVAL_ID --path src --json",
        ],
        "checkpoint" => &["list last", "create last --kind workspace"],
        "checkpoint create" => &["last --kind workspace", "last --kind execution"],
        "checkpoint delete" | "checkpoint show" | "checkpoint verify" => &["last CHECKPOINT_ID"],
        "checkpoint gc" => &["last --kind workspace"],
        "checkpoint import-base" => &["last ./rootfs"],
        "checkpoint list" => &["last", "last --kind execution --json"],
        "checkpoint verify-base" => &["last BASE_ID"],
        "drop" => &[
            "edit --interactive",
            "edit --reviewed REMAINING_REVIEW_ID --json",
        ],
        "fork" => &["last --name experiment -- sh"],
        "history" => &[
            "edit",
            "pin edit@3 stable",
            "edit --pinned",
            "unpin edit@stable",
            "edit --applied",
        ],
        "history pin" => &["edit stable", "edit@3 tested", "edit@latest candidate"],
        "history unpin" => &["edit@stable"],
        "resume" | "suspend" => &["last"],
        "review" => &[
            "edit --diff",
            "edit@1..2 --diff",
            "edit --files",
            "edit --details",
            "edit --history",
            "../stage-review --json",
        ],
        #[cfg(target_os = "macos")]
        "spawn" => &[
            "-- echo hello",
            "--vm --rootfs image=alpine:3.20 --stage ../stage-review -- /bin/sh",
        ],
        #[cfg(not(target_os = "macos"))]
        "spawn" => &["-- echo hello", "--safe --stage ../stage-review -- claude"],
        "status" => &["last", "last --lifecycle --json"],
        _ => &[],
    }
}
