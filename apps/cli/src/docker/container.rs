use super::*;
use crate::host::{SessionCommand, frontend::Frontend};
use crate::session::exec as session_exec;
use crate::session::stage_source::control_target;
use std::path::Path;

fn exec_staged(
    args: &Exec,
    select: impl FnOnce() -> anyhow::Result<pvisor::ExecutionRecord>,
) -> anyhow::Result<i32> {
    ensure!(
        args.env.is_empty()
            && args.env_files.is_empty()
            && args.cwd.is_none()
            && args.user.is_none(),
        "Session exec inherits cwd, environment and identity; overrides are unsupported"
    );
    ensure!(
        args.detach_keys.is_none(),
        "--detach-keys requires an image container"
    );
    let _terminal = Terminal::new(args.tty, args.interactive)?;
    session_exec::run(select, &args.invocation[1..], args.interactive, args.tty)
}

pub(super) fn exec(args: Exec, grouped: bool) -> anyhow::Result<i32> {
    let selector = &args.invocation[0];
    if let Some((source, version)) =
        crate::session::stage_source::split_version(Path::new(selector))?
    {
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        bail!("historical exec of {source:?}@{version} requires Linux x86-64 RNGK");
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            use crate::session::stage_source::{MountHint, resolve};
            use std::io::IsTerminal;
            ensure!(
                args.env.is_empty()
                    && args.env_files.is_empty()
                    && args.cwd.is_none()
                    && args.user.is_none()
                    && args.detach_keys.is_none(),
                "historical exec supports --name, -i and -t only; it uses the pinned image, original user and working directory"
            );
            ensure!(
                !args.tty || args.interactive && io::stdin().is_terminal(),
                "historical exec -t requires -i and a terminal"
            );
            let store = Store::discover()?;
            let home = pvisor::default_session_home();
            let child = if let Some(instance) = crate::session::stage_source::image(&source, &home)?
                && instance.state == "running"
            {
                let history = store.live_versions(&instance)?;
                store.branch_version(
                    &history,
                    &version,
                    args.name,
                    args.invocation[1..].to_vec(),
                    args.interactive,
                    args.tty.then(terminal_size),
                )?
            } else {
                let selected = resolve(Some(&source), &home, None, MountHint::Unsupported("exec"))?;
                store.create_from_version(
                    &selected.record,
                    &version,
                    args.name,
                    args.invocation[1..].to_vec(),
                    args.interactive,
                    args.tty.then(terminal_size),
                )?
            };
            eprintln!(
                "Created {} from {selector} (fresh offline VM; workspace only, not processes or rootfs edits)",
                child.name
            );
            return super::run::launch(
                store,
                child,
                false,
                Connection {
                    detach_keys: None,
                    sig_proxy: true,
                },
            );
        }
    }
    ensure!(
        args.name.is_none(),
        "--name requires a saved workspace target such as edit@2"
    );
    if !grouped && let Some(record) = control_target(selector, &pvisor::default_session_home())? {
        return exec_staged(&args, || Ok(record));
    }
    let store = Store::discover()?;
    let instance = match store.resolve_container(selector)? {
        docker::Container::Image(instance) => instance,
        docker::Container::Staged(staged) => return exec_staged(&args, || staged.record()),
    };
    let _terminal = Terminal::new(args.tty, args.interactive)?;
    let mut stream = store.connect(&instance)?;
    let (mut env, unset_env) = environment(&args.env, &args.env_files)?;
    if args.tty && !instance.env.contains_key("TERM") && !unset_env.iter().any(|key| key == "TERM")
    {
        env.entry("TERM".into()).or_insert_with(|| "xterm".into());
    }
    let tty = args.tty.then(terminal_size);
    GuestFrameWrite::write_frame(
        &mut stream,
        &GuestRequest::Exec {
            argv: args.invocation[1..].to_vec(),
            env,
            unset_env,
            cwd: args.cwd,
            user: args.user,
            tty,
        },
    )?;
    let first: GuestReply = GuestFrameRead::read_frame(&mut stream)?;
    match first {
        GuestReply::Ready => {}
        GuestReply::Error { message } => {
            eprintln!("{message}");
            if let Ok(GuestReply::Exit { code }) = GuestFrameRead::read_frame(&mut stream) {
                return Ok(code);
            }
            return Ok(125);
        }
        _ => bail!("unexpected guest response"),
    }
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(None)?;
    if args.interactive {
        let mut input = stream.try_clone()?;
        std::thread::spawn(move || {
            if let Ok(true) = run::send_stdin(&mut input, tty, args.detach_keys.unwrap_or_default())
            {
                let _ = GuestFrameWrite::write_frame(&mut input, &GuestStdin::Detach {});
            }
        });
    } else {
        GuestFrameWrite::write_frame(&mut stream, &GuestStdin::Eof {})?;
    }
    loop {
        match GuestFrameRead::read_frame(&mut stream)? {
            GuestReply::Output { stream: 1, bytes } => {
                io::stdout().write_all(&bytes)?;
                io::stdout().flush()?;
            }
            GuestReply::Output { stream: 2, bytes } => {
                io::stderr().write_all(&bytes)?;
                io::stderr().flush()?;
            }
            GuestReply::Ready => bail!("read escape sequence"),
            GuestReply::Exit { code } => return Ok(code),
            GuestReply::Error { message } => bail!("{message}"),
            _ => bail!("invalid guest output channel"),
        }
    }
}

