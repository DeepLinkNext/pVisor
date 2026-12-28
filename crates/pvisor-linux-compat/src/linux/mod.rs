// SPDX-License-Identifier: MPL-2.0

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod devfs;
mod procfs;
mod reference;
mod resources;
mod scheduler;
mod signal;
mod support;
mod syscall;
mod sysfs;
mod tmpfs;
mod tty;
mod vfs;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Target {
    Linux,
    LinuxFw,
    Rngk,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Scope {
    Portable,
    Ipv6,
    GuestPair,
    Staged,
    Rngk,
}

impl Scope {
    fn includes(self, target: Target) -> bool {
        match self {
            Self::Portable => true,
            // The x86 Linux FW profile disables CONFIG_IPV6.
            Self::Ipv6 => target != Target::LinuxFw || cfg!(target_arch = "aarch64"),
            Self::GuestPair | Self::Staged => target != Target::Linux,
            Self::Rngk => target == Target::Rngk,
        }
    }
}

struct Case {
    id: String,
    scope: Scope,
    cpus: std::ops::RangeInclusive<u8>,
    expected: Value,
    observe: Box<dyn Fn() -> Result<Value>>,
}

#[derive(Default)]
struct Suite(Vec<Case>);

impl Suite {
    fn case(
        &mut self,
        id: impl Into<String>,
        expected: impl Serialize,
        observe: impl Fn() -> Result<Value> + 'static,
    ) {
        self.0.push(Case {
            id: id.into(),
            scope: Scope::Portable,
            cpus: 1..=64,
            expected: json!(expected),
            observe: Box::new(observe),
        });
    }

    fn contract(
        &mut self,
        id: impl Into<String>,
        scope: Scope,
        check: impl Fn() -> Result<()> + 'static,
    ) -> &mut Case {
        self.0.push(Case {
            id: id.into(),
            scope,
            cpus: 1..=64,
            expected: json!("ok"),
            observe: Box::new(move || {
                check()?;
                Ok(json!("ok"))
            }),
        });
        self.0.last_mut().unwrap()
    }

    fn select(filter: Option<&str>) -> Result<Vec<Case>> {
        let mut suite = Self::default();
        syscall::register(&mut suite);
        procfs::register(&mut suite);
        resources::register(&mut suite);
        scheduler::register(&mut suite);
        signal::register(&mut suite);
        sysfs::register(&mut suite);
        tmpfs::register(&mut suite);
        devfs::register(&mut suite);
        tty::register(&mut suite);
        vfs::register(&mut suite);
        suite.selected(filter)
    }

    fn selected(mut self, filter: Option<&str>) -> Result<Vec<Case>> {
        self.0.sort_by(|a, b| a.id.cmp(&b.id));
        let mut previous = None;
        for case in &self.0 {
            let id = &case.id;
            ensure!(
                id.split('/').count() == 3 && id.split('/').all(|s| !s.is_empty()),
                "bad ID: {id}"
            );
            ensure!(previous != Some(id), "duplicate ID: {id}");
            previous = Some(id);
        }
        if let Some(filter) = filter {
            self.0.retain(|c| {
                c.id == filter
                    || c.id
                        .strip_prefix(filter)
                        .is_some_and(|s| s.starts_with('/'))
            });
        }
        ensure!(!self.0.is_empty(), "no cases match {filter:?}");
        Ok(self.0)
    }
}

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    action: Action,
    /// Exact category, category/subject, or category/subject/case.
    #[arg(long, global = true)]
    filter: Option<String>,
    /// Use guest writeback and RNGK root WAL instead of a tmpfs work directory.
    #[arg(long, global = true)]
    staged: bool,
}

#[derive(Subcommand)]
enum Action {
    /// List the inventory and execution scope without booting a VM.
    List,
    /// Compare both guests to an independent distribution kernel and fixed contracts.
    Check {
        #[arg(long)]
        kernel: PathBuf,
        #[arg(long)]
        runner: PathBuf,
        #[arg(long)]
        firmware: PathBuf,
        #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=64))]
        cpus: u8,
        #[arg(long)]
        report: Option<PathBuf>,
    },
    #[command(hide = true)]
    Probe {
        target: Target,
        #[arg(long)]
        verify: bool,
    },
    #[command(hide = true)]
    ReferenceInit,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    target: Target,
    release: String,
    arch: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    result: Result<Value, String>,
}

