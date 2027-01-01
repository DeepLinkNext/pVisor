//! Local checks and an opt-in temporary VM exercise.
use crate::vm_check;
use serde::Serialize;
use std::{
    env::consts,
    io::{IsTerminal, Write},
};

pub(crate) const HELP: &str = "Check local prerequisites without starting a workload, pulling images or contacting external services. Exit 0 means the report was written, not that a run will succeed.";

pub(crate) const MAC_WORKSPACE: &str = "On Apple Silicon, stage the current project with pvisor run --workspace-stage DIR IMAGE COMMAND. See pvisor run --help or https://deeplinknext.github.io/pVisor/start/first-run/#macos-stage";

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Print one JSON report instead of text.
    #[arg(long)]
    json: bool,
    /// Include all platform checks and alternative execution modes.
    #[arg(long, conflicts_with = "json")]
    verbose: bool,
}

#[derive(Serialize)]
struct Check {
    status: &'static str,
    reason: String,
}

fn check(status: &'static str, reason: impl Into<String>) -> Check {
    Check {
        status,
        reason: reason.into(),
    }
}

#[cfg(unix)]
fn owner() -> Check {
    match crate::host::check_owner_executable() {
        Ok(()) => check(
            "available",
            "Session owner executable passed trust and identity checks",
        ),
        Err(error) => check(
            if error.is::<std::io::Error>() {
                "unknown"
            } else {
                "unavailable"
            },
            format!(
                "{}. Reinstall under a trusted user- or root-owned path; check UID mapping and parent permissions.",
                format!("{error:#}").trim_end_matches('.')
            ),
        ),
    }
}

#[cfg(windows)]
fn owner() -> Check {
    check(
        "unsupported",
        "Unix Session owner checks do not apply to Windows containers",
    )
}

#[cfg(target_os = "linux")]
fn host_checks(trusted: bool) -> [Check; 3] {
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    let fuse = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open("/dev/fuse")
        .and_then(|file| file.metadata())
    {
        Ok(m) if m.file_type().is_char_device() => check(
            "available",
            "/dev/fuse opened read/write; mount and helper not tested",
        ),
        Ok(_) => check("unavailable", "/dev/fuse is not a character device"),
        Err(error) => check(
            "unavailable",
            format!("Cannot open /dev/fuse read/write: {error}"),
        ),
    };
    let probe = |network, description| {
        if !trusted {
            check(
                "unknown",
                "Skipped self-exec: owner executable not verified",
            )
        } else if pvisor::rootless_runtime_available("/proc/self/exe", network) {
            check("available", format!("{description} probe passed"))
        } else {
            // The runtime returns false for both setup and launcher errors.
            check(
                "unknown",
                format!("{description} probe did not pass; failing step unknown"),
            )
        }
    };
    [
        fuse,
        probe(false, "User/mount/PID namespaces and synthetic root"),
        probe(true, "User/mount/network namespaces and private loopback"),
    ]
}

#[cfg(not(target_os = "linux"))]
fn host_checks(_: bool) -> [Check; 3] {
    std::array::from_fn(|_| check("unsupported", "Linux Host staging only"))
}

// The VM workspace needs a trusted Session owner but not Host staging or FUSE.
fn onboarding_blocker(owner: &Check, vm: &vm_check::Report) -> Option<String> {
    if owner.status != "available" {
        Some(format!("Session owner unavailable: {}", owner.reason))
    } else if !vm.can_create_vm {
        Some(vm.reason.clone())
    } else if vm.firmware == "missing" {
        Some("Missing VM firmware; check the selected guest kernel and installation.".into())
    } else {
        None
    }
}