fn stop_duration(seconds: i64) -> Duration {
    if seconds == -1 {
        Duration::MAX
    } else {
        Duration::from_secs(seconds as u64)
    }
}

pub(super) fn branch(
    source: &str,
    names: &[String],
    offload: bool,
    pressure_cgroup: &[PathBuf],
    memory_pool: Option<&std::path::Path>,
) -> anyhow::Result<i32> {
    let store = Store::discover()?;
    let children = if pressure_cgroup.is_empty() {
        store.fork_running_with_offload(source, names, offload)?
    } else {
        store.fork_running_with_pressure(source, names, pressure_cgroup, memory_pool)?
    };
    for child in children {
        println!("{}", child.name);
    }
    Ok(0)
}

pub(super) fn start(args: Start) -> anyhow::Result<i32> {
    ensure!(
        !args.attach || args.select.containers.len() == 1,
        "start --attach requires exactly one container"
    );
    let store = Store::discover()?;
    if args.attach {
        let (started, output) = store.start_attached(&args.select.containers[0])?;
        let _signals = if started.state == "exited" {
            None
        } else {
            Some(run::Signals::forward(store, started.clone())?)
        };
        return output.follow(&started.generation, &mut io::stdout(), &mut io::stderr());
    }
    batch(&args.select.containers, |selector| {
        store.start(selector)?;
        println!("{selector}");
        Ok(())
    })
}

pub(super) fn kill(args: Kill, grouped: bool) -> anyhow::Result<i32> {
    let signal = pvisor_init::api::GuestSignal::parse_signal(args.signal.as_str())?;
    ensure!(
        !grouped || args.output_dir.is_none(),
        "--store requires top-level kill"
    );
    let home = pvisor::default_session_home();
    let storage = args.output_dir.as_deref().unwrap_or(&home);
    let mut frontend = None;
    let mut store = None;
    let status = batch(&args.selectors, |selector| {
        if frontend.as_ref().and_then(Frontend::interruption).is_some() {
            return Ok(());
        }
        let source = if grouped {
            None
        } else if args.output_dir.is_some() {
            Some(pvisor::resolve_session(Some(Path::new(selector)), storage)?)
        } else {
            control_target(selector, storage)?
        };
        let Some(record) = source else {
            let store = match &store {
                Some(store) => store,
                None => store.insert(Store::discover()?),
            };
            let id = store.signal_container(selector, &args.signal)?;
            if args.json {
                println!("{}", serde_json::json!({"Id":id,"Signal":signal}));
            } else {
                println!("{selector}");
            }
            return Ok(());
        };
        ensure!(
            [9, 15].contains(&signal),
            "native task profile does not support arbitrary process signals"
        );
        let frontend = match &frontend {
            Some(frontend) => frontend,
            None => frontend.insert(Frontend::new()?),
        };
        let code = frontend.call(SessionCommand::Kill(crate::session::status::KillArgs {
            selector: record.stage_dir(),
            output_dir: storage.to_owned(),
            json: args.json,
        }))?;
        ensure!(code == 0, "Session cancellation failed with code {code}");
        Ok(())
    })?;
    Ok(frontend
        .as_ref()
        .and_then(Frontend::interruption)
        .unwrap_or(status))
}