fn emit(value: impl Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &value)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

fn probe(target: Target, cases: &[Case], verify: bool, staged: bool) -> Result<()> {
    let init = if target == Target::Linux {
        ensure!(
            std::process::id() == 1,
            "reference must be the kit initramfs"
        );
        "rdinit=/init"
    } else {
        ensure!(
            env::current_exe()? == Path::new("/probe"),
            "expected guest /probe"
        );
        "init=/init.pvisor"
    };
    ensure!(
        fs::read_to_string("/proc/cmdline")?
            .split_whitespace()
            .any(|s| s == init),
        "cases require a disposable compatibility guest"
    );
    ensure!(
        Path::new("/proc/rngk_syscalls").try_exists()? == (target == Target::Rngk),
        "unexpected kernel for {target:?}"
    );
    // Separate mounts make EXDEV independent of the host storage layout.
    reference::mount(c"/tmp", c"tmpfs", c"mode=1777")?;
    if !staged || target == Target::Linux {
        reference::mount(c"/work", c"tmpfs", c"mode=1777")?;
    }
    let version = fs::read_to_string("/proc/version")?;
    emit(Header {
        target,
        release: version
            .split_whitespace()
            .nth(2)
            .context("missing release")?
            .into(),
        arch: env::consts::ARCH.into(),
    })?;
    let mut ran = 0;
    let cpus = scheduler::mask()?.count_ones() as u8;
    for case in cases
        .iter()
        .filter(|c| c.scope.includes(target) && c.cpus.contains(&cpus))
    {
        ran += 1;
        // The probe stays single-threaded. Each child owns its signals, FDs, cwd and limits.
        let pid = support::fork()?;
        if pid == 0 {
            // SAFETY: the deadline and core limit apply only to the isolated child.
            unsafe {
                libc::alarm(10);
                libc::setrlimit(
                    libc::RLIMIT_CORE,
                    &libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    },
                );
            }
            let result = (case.observe)().map_err(|e| format!("{e:#}"));
            let passed = result.as_ref().ok() == Some(&case.expected);
            let ok = emit(Row {
                id: case.id.clone(),
                result,
            })
            .is_ok()
                && (!verify || passed);
            // SAFETY: do not run the parent's cleanup or flush inherited streams.
            unsafe { libc::_exit(i32::from(!ok)) }
        }
        let status = support::wait(pid, 0)?;
        if status != 0 {
            ensure!(!verify, "{}: child wait status {status}", case.id);
            emit(Row {
                id: case.id.clone(),
                result: Err(format!("child wait status {status}")),
            })?;
        }
    }
    if verify {
        ensure!(ran > 0, "no matching cases");
        println!("LINUX_COMPAT_OK");
    }
    Ok(())
}

struct Run {
    header: Header,
    rows: BTreeMap<String, Result<Value, String>>,
}

fn parse(target: Target, cases: &[Case], output: &[u8]) -> Result<Run> {
    let mut lines = std::str::from_utf8(output)?.lines();
    let header: Header = serde_json::from_str(lines.next().context("missing probe header")?)?;
    ensure!(
        header.target == target && header.arch == env::consts::ARCH && !header.release.is_empty(),
        "unexpected probe header for {target:?}"
    );
    let mut rows = BTreeMap::new();
    for case in cases.iter().filter(|c| c.scope.includes(target)) {
        let row: Row = serde_json::from_str(
            lines
                .next()
                .with_context(|| format!("missing {}", case.id))?,
        )?;
        ensure!(row.id == case.id, "expected {}, got {}", case.id, row.id);
        rows.insert(row.id, row.result);
    }
    ensure!(lines.next().is_none(), "unexpected extra probe output");
    Ok(Run { header, rows })
}

