//! Opt-in real VM cases for recovery, authority and concurrent convergence.
use super::*;
use std::os::unix::fs::PermissionsExt;

struct Case {
    native: Native,
    store: pvisor::docker::Store,
    file: PathBuf,
}

impl Case {
    fn new() -> Self {
        let native = Native::new();
        let store = pvisor::docker::Store::open(native.home.clone()).unwrap();
        let file = native.home.parent().unwrap().join("edge-compose.json");
        Self {
            native,
            store,
            file,
        }
    }

    fn root(&self) -> &Path {
        self.native.home.parent().unwrap()
    }

    fn write(&self, mut document: serde_json::Value) {
        document["name"] = "compose-edge".into();
        fs::write(&self.file, serde_json::to_vec(&document).unwrap()).unwrap();
    }

    fn command(&self, args: &[&str]) -> Vec<String> {
        let mut command = vec![
            "compose".into(),
            "-f".into(),
            self.file.to_str().unwrap().into(),
        ];
        command.extend(args.iter().map(|arg| (*arg).into()));
        command
    }

    fn call(&self, args: &[&str], expected: i32) -> Output {
        let command = self.command(args);
        let command: Vec<_> = command.iter().map(String::as_str).collect();
        self.native.call(&command, None, expected)
    }

    fn exec(&self, service: &str, script: &str, expected: i32) -> Output {
        self.call(
            &[
                "exec",
                "-T",
                "--interactive=false",
                service,
                "sh",
                "-c",
                script,
            ],
            expected,
        )
    }

    fn instance(&self, service: &str) -> pvisor::docker::Instance {
        self.store
            .resolve(&format!("compose-edge-{service}-1"))
            .unwrap()
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        for instance in self.store.instances(true).unwrap_or_default() {
            if instance
                .compose
                .as_ref()
                .is_some_and(|member| member.project == "compose-edge")
            {
                if std::thread::panicking() {
                    eprintln!(
                        "FAILED EDGE CASE: {} {} {:?}",
                        instance.name, instance.state, instance.exit_code
                    );
                    let _ = self.store.logs(
                        &instance.id,
                        false,
                        &mut std::io::stderr(),
                        &mut std::io::stderr(),
                    );
                }
                let _ = self.store.stop(&instance.id, Duration::ZERO, None);
                let _ = self.store.remove(&instance.id, false);
            }
        }
        let _ = self.store.remove_network("compose-edge_default", true);
    }
}

fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh, cat and sleep"]
fn compose_native_watch_updates_restarts_and_rebuilds_only_the_selected_member() {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;
    use std::time::Instant;

    struct Watcher(std::process::Child);
    impl Drop for Watcher {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let case = Case::new();
    let context = case.root().join("app");
    let src = context.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        context.join("Dockerfile"),
        "FROM fixture:latest\nCOPY version /version\nCMD [\"sleep\",\"240\"]\n",
    )
    .unwrap();
    fs::write(context.join("version"), "v1").unwrap();
    fs::write(context.join("restart"), "1").unwrap();
    fs::write(context.join(".dockerignore"), "src/omit\n").unwrap();
    fs::write(src.join("omit"), "private").unwrap();
    fs::write(src.join("hidden.tmp"), "ignore").unwrap();
    fs::write(src.join("value"), "one").unwrap();
    case.write(serde_json::json!({"services":{
        "app":{"build":"./app","develop":{"watch":[
            {"action":"sync","path":"./app/src","target":"/app","initial_sync":true,"ignore":["*.tmp"]},
            {"action":"sync+restart","path":"./app/restart","target":"/restart"},
            {"action":"rebuild","path":"./app/version"}
        ]}},
        "peer":{"image":"fixture:latest","command":["sleep","240"]}
    }}));
    case.call(&["up", "--wait"], 0);
    let peer = case.instance("peer");
    let original = case.instance("app");
    let mut watcher = Watcher(
        Command::new(&case.native.binary)
            .env("PVISOR_DOCKER_HOME", &case.native.home)
            .args(case.command(&["watch", "--no-up", "app"]))
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = watcher.0.stderr.take().unwrap();
    let (send, receive) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if send.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let wait = |event: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let line = receive
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            eprintln!("{line}");
            if line == event {
                break;
            }
        }
    };
    wait("Watching service app");
    assert_eq!(
        case.exec(
            "app",
            "test ! -e /app/omit && test ! -e /app/hidden.tmp && cat /app/value",
            0
        )
        .stdout,
        b"one"
    );
    fs::write(src.join("value"), "two").unwrap();
    wait("Synced app");
    assert_eq!(case.exec("app", "cat /app/value", 0).stdout, b"two");
    assert_eq!(case.instance("app").generation, original.generation);
    fs::write(context.join("restart"), "2").unwrap();
    wait("Restarted app");
    let restarted = case.instance("app");
    assert_eq!(restarted.id, original.id);
    assert_ne!(restarted.generation, original.generation);
    assert_eq!(case.exec("app", "cat /restart", 0).stdout, b"2");
    fs::write(context.join("version"), "v2").unwrap();
    wait("Rebuilt app");
    wait("Synced app");
    assert_ne!(case.instance("app").id, original.id);
    assert_eq!(
        case.exec("app", "cat /version /app/value", 0).stdout,
        b"v2two"
    );
    fs::remove_file(src.join("value")).unwrap();
    wait("Synced app");
    case.exec("app", "test ! -e /app/value", 0);
    assert_eq!(case.instance("peer").generation, peer.generation);
    drop(watcher);
    reader.join().unwrap();
    case.call(&["down", "-t", "1"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh"]
fn compose_native_secret_is_read_only_and_scoped_to_granted_service() {
    let case = Case::new();
    let file = case.root().join("input");
    fs::write(&file, "example\n").unwrap();
    case.write(serde_json::json!({
        "services": {
            "app": {"image": "fixture:latest", "secrets": ["message"]},
            "other": {"image": "fixture:latest"}
        },
        "secrets": {"message": {"file": "input"}}
    }));
    let result = case.call(&["run", "--rm", "app", "sh", "-ec",
        "read msg </run/secrets/message; test \"$msg\" = example; ! (echo changed >/run/secrets/message)"], 0);
    assert!(result.stdout.is_empty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "example\n");
    case.call(
        &[
            "run",
            "--rm",
            "other",
            "sh",
            "-ec",
            "test ! -e /run/secrets/message",
        ],
        0,
    );
    case.call(&["down", "-v"], 0);
    assert_eq!(fs::read_to_string(&file).unwrap(), "example\n");
}

#[test]
#[ignore = "requires native Linux guest virtualization, firmware and a fixture image with sh"]
fn compose_native_nonroot_service_reopens_private_output_pipes_and_can_bind_low_ports() {
    let case = Case::new();
    case.write(serde_json::json!({
        "services": {"web": {"image": "fixture:latest", "user": "1000:1000"}}
    }));
    let output = case.call(
        &[
            "run",
            "--rm",
            "web",
            "sh",
            "-ec",
            "read low </proc/sys/net/ipv4/ip_unprivileged_port_start; test \"$low\" = 0; \
           echo access >>/dev/stdout; echo error >>/dev/stderr",
        ],
        0,
    );
    assert_eq!(output.stdout, b"access\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("error\n"));
    case.call(&["down", "-v"], 0);
}

#[test]
#[ignore = "requires Linux guest virtualization, matching firmware, sh and sleep"]
fn compose_native_private_pid_exec_and_guest_admin_are_service_scoped() {
    let case = Case::new();
    case.write(serde_json::json!({
        "services": {
            "gateway": {
                "image": "fixture:latest", "command": ["sleep", "120"],
                "pid": "private", "cap_add": ["NET_ADMIN"],
                "sysctls": ["net.ipv4.conf.all.src_valid_mark=1"]
            },
            "plain": {
                "image": "fixture:latest", "command": ["sleep", "120"], "pid": "private"
            }
        }
    }));
    case.call(&["--allow-guest-cap", "NET_ADMIN", "up", "--wait"], 0);
    let check = |name, expected: &[u8]| {
        let output = case.exec(
            name,
            r#"
            read init </proc/1/comm
            read mark </proc/sys/net/ipv4/conf/all/src_valid_mark
            while read field mask rest; do
                if test "$field" = CapBnd:; then
                    echo "$init $mark $((0x$mask & 0x02811000))"
                    exit 0
                fi
            done </proc/self/status
            exit 1
            "#,
            0,
        );
        assert_eq!(output.stdout, expected);
    };
    // NET_ADMIN is bit 12; SYS_MODULE, SYS_NICE and SYS_TIME must remain absent.
    check("gateway", b"sleep 1 4096\n");
    check("plain", b"sleep 0 0\n");
    case.call(&["stop", "-t", "1", "gateway"], 0);
    case.call(&["start", "gateway"], 0);
    check("gateway", b"sleep 1 4096\n");
    case.call(&["down", "-v", "-t", "1"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh, cat and sleep"]
fn compose_native_ports_hostname_and_anonymous_volume_survive_recreation() {
    let case = Case::new();
    case.write(serde_json::json!({
        "services": {"web": {
            "image": "fixture:latest", "command": ["sh", "-c", "echo out; echo err >&2; exec sleep 90"],
            "hostname": "web-node", "ports": ["127.0.0.1:0:8080"], "volumes": ["/data"]
        }}
    }));
    case.call(&["up", "--wait"], 0);
    let web = case.instance("web");
    let binding = case.call(&["port", "web", "8080"], 0);
    let addr = std::str::from_utf8(&binding.stdout).unwrap().trim();
    let port = addr.parse::<std::net::SocketAddr>().unwrap();
    assert!(port.ip().is_loopback() && port.port() != 0);
    assert_eq!(web.published_ports()[0].host, port.port());
    let ps = case.call(&["ps"], 0);
    assert!(String::from_utf8_lossy(&ps.stdout).contains(&format!("{addr}->8080/tcp")));
    assert_eq!(
        case.exec(
            "web",
            "cat /proc/sys/kernel/hostname; echo saved >/data/value",
            0
        )
        .stdout,
        b"web-node\n"
    );
    case.call(&["stop", "-t", "1", "web"], 0);
    case.call(&["port", "web", "8080"], 1);
    let last = case.call(&["logs", "--no-log-prefix", "--tail", "1", "web"], 0);
    assert_eq!(
        last.stdout
            .iter()
            .chain(&last.stderr)
            .filter(|&&b| b == b'\n')
            .count(),
        1
    );
    case.call(&["up", "--force-recreate", "--wait"], 0);
    assert_ne!(web.id, case.instance("web").id);
    assert_eq!(case.exec("web", "cat /data/value", 0).stdout, b"saved\n");
    case.call(&["down", "-v", "-t", "1"], 0);
    assert!(case.store.volumes().unwrap().is_empty());
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sleep"]
fn compose_native_recreated_dynamic_ip_is_released_before_adding_a_dependent() {
    let case = Case::new();
    let service = serde_json::json!({"image": "fixture:latest", "command": ["sleep", "90"]});
    let mut project = serde_json::json!({"services": {"app": service}});
    case.write(project.clone());
    case.call(&["up", "-d"], 0);
    let first = case.instance("app");
    case.call(&["stop", "-t", "1", "app"], 0);
    case.call(&["up", "-d", "--force-recreate"], 0);
    let replacement = case.instance("app");
    assert_ne!(first.id, replacement.id);
    let released = replacement.config.peers.unwrap().address;
    case.call(&["stop", "-t", "1", "app"], 0);
    project["services"]["worker"] = service;
    project["services"]["worker"]["depends_on"] = serde_json::json!(["app"]);
    case.write(project);
    case.call(&["up", "-d"], 0);
    let app = case.instance("app");
    let worker = case.instance("worker");
    assert_eq!(app.id, replacement.id);
    assert_eq!(app.state, "running");
    assert_eq!(worker.state, "running");
    assert_eq!(worker.config.peers.unwrap().address, released);
    assert_ne!(app.config.peers.unwrap().address, released);
    assert_eq!(app.config.ipv4_address, None);
    case.call(&["down", "-t", "1"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh, cat and sleep"]
fn compose_native_nested_volume_seeds_from_image_not_parent_bind() {
    let case = Case::new();
    let context = case.root().join("build-inputs");
    fs::create_dir(&context).unwrap();
    fs::write(context.join("value"), "image\n").unwrap();
    fs::write(
        context.join("Dockerfile"),
        "FROM fixture:latest\nCOPY value /app/deps/value\n",
    )
    .unwrap();
    let host = case.root().join("source");
    fs::create_dir_all(host.join("deps")).unwrap();
    fs::write(host.join("source-only"), "bind\n").unwrap();
    fs::write(host.join("deps/value"), "host\n").unwrap();
    case.write(serde_json::json!({
        "services": {"web": {
            "build": "./build-inputs", "command": ["sleep", "90"],
            "volumes": ["./source:/app", "/app/deps"]
        }}
    }));
    case.call(&["up", "--wait"], 0);
    let read = "cat /app/source-only /app/deps/value";
    assert_eq!(case.exec("web", read, 0).stdout, b"bind\nimage\n");
    case.exec("web", "echo saved >/app/deps/value", 0);
    case.call(&["up", "--force-recreate", "--wait"], 0);
    assert_eq!(case.exec("web", read, 0).stdout, b"bind\nsaved\n");
    case.call(&["down", "-v", "-t", "1"], 0);
    assert_eq!(fs::read(host.join("deps/value")).unwrap(), b"host\n");
    assert!(case.store.volumes().unwrap().is_empty());
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sleep"]
fn compose_native_explicit_run_timeout_is_enforced_per_build() {
    let case = Case::new();
    let context = case.root().join("slow-build");
    fs::create_dir(&context).unwrap();
    fs::write(
        context.join("Dockerfile"),
        "FROM fixture:latest\nRUN [\"/bin/sleep\", \"3\"]\n",
    )
    .unwrap();
    case.write(serde_json::json!({"services": {"app": {"build": "./slow-build"}}}));
    let short = case.call(&["build", "--timeout", "1"], 1);
    assert!(String::from_utf8_lossy(&short.stderr).contains("RUN exceeded its time budget"));
    case.call(&["build", "--timeout", "30"], 0);
    case.call(&["down"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh, sleep and cat"]
fn compose_native_profiles_overrides_and_cross_checkout_warning() {
    let case = Case::new();
    let dir = case.root().join("second");
    fs::create_dir(&dir).unwrap();
    case.write(serde_json::json!({"services": {
        "web":{"image":"fixture:latest","pull_policy":"never","command":["sh","-c","exit 23"]},
        "tool":{"image":"fixture:latest","profiles":["dev"],"command":["sleep","120"],
                "healthcheck":{"test":["CMD","sh","-c","true"],"interval":"200ms","timeout":"2s"}}
    }}));
    let overlay = dir.join("dev.yml");
    fs::write(&overlay, "services: {web: {command: [sleep, '120']}}").unwrap();
    let file = overlay.to_str().unwrap();
    let started = case.call(&["-f", file, "up", "--wait", "--pull", "never"], 0);
    assert!(String::from_utf8_lossy(&started.stdout).contains("running (no healthcheck)"));
    assert_eq!(case.store.instances(true).unwrap().len(), 1);
    let web = case.instance("web");
    let enabled = case.call(
        &[
            "-f",
            file,
            "--profile",
            "dev",
            "up",
            "--wait",
            "--pull",
            "never",
        ],
        0,
    );
    assert!(String::from_utf8_lossy(&enabled.stdout).contains("running (healthy)"));
    assert_eq!(case.instance("web").id, web.id);
    let foreign = dir.join("compose.yaml");
    fs::copy(&case.file, &foreign).unwrap();
    let second = case.native.call(
        &["compose", "-f", foreign.to_str().unwrap(), "ps", "-q"],
        None,
        0,
    );
    assert!(String::from_utf8_lossy(&second.stderr).contains("distinct -p NAME"));
    assert_eq!(String::from_utf8_lossy(&second.stdout).trim(), web.id);
    case.call(&["down", "-t", "1", "--remove-orphans"], 0);
    assert_eq!(case.instance("tool").state, "running");
    case.call(&["--profile", "*", "down", "-t", "1"], 0);
    assert!(case.store.instances(true).unwrap().is_empty());
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh and cat"]
fn compose_native_build_secret_is_scoped_and_uncached() {
    let case = Case::new();
    let context = case.root().join("app");
    fs::create_dir(&context).unwrap();
    let secret = context.join("private");
    fs::write(&secret, "test-only-marker\n").unwrap();
    fs::hard_link(&secret, context.join("alias")).unwrap();
    fs::write(context.join("public"), "ok\n").unwrap();
    fs::write(context.join("Dockerfile"), r#"FROM fixture:latest
COPY . /context/
COPY public /existing
RUN --mount=type=secret,id=token,required=true \
    --mount=type=secret,id=token,target=/existing \
    test ! -e /context/private && test ! -e /context/alias && \
    cat /run/secrets/token && read v </run/secrets/token && read w </existing && test "$v" = "$w" && \
    ! (echo rejected >/run/secrets/token) && echo ok >/built
RUN test ! -e /run/secrets/token
CMD ["sh","-ec","test ! -e /run/secrets/token; cat /built /context/public /existing"]
"#).unwrap();
    case.write(serde_json::json!({"services":{"app":{"build":{
        "context":"./app","network":"none","secrets":[{"source":"auth","target":"token"}]
    }}},"secrets":{"auth":{"file":"./app/private"}}}));
    case.call(&["build", "--check"], 0);
    for _ in 0..2 {
        let output = case.call(&["build"], 0);
        for stream in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(stream);
            assert!(!text.contains("test-only-marker") && !text.contains("Using cache"));
        }
        assert_eq!(fs::read_to_string(&secret).unwrap(), "test-only-marker\n");
    }
    assert_eq!(
        case.call(&["run", "--rm", "app"], 0).stdout,
        b"ok\nok\nok\n"
    );
    case.call(&["down"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh and cat"]
fn compose_native_named_cache_survives_builds_but_not_prune_or_context_changes() {
    let case = Case::new();
    for dir in ["one", "two"] {
        let context = case.root().join(dir);
        fs::create_dir(&context).unwrap();
        fs::write(context.join("Dockerfile"), r#"FROM fixture:latest
RUN --mount=type=cache,id=packages,sharing=locked,target=/cache \
    if test -f /cache/value; then cat /cache/value >/result; else echo cold >/result; fi && echo warm >/cache/value
CMD ["sh","-ec","test ! -e /cache/value; cat /result"]
"#).unwrap();
    }
    let check = |dir: &str, expected: &[u8]| {
        case.write(serde_json::json!({"services":{"app":{"build":dir}}}));
        case.call(&["build", "--no-cache"], 0);
        assert_eq!(case.call(&["run", "--rm", "app"], 0).stdout, expected);
    };
    check("./one", b"cold\n");
    check("./one", b"warm\n");
    check("./two", b"cold\n");
    case.native
        .call(&["builder", "prune", "--all", "--force"], None, 0);
    check("./one", b"cold\n");
    case.call(&["down"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh, date and cat"]
fn compose_native_run_has_wall_time_after_copy() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let case = Case::new();
    let context = case.root().join("clock");
    fs::create_dir(&context).unwrap();
    fs::write(context.join("input"), "payload").unwrap();
    // COPY populates the upper before boot, excluding the empty-upper WAL path.
    fs::write(
        context.join("Dockerfile"),
        "FROM fixture:latest\nCOPY input /input\nRUN date +%s >/epoch\nCMD [\"cat\", \"/epoch\"]\n",
    )
    .unwrap();
    case.write(serde_json::json!({"services": {"app": {"build": "./clock"}}}));
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let before = now();
    case.call(&["build", "--no-cache"], 0);
    let after = now();
    let result = case.call(&["run", "--rm", "app"], 0);
    let epoch: u64 = std::str::from_utf8(&result.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        (before.saturating_sub(2)..=after + 2).contains(&epoch),
        "RUN reported {epoch}, expected near {before}..{after}"
    );
    case.call(&["down"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh and cat"]
fn compose_native_inline_build_cache_tags_and_rebuild() {
    let case = Case::new();
    let context = case.root().join("inline");
    fs::create_dir(&context).unwrap();
    fs::write(context.join("Dockerfile"), "INVALID\n").unwrap();
    let config = |no_cache| {
        case.write(serde_json::json!({"services": {"app": {
            "image": "test-app:current",
            "build": {
                "context": "./inline",
                "dockerfile_inline": "FROM fixture:latest AS src\nARG MSG\nCOPY value /input\nRUN echo \"$$MSG\" > /result && cat /input >> /result\nFROM fixture:latest\nCOPY --from=src /result /result\nCMD [\"cat\", \"/result\"]\n",
                "args": {"MSG": "default"},
                "tags": ["test-app:alias"],
                "network": "none",
                "no_cache": no_cache
            }
        }}}));
    };
    fs::write(context.join("value"), "first\n").unwrap();
    config(false);
    case.call(&["config", "-q", "--check-runtime", "--check-local"], 0);
    case.call(&["build", "--check"], 0);
    let build = ["build", "--build-arg", "MSG=override"];
    case.call(&build, 0);
    let cached = case.call(&build, 0);
    assert!(String::from_utf8_lossy(&cached.stderr).contains("Using cache"));
    let run = ["run", "--rm", "app"];
    assert_eq!(case.call(&run, 0).stdout, b"override\nfirst\n");
    assert_eq!(
        case.native
            .call(
                &["run", "--rm", "--network", "none", "test-app:alias"],
                None,
                0
            )
            .stdout,
        b"override\nfirst\n"
    );
    config(true);
    let uncached = case.call(&build, 0);
    assert!(!String::from_utf8_lossy(&uncached.stderr).contains("Using cache"));
    fs::write(context.join("value"), "second\n").unwrap();
    case.call(&["build"], 0);
    assert_eq!(case.call(&run, 0).stdout, b"default\nsecond\n");
    case.call(&["down"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh"]
fn compose_native_heredoc_and_linked_copy_execute_and_invalidate_cache() {
    let case = Case::new();
    let context = case.root().join("build-inputs");
    fs::create_dir(&context).unwrap();
    case.write(serde_json::json!({"services": {"app": {"build": "./build-inputs"}}}));
    for message in ["first", "changed"] {
        fs::write(context.join("Dockerfile"), format!(
            "FROM fixture:latest AS build\nRUN <<'SCRIPT' sh\nset -eu\necho {message} >/value\nSCRIPT\nFROM fixture:latest\nCOPY --link --from=build /value /linked\nCMD [\"sh\", \"-ec\", \"read v </linked; echo $v\"]\n"
        )).unwrap();
        case.call(&["build"], 0);
        let result = case.call(&["run", "--rm", "app"], 0);
        assert_eq!(result.stdout, format!("{message}\n").as_bytes());
    }
    case.call(&["down"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh"]
fn compose_native_build_cache_mounts_are_shared_only_inside_the_build() {
    let case = Case::new();
    let context = case.root().join("builder");
    fs::create_dir(&context).unwrap();
    fs::write(context.join("Dockerfile"), r#"FROM fixture:latest AS app
RUN --mount=type=cache,target=/cache --mount=type=cache,target=/other \
    test ! -f /cache/check && echo cached >/cache/check && test ! -f /other/check
RUN --mount=type=cache,target=/cache ["sh","-ec","read v </cache/check; test \"$v\" = cached; echo ok >/result"]
CMD ["sh","-ec","test ! -f /cache/check && read v </result && echo \"$v\""]
FROM app AS dev-envs
RUN <<EOF
exit 1
EOF
"#).unwrap();
    case.write(serde_json::json!({
        "services": {"app": {
            "build": {"context": "./builder", "target": "app", "network": "none"}
        }}
    }));
    for _ in 0..2 {
        case.call(&["build", "--no-cache"], 0);
        let result = case.call(&["run", "--rm", "app"], 0);
        assert_eq!(result.stdout, b"ok\n");
    }
    case.call(&["down"], 0);
    assert!(case.store.instances(true).unwrap().is_empty());
}

#[test]
#[ignore = "requires native virtualization, firmware and a fixture image with sh and sleep"]
fn compose_native_foreground_restart_and_disposable_jobs() {
    let case = Case::new();
    case.write(serde_json::json!({
        "services": {
            "db": {
                "image": "fixture:latest", "command": ["sh", "-c", "exec sleep 90"]
            },
            "api": {
                "image": "fixture:latest", "depends_on": ["db"],
                "environment": {"ROLE": "orders"},
                "command": ["sh", "-c", "echo ready; exec sleep 90"]
            },
            "report": {
                "image": "fixture:latest", "command": ["sh", "-c", "echo done"]
            }
        }
    }));
    case.call(&["up", "--wait", "api"], 0);
    let original = case.instance("api");
    let db = case.instance("db");
    let job = case.call(
        &["run", "--rm", "api", "sh", "-c", "echo \"$ROLE\"; exit 17"],
        17,
    );
    assert_eq!(job.stdout, b"orders\n");
    assert_eq!(case.store.instances(true).unwrap().len(), 2);
    case.call(&["restart", "-t", "1", "api"], 0);
    let restarted = case.instance("api");
    assert_eq!(original.id, restarted.id);
    assert_ne!(original.generation, restarted.generation);
    assert_eq!(case.instance("db").generation, db.generation);
    for _ in 0..2 {
        let result = case.call(&["up", "--foreground", "report"], 0);
        assert_eq!(result.stdout, b"report | done\n");
    }
    assert_eq!(
        case.call(&["logs", "report"], 0).stdout,
        b"report | done\nreport | done\n"
    );
    assert_eq!(
        case.call(&["logs", "--tail", "all", "--no-log-prefix", "report"], 0)
            .stdout,
        b"done\ndone\n"
    );
    let tail = case.call(&["logs", "--tail", "1", "--timestamps", "report"], 0);
    let line = std::str::from_utf8(&tail.stdout).unwrap();
    let stamp = line
        .strip_prefix("report | ")
        .unwrap()
        .strip_suffix(" done\n")
        .unwrap();
    chrono::DateTime::parse_from_rfc3339(stamp).unwrap();
    case.call(&["down", "-t", "1"], 0);
    assert!(case.store.instances(true).unwrap().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Linux virtualization, firmware and an image with GNU sed/coreutils"]
fn compose_native_gnu_atomic_replacement_preserves_virtual_permissions() {
    let case = Case::new();
    let image = std::env::var("PVISOR_COMPOSE_TEST_GNU")
        .unwrap_or_else(|_| "mirror.gcr.io/library/debian:bookworm-slim".into());
    case.native.call(&["pull", &image], None, 0);
    case.write(serde_json::json!({
        "services": {"app": {
            "image": image,
            "command": ["sh", "-c", "trap 'exit 0' TERM; while :; do sleep 1; done"],
            "volumes": ["data:/data"]
        }},
        "volumes": {"data": {}}
    }));
    case.call(&["up", "-d", "--wait", "--wait-timeout", "10"], 0);
    case.exec(
        "app",
        "set -eux; sed --version | grep -q 'GNU sed'; \
         for path in /tmp/proof /data/proof; do \
         printf original > \"$path\"; chmod 644 \"$path\"; chown 1234:2345 \"$path\"; \
         sed -i s/original/changed/ \"$path\"; \
         test \"$(stat -c %a:%u:%g \"$path\")\" = 644:1234:2345; \
         test \"$(cat \"$path\")\" = changed; \
         cp --preserve=mode,ownership \"$path\" \"$path.copy\"; \
         test \"$(stat -c %a:%u:%g \"$path.copy\")\" = 644:1234:2345; done",
        0,
    );
    case.call(&["down", "-v", "-t", "5"], 0);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Linux native virtualization, firmware and an Alpine image with chown/stat"]
fn compose_native_rootfs_symlink_ownership_survives_restart_without_changing_target() {
    let case = Case::new();
    case.write(serde_json::json!({
        "services": {"app": {
            "image": "fixture:latest",
            "command": ["sh", "-c", "trap 'exit 0' TERM; while :; do sleep 1; done"],
            "volumes": ["data:/data"]
        }},
        "volumes": {"data": {}}
    }));
    case.call(&["up", "-d", "--wait", "--wait-timeout", "10"], 0);
    case.exec(
        "app",
        "set -eu; test -L /etc/mtab; chown -h 7474:7475 /etc/mtab; \
         test \"$(stat -c %u:%g /etc/mtab)\" = 7474:7475; \
         chown 0:0 /data; ln -s /data /volume-link; \
         chown -h 7474:7475 /volume-link; \
         test \"$(stat -c %u:%g /volume-link)\" = 7474:7475; \
         test \"$(stat -c %u:%g /data)\" = 0:0; \
         printf durable > /data/proof",
        0,
    );
    case.call(&["stop", "-t", "5"], 0);
    case.call(&["start"], 0);
    case.exec(
        "app",
        "set -eu; test -L /etc/mtab; \
         test \"$(stat -c %u:%g /etc/mtab)\" = 7474:7475; \
         test \"$(readlink /volume-link)\" = /data; \
         test \"$(stat -c %u:%g /volume-link)\" = 7474:7475; \
         test \"$(stat -c %u:%g /data)\" = 0:0; \
         test \"$(cat /data/proof)\" = durable",
        0,
    );
    case.call(&["down", "-v", "-t", "5"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a native image with sh/cat"]
fn compose_native_standard_stream_paths_reach_the_captured_descriptors() {
    let native = Native::new();
    let output = native.call(
        &[
            "run",
            "--rm",
            "-i",
            "--network",
            "none",
            "fixture:latest",
            "sh",
            "-c",
            "cat /dev/stdin; printf dev-stdout >/dev/stdout; printf dev-stderr >/dev/stderr",
        ],
        Some(b"input-bytes\n"),
        0,
    );
    assert_eq!(output.stdout, b"input-bytes\ndev-stdout");
    assert_eq!(output.stderr, b"dev-stderr");
}

#[test]
#[ignore = "requires native virtualization, firmware and registry access for Python"]
fn compose_native_mmap_with_append_open_retains_managed_volume_bytes() {
    let case = Case::new();
    let python =
        std::env::var("PVISOR_COMPOSE_TEST_PYTHON").unwrap_or_else(|_| "python:3.12-alpine".into());
    case.native.call(&["pull", &python], None, 0);
    let script = r#"
import mmap, os, sys
path = "/data/page.dat"
size = 4 * 1024 * 1024
expected = bytes(range(256)) * 256
if sys.argv[1] == "write":
    with open(path, "w+b") as file:
        file.truncate(size)
        with mmap.mmap(file.fileno(), 0) as writable:
            with open(path, "a+b") as append:
                with mmap.mmap(append.fileno(), 0, access=mmap.ACCESS_READ) as sequential:
                    for offset in [0, size - len(expected)]:
                        writable[offset:offset + len(expected)] = expected
                    writable.flush()
        os.fsync(file.fileno())
with open(path, "rb") as file:
    actual = file.read()
assert len(actual) == size, (len(actual), size)
for offset in [0, size - len(expected)]:
    assert actual[offset:offset + len(expected)] == expected, offset
"#;
    let mut document = serde_json::json!({
        "services":{"app":{"image":python,"cpus":1,"mem_limit":"256m",
            "command":["python3","-c",script,"write"],"volumes":["data:/data"]}},
        "volumes":{"data":{}}
    });
    case.write(document.clone());
    let completed = || {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let instance = case.instance("app");
            if instance.state == "exited" {
                assert_eq!(instance.exit_code, Some(0));
                return instance;
            }
            assert!(Instant::now() < deadline, "mmap workload did not complete");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    case.call(&["up", "-d"], 0);
    let original = completed();
    document["services"]["app"]["command"][3] = "read".into();
    case.write(document);
    case.call(&["up", "-d"], 0);
    assert_ne!(completed().id, original.id);
    case.call(&["down", "-v", "-t", "0"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and a native image with sh/sleep"]
fn compose_native_service_stop_signal_keeps_admitted_settings_and_explicit_precedence() {
    let case = Case::new();
    let mut document = serde_json::json!({"services":{"app":{
        "image":"fixture:latest","cpus":1,"mem_limit":"128m",
        "command":["sh","-c",
            "trap 'exit 23' INT; trap 'exit 24' TERM; touch /signal-ready; while :; do sleep 0.1; done"],
        "stop_signal":"SIGINT"
    }}});
    case.write(document.clone());
    let ready = || {
        case.exec(
            "app",
            "for i in $(seq 1 100); do if test -f /signal-ready; then rm /signal-ready; exit 0; fi; sleep 0.05; done; exit 1",
            0,
        );
    };
    case.call(&["up", "--wait"], 0);
    ready();
    let original = case.instance("app");
    case.call(&["stop", "-t", "2"], 0);
    assert_eq!(case.instance("app").exit_code, Some(23));
    case.call(&["start", "app"], 0);
    ready();
    document["services"]["app"]["stop_signal"] = "SIGTERM".into();
    case.write(document.clone());
    case.call(&["up", "--wait", "--no-recreate"], 0);
    assert_eq!(case.instance("app").id, original.id);
    case.call(&["stop", "-t", "2"], 0);
    assert_eq!(case.instance("app").exit_code, Some(23));
    case.call(&["up", "--wait"], 0);
    ready();
    let replacement = case.instance("app");
    assert_ne!(replacement.id, original.id);
    case.native
        .call(&["stop", "-s", "INT", "-t", "2", &replacement.id], None, 0);
    assert_eq!(case.instance("app").exit_code, Some(23));
    case.call(&["start", "app"], 0);
    ready();
    case.call(&["stop", "-t", "2"], 0);
    assert_eq!(case.instance("app").exit_code, Some(24));
    // Empty/null must inherit a non-TERM image signal, not the shared image
    // signal parser's legacy empty => TERM fallback.
    let context = case.root().join("signal-image");
    fs::create_dir(&context).unwrap();
    fs::write(
        context.join("Dockerfile"),
        "FROM fixture:latest\nSTOPSIGNAL SIGINT\n",
    )
    .unwrap();
    case.native.call(
        &[
            "build",
            "-t",
            "signal-fixture:latest",
            context.to_str().unwrap(),
        ],
        None,
        0,
    );
    document["services"]["app"]["image"] = "signal-fixture:latest".into();
    for value in [serde_json::json!(""), serde_json::Value::Null] {
        document["services"]["app"]["stop_signal"] = value;
        case.write(document.clone());
        case.call(&["up", "--wait"], 0);
        ready();
        let admitted = case.instance("app");
        assert_eq!(admitted.image.stop_signal, 2);
        assert!(admitted.config.stop_signal.is_none());
        case.call(&["stop", "-t", "2"], 0);
        assert_eq!(case.instance("app").exit_code, Some(23));
    }
    case.call(&["down", "-t", "0"], 0);
}

#[test]
#[ignore = "requires native virtualization, firmware and registry access for python:3.12-alpine"]
fn compose_native_nonroot_unix_socket_and_boot_hostname_survive_restart() {
    let case = Case::new();
    let python =
        std::env::var("PVISOR_COMPOSE_TEST_PYTHON").unwrap_or_else(|_| "python:3.12-alpine".into());
    case.native.call(&["pull", &python], None, 0);
    // The released Python image supplies its own hosts file, which must remain
    // untouched. Exercise the separate generated-hosts contract deliberately.
    let context = case.root().join("socket-image");
    fs::create_dir(&context).unwrap();
    fs::write(
        context.join("Dockerfile"),
        format!("FROM {python}\nRUN rm -f /etc/hosts\n"),
    )
    .unwrap();
    case.native.call(
        &[
            "build",
            "-t",
            "socket-python:latest",
            context.to_str().unwrap(),
        ],
        None,
        0,
    );
    let server = r#"
import os, socket
path = "/tmp/compose.sock"
try: os.unlink(path)
except FileNotFoundError: pass
os.umask(0o077)
with socket.socket(socket.AF_UNIX) as server:
    server.bind(path)
    server.listen()
    while True:
        peer, _ = server.accept()
        with peer:
            assert peer.recv(4) == b"ping"
            peer.sendall(b"pong")
"#;
    let client = "import socket; s=socket.socket(socket.AF_UNIX); s.connect('/tmp/compose.sock'); s.sendall(b'ping'); assert s.recv(4)==b'pong'";
    case.write(serde_json::json!({"services":{"app":{
        "image":"socket-python:latest","cpus":1,"mem_limit":"128m","user":"65534:65534",
        "command":["python","-u","-c",server],
        "healthcheck":{"test":["CMD","python","-c",client],"interval":"100ms",
            "timeout":"1s","retries":5,"start_period":"2s","start_interval":"100ms"}
    }}}));
    case.call(&["up", "--wait", "--wait-timeout", "15"], 0);
    let initial = case.instance("app");
    let inspect = r#"
import os, socket, stat
st = os.stat("/tmp/compose.sock")
assert stat.S_ISSOCK(st.st_mode)
# Linux bind starts with 0777, so umask 077 yields 0700 (not regular-file 0600).
assert (st.st_uid, st.st_gid, stat.S_IMODE(st.st_mode)) == (65534, 65534, 0o700), st
host = socket.gethostname()
assert host.startswith("pvisor-") and host != "localhost", host
try:
    assert socket.gethostbyname(host) == "127.0.0.1"
except Exception:
    import sys
    print("hostname:", host, "hosts stat:", os.stat("/etc/hosts"), file=sys.stderr)
    print(open("/etc/hosts").read(), file=sys.stderr)
    raise
assert socket.getfqdn("0.0.0.0") != "(none)"
print(host)
"#;
    let observed = case.call(
        &[
            "exec",
            "-T",
            "--interactive=false",
            "app",
            "python",
            "-c",
            inspect,
        ],
        0,
    );
    let denied = case.call(
        &[
            "exec",
            "-T",
            "--interactive=false",
            "-u",
            "65533:65533",
            "app",
            "python",
            "-c",
            client,
        ],
        1,
    );
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("PermissionError"),
        "{denied:?}"
    );
    case.call(&["stop", "-t", "0", "app"], 0);
    case.call(&["start", "app"], 0);
    case.call(&["up", "--wait", "--wait-timeout", "15"], 0);
    let restarted = case.instance("app");
    assert_eq!(restarted.id, initial.id);
    assert_ne!(restarted.generation, initial.generation);
    let after = case.call(
        &[
            "exec",
            "-T",
            "--interactive=false",
            "app",
            "python",
            "-c",
            inspect,
        ],
        0,
    );
    assert_ne!(
        after.stdout, observed.stdout,
        "cold boots must have distinct fallback hostnames"
    );
}

#[test]
#[ignore = "requires native virtualization, firmware and a native image with sh/cat/sleep/id"]
fn compose_native_nonroot_atomic_file_replacement_and_missing_source_recovery() {
    let case = Case::new();
    let input = case.root().join("input");
    let output = case.root().join("output");
    let retired = case.root().join("retired-output");
    write_mode(&input, b"original", 0o444);
    write_mode(&output, b"original-output", 0o666);
    case.write(serde_json::json!({"services":{"app":{
        "image":"fixture:latest","cpus":1,"mem_limit":"128m","user":"65534:65534",
        "working_dir":"/tmp","environment":{"CASE_ENV":"configured"},
        "command":["sh","-c","sleep 300"],
        "volumes":[format!("{}:/input:ro",input.display()),format!("{}:/output:rw",output.display())],
        "healthcheck":{"test":["CMD-SHELL",
            "test \"$(id -u)\" = 65534 && test \"$$CASE_ENV\" = configured && test \"$$PWD\" = /tmp && test -r /input && test -w /output"],
            "interval":"100ms","timeout":"1s","retries":3,"start_period":"1s","start_interval":"100ms"}
    }}}));
    case.call(&["up", "--wait", "--wait-timeout", "15"], 0);
    let initial = case.instance("app");
    let observed = case.exec(
        "app",
        "printf '%s:%s:%s:' \"$(id -u)\" \"$PWD\" \"$CASE_ENV\"; cat /input",
        0,
    );
    assert_eq!(observed.stdout, b"65534:/tmp:configured:original");
    let denied = case.exec("app", "echo denied > /input", 1);
    let denial = String::from_utf8_lossy(&denied.stderr).to_ascii_lowercase();
    assert!(
        denial.contains("read-only file system") || denial.contains("permission denied"),
        "{denied:?}"
    );
    // Atomic pathname replacement must not retarget a running bind. Preserve
    // the old writable inode separately so writeback authority is observable.
    fs::hard_link(&output, &retired).unwrap();
    let replacement = case.root().join("replacement");
    write_mode(&replacement, b"replacement", 0o444);
    fs::rename(&replacement, &input).unwrap();
    write_mode(&replacement, b"replacement-output", 0o666);
    fs::rename(&replacement, &output).unwrap();
    assert_eq!(
        case.exec("app", "cat /input; printf old-inode > /output", 0)
            .stdout,
        b"original"
    );
    assert_eq!(fs::read(&retired).unwrap(), b"old-inode");
    assert_eq!(fs::read(&output).unwrap(), b"replacement-output");
    case.call(&["stop", "-t", "0", "app"], 0);
    case.call(&["start", "app"], 0);
    case.call(&["up", "--wait", "--wait-timeout", "15", "app"], 0);
    let restarted = case.instance("app");
    assert_eq!(restarted.id, initial.id);
    assert_ne!(restarted.generation, initial.generation);
    assert_eq!(
        case.exec("app", "cat /input; printf new-inode > /output", 0)
            .stdout,
        b"replacement"
    );
    assert_eq!(fs::read(&output).unwrap(), b"new-inode");
    assert_eq!(fs::read(&retired).unwrap(), b"old-inode");
    // Deletion still leaves the running inode readable. A new launch must fail
    // rather than silently sharing a different object, and can retry on restore.
    fs::remove_file(&input).unwrap();
    assert_eq!(case.exec("app", "cat /input", 0).stdout, b"replacement");
    case.call(&["stop", "-t", "0", "app"], 0);
    case.call(&["start", "app"], 1);
    assert_eq!(case.instance("app").state, "exited");
    write_mode(&input, b"restored", 0o444);
    case.call(&["start", "app"], 0);
    case.call(&["up", "--wait", "--wait-timeout", "15", "app"], 0);
    assert_eq!(case.instance("app").id, initial.id);
    assert_eq!(case.exec("app", "cat /input", 0).stdout, b"restored");
}

#[test]
#[ignore = "requires native virtualization, firmware and a native image with sh/cat/sleep"]
fn compose_native_failed_completion_job_recovers_without_rerunning_success() {
    let case = Case::new();
    let gate = case.root().join("gate");
    fs::write(&gate, b"blocked").unwrap();
    case.write(serde_json::json!({"services":{
        "job":{"image":"fixture:latest","cpus":1,"mem_limit":"128m",
            "command":["sh","-c","test \"$(cat /gate)\" = ready || exit 17"],
            "volumes":[format!("{}:/gate:ro",gate.display())]},
        "app":{"image":"fixture:latest","cpus":1,"mem_limit":"128m","command":["sh","-c","sleep 300"],
            "depends_on":{"job":{"condition":"service_completed_successfully"}}}
    }}));
    let failed = case.call(&["up", "--wait", "--wait-timeout", "15"], 1);
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("17"),
        "{failed:?}"
    );
    let job = case.instance("job");
    let blocked = case.instance("app");
    assert_eq!(job.exit_code, Some(17));
    assert_eq!(blocked.state, "created");
    assert_eq!(blocked.started_ms, 0);
    fs::write(&gate, b"ready").unwrap();
    case.call(&["up", "--wait", "--wait-timeout", "15"], 0);
    let completed = case.instance("job");
    let app = case.instance("app");
    assert_eq!(completed.id, job.id);
    assert_ne!(completed.generation, job.generation);
    assert_eq!(completed.exit_code, Some(0));
    assert_eq!(app.id, blocked.id);
    assert_eq!(app.state, "running");
    case.call(&["up", "--wait", "--wait-timeout", "15"], 0);
    assert_eq!(case.instance("job").generation, completed.generation);
    assert_eq!(case.instance("app").generation, app.generation);
    case.call(&["stop", "-t", "0", "app"], 0);
    case.call(&["up", "--wait", "--wait-timeout", "15", "app"], 0);
    assert_eq!(case.instance("job").generation, completed.generation);
    assert_eq!(case.instance("app").id, app.id);
    assert_ne!(case.instance("app").generation, app.generation);
}

#[test]
#[ignore = "requires native virtualization, firmware and a native image with sh/cat/sleep"]
fn compose_native_unhealthy_dependency_recovers_and_no_recreate_keeps_effective_health() {
    let case = Case::new();
    let gate = case.root().join("gate");
    fs::write(&gate, b"blocked").unwrap();
    let mut document = serde_json::json!({"services":{
        "db":{"image":"fixture:latest","cpus":1,"mem_limit":"128m","command":["sh","-c","sleep 300"],
            "volumes":[format!("{}:/gate:ro",gate.display())],
            "healthcheck":{"test":["CMD-SHELL","test \"$(cat /gate)\" = ready"],
                "interval":"100ms","timeout":"1s","retries":1}},
        "app":{"image":"fixture:latest","cpus":1,"mem_limit":"128m","command":["sh","-c","sleep 300"],
            "depends_on":{"db":{"condition":"service_healthy"}}}
    }});
    case.write(document.clone());
    let failed = case.call(&["up", "--wait", "--wait-timeout", "15"], 1);
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("unhealthy"),
        "{failed:?}"
    );
    let db = case.instance("db");
    assert_eq!(db.state, "running");
    assert_eq!(case.instance("app").started_ms, 0);
    fs::write(&gate, b"ready").unwrap();
    // Let the owner observe recovery before the next up, which correctly fails
    // fast on an existing unhealthy observation rather than waiting it away.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if case.store.health(&db.id).unwrap().unwrap().state
            == pvisor::docker::health::State::Healthy
        {
            break;
        }
        assert!(Instant::now() < deadline, "owner health did not recover");
        std::thread::sleep(Duration::from_millis(20));
    }
    case.call(&["up", "--wait", "--wait-timeout", "15"], 0);
    let app = case.instance("app");
    assert_eq!(case.instance("db").generation, db.generation);
    document["services"]["db"]["healthcheck"]["test"] = serde_json::json!(["CMD", "false"]);
    document["services"]["app"]["environment"] = serde_json::json!({"CHANGED":"desired-only"});
    case.write(document);
    case.call(
        &["up", "--wait", "--wait-timeout", "15", "--no-recreate"],
        0,
    );
    assert_eq!(case.instance("db").generation, db.generation);
    assert_eq!(case.instance("app").generation, app.generation);
    assert_eq!(
        case.store.health(&db.id).unwrap().unwrap().state,
        pvisor::docker::health::State::Healthy
    );
    assert!(!case.instance("app").env.contains_key("CHANGED"));
}

#[test]
#[ignore = "requires native virtualization, firmware and a native image with sh/cat/sleep"]
fn compose_native_concurrent_up_and_failed_replacement_preserve_old_members() {
    let case = Case::new();
    let source = case.root().join("source");
    fs::write(&source, b"old-config").unwrap();
    let mut document = serde_json::json!({"services":{
        "a-peer":{"image":"fixture:latest","cpus":1,"mem_limit":"128m","command":["sh","-c","sleep 300"]},
        "z-app":{"image":"fixture:latest","cpus":1,"mem_limit":"128m","command":["sh","-c","sleep 300"],
            "volumes":[format!("{}:/config:ro",source.display())]}
    }});
    case.write(document.clone());
    let mut clients = Vec::new();
    for _ in 0..2 {
        clients.push(
            Command::new(&case.native.binary)
                .env("PVISOR_DOCKER_HOME", &case.native.home)
                .args(case.command(&["up", "--wait", "--wait-timeout", "15"]))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    for client in clients {
        let result = client.wait_with_output().unwrap();
        assert!(result.status.success(), "{result:?}");
    }
    let peer = case.instance("a-peer");
    let app = case.instance("z-app");
    assert_eq!(case.store.instances(true).unwrap().len(), 2);
    case.call(&["up", "--wait", "--wait-timeout", "15"], 0);
    assert_eq!(case.instance("a-peer").generation, peer.generation);
    assert_eq!(case.instance("z-app").generation, app.generation);
    case.exec("z-app", "touch /old-upper", 0);
    for service in ["a-peer", "z-app"] {
        document["services"][service]["environment"] = serde_json::json!({"VERSION":"new"});
    }
    case.write(document);
    fs::remove_file(&source).unwrap();
    let failed = case.call(&["up", "-d"], 1);
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("bind source"),
        "{failed:?}"
    );
    for original in [&peer, &app] {
        let current = case.store.resolve(&original.id).unwrap();
        assert_eq!(current.state, "running");
        assert_eq!(current.generation, original.generation);
    }
    let records = case.store.instances(true).unwrap();
    assert_eq!(
        records.len(),
        3,
        "the earlier admitted candidate is retained for recovery"
    );
    assert_eq!(
        records
            .iter()
            .filter(|record| record.compose.as_ref().unwrap().replaces.is_some())
            .count(),
        1
    );
    assert_eq!(
        case.exec("z-app", "test -f /old-upper && cat /config", 0)
            .stdout,
        b"old-config"
    );
    fs::write(&source, b"new-config").unwrap();
    case.call(&["up", "--wait", "--wait-timeout", "15"], 0);
    let current = case.store.instances(true).unwrap();
    assert_eq!(current.len(), 2);
    assert!(
        current
            .iter()
            .all(|record| record.compose.as_ref().unwrap().replaces.is_none())
    );
    assert_ne!(case.instance("a-peer").id, peer.id);
    assert_ne!(case.instance("z-app").id, app.id);
    assert_eq!(
        case.exec("z-app", "test ! -e /old-upper && cat /config", 0)
            .stdout,
        b"new-config"
    );
}