pub(crate) fn print(args: Args) -> anyhow::Result<()> {
    let owner = owner();
    #[cfg(target_os = "linux")]
    let scratch = match pvisor::check_host_scratch() {
        Ok(()) => check(
            "available",
            "Private launcher scratch outside projected state",
        ),
        Err(error) => check(
            "unavailable",
            format!("{error}; check TMPDIR permissions and location"),
        ),
    };
    #[cfg(not(target_os = "linux"))]
    let scratch = check("unsupported", "Linux Host staging only");
    let [fuse, filesystem, network] = host_checks(owner.status == "available");
    let vm = vm_check::report();
    let host_checks_passed = [&owner, &fuse, &filesystem, &network, &scratch]
        .iter()
        .all(|c| c.status == "available");
    let host = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "run @host requires Linux. Use a VM workspace for staged edits."
    } else if !cfg!(target_os = "linux") {
        "run @host requires Linux; use a Linux host for staged local edits."
    } else if scratch.status != "available" {
        "Set TMPDIR to a writable directory outside HOME and XDG state directories, then rerun pvisor doctor."
    } else if host_checks_passed {
        "Host checks passed. Try the @host demo from an empty project; VM firmware is not required. Start in the common parent of all files you want staged."
    } else {
        "For run @host, check owner trust, FUSE device access and fusermount3, writable temp storage, Landlock and user/mount/PID/network namespace policy; ask the host administrator."
    };
    let image = if cfg!(windows) {
        "WHP access unknown. For run IMAGE, verify Windows Hypervisor Platform, hardware virtualization, libkrunfw.dll and pvisor-rootfs.bin.gz beside pvisor.exe."
    } else if vm.backend == "unsupported" {
        "Use Linux x86_64/KVM or Apple Silicon macOS/HVF for run IMAGE."
    } else if !vm.can_create_vm {
        "For run IMAGE, check hypervisor access and install matching packaged firmware if missing; repeat pvisor doctor --json."
    } else if vm.firmware == "missing" {
        "For run IMAGE, check PVISOR_GUEST_KERNEL and install matching packaged firmware or a build with an embedded kernel; repeat pvisor doctor --json."
    } else {
        "Test guest boot (the host may pull a toolchain image):\n  pvisor run --rm --network none alpine:3.20 echo hello"
    };
    let (root, staged_bind) = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        (
            "For run @root, check owner trust and KVM/firmware first. Host files including credentials remain readable.",
            "For :stage, check image VM prerequisites and use an existing project directory with -v ./project:/workspace:stage, without --rm.",
        )
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        ("run @root requires Linux x86_64/KVM.", MAC_WORKSPACE)
    } else {
        (
            "run @root requires Linux x86_64/KVM.",
            "Use Linux x86_64/KVM for image :stage binds.",
        )
    };
    let blocker = onboarding_blocker(&owner, &vm);
    let checks = [
        ("owner_executable", owner),
        ("sandbox_scratch", scratch),
        ("fuse", fuse),
        ("filesystem_namespaces", filesystem),
        ("network_namespaces", network),
    ];
    let steps = [
        ("host", host),
        ("root", root),
        ("image", image),
        ("staged_bind", staged_bind),
        (
            "onboard",
            blocker.as_deref().unwrap_or("Try pvisor onboard --demo."),
        ),
    ];
    let scope = "Local prerequisites only; no workload, guest boot, staged writes, connectivity or apply verified.";
    let mut out = std::io::stdout().lock();
    if args.json {
        use std::collections::BTreeMap;
        let report = serde_json::json!({
            "schema_version": 1, "operation": "doctor",
            "cli_version": env!("CARGO_PKG_VERSION"), "host_checks_passed": host_checks_passed,
            "platform": consts::OS, "architecture": consts::ARCH, "scope": scope,
            "checks": BTreeMap::from(checks), "vm": vm, "next_steps": BTreeMap::from(steps),
        });
        writeln!(out, "{report}")?;
    } else {
        writeln!(
            out,
            "pvisor doctor {} ({} {})",
            env!("CARGO_PKG_VERSION"),
            consts::OS,
            consts::ARCH
        )?;
        if !args.verbose && out.is_terminal() {
            if let Some(reason) = &blocker {
                writeln!(out, "Workspace demo blocked: {reason}")?;
                writeln!(out, "Run IMAGE: {image}")?;
                if host_checks_passed {
                    writeln!(out, "{host}")?;
                }
            } else {
                writeln!(
                    out,
                    "VM prerequisites passed. Try isolation and writeback in a temporary project (may pull a toolchain image):\n  pvisor onboard"
                )?;
            }
            writeln!(
                out,
                "Local prerequisites only. Details: pvisor doctor --verbose"
            )?;
            return Ok(out.flush()?);
        }
        if let Ok(path) = std::env::current_exe() {
            writeln!(out, "CLI: {path:?}")?;
        }
        writeln!(
            out,
            "VM ({}): {}; firmware: {}",
            vm.backend, vm.reason, vm.firmware
        )?;
        writeln!(out, "Run IMAGE: {image}")?;
        if let Some(reason) = &blocker {
            writeln!(out, "Workspace demo blocked: {reason}")?;
        } else {
            writeln!(out, "Try isolation and writeback: pvisor onboard")?;
        }
        writeln!(
            out,
            "\nReview edits (:stage binds require Linux): {staged_bind}"
        )?;
        writeln!(out, "@host: {host}")?;
        if cfg!(target_os = "linux") {
            for (name, result) in checks {
                writeln!(
                    out,
                    "  {name}: {} — {}",
                    result.status,
                    result.reason.escape_default()
                )?;
            }
        }
        writeln!(out, "@root: {root}\n\n{scope}")?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(unix)]
