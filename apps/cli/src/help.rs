//! Help presentation shared by the pvisor frontends.
use clap::{
    Command,
    error::{ContextKind, ContextValue, ErrorKind},
};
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

pub(crate) fn unknown_option(error: &clap::Error) -> bool {
    matches!(error.kind(), ErrorKind::UnknownArgument | ErrorKind::InvalidSubcommand)
        && [ContextKind::InvalidArg, ContextKind::InvalidSubcommand].iter().any(|key| {
            matches!(error.get(*key), Some(ContextValue::String(arg)) if arg.starts_with('-') && arg != "-")
        })
}

pub(crate) fn exit(error: clap::Error) -> ! {
    if unknown_option(&error) {
        let _ = error.print();
        std::process::exit(125);
    }
    error.exit()
}

// Only command names can introduce help. A guest may receive literal "help --help".
pub(crate) fn normalize(command: &Command, args: &mut Vec<OsString>, offset: usize) {
    if !args
        .last()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        return;
    }
    let mut group = command;
    for index in offset..args.len() {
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
    decorate(command)
}

pub(crate) fn command_list(heading: &str, commands: Vec<&Command>) -> String {
    let mut rows: Vec<_> = commands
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
    rows.sort_unstable();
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

fn decorate(command: Command) -> Command {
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
    let mut names: Vec<_> = command
        .get_arguments()
        .filter_map(|arg| arg.get_long().map(str::to_owned))
        .collect();
    names.sort_unstable();
    let path = name.strip_prefix("pvisor ").unwrap_or(&name);
    let show_feature = matches!(
        path,
        "pvisor" | "feature" | "spawn" | "run" | "container run"
    );
    let grouped_inspect = matches!(path, "image inspect" | "container inspect");
    let aliases = command.get_visible_aliases().collect::<Vec<_>>();
    let mut extra = command
        .get_after_help()
        .map(ToString::to_string)
        .unwrap_or_default();
    if !aliases.is_empty() {
        extra.push_str(&format!("Aliases:\n  {}", aliases.join(", ")));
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
    let command = match path {
        "push" | "image push" | "image publish" =>
            command.override_usage(format!("{name} [OPTIONS] <IMAGE> --to <URI>")),
        "image inspect" => command.override_usage("pvisor image inspect [OPTIONS] <IMAGE>..."),
        "container inspect" => command.override_usage("pvisor container inspect [OPTIONS] <CONTAINER>..."),
        "inspect" => command.override_usage("pvisor inspect [OPTIONS] [--] NAME...\n  pvisor inspect --files [OPTIONS] [SOURCE] [-- COMMAND...]"),
        _ => command,
    };
    let command = command
        .mut_args(|arg| {
            if arg.get_long() == Some("feature") && !show_feature {
                return arg.hide(true);
            }
            if grouped_inspect
                && matches!(
                    arg.get_id().as_str(),
                    "files"
                        | "checkpoint"
                        | "output_dir"
                        | "after_separator"
                        | "kind"
                        | "selectors"
                )
            {
                return arg.hide(true);
            }
            if matches!(
                (path, arg.get_id().as_str()),
                ("container inspect", "images_dir")
                    | (
                        "container exec" | "container kill",
                        "session" | "output_dir"
                    )
            ) {
                return arg.hide(true);
            }
            match arg
                .get_long()
                .and_then(|long| names.binary_search_by(|s| s.as_str().cmp(long)).ok())
            {
                Some(order) => arg.display_order(order),
                None => arg,
            }
        })
        .mut_subcommands(decorate);
    let group = command.has_subcommands() && command.get_name() != "pvisor";
    if group
        && command
            .get_arguments()
            .all(|arg| arg.is_hide_set() || arg.get_long() == Some("help"))
    {
        let list = command_list(
            "Available Commands",
            command
                .get_subcommands()
                .filter(|sub| !sub.is_hide_set())
                .collect(),
        );
        command
            .after_help(format!("{list}\n\n{extra}"))
            .help_template("{about-with-newline}\n{usage-heading}\n  {usage}{after-help}")
    } else if extra.is_empty() {
        command
    } else {
        command.after_help(extra)
    }
}

fn examples(path: &str) -> &'static [&'static str] {
    #[cfg(windows)]
    match path {
        "pull" | "image pull" => return &["alpine:3.20"],
        "images" | "image ls" => return &["", "-q"],
        "image" => return &["ls", "pull alpine:3.20"],
        _ => {}
    }
    match path {
        "daemon" => &["start --cache-server --memory-pool", "status", "stop"],
        "daemon start" => &[
            "--cache-server --memory-pool",
            "--pressure-server --pressure-config pressure.json",
            "--sandbox-server --images-dir /srv/pvi --cgroup-root /sys/fs/cgroup/pvd",
        ],
        "daemon stop" | "daemon status" => &[""],
        "image registry list" => &[""],
        "image prepare" => &["--name ubuntu --image ubuntu:24.04"],
        "image registry" => &["list"],
        "image registry add" => &["mirror https://mirror.example/pvisor --download-only"],
        "image registry move" => &["mirror 1"],
        "image registry remove" => &["mirror"],
        "build" | "image build" => &["-t myapp:dev .", "-f Dockerfile.prod -t myapp:prod ."],
        "builder" => &["prune --filter until=24h"],
        "builder prune" => &["--filter until=24h", "--keep-storage 2GB"],
        "compose" => &["-f compose.yaml config", "up -d", "ps"],
        "compose build" => &["web", "--no-cache web"],
        "compose config" => &["--quiet", "--services"],
        "compose down" => &["", "--remove-orphans"],
        "compose exec" => &["web sh", "-T web printenv PATH"],
        "compose logs" => &["", "-f web"],
        "compose ps" => &["-a", "-q web"],
        "compose pull" => &["", "web db"],
        "compose start" => &["", "web"],
        "compose stop" => &["web", "-t 30 web db"],
        "compose up" => &["-d", "--build --wait web"],
        "container" => &["ls -a", "run --rm alpine:3.20 echo hello"],
        "container branch" => &["base --names worker1 worker2"],
        "container offload" | "container resume" => &["worker1"],
        "cp" | "container cp" => &["web:/etc/hosts ./hosts", "./app.conf web:/tmp/app.conf"],
        "exec" | "container exec" => &["-it web sh", "web printenv PATH"],
        "export" => &["-o web.tar web", "last --output ./results --path src"],
        "doctor" | "image df" | "image verify" | "vm-check" => &["", "--json"],
        "image stats" => &["--json", "--endpoint tcp://127.0.0.1:8081"],
        "image inspect" => &[
            "alpine:3.20",
            "--format '{{.Pvisor.Source}}' alpine:lazy",
            "base --images-dir ./templates",
        ],
        "image prune" => &["--dry-run", "--until 24h --dry-run"],
        "image prune-staging" => &[""],
        "images" | "image ls" => &["", "-q", "--images-dir ./templates"],
        "inspect" => &["web", "--format json web", "--files last -- ls"],
        "container inspect" => &["web", "--format json web"],
        "kill" => &["-s TERM web", "--session last"],
        "container kill" => &["-s TERM web"],
        "logs" | "container logs" => &["web", "-f web"],
        "network" => &["ls", "inspect dev"],
        "network create" => &["dev", "--subnet 192.168.50.0/24 dev"],
        "network inspect" | "network rm" => &["dev"],
        "network ls" | "volume ls" => &["", "-q"],
        "ps" | "container ls" => &["-a", "-aq --no-trunc"],
        "pull" | "image pull" => &[
            "alpine:3.20",
            "alpine:lazy --from \"$SOURCE\"",
            "alpine:lazy --from \"$SOURCE\" --refresh",
            "base --images-dir ./templates",
        ],
        "push" | "image push" | "image publish" => &[
            "alpine:3.20 --to file:///tmp/images",
            "myapp:dev --to s3://my-bucket/releases",
            "base --images-dir ./templates --to gs://my-bucket/templates",
        ],
        "restart" | "container restart" => &["web", "-t 30 web db"],
        "rm" | "container rm" => &["web", "web db", "-i build"],
        "rmi" | "image rm" => &["myapp:dev"],
        #[cfg(target_os = "linux")]
        "run" | "container run" => &[
            "--rm alpine:3.20 echo hello",
            "-it --rm alpine:3.20 sh",
            "--network none @host echo hello",
            "-it -v ../stage-review:/:stage @root /bin/sh",
        ],
        #[cfg(not(target_os = "linux"))]
        "run" | "container run" => &["--rm alpine:3.20 echo hello", "-it --rm alpine:3.20 sh"],
        "start" | "container start" => &["web", "web db"],
        "stop" | "container stop" => &["web", "-t 30 web db"],
        "volume" => &["create app-data", "ls"],
        "volume create" | "volume inspect" | "volume rm" => &["app-data"],
        "wait" | "container wait" => &["web", "web db"],
        "apply" => &[
            "edit --interactive",
            "edit --reviewed REVIEW_ID --path src --dry-run --json --json-diff",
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
        "feature" => &["list", "--json"],
        "fork" => &["last --name experiment -- sh"],
        "pvisor-replay" => &["--config replay.toml", "--request request.json"],
        "resume" | "suspend" => &["last"],
        "review" => &[
            "edit --diff",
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