fn prepare_staged_root(root: &Path, cases: &[Case]) -> Result<()> {
    use std::os::fd::AsRawFd;

    // The lower root selects virtual ownership for rootless image copy-up.
    let image_tmp = root.join("image-tmp");
    fs::create_dir(&image_tmp)?;
    let set_identity = |path: &Path, identity: &[u8]| -> Result<()> {
        let file = fs::File::open(path)?;
        // SAFETY: the open descriptor and complete value live through fsetxattr.
        support::ok(unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"user.containers.override_stat".as_ptr(),
                identity.as_ptr().cast(),
                identity.len(),
                libc::XATTR_CREATE,
            )
        })
        .with_context(|| format!("set staged image metadata on {}", path.display()))?;
        Ok(())
    };
    set_identity(root, b"0:0:040755")?;
    set_identity(&image_tmp, b"0:0:041777")?;
    if cases.iter().any(|case| case.id == vfs::COPY_UP) {
        let source = root.join(vfs::LOWER_FILE);
        fs::write(&source, vfs::LOWER_BYTES)?;
        set_identity(&source, b"123:456:100640")?;
    }
    Ok(())
}

fn check_staged_lower(root: &Path, run: &mut Run) {
    let Some(row) = run.rows.get_mut(vfs::COPY_UP) else {
        return;
    };
    let source = root.join(vfs::LOWER_FILE);
    let contents = fs::symlink_metadata(&source).and_then(|m| {
        if !m.is_file() || m.len() != vfs::LOWER_BYTES.len() as u64 {
            return Err(io::Error::other("unexpected lower file type or size"));
        }
        fs::read(source)
    });
    let reason = match contents {
        Ok(bytes) if bytes == vfs::LOWER_BYTES => return,
        Ok(_) => "host lower contents changed".to_owned(),
        Err(error) => format!("cannot read host lower: {error}"),
    };
    *row = Err(format!("{reason}; guest: {row:?}"));
}

fn collect(
    target: Target,
    cases: &[Case],
    filter: Option<&str>,
    runner: &Path,
    firmware: &Path,
    cpus: u8,
    staged: bool,
) -> Result<Run> {
    let exe = env::current_exe()?;
    let root = tempfile::tempdir()?;
    let stage = tempfile::tempdir()?;
    let readonly = tempfile::tempdir()?;
    let mut cmd = Command::new("timeout");
    cmd.args(["--kill-after=3s", "45s"]);
    for (key, _) in env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"PVISOR_") {
            cmd.env_remove(key);
        }
    }
    for dir in ["dev", "proc", "sys", "tmp", "etc", "work", "readonly"] {
        fs::create_dir(root.path().join(dir))?;
    }
    fs::write(
        root.path().join("etc/hosts"),
        "127.0.0.1 localhost pvisor\n",
    )?;
    fs::copy(exe, root.path().join("probe"))?;
    cmd.arg(runner)
        .arg("--rootfs")
        .arg(root.path())
        .arg("--cpus")
        .arg(cpus.to_string())
        .arg("--readonly")
        .arg(readonly.path())
        .args(["--memory", "256", "--task-stdio"]);
    if staged {
        prepare_staged_root(root.path(), cases)?;
        cmd.arg("--stage-workspace").arg(stage.path());
        cmd.env(
            if target == Target::LinuxFw {
                "PVISOR_VM_FS_WRITEBACK"
            } else {
                "PVISOR_REQUIRE_ROOT_WAL"
            },
            "1",
        );
    }
    if target == Target::LinuxFw {
        cmd.env("PVISOR_GUEST_KERNEL", "linux")
            .arg("--firmware")
            .arg(firmware);
    } else {
        cmd.env("PVISOR_GUEST_KERNEL", "rust-native")
            .env("PVISOR_RNGK_SYSCALL_PROFILE", "1");
    }
    cmd.args(["--", "/probe"]);
    cmd.arg("probe")
        .arg(target.to_possible_value().unwrap().get_name());
    if staged {
        cmd.arg("--staged");
    }
    if let Some(filter) = filter {
        cmd.args(["--filter", filter]);
    }
    let out = cmd.stdin(Stdio::piped()).output()?;
    ensure!(
        out.status.success(),
        "{target:?} {}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let mut run = parse(target, cases, &out.stdout)
        .with_context(|| format!("{target:?}: {}", String::from_utf8_lossy(&out.stderr)))?;
    if staged {
        check_staged_lower(root.path(), &mut run);
    }
    Ok(run)
}

