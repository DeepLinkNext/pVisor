//! Benchmark: B-GUEST-KERNEL (benchmark/REGISTRY.md#b-guest-kernel), role user-facing.
//! Motivation: choose a guest kernel based on the operations a task repeats.
//! Conclusion sought: per-operation medians and paired difference intervals.
//! Design: 30 balanced randomized blocks of three fresh 4-vCPU KVM guests per operation.

use super::{Subjects, backing_fs, checked, fs, json, output, required, save, sha, vm_matrix};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeSet, path::Path, process::Command};

const BLOCKS: usize = 30;
const SEED: u64 = 0x7067_6b32_3032_3601;
const PERMUTATIONS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

pub(crate) fn measure(selector: Option<&str>, quick: bool) -> Result<()> {
    let cases = if let Some(selector) = selector {
        let plan = super::micro::plan(selector)?;
        if selector == "list" {
            for (name, cpus) in plan {
                println!("{:10} {name} ({cpus} vCPU)", vm_matrix::domain(&name));
            }
            return Ok(());
        }
        plan
    } else {
        let mut cases = vec![(vm_matrix::DIRECT_START.to_owned(), 4)];
        cases.extend(vm_matrix::ORIGINAL.map(|name| (format!("{name}-4vcpu"), 4)));
        cases
    };
    let blocks = if quick { 6 } else { BLOCKS };
    let batch = output()?;
    let runtime = Subjects::prepared(required("PVISOR_BENCH_GUEST")?, false)?;
    let startup = Subjects::prepared(required("PVISOR_BENCH_STARTUP_GUEST")?, false)?;
    let filesystem = backing_fs(&batch)?;
    save(
        batch.join("manifest.json"),
        &json!({
            "benchmark": if selector.is_some() {"B-VM-GUEST-ENG"} else {"B-GUEST-KERNEL"},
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
    for (name, contents) in [
        ("publication.rs", include_str!("publication.rs")),
        ("micro.rs", include_str!("micro.rs")),
        ("vm_guest.rs", include_str!("../vm_guest.rs")),
        ("vm_matrix.rs", include_str!("../vm_matrix.rs")),
        ("probe.c", include_str!("../../../vm/probe.c")),
        (
            "startup_probe.c",
            include_str!("../../../vm/startup_probe.c"),
        ),
    ] {
        fs::write(batch.join(name), contents)?;
    }
    let direct = batch.join("direct");
    let guest = batch.join("guest");
    fs::create_dir(&direct)?;
    fs::create_dir(&guest)?;
    startup.prepare_template(&direct)?;
    runtime.prepare_template(&guest)?;
    let mut seed = SEED;
    let mut rows = Vec::new();
    for (metric, cpus) in cases {
        let (subjects, dir) = if metric == vm_matrix::DIRECT_START {
            (&startup, &direct)
        } else {
            (&runtime, &guest)
        };
        let mut row = operation(subjects, dir, &metric, cpus, blocks, &mut seed)?;
        if selector.is_some() {
            row["domain"] = json!(vm_matrix::domain(&metric));
            row["vcpus"] = json!(cpus);
        }
        rows.push(row);
    }
    if selector.is_some() {
        super::micro::write_reports(&batch, &rows, blocks)?;
    }
    save(batch.join("summary.json"), &json!(rows))
}

fn physical_affinity() -> Result<Vec<usize>> {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut set) } == 0,
        "query CPU affinity: {}",
        std::io::Error::last_os_error()
    );
    let cpus: Vec<_> = (0..libc::CPU_SETSIZE as usize)
        .filter(|&cpu| unsafe { libc::CPU_ISSET(cpu, &set) })
        .collect();
    ensure!(cpus.len() == 4, "bind to exactly four logical CPUs");
    let mut cores = BTreeSet::new();
    for cpu in &cpus {
        let siblings = fs::read_to_string(format!(
            "/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list"
        ))?;
        ensure!(
            cores.insert(siblings),
            "bind to four distinct physical cores"
        );
    }
    Ok(cpus)
}

