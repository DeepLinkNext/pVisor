//! Benchmark: B-PATHS (benchmark/REGISTRY.md#b-paths), role diagnostic.
//! Motivation: distinguish repeated operation cost from CLI and complete task latency.
//! Conclusion sought: per-clock medians and paired differences, never a composite score.
//! Design: one local image, fresh Docker/Linux FW/RNGK runs in balanced random blocks.
mod report;
mod subjects;
mod workload;

use crate::{
    Args, blocks,
    filesystem::support::{Rng, checked, output, run as execute, save, sha},
    vm_guest,
};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use subjects::{ARMS, Subjects};
use workload::{Case, Fixture};

pub fn run(entry: &str, layer: Option<&str>, args: &Args) -> Result<()> {
    let selector = args.case.as_deref().unwrap_or("all");
    let count = if args.quick { 6 } else { blocks::FULL };
    match entry {
        "suite/paths.md" => {
            let cases = workload::path_cases(selector, layer)?;
            if args.list {
                println!("B-PATHS · Docker / pVisor + Linux FW / pVisor + RNGK · 4 CPUs, 256 MiB");
                if let Some(layer) = layer {
                    println!(
                        "{layer}/paths · matching cases only; use suite for cross-layer controls"
                    );
                } else {
                    println!(
                        "--case all | repair | pack | micro | runtime | e2e | core | io | subsystem | workload"
                    );
                }
                for case in cases {
                    println!("{:8} {:40} {}", case.layer(), case.name(), case.question());
                }
                return Ok(());
            }
            local(
                entry,
                args,
                "B-PATHS",
                |batch| campaign(batch, &cases, count),
                report::write,
            )
        }
        "suite/vm-micro.md" => {
            let selector = match (layer, selector) {
                (Some("micro"), "all") => "micro",
                (Some("runtime"), "all") => "startup",
                _ => selector,
            };
            let cases = workload::vm_cases(selector, layer)?;
            if args.list {
                for (name, cpus) in cases {
                    println!(
                        "{:10} {name} ({cpus} vCPU)",
                        crate::vm_matrix::domain(&name)
                    );
                }
                return Ok(());
            }
            local(
                entry,
                args,
                "B-VM-MICRO",
                |batch| vm_guest::micro::measure(batch, selector, cases, count),
                vm_guest::micro::write_reports,
            )
        }
        _ => bail!("unknown local suite {entry}"),
    }
}

fn local<T>(
    entry: &str,
    args: &Args,
    id: &str,
    measure: impl FnOnce(&Path) -> Result<Vec<T>>,
    report: impl FnOnce(&Path, &[T]) -> Result<()>,
) -> Result<()> {
    args.prepare(entry, "suite")?;
    let batch = output()?;
    println!("Evidence: {}", batch.display());
    let result = (|| {
        blocks::bind_local()?;
        fs::write(batch.join("lscpu"), checked(&mut Command::new("lscpu"))?)?;
        let pressure = |when: &str| -> Result<()> {
            let mut data = String::new();
            for resource in ["cpu", "memory", "io"] {
                data.push_str(&fs::read_to_string(format!("/proc/pressure/{resource}"))?);
            }
            fs::write(batch.join(format!("pressure-{when}")), data)?;
            Ok(())
        };
        pressure("before")?;
        let rows = measure(&batch);
        let after = pressure("after");
        let rows = rows?;
        after?;
        report(&batch, &rows)
    })();
    if let Err(error) = &result {
        save(
            batch.join("failure.json"),
            &json!({"benchmark":id, "error":format!("{error:#}")}),
        )?;
    } else {
        println!("Report: {}", batch.join("report.md").display());
    }
    result
}

