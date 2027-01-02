//! Local checks and an opt-in temporary VM exercise.
use crate::vm_check;
use serde::Serialize;
use std::{
    env::consts,
    io::{IsTerminal, Write},
};

pub(crate) const HELP: &str = "Check local prerequisites without starting a workload, pulling images or contacting external services. Exit 0 normally means the report was written. Use --check-vm to require empty VM creation and firmware discovery. Neither verifies guest boot.";

pub(crate) const MAC_WORKSPACE: &str = "On Apple Silicon, stage the current project with pvisor run --workspace-stage DIR IMAGE COMMAND. See pvisor run --help or https://deeplinknext.github.io/pVisor/start/first-run/#macos-stage";

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Exit 1 if the source is ineligible for saved versions. Does not verify the image or guest.
    #[arg(long, value_name = "DIR")]
    workspace: Option<std::path::PathBuf>,
    /// Exit 1 after reporting if VM creation or firmware discovery did not pass.
    #[arg(long)]
    check_vm: bool,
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

fn vm_ready(vm: &vm_check::Report) -> bool {
    vm.can_create_vm && matches!(vm.firmware, "embedded" | "bundled_unloaded")
}

const FIRMWARE_HINT: &str = "VM firmware unavailable. Check PVISOR_GUEST_KERNEL and reinstall the matching package. For a source checkout, run `mise run build` instead of `cargo build`. Retry `pvisor doctor --check-vm`.";

// The VM workspace needs a trusted Session owner but not Host staging or FUSE.
fn onboarding_blocker(owner: &Check, vm: &vm_check::Report) -> Option<String> {
    if owner.status != "available" {
        Some(format!("Session owner unavailable: {}", owner.reason))
    } else if !vm.can_create_vm {
        Some(vm.reason.clone())
    } else if !vm_ready(vm) {
        Some(FIRMWARE_HINT.into())
    } else {
        None
    }
}

pub(crate) fn print(args: Args) -> anyhow::Result<i32> {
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
    let owner_available = owner.status == "available";
    let [fuse, filesystem, network] = host_checks(owner_available);
    let vm = vm_check::report();
    #[cfg(unix)]
    let cache_warning = pvisor::cache::socket_path_warning();
    #[cfg(not(unix))]
    let cache_warning: Option<&str> = None;
    let ready = vm_ready(&vm);
    #[cfg(unix)]
    let mut scan = None;
    #[cfg(unix)]
    let workspace = args.workspace.map(
        |path| match pvisor::session_service::WorkspaceStorage::scan(&path) {
            Ok(report) => {
                let result = match &report.blocker {
                    Some(reason) => check("unavailable", reason),
                    None => check(
                        "eligible",
                        "source only; use run --versioned to require history at launch",
                    ),
                };
                scan = Some(report);
                result
            }
            Err(error) => check("unavailable", format!("{error:#}")),
        },
    );
    #[cfg(windows)]
    let workspace = args.workspace.map(|_| {
        check(
            "unsupported",
            "versioned workspaces require Linux x86-64 RNGK",
        )
    });
    let exit = i32::from(
        args.check_vm && !ready || workspace.as_ref().is_some_and(|c| c.status != "eligible"),
    );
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
        "Check hypervisor access before running an image. See https://deeplinknext.github.io/pVisor/start/installation/"
    } else if !ready {
        FIRMWARE_HINT
    } else {
        "Test guest boot (the host may download Alpine; the guest stays offline):\n  pvisor run --rm --network none alpine:3.20 echo hello"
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
        let mut report = serde_json::json!({
            "schema_version": 1, "operation": "doctor",
            "cli_version": env!("CARGO_PKG_VERSION"), "host_checks_passed": host_checks_passed,
            "platform": consts::OS, "architecture": consts::ARCH, "scope": scope,
            "checks": BTreeMap::from(checks), "vm": vm, "next_steps": BTreeMap::from(steps),
        });
        if let Some(warning) = cache_warning {
            report["cache_warning"] = warning.into();
        }
        if let Some(workspace) = workspace {
            report["workspace"] = serde_json::to_value(workspace)?;
            #[cfg(unix)]
            {
                report["workspace"]["scan"] = serde_json::to_value(scan)?;
            }
        }
        writeln!(out, "{report}")?;
    } else {
        writeln!(
            out,
            "pvisor doctor {} ({} {})",
            env!("CARGO_PKG_VERSION"),
            consts::OS,
            consts::ARCH
        )?;
        if let Some(workspace) = workspace {
            writeln!(
                out,
                "Versioned workspace: {} ({})",
                workspace.status, workspace.reason
            )?;
            #[cfg(unix)]
            if let Some(scan) = scan {
                writeln!(
                    out,
                    "  {} files, {} entries, {}{} (limits: 65,536 entries, 64 MiB)",
                    scan.files,
                    scan.entries,
                    crate::terminal::bytes(scan.bytes),
                    if scan.complete { "" } else { " (partial scan)" }
                )?;
                for (name, bytes) in scan.largest {
                    writeln!(out, "  {:>12}  {name:?}", crate::terminal::bytes(bytes))?;
                }
                if scan.blocker.is_some() {
                    writeln!(
                        out,
                        "  Stage only the project sources; keep generated files and dependency caches outside the bind."
                    )?;
                }
            }
        }
        let brief = !args.verbose && out.is_terminal();
        if !brief && let Ok(path) = std::env::current_exe() {
            writeln!(out, "CLI: {path:?}")?;
        }
        writeln!(
            out,
            "VM ({}): {}; firmware: {}",
            vm.backend, vm.reason, vm.firmware
        )?;
        writeln!(out, "Run IMAGE: {image}")?;
        if let Some(warning) = cache_warning {
            writeln!(out, "Image cache: {warning}")?;
        }
        if ready || (!brief && !owner_available) {
            if let Some(reason) = &blocker {
                writeln!(out, "Workspace demo blocked: {reason}")?;
            } else {
                writeln!(
                    out,
                    "Try staged edits in a temporary project: pvisor onboard --demo"
                )?;
            }
        }
        if brief {
            if host_checks_passed {
                writeln!(out, "{host}")?;
            }
            writeln!(
                out,
                "Local prerequisites only. Details: pvisor doctor --verbose"
            )?;
            out.flush()?;
            return Ok(exit);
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
    Ok(exit)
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
        cmd.current_dir(&project).stdin(std::process::Stdio::null());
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
    #[case::embedded(true, "embedded", true)]
    #[case::packaged(true, "bundled_unloaded", true)]
    #[case::missing(true, "missing", false)]
    #[case::unavailable(false, "embedded", false)]
    #[case::unsupported(false, "unsupported", false)]
    fn vm_preflight(#[case] created: bool, #[case] firmware: &'static str, #[case] ready: bool) {
        let mut vm = vm_check::report();
        vm.can_create_vm = created;
        vm.firmware = firmware;
        assert_eq!(super::vm_ready(&vm), ready);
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