fn schedule(seed: &mut u64) -> Vec<[usize; 3]> {
    let mut result = Vec::with_capacity(BLOCKS);
    for _ in 0..BLOCKS / PERMUTATIONS.len() {
        let mut batch = PERMUTATIONS;
        for i in (1..batch.len()).rev() {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            batch.swap(i, (*seed % (i + 1) as u64) as usize);
        }
        result.extend(batch);
    }
    result
}

fn operation(
    subjects: &Subjects,
    batch: &Path,
    metric: &str,
    cpus: u32,
    count: usize,
    seed: &mut u64,
) -> Result<serde_json::Value> {
    let logs = batch.join(metric);
    let run = |block: &str, order: [usize; 3]| -> Result<[f64; 3]> {
        let path = logs.join(block);
        fs::create_dir_all(&path)?;
        save(
            path.join("order.json"),
            &json!(order.map(|i| vm_matrix::BACKENDS[i])),
        )?;
        let mut values = [0.; 3];
        for index in order {
            let backend = vm_matrix::BACKENDS[index];
            let arm = path.join(backend);
            values[index] = subjects
                .operation(batch, &arm, backend, metric, cpus)
                .with_context(|| format!("trial failed: {}", arm.display()))?
                .as_secs_f64()
                * 1000.;
        }
        Ok(values)
    };
    run("warmup", PERMUTATIONS[0])?;
    let blocks = schedule(seed)
        .into_iter()
        .take(count)
        .enumerate()
        .map(|(i, order)| run(&format!("{i:02}"), order))
        .collect::<Result<Vec<_>>>()?;
    let row = summarize(metric, &blocks);
    save(logs.join("summary.json"), &row)?;
    println!("{row}");
    Ok(row)
}

fn summarize(metric: &str, blocks: &[[f64; 3]]) -> serde_json::Value {
    let n = blocks.len();
    assert!(matches!(n, 6 | BLOCKS));
    let sorted = |select: fn(&[f64; 3]) -> f64| {
        let mut values: Vec<_> = blocks.iter().map(select).collect();
        values.sort_by(f64::total_cmp);
        values
    };
    let median = |v: &[f64]| (v[n / 2 - 1] + v[n / 2]) / 2.;
    let arm = |select| median(&sorted(select));
    let contrast = |select| {
        let v = sorted(select);
        // For n=30, binomial sign coverage of ranks [10,21] is 95.72%.
        if n == BLOCKS {
            json!({"median": median(&v), "ci95": [v[9], v[20]]})
        } else {
            json!({"median": median(&v)})
        }
    };
    json!({
        "metric": metric, "n": n,
        "p50_ms": [arm(|v| v[0]), arm(|v| v[1]), arm(|v| v[2])],
        "rust_minus_linux_ms": contrast(|v| v[1] - v[0]),
        "rust_minus_firecracker_ms": contrast(|v| v[1] - v[2]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_sample_uses_middle_two_without_claiming_a_sign_interval() {
        let blocks = [1., 2., 3., 4., 5., 6.].map(|x| [x, 2. * x, 3. * x]);
        let summary = summarize("quick", &blocks);
        assert_eq!(summary["p50_ms"], json!([3.5, 7., 10.5]));
        assert_eq!(
            summary["rust_minus_firecracker_ms"],
            json!({"median": -3.5})
        );
    }

    #[test]
    fn every_six_blocks_have_each_order_once() {
        let mut seed = SEED;
        let orders = schedule(&mut seed);
        assert_eq!(orders.len(), BLOCKS);
        let expected = BTreeSet::from(PERMUTATIONS);
        for group in orders.chunks_exact(6) {
            assert_eq!(group.iter().copied().collect::<BTreeSet<_>>(), expected);
        }
        assert_ne!(orders, schedule(&mut (SEED + 1)));
    }

    #[test]
    fn interval_uses_paired_differences_not_differences_of_arm_medians() {
        let blocks: Vec<_> = [[1., 101., 10.], [11., 2., 10.], [21., 3., 10.]]
            .into_iter()
            .cycle()
            .take(BLOCKS)
            .collect();
        let summary = summarize("example", &blocks);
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
