//! Criterion entry; experiments, not a Markdown benchmark language.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod blocks;
mod command;
#[cfg(target_os = "linux")]
mod estimates;
mod filesystem;
mod harness;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "storage/pack.rs"]
mod image_pack;
mod network;
mod process;
mod registry;
mod replay;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod shared_paths;
#[cfg(target_os = "linux")]
mod startup;
mod startup_plan;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod suite;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod tree_granularity;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod vm_guest;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod vm_matrix;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use criterion::{Criterion, SamplingMode};
use pvisor_benchmarks::memory;
#[cfg(all(target_os = "linux", feature = "storage-tls"))]
use pvisor_benchmarks::storage;
use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Parser)]
#[command(about = "Registered pVisor Criterion experiments; never publishes measurements")]
struct Args {
    /// Workload or legacy entry. Defaults to smoke. List micro / runtime / e2e / capacity.
    entry: Option<String>,
    /// runtime/startup (startup/timing): one or more backends, comma-separated or repeated.
    #[arg(long, alias = "row", value_delimiter = ',')]
    backend: Vec<String>,
    /// Historical startup/timing "pvisor vm" spelling.
    #[arg(hide = true, conflicts_with = "backend")]
    startup_row: Option<String>,
    /// Prepared product executable (no build or download is performed).
    #[arg(long)]
    binary: Option<PathBuf>,
    /// Fresh raw evidence directory.
    #[arg(long)]
    output: Option<PathBuf>,
    /// Shared Criterion result directory, including saved baselines.
    #[arg(long)]
    criterion_output: Option<PathBuf>,
    /// Use six balanced blocks, without confidence intervals.
    #[arg(long)]
    quick: bool,
    /// Local suite selection or layered filesystem clock (M01–M12, R01–R04, S01–S03).
    #[arg(long)]
    case: Option<String>,
    /// Legacy spelling of vm-micro --case.
    #[arg(long, hide = true, conflicts_with = "case")]
    micro: Option<String>,
    /// List registered entries and readiness without running commands.
    #[arg(long)]
    list: bool,
    /// Only show workloads with a benchmark-compare policy.
    #[arg(long, requires = "list")]
    gates: bool,
    /// Tool-independent, short Criterion boundary smoke, NOT product evidence.
    #[arg(long, conflicts_with = "entry")]
    smoke: bool,
    /// Diagnose a completed batch outside all gate samples (process smoke or vm/guest).
    #[arg(long)]
    diagnose: Option<PathBuf>,
    /// Criterion baseline options: --save-baseline NAME or --baseline NAME.
    #[arg(last = true, allow_hyphen_values = true)]
    criterion_args: Vec<String>,
}

fn catalog(layer: Option<&str>, gates: bool) -> Result<()> {
    let entries = registry::entries()?;
    println!("{:<32} {:<16} {:<16} Question", "Workload", "Role", "Gate");
    let mut shown = 0;
    for ready in [true, false] {
        let mut heading = true;
        for entry in &entries {
            if entry.ready() != ready || (gates && entry.gate.is_none()) {
                continue;
            }
            for name in entry.workloads.split('|') {
                if layer.is_some() && entry.layer(name) != layer {
                    continue;
                }
                if heading {
                    println!(
                        "\n{}",
                        if ready {
                            "Implemented (check prerequisites)"
                        } else {
                            "Unprepared (not runnable)"
                        }
                    );
                    heading = false;
                }
                let gate = entry
                    .gate
                    .map_or_else(|| "-".into(), |gate| gate.to_string());
                println!(
                    "{name:<32} {:<16} {gate:<16} {}",
                    entry.role, entry.question
                );
                shown += 1;
            }
        }
    }
    if shown == 0 {
        println!("No matching workloads.");
    }
    Ok(())
}

fn configure(args: &Args) -> Criterion {
    let mut c = Criterion::default();
    if let Some(path) = &args.criterion_output {
        c = c.output_directory(path);
        unsafe {
            std::env::set_var("PVISOR_CRITERION_OUTPUT", path);
        }
    }
    c.with_output_color(false)
}