fn compare(
    cases: &[Case],
    runs: &[Run; 3],
    report: Option<&Path>,
    cpus: u8,
    staged: bool,
) -> Result<u8> {
    ensure!(
        runs.each_ref().map(|r| r.header.target) == [Target::Linux, Target::LinuxFw, Target::Rngk],
        "missing or duplicated kernel"
    );
    let mut results = Vec::new();
    let mut failed = 0;
    let mut portable = 0;
    for case in cases {
        let mut observations = serde_json::Map::new();
        let mut bad = Vec::new();
        let mut different = Vec::new();
        let reference = runs[0].rows.get(&case.id).and_then(|r| r.as_ref().ok());
        if matches!(case.scope, Scope::Portable) {
            portable += 1;
        }
        for run in runs {
            let target = run.header.target;
            if !case.scope.includes(target) {
                continue;
            }
            let result = run.rows.get(&case.id).context("incomplete run")?;
            let label = target.to_possible_value().unwrap();
            if result.as_ref().ok() != Some(&case.expected) {
                bad.push(label.get_name().to_owned());
            }
            if reference.is_some_and(|v| result.as_ref().ok() != Some(v)) {
                different.push(label.get_name().to_owned());
            }
            observations.insert(label.get_name().into(), json!(result));
        }
        if !bad.is_empty() || !different.is_empty() {
            failed += 1;
            eprintln!(
                "FAIL {} contract={bad:?} differs_from_linux={different:?}: expected {}, observed {}",
                case.id,
                case.expected,
                json!(observations)
            );
        }
        results.push(json!({
            "id": case.id,
            "scope": case.scope,
            "expected": case.expected,
            "observations": observations,
            "contract_failures": bad,
            "differs_from_linux": different
        }));
    }
    ensure!(!results.is_empty(), "no cases for selected target");
    let kernels: Vec<_> = runs.iter().map(|r| &r.header).collect();
    println!(
        "{}: {} cases ({portable} three-way), {failed} failed",
        json!(kernels),
        results.len()
    );
    if let Some(path) = report {
        fs::write(
            path,
            serde_json::to_vec_pretty(&json!({
                "kernels": kernels, "cpus": cpus, "staged": staged,
                "three_way": portable, "cases": results, "failed": failed
            }))?,
        )?;
    }
    Ok(u8::from(failed != 0))
}

pub(super) fn run() -> Result<u8> {
    if let Some(status) = syscall::exec_child()? {
        return Ok(status);
    }
    let cli = Cli::parse();
    let filter = cli.filter.as_deref();
    let mut cases = Suite::select(filter)?;
    if let Action::Check { cpus, .. } = &cli.action {
        cases.retain(|case| case.cpus.contains(cpus));
        ensure!(!cases.is_empty(), "no selected cases for {cpus} CPUs");
    }
    if !cli.staged && !matches!(cli.action, Action::List) {
        cases.retain(|c| !matches!(c.scope, Scope::Staged));
        ensure!(!cases.is_empty(), "selected cases require --staged");
    }
    match cli.action {
        Action::List => {
            for case in cases {
                println!("{}\t{:?}\t{:?} CPUs", case.id, case.scope, case.cpus);
            }
        }
        Action::Probe { target, verify } => probe(target, &cases, verify, cli.staged)?,
        Action::ReferenceInit => reference::init()?,
        Action::Check {
            kernel,
            runner,
            firmware,
            cpus,
            report,
        } => {
            let guest =
                |target| collect(target, &cases, filter, &runner, &firmware, cpus, cli.staged);
            let runs = [
                reference::boot(&kernel, cpus, filter, &cases)?,
                guest(Target::LinuxFw)?,
                guest(Target::Rngk)?,
            ];
            return compare(&cases, &runs, report.as_deref(), cpus, cli.staged);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests;
