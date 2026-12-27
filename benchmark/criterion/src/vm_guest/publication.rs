//! Benchmark: B-GUEST-KERNEL (benchmark/REGISTRY.md#b-guest-kernel), role user-facing.
//! Motivation: choose a guest kernel based on the operations a task repeats.
//! Conclusion sought: per-operation medians and paired difference intervals.
//! Design: 30 balanced randomized blocks of three fresh 4-vCPU KVM guests per operation.

use super::{Subjects, backing_fs, checked, fs, json, output, required, save, sha, vm_matrix};
use crate::{
    blocks::{self, FULL as BLOCKS, SEED, physical_affinity},
    filesystem::support::Rng,
};
use anyhow::Result;
use serde::Serialize;
use std::{collections::BTreeSet, path::Path, process::Command};

pub(crate) fn measure() -> Result<()> {
    let mut cases = vec![(vm_matrix::DIRECT_START.to_owned(), 4)];
    cases.extend(vm_matrix::ORIGINAL.map(|name| (format!("{name}-4vcpu"), 4)));
    let batch = output()?;
    let rows = campaign(&batch, None, cases, BLOCKS)?;
    let rows: Vec<_> = rows.into_iter().map(|(row, _)| row).collect();
    save(batch.join("summary.json"), &json!(rows))
}

pub(super) fn campaign(
    batch: &Path,
    selector: Option<&str>,
    cases: Vec<(String, u32)>,
    blocks: usize,
) -> Result<Vec<(Row, u32)>> {
    let sources = crate::suite::freeze(
        batch,
        &[
            ("publication.rs", include_str!("publication.rs")),
            (
                "startup_probe.c",
                include_str!("../../../vm/startup_probe.c"),
            ),
        ],
    )?;
    let probe = |key, name| {
        if selector.is_some() && std::env::var_os(key).is_none() {
            crate::suite::compile_probe(batch, name)
        } else {
            required(key)
        }
    };
    let runtime = Subjects::prepared(probe("PVISOR_BENCH_GUEST", "probe")?, false)?;
    let startup = Subjects::prepared(probe("PVISOR_BENCH_STARTUP_GUEST", "startup_probe")?, false)?;
    let filesystem = backing_fs(batch)?;
    save(
        batch.join("manifest.json"),
        &json!({
            "benchmark": if selector.is_some() {"B-VM-MICRO"} else {"B-GUEST-KERNEL"},
            "sources_sha256":sources, "arms":vm_matrix::BACKENDS,
            "selection":selector, "cases":cases, "pvisor_workspace":"passthrough",
            "blocks_per_operation": blocks, "seed": SEED, "vcpus": if selector.is_none() {json!(4)} else {json!(cases.iter().map(|c| c.1).collect::<BTreeSet<_>>())}, "memory_mib": 256,
            "backing_fs": filesystem, "affinity": physical_affinity()?,
            "host": checked(Command::new("uname").arg("-a"))?.trim(),
            "harness_sha256": sha(&std::env::current_exe()?)?,
            "vm_sha256": sha(&runtime.vm)?, "linux_fw_sha256": sha(&runtime.firmware)?,
            "firecracker_sha256": sha(&runtime.fc)?, "fc_kernel_sha256": sha(&runtime.kernel)?,
            "runtime_probe_sha256": sha(&runtime.guest)?, "startup_probe_sha256": sha(&startup.guest)?,
        }),
    )?;
    let direct = batch.join("direct");
    let guest = batch.join("guest");
    fs::create_dir(&direct)?;
    fs::create_dir(&guest)?;
    startup.prepare_template(&direct)?;
    runtime.prepare_template(&guest)?;
    let mut rng = Rng(SEED);
    let mut rows = Vec::new();
    for (metric, cpus) in cases {
        let (subjects, dir) = if metric == vm_matrix::DIRECT_START {
            (&startup, &direct)
        } else {
            (&runtime, &guest)
        };
        let row = operation(subjects, dir, &metric, cpus, blocks, &mut rng)?;
        rows.push((row, cpus));
    }
    Ok(rows)
}

#[derive(Serialize)]
pub(super) struct Row {
    pub metric: String,
    pub n: usize,
    pub p50_ms: [f64; 3],
    pub rust_minus_linux_ms: blocks::Estimate,
    pub rust_minus_firecracker_ms: blocks::Estimate,
}

fn operation(
    subjects: &Subjects,
    batch: &Path,
    metric: &str,
    cpus: u32,
    count: usize,
    rng: &mut Rng,
) -> Result<Row> {
    let logs = batch.join(metric);
    let blocks = blocks::measure(&logs, vm_matrix::BACKENDS, count, rng, |arm, backend| {
        let time = subjects.operation(batch, arm, backend, metric, cpus)?;
        Ok(time.as_secs_f64() * 1000.)
    })?;
    let row = summarize(metric, &blocks);
    save(logs.join("summary.json"), &json!(row))?;
    println!("{}", json!(row));
    Ok(row)
}

pub(super) fn summarize(metric: &str, blocks: &[[f64; 3]]) -> Row {
    Row {
        metric: metric.to_owned(),
        n: blocks.len(),
        p50_ms: blocks::medians(blocks),
        rust_minus_linux_ms: blocks::estimate(blocks, |v| v[1] - v[0]),
        rust_minus_firecracker_ms: blocks::estimate(blocks, |v| v[1] - v[2]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_sample_uses_middle_two_without_claiming_a_sign_interval() {
        let blocks = [1., 2., 3., 4., 5., 6.].map(|x| [x, 2. * x, 3. * x]);
        let summary = json!(summarize("quick", &blocks));
        assert_eq!(summary["p50_ms"], json!([3.5, 7., 10.5]));
        assert_eq!(
            summary["rust_minus_firecracker_ms"],
            json!({"median": -3.5})
        );
    }

    #[test]
    fn interval_uses_paired_differences_not_differences_of_arm_medians() {
        let blocks: Vec<_> = [[1., 101., 10.], [11., 2., 10.], [21., 3., 10.]]
            .into_iter()
            .cycle()
            .take(BLOCKS)
            .collect();
        let summary = json!(summarize("example", &blocks));
        assert_eq!(summary["p50_ms"], json!([11., 3., 10.]));
        assert_eq!(
            summary["rust_minus_linux_ms"],
            json!({"median": -9., "ci95": [-18., 100.]})
        );
        assert_eq!(
            summary["rust_minus_firecracker_ms"]["ci95"],
            json!([-8., 91.])
        );
    }
}
