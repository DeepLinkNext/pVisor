use super::*;
use crate::host::{SessionCommand, frontend::Frontend};
use crate::session::exec as session_exec;
use std::path::Path;

fn exec_staged(
    args: &Exec,
    select: impl FnOnce() -> anyhow::Result<pvisor::RunRecord>,
) -> anyhow::Result<i32> {
    ensure!(
        args.env.is_empty()
            && args.env_files.is_empty()
            && args.cwd.is_none()
            && args.user.is_none(),
        "Session exec inherits cwd, environment and identity; overrides are unsupported"
    );
    let _terminal = Terminal::new(args.tty, args.interactive)?;
    session_exec::run(select, &args.invocation[1..], args.interactive, args.tty)
}

pub(super) fn exec(args: Exec) -> anyhow::Result<i32> {
    let selector = &args.invocation[0];
    if args.session {
        return exec_staged(&args, || session_exec::select(Path::new(selector)));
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
            let _ = run::send_stdin(&mut input, tty);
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

pub(super) fn kill(args: Kill) -> anyhow::Result<i32> {
    let signal = pvisor_guest::api::GuestSignal::parse_signal(args.signal.as_str())?;
    if !args.session {
        let store = Store::discover()?;
        return batch(&args.selectors, |selector| {
            let id = store.signal_container(selector, &args.signal)?;
            if args.json {
                println!("{}", serde_json::json!({"Id":id,"Signal":signal}));
            } else {
                println!("{selector}");
            }
            Ok(())
        });
    }
    ensure!(
        [9, 15].contains(&signal),
        "native task profile does not support arbitrary process signals"
    );
    let frontend = Frontend::new()?;
    let status = batch(&args.selectors, |selector| {
        if frontend.interruption().is_some() {
            return Ok(());
        }
        let code = frontend.call(SessionCommand::Kill(crate::session::status::KillArgs {
            selector: selector.into(),
            output_dir: args.output_dir.clone(),
            json: args.json,
        }))?;
        ensure!(code == 0, "Session cancellation failed with code {code}");
        Ok(())
    })?;
    Ok(frontend.interruption().unwrap_or(status))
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
    ensure!(value != "-", "cp archive stdin/stdout is unsupported");
    Ok(None)
}

pub(super) fn cp(args: Copy) -> anyhow::Result<i32> {
    match (
        copy_endpoint(&args.source)?,
        copy_endpoint(&args.destination)?,
    ) {
        (Some((container, path)), None) => {
            Store::discover()?.copy_from(container, &path, Path::new(&args.destination))?
        }
        (None, Some((container, path))) => {
            Store::discover()?.copy_to(Path::new(&args.source), container, &path)?
        }
        _ => bail!("cp requires exactly one CONTAINER:PATH endpoint"),
    }
    Ok(0)
}

pub(super) fn rm(store: Store, args: Remove) -> anyhow::Result<i32> {
    batch(&args.containers, |selector| {
        if args.retired {
            store.remove_retired(selector)?;
        } else if args.force {
            store.force_remove(selector, args.volumes)?;
        } else {
            store.remove(selector, args.volumes)?;
        }
        println!("{selector}");
        Ok(())
    })
}

pub(super) fn logs(store: Store, args: Logs) -> anyhow::Result<i32> {
    store.logs(
        &args.container,
        args.follow,
        &mut io::stdout(),
        &mut io::stderr(),
    )?;
    Ok(0)
}