pub(super) fn stop(store: Store, args: Stop) -> anyhow::Result<i32> {
    batch(&args.containers, |selector| {
        store.stop_container(
            selector,
            args.timeout.map(stop_duration),
            args.signal.as_deref(),
        )?;
        println!("{selector}");
        Ok(())
    })
}

pub(super) fn restart(store: Store, args: Restart) -> anyhow::Result<i32> {
    batch(&args.containers, |selector| {
        store.restart(selector, args.timeout.map(stop_duration))?;
        println!("{selector}");
        Ok(())
    })
}

pub(super) fn wait(store: Store, args: Select) -> anyhow::Result<i32> {
    batch_results(store.wait_each(&args.containers)?.map(|result| {
        println!("{}", result?);
        Ok(())
    }))
}

fn copy_endpoint(value: &str) -> anyhow::Result<Option<(&str, PathBuf)>> {
    if let Some((container, path)) = value.split_once(':')
        && !container.contains('/')
    {
        ensure!(
            !container.is_empty() && !path.is_empty(),
            "invalid CONTAINER:PATH"
        );
        return Ok(Some((container, Path::new("/").join(path))));
    }
    Ok(None)
}

pub(super) fn cp(args: Copy) -> anyhow::Result<i32> {
    ensure!(args.source != "-", "cp archive stdin is unsupported");
    match (
        copy_endpoint(&args.source)?,
        copy_endpoint(&args.destination)?,
    ) {
        (Some((container, path)), None) => {
            let store = Store::discover()?;
            let result = if args.destination == "-" {
                store.copy_archive(container, &path, &mut io::stdout().lock())
            } else {
                store.copy_from(container, &path, Path::new(&args.destination))
            };
            if let Err(error) = result {
                if let Ok(selected) = store.resolve_container(container)
                    && let Some(hint) = staged_copy_hint(&selected, &path)
                {
                    bail!("{error:#}\n{hint}");
                }
                return Err(error);
            }
        }
        (None, Some((container, path))) => {
            Store::discover()?.copy_to(Path::new(&args.source), container, &path)?
        }
        _ => bail!("cp requires exactly one CONTAINER:PATH endpoint"),
    }
    Ok(0)
}

pub(super) fn review_commands(selector: &str, mounts: &[docker::Mount]) -> String {
    let command = format!("pvisor review {selector} --files");
    if mounts.iter().filter(|m| m.staged).count() <= 1 {
        return command;
    }
    let mut commands = Vec::new();
    for mount in mounts.iter().filter(|m| m.staged) {
        if !mount
            .target
            .to_str()
            .is_some_and(|s| !s.chars().any(char::is_control))
        {
            return format!("pvisor inspect {selector} --format '{{{{json .Pvisor.Changes}}}}'");
        }
        commands.push(format!(
            "{command} --mount {}",
            crate::terminal::shell::quote_path(&mount.target)
        ));
    }
    commands.join("\n  ")
}

fn staged_copy_hint(container: &docker::Container, path: &Path) -> Option<String> {
    use crate::terminal::shell::quote_path;
    let selector =
        crate::session::stage_source::container_argument(container.name(), container.id());
    let mut hint =
        format!("After exit, list staged project paths: pvisor review {selector} --files");
    let project = match container {
        docker::Container::Staged(binding) => binding.record().ok().and_then(|r| r.workspace),
        docker::Container::Image(i) => {
            let mut mounts = i.config.mounts.iter().filter(|m| m.staged);
            let first = mounts.next()?;
            if mounts.next().is_some() {
                let commands = review_commands(selector, &i.config.mounts);
                return Some(format!(
                    "After exit, review each staged mount:\n  {commands}\nUse review --details for mount-specific export commands."
                ));
            }
            Some(first.target.clone())
        }
    };
    if let Some(root) = project
        && let Ok(file) = path.strip_prefix(root)
        && !file.as_os_str().is_empty()
        && file
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        && file
            .to_str()
            .is_some_and(|s| !s.chars().any(char::is_control))
    {
        hint.push_str(&format!(
            "\nIf listed, export to a new directory outside the project:\n  pvisor export {selector} --path={} -o ../build-results\nCheck ../build-results/files/ and manifest.json. Export keeps changes staged.",
            quote_path(file)
        ));
    } else {
        hint.push_str("\nFor a listed path, use pvisor export with --path relative to the project root and -o NEW_DIRECTORY.");
    }
    Some(hint)
}

