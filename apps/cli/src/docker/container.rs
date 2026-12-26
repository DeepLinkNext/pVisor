use super::*;

pub(super) fn exec(store: Store, args: Exec) -> anyhow::Result<i32> {
    let _terminal = Terminal::new(args.tty, args.interactive)?;
    let instance = store.resolve(&args.invocation[0])?;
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

pub(super) fn start(store: Store, args: Start) -> anyhow::Result<i32> {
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

pub(super) fn stop(store: Store, args: Stop) -> anyhow::Result<i32> {
    batch(&args.containers, |selector| {
        let instance = store.resolve(selector)?;
        store.stop(
            &instance.id,
            args.timeout
                .map(stop_duration)
                .unwrap_or(Duration::from_millis(instance.config.stop_timeout_ms)),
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

pub(super) fn cp(store: Store, args: Copy) -> anyhow::Result<i32> {
    let source = query::copy_endpoint(&args.source)?;
    let destination = query::copy_endpoint(&args.destination)?;
    match (source, destination) {
        (Some((container, path)), None) => {
            store.copy_from(&container, &path, PathBuf::from(args.destination).as_path())?
        }
        (None, Some((container, path))) => {
            store.copy_to(PathBuf::from(args.source).as_path(), &container, &path)?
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