fn run() -> Result<()> {
    let mut args = Args::parse();
    let layer = args
        .entry
        .as_deref()
        .filter(|name| registry::LAYERS.contains(name));
    if layer.is_some() || args.gates {
        ensure!(
            args.list
                && (layer.is_some() || args.entry.is_none())
                && args.case.is_none()
                && args.backend.is_empty()
                && args.startup_row.is_none()
                && args.micro.is_none()
                && !args.quick
                && !args.smoke
                && args.diagnose.is_none()
                && args.criterion_args.is_empty(),
            "use [micro|runtime|e2e|capacity] --list [--gates] or select one workload"
        );
        return catalog(layer, args.gates);
    }
    let mut requested = args.entry.as_deref().unwrap_or("smoke");
    if let Some(selector) = args.micro.take() {
        ensure!(
            requested == "vm/guest-kernels",
            "--micro requires vm/guest-kernels"
        );
        requested = "vm-micro";
        if selector == "list" {
            args.list = true;
        } else {
            args.case = Some(selector);
        }
    }
    if let Some(backend) = startup_plan::Backend::legacy_entry(requested) {
        ensure!(
            args.backend.is_empty() && args.startup_row.is_none(),
            "single-backend alias already selects {}; use startup/timing --backend for a subset",
            backend.name()
        );
        requested = startup_plan::ENTRY;
        args.backend.push(backend.name());
    }
    let experiment = registry::resolve(requested)?;
    let entry = experiment.path;
    let family = entry
        .split_once('/')
        .context("registered entry has no family")?
        .0;
    let layer = experiment.layer(requested);
    let timing = if entry == startup_plan::ENTRY {
        ensure!(
            !args.quick && args.case.is_none() && !args.smoke && args.diagnose.is_none(),
            "startup/timing uses --backend and the registered Criterion protocol"
        );
        if let Some(row) = args.startup_row.take() {
            args.backend.push(row);
        }
        let plan = startup_plan::Plan::select(&args.backend)?;
        if args.list {
            plan.list();
            return Ok(());
        }
        Some(plan)
    } else {
        ensure!(
            args.backend.is_empty() && args.startup_row.is_none(),
            "backend selection requires startup/timing"
        );
        None
    };
    if family == "suite" {
        ensure!(
            !args.smoke
                && args.diagnose.is_none()
                && args.criterion_output.is_none()
                && args.criterion_args.is_empty(),
            "local suites use fixed blocks, not smoke, diagnosis or Criterion baselines"
        );
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return suite::run(entry, layer, &args);
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        bail!("local suites require Linux x86_64/KVM");
    }
    let filesystem = if family == "filesystem" {
        Some(filesystem::Plan::select(entry, layer, args.case.take())?)
    } else {
        None
    };
    ensure!(
        args.case.is_none(),
        "--case requires a local suite or layered filesystem workload"
    );
    ensure!(!args.quick, "--quick requires suite or vm-micro");
    if args.list {
        if args.entry.is_none() {
            print!("{}", registry::CSV);
        } else {
            println!(
                "{} · {} · {}",
                experiment.id, experiment.role, experiment.question
            );
            println!(
                "Workloads: {}\nEntry: benchmark/{entry}\nImplementation: benchmark/{}",
                experiment.workloads, experiment.implementation
            );
            if let Some(plan) = filesystem {
                plan.list();
            }
            if family == "storage" && experiment.workloads.contains('|') {
                println!(
                    "PVISOR_STORAGE_CONFIG metric: runtime = ready_ns/exit_ns; capacity = empty/one/four/one_increment/four_increment"
                );
                if let Some(layer) = layer {
                    println!("Required metric family: {layer}");
                }
            }
            if let Some(gate) = experiment.gate {
                println!("Comparison: benchmark-compare --entry {requested} (policy: {gate})");
            }
        }
        return Ok(());
    }
    if let Some(batch) = args.diagnose {
        if entry == "vm/guest.md" {
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            return vm_guest::diagnose(&batch);
            #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
            bail!("VM guest diagnosis requires Linux x86_64/KVM");
        }
        ensure!(
            family == "process",
            "diagnosis requires a process or VM guest gate"
        );
        return process::diagnose(&batch);
    }
    // Criterion's own parser sees only its options, not this tool's arguments.
    // configure_from_args uses process args, so explicit stable builder options
    // are used here rather than handing two incompatible CLIs the same argv.
    let mut c = configure(&args);
    let mut flags = args.criterion_args.iter();
    while let Some(flag) = flags.next() {
        c = match flag.as_str() {
            "--save-baseline" => {
                let name = flags.next().context("baseline name required")?.clone();
                ensure!(
                    !name.is_empty() && !name.contains(['/', '\\']),
                    "invalid baseline name"
                );
                unsafe {
                    std::env::set_var("PVISOR_CRITERION_SAVE_BASELINE", &name);
                }
                c.save_baseline(name)
            }
            "--baseline" => {
                let name = flags.next().context("baseline name required")?.clone();
                ensure!(
                    !name.is_empty() && !name.contains(['/', '\\']),
                    "invalid baseline name"
                );
                unsafe {
                    std::env::set_var("PVISOR_CRITERION_BASELINE", &name);
                }
                c.retain_baseline(name, true)
            }
            _ => bail!(
                "unsupported Criterion option {flag:?}; supported: --save-baseline NAME, --baseline NAME"
            ),
        };
    }
    if args.smoke {
        c = c
            .sample_size(10)
            .warm_up_time(Duration::from_millis(10))
            .measurement_time(Duration::from_millis(20));
        let mut group = c.benchmark_group("harness");
        group.sampling_mode(SamplingMode::Flat);
        group.bench_function("self-reported-boundary", |b| {
            b.iter_custom(|iters| {
                command::measured_total(iters, || {
                    // Deliberately expensive excluded work. Criterion gets exactly
                    // the self-reported duration, never this fixture overhead.
                    std::thread::sleep(Duration::from_micros(50));
                    Ok(Duration::from_micros(10))
                })
                .expect("harness operation")
            })
        });
        group.finish();
        c.final_summary();
        harness::bytes();
        return Ok(());
    }
    args.prepare(entry, family)?;
    if entry == "storage/image-pack.md" {
        ensure!(
            args.criterion_args.is_empty() && args.criterion_output.is_none(),
            "Image Pack uses fixed rounds, not Criterion baselines"
        );
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return image_pack::measure();
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        bail!("Image Pack requires Linux x86_64/KVM");
    }
    match family {
        "filesystem" => filesystem
            .context("missing filesystem plan")?
            .register(&mut c)?,
        "memory" => memory::register(&mut c),
        "network" => network::register(&mut c),
        "process" => process::register(&mut c, entry == "process/nightly.md")?,
        "replay" => replay::register(&mut c),
        "startup" => {
            #[cfg(target_os = "linux")]
            if let Some(plan) = timing {
                let directory = args
                    .criterion_output
                    .unwrap_or_else(startup::criterion_directory);
                c = c.output_directory(&directory);
                startup::timing(&mut c, &plan, &directory)?;
            } else {
                startup::register(&mut c, entry)?;
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = timing;
                bail!("prepared startup/image experiments require Linux");
            }
        }
        "storage" => {
            #[cfg(all(target_os = "linux", feature = "storage-tls"))]
            storage::register(&mut c, entry, experiment.id, experiment.role, layer)?;
            #[cfg(not(all(target_os = "linux", feature = "storage-tls")))]
            bail!("storage experiments require Linux and the storage-tls feature");
        }
        "vm" => {
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            if entry == "vm/tree-granularity.md" {
                tree_granularity::register(&mut c)?;
            } else if entry == "vm/shared-paths.md" {
                ensure!(
                    args.criterion_args.is_empty() && args.criterion_output.is_none(),
                    "the shared-path comparison uses fixed blocks, not Criterion baselines"
                );
                shared_paths::measure()?;
            } else if entry == "vm/guest-kernels.md" {
                ensure!(
                    args.criterion_args.is_empty() && args.criterion_output.is_none(),
                    "the guest-kernel comparison uses fixed blocks, not Criterion baselines"
                );
                vm_guest::publication::measure()?;
            } else {
                vm_guest::register(&mut c, entry == "vm/startup.md")?;
            }
            #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
            bail!("VM guest regression measurements require Linux x86_64/KVM");
        }
        _ => bail!("experiment family {family:?} is not yet integrated"),
    }
    c.final_summary();
    Ok(())
}