pub(crate) fn freeze(batch: &Path, extra: &[(&str, &str)]) -> Result<Value> {
    let sources = batch.join("sources");
    fs::create_dir(&sources)?;
    let mut hashes = json!({});
    for (name, source) in [
        ("mod.rs", include_str!("mod.rs")),
        ("workload.rs", include_str!("workload.rs")),
        ("main.rs", include_str!("../main.rs")),
        ("registry.rs", include_str!("../registry.rs")),
        ("registry.csv", crate::registry::CSV),
        ("blocks.rs", include_str!("../blocks.rs")),
        ("support.rs", include_str!("../filesystem/support.rs")),
        ("observer.rs", include_str!("../startup/observer.rs")),
        ("vm_guest.rs", include_str!("../vm_guest.rs")),
        ("vm_matrix.rs", include_str!("../vm_matrix.rs")),
        ("micro.rs", include_str!("../vm_guest/micro.rs")),
        ("probe.c", include_str!("../../../vm/probe.c")),
    ]
    .into_iter()
    .chain(extra.iter().copied())
    {
        let path = sources.join(name);
        fs::write(&path, source)?;
        hashes[name] = json!(sha(&path)?);
    }
    Ok(hashes)
}

pub(crate) fn compile_probe(batch: &Path, name: &str) -> Result<PathBuf> {
    let dir = batch.join(name);
    fs::create_dir(&dir)?;
    let probe = dir.join(name);
    execute(
        Command::new("cc")
            .args(["-O2", "-static", "-pthread", "-Wall", "-Wextra", "-Werror"])
            .arg(batch.join("sources").join(format!("{name}.c")))
            .arg("-o")
            .arg(&probe),
        &batch.join(format!("compile-{name}")),
        Duration::from_secs(60),
        &[],
    )?;
    Ok(probe)
}

fn campaign(batch: &Path, cases: &[Case], count: usize) -> Result<Vec<report::Row>> {
    let cpus = blocks::physical_affinity()?;
    let sources = freeze(
        batch,
        &[
            ("subjects.rs", include_str!("subjects.rs")),
            ("report.rs", include_str!("report.rs")),
            ("repair-test.sh", Case::Repair.script()),
            ("pack-verify.sh", Case::Pack.script()),
        ],
    )?;
    let subjects = Subjects::prepared(batch, &cpus)?;
    let identity = subjects.identity()?;
    let probe = cases
        .iter()
        .any(|case| matches!(case, Case::Micro(_)))
        .then(|| sha(&compile_probe(batch, "probe")?))
        .transpose()?;
    let input = batch.join("input");
    let fixture = Fixture::prepare(&input)?;
    save(
        batch.join("manifest.json"),
        &json!({
            "benchmark": "B-PATHS", "role": "diagnostic", "arms": ARMS,
            "layers": cases.iter().map(Case::layer).collect::<std::collections::BTreeSet<_>>(),
            "cases": cases.iter().map(Case::name).collect::<Vec<_>>(),
            "seed": blocks::SEED, "blocks": count, "warmup_blocks": 1, "memory_mib": 256,
            "affinity": cpus, "host": checked(Command::new("uname").arg("-a"))?.trim(),
            "backing_fs": vm_guest::backing_fs(batch)?, "subjects": identity,
            "harness_sha256": sha(&std::env::current_exe()?)?, "sources_sha256": sources, "probe_sha256": probe,
        }),
    )?;
    subjects.verify_kernels()?;
    fixture.check_input(&input)?;
    let mut rng = Rng(blocks::SEED);
    let mut rows = Vec::new();
    for case in cases {
        println!("{} / {}", case.layer(), case.name());
        let logs = batch.join(case.layer()).join(case.name());
        let samples = blocks::measure(&logs, ARMS, count, &mut rng, |dir, arm| {
            let sample = subjects.trial(arm, dir, case)?;
            fixture.check_input(&input)?;
            fixture.check_output(case, &dir.join("work"))?;
            save(dir.join("validated.json"), &json!(sample))?;
            Ok(sample)
        })?;
        rows.extend(report::summarize(case, &samples));
    }
    ensure!(subjects.identity()? == identity, "subject artifact changed");
    if let Some(hash) = probe {
        ensure!(sha(&batch.join("probe/probe"))? == hash, "probe changed");
    }
    Ok(rows)
}
