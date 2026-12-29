//! Local prerequisites only. No Session or container store is opened.
use crate::vm_check;
use serde::Serialize;
use std::{env::consts, io::Write};

pub(crate) const HELP: &str = "Check local prerequisites without starting a workload, pulling images or contacting external services. Exit 0 means the report was written, not that a run will succeed.";

pub(crate) const MAC_WORKSPACE: &str = "On Apple Silicon, stage the current project with pvisor spawn --vm. See pvisor help spawn or https://deeplinknext.github.io/pVisor/start/first-run/#macos-stage";

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Print one JSON report instead of text.
    #[arg(long)]
    json: bool,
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
                "{error:#}. Reinstall under a trusted user- or root-owned path; check UID mapping and parent permissions."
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
        "Test guest boot (the host may pull Alpine):\n  pvisor run --rm --network none alpine:3.20 echo hello"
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
        if let Ok(path) = std::env::current_exe() {
            writeln!(out, "CLI: {path:?}")?;
        }
        writeln!(
            out,
            "VM ({}): {}; firmware: {}",
            vm.backend, vm.reason, vm.firmware
        )?;
        writeln!(out, "Run IMAGE: {image}")?;
        if vm.can_create_vm && vm.firmware != "missing" {
            writeln!(
                out,
                r#"After hello, in a trusted Git project with Node.js 22.19+ and Codex signed in:
  pvisor codex "Fix the failing tests""#
            )?;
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