impl Args {
    fn prepare(&self, entry: &str, family: &str) -> Result<()> {
        let output = self.output.clone().unwrap_or_else(|| {
            let ticks = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
            let (dir, prefix) = if family == "suite" {
                (
                    "suite/.data",
                    entry.trim_start_matches("suite/").trim_end_matches(".md"),
                )
            } else {
                (".data", "criterion")
            };
            root.join(dir)
                .join(format!("{prefix}-{ticks}-{}", std::process::id()))
        });
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Configure this process before any measurement threads start.
        unsafe {
            std::env::set_var("PVISOR_BENCH_ENTRY", entry);
            std::env::set_var("PVISOR_BENCH_FAMILY", family);
            std::env::set_var("PVISOR_BENCH_OUTPUT", &output);
            if let Some(binary) = &self.binary {
                std::env::set_var("PVISOR_BENCH_BINARY", binary.canonicalize()?);
            } else if entry == "suite/vm-micro.md"
                && std::env::var_os("PVISOR_BENCH_BINARY").is_none()
            {
                let example = std::env::current_exe()?
                    .with_file_name("examples")
                    .join("vm_api_case");
                std::env::set_var("PVISOR_BENCH_BINARY", example);
            }
        }
        Ok(())
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    if let Some(code) = startup::worker_dispatch() {
        std::process::exit(code);
    }
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}