#[derive(serde::Deserialize)]
struct DemoImage {
    image: String,
    store: Option<std::path::PathBuf>,
}

#[cfg(unix)]
fn project_image(agent: Option<&std::path::Path>) -> anyhow::Result<Option<DemoImage>> {
    let Some(agent) = agent else {
        return Ok(None);
    };
    let output = std::process::Command::new(agent)
        .arg("project-image")
        .stderr(std::process::Stdio::inherit())
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "Project setup failed. Try pvisor onboard --demo for the standalone demo."
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[cfg(unix)]
pub(crate) fn onboard(demo: bool) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::{fs, process::Command};
    if let Some(reason) = onboarding_blocker(&owner(), &vm_check::report()) {
        anyhow::bail!("Workspace demo blocked: {reason}");
    }
    let agent = if demo {
        None
    } else {
        crate::companions::find("agent")?.map(|(path, _)| path)
    };
    let profile = project_image(agent.as_deref())?;
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let project = root.join("demo");
    fs::create_dir(&project)?;
    let stage = root.join("stage");
    let stage = stage.to_str().context("Use a UTF-8 temporary directory")?;
    let exe = std::env::current_exe()?;
    let run = |args: &[&str]| -> anyhow::Result<serde_json::Value> {
        let output = Command::new(&exe)
            .current_dir(&project)
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "{} failed: {} {}",
            args[0],
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let image = profile.as_ref().map_or("alpine:3.20", |p| p.image.as_str());
    let image_command = || {
        let mut cmd = Command::new(&exe);
        cmd.current_dir(&project);
        if let Some(store) = profile.as_ref().and_then(|p| p.store.as_ref()) {
            cmd.env("PVISOR_IMAGE_STORE", store.join("images"))
                .env("PVISOR_DOCKER_HOME", store.join("catalog"))
                .env("PVISOR_CACHE_SERVER", "off");
        }
        cmd
    };
    println!("1/3 Preparing {image} for an offline VM. Only a temporary demo will be updated.");
    if !image_command()
        .args(["image", "inspect", "--", image])
        .output()?
        .status
        .success()
    {
        let mut pull = image_command()
            .args(["pull", "--", image])
            .stdout(std::process::Stdio::null())
            .spawn()?;
        let start = std::time::Instant::now();
        let mut next = 10;
        let status = loop {
            if let Some(status) = pull.try_wait()? {
                break status;
            }
            let elapsed = start.elapsed().as_secs();
            if elapsed >= next {
                eprintln!("\nPreparing {image} · {elapsed}s elapsed. Waiting for the image cache…");
                next = elapsed + 10;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        ensure!(
            status.success(),
            "Could not prepare {image}. Check host connectivity and retry."
        );
    }
    if profile.is_some() {
        println!("Agent image cached: {image}. Starting the demo…");
    }
    let mut child = image_command()
        .args([
            "run",
            "--workspace-stage",
            stage,
            "--network",
            "none",
            "--timeout",
            "60s",
            image,
            "sh",
            "-c",
            "echo hello > hello.txt",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    use std::io::BufRead;
    let mut diagnostics = String::new();
    let stderr = child.stderr.take().context("VM diagnostics unavailable")?;
    for line in std::io::BufReader::new(stderr).lines() {
        let Ok(line) = line else { break };
        if line.starts_with("pVisor image:") && line.contains("still waiting") {
            eprintln!("{line}");
        }
        diagnostics.push_str(&line);
        diagnostics.push('\n');
    }
    ensure!(
        child.wait()?.success(),
        "VM demo failed. Run pvisor doctor --verbose\n{diagnostics}"
    );
    let file = project.join("hello.txt");
    let review = run(&["review", stage, "--json"])?;
    let fs_view = &review["filesystem"];
    ensure!(
        fs_view["target"]
            == project
                .to_str()
                .context("Use a UTF-8 temporary directory")?
            && fs_view["changes"]
                .as_array()
                .is_some_and(|c| c.len() == 1 && c[0]["path"] == "hello.txt")
            && !file.try_exists()?,
        "Unexpected demo changes. No writeback attempted."
    );
    let id = review["review_context"]["review_id"]
        .as_str()
        .context("Demo review unavailable")?;
    println!("2/3 Review: + hello.txt in the VM. Demo project still empty.");
    let plan = run(&[
        "apply",
        stage,
        "--path",
        "hello.txt",
        "--reviewed",
        id,
        "--dry-run",
        "--json",
    ])?;
    let approval = plan["approval_id"]
        .as_str()
        .context("Demo writeback blocked")?;
    let receipt = run(&[
        "apply",
        stage,
        "--path",
        "hello.txt",
        "--approved",
        approval,
        "--json",
    ])?;
    ensure!(
        receipt["execution"]["ledger_confirmed"] == true && fs::read(&file)? == b"hello\n",
        "Demo writeback unconfirmed"
    );
    temp.close()?;
    println!("3/3 Verified hello.txt contains 'hello'. Demo removed. Your project is unchanged.");
    if agent.is_some() {
        println!("Next, choose a native agent or staged delegation: pvisor agent --help");
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::{check, onboarding_blocker, project_image, vm_check};
    use std::os::unix::fs::PermissionsExt;

    #[rstest::rstest]
    #[case::minimal(None, None)]
    #[case::no_profile(Some("null"), None)]
    #[case::detected(
        Some(r#"{"image":"rust:slim","store":"/tmp/cache"}"#),
        Some("rust:slim")
    )]
    fn onboard_agent_profile(#[case] reply: Option<&str>, #[case] expected: Option<&str>) {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("pvisor-agent");
        let path = reply.map(|json| {
            std::fs::write(
                &agent,
                format!("#!/bin/sh\n[ \"$1\" = project-image ] && echo '{json}'\n"),
            )
            .unwrap();
            std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
            agent.as_path()
        });
        let profile = project_image(path).unwrap();
        assert_eq!(profile.as_ref().map(|p| p.image.as_str()), expected);
        if let Some(profile) = profile {
            assert_eq!(profile.store.unwrap(), std::path::Path::new("/tmp/cache"));
        }
    }

    #[rstest::rstest]
    fn workspace_demo_prerequisites() {
        let mut vm = vm_check::report();
        vm.can_create_vm = true;
        vm.firmware = "embedded";
        let trusted = check("available", "verified");
        assert!(onboarding_blocker(&trusted, &vm).is_none());
        for status in ["unavailable", "unknown"] {
            let reason = onboarding_blocker(&check(status, "owner check"), &vm).unwrap();
            assert!(reason.contains("owner check"));
        }
        vm.firmware = "missing";
        assert!(
            onboarding_blocker(&trusted, &vm)
                .unwrap()
                .contains("firmware")
        );
        vm.can_create_vm = false;
        vm.reason = "VM denied".into();
        assert_eq!(
            onboarding_blocker(&trusted, &vm).as_deref(),
            Some("VM denied")
        );
    }
}