pub(super) fn rm(store: Store, args: Remove) -> anyhow::Result<i32> {
    if args.interactive {
        let [selector] = args.containers.as_slice() else {
            bail!("rm -i requires exactly one stopped @host or @root container");
        };
        let container = store.resolve_container(selector)?;
        let docker::Container::Staged(binding) = &container else {
            bail!(
                "rm -i only releases a stopped foreground task. For image containers, review each :stage bind separately before rm."
            );
        };
        let record = binding.record()?;
        record.require_stopped()?;
        let code =
            Frontend::new()?.call(SessionCommand::Drop(crate::session::status::SelectArgs {
                no_hints: false,
                release: Some((record.session_id.clone(), container.name().to_owned())),
                selector: record.stage_dir(),
                output_dir: pvisor::default_session_home(),
                interactive: true,
                reviewed: None,
                mount: None,
                container: None,
                json: false,
            }))?;
        if code != 0 {
            return Ok(code);
        }
        store.release_discarded(&record, container.name()).with_context(|| format!(
            "Changes discarded, but name release was not confirmed. Check pvisor ps -a --no-trunc for {} before retrying rm", container.id()
        ))?;
        println!(
            "Discarded remaining changes and released {}. Applied files and exports remain.",
            container.name()
        );
        return Ok(0);
    }
    batch(&args.containers, |selector| {
        let result = if args.retired {
            store.remove_retired(selector)
        } else if args.force {
            store.force_remove_with_timeout(
                selector,
                args.volumes,
                Duration::from_secs(args.timeout.unwrap_or(0)),
            )
        } else {
            store.remove(selector, args.volumes)
        };
        if let Err(error) = result {
            let Some(stage) = error.downcast_ref::<docker::PendingStage>() else {
                return Err(error);
            };
            let name = crate::session::stage_source::container_argument(&stage.name, &stage.id);
            let mut source = name.to_owned();
            if let Some(target) = &stage.mount {
                let Some(option) = crate::session::stage_source::mount_option(target) else {
                    return Err(error);
                };
                source.push(' ');
                source.push_str(&option);
            }
            let finish = if stage.mount.is_none() {
                format!("\n  Or confirm discard and release the name together: pvisor rm -i {name}")
            } else {
                String::new()
            };
            bail!(
                "container {name} has unaccepted staged changes. Export alone does not clear them.\n  Review first: pvisor review {source} --diff\n  Keep selected files: pvisor apply {source} --interactive\n  Discard ALL remaining changes in this stage: pvisor drop -i {source}\nAfter resolving all stages: pvisor rm {name}{finish}"
            );
        }
        println!("{selector}");
        Ok(())
    })
}

pub(super) fn logs(store: Store, args: Logs) -> anyhow::Result<i32> {
    store.logs_with_options(
        &args.container,
        &docker::ContainerLogOptions {
            follow: args.follow,
            // Docker treats negative and non-integer tail counts as "all".
            tail: args
                .tail
                .parse::<i64>()
                .ok()
                .and_then(|n| n.try_into().ok()),
            timestamps: args.timestamps,
            details: args.details,
            since: args.since.filter(|t| *t != chrono::DateTime::UNIX_EPOCH),
            until: args.until.filter(|t| *t != chrono::DateTime::UNIX_EPOCH),
            latest_run: args.latest_run,
        },
        &mut io::stdout(),
        &mut io::stderr(),
    )?;
    Ok(0)
}
