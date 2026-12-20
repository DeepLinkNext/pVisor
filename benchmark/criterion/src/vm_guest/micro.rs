//! B-VM-GUEST-ENG: local diagnostic selection and reports, not a Stage gate.
use super::vm_matrix::{self, DIRECT_START, Tier, domain};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{fmt::Write, fs, path::Path};

pub(super) fn plan(selector: &str) -> Result<Vec<(String, u32)>> {
    let tier = match selector {
        "core" => Tier::Core,
        "io" => Tier::Io,
        _ => Tier::All,
    };
    let mut cases = Vec::new();
    if matches!(selector, "all" | "list" | "startup" | DIRECT_START) {
        cases.push((DIRECT_START.to_owned(), 4));
    }
    for (backend, _, metric, cpus) in vm_matrix::cells(tier) {
        if backend != vm_matrix::BACKENDS[0] {
            continue;
        }
        if matches!(selector, "all" | "list" | "core" | "io")
            || selector == domain(&metric)
            || selector == metric.trim_end_matches("-4vcpu")
            || selector == metric
        {
            cases.push((metric, cpus));
        }
    }
    ensure!(
        !cases.is_empty(),
        "unknown subsystem or workload: {selector}; use microbench -- list"
    );
    cases.sort_by_key(|(metric, _)| (domain(metric), metric.clone()));
    Ok(cases)
}

fn report(rows: &[Value], blocks: usize) -> String {
    let mut text = format!(
        "# Local KVM microbenchmarks · {blocks} balanced blocks\n\n\
        256 MiB · median ms/workload · lower is better. Ratios use backend medians. \
        pVisor passthrough virtio-fs vs Firecracker ext4/virtio-blk; not a Stage regression gate.\n"
    );
    if blocks == 6 {
        text.push_str("\nExploratory only; no interval estimates.\n");
    } else {
        text.push_str("\nΔ = paired RNGK − Firecracker, ms [95.72% sign interval].\n");
    }
    for group in rows.chunk_by(|a, b| a["domain"] == b["domain"]) {
        writeln!(text, "\n## {}\n\n| Workload | vCPU | Linux FW | RNGK | Firecracker | RNGK/FW | RNGK/FC | Δ vs FC |\n|---|---:|---:|---:|---:|---:|---:|---:|", group[0]["domain"].as_str().unwrap()).unwrap();
        for row in group {
            let [fw, rngk, fc] = [0usize, 1, 2].map(|i| row["p50_ms"][i].as_f64().unwrap());
            let metric = row["metric"].as_str().unwrap().trim_end_matches("-4vcpu");
            let delta = &row["rust_minus_firecracker_ms"];
            let interval = if let Some(ci) = delta.get("ci95") {
                format!(
                    "{:+.3} [{:+.3}, {:+.3}]",
                    delta["median"].as_f64().unwrap(),
                    ci[0].as_f64().unwrap(),
                    ci[1].as_f64().unwrap()
                )
            } else {
                "—".to_string()
            };
            writeln!(text,"| `{metric}` | {} | {fw:.3} | {rngk:.3} | {fc:.3} | {:.3}× | {:.3}× | {interval} |", row["vcpus"], rngk/fw, rngk/fc).unwrap();
        }
    }
    text
}

pub(super) fn write_reports(batch: &Path, rows: &[Value], blocks: usize) -> Result<()> {
    let text = report(rows, blocks);
    for group in rows.chunk_by(|a, b| a["domain"] == b["domain"]) {
        let name = group[0]["domain"].as_str().unwrap();
        fs::write(batch.join(format!("{name}.md")), report(group, blocks))?;
    }
    fs::write(batch.join("report.md"), &text)?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    #[test]
    fn subsystem_plans_partition_all_cases() {
        let all = plan("all").unwrap();
        assert_eq!(all, plan("list").unwrap());
        assert_eq!(all.len(), 45);
        let domains: BTreeSet<_> = all.iter().map(|(metric, _)| domain(metric)).collect();
        let union: Vec<_> = domains
            .iter()
            .flat_map(|name| plan(name).unwrap())
            .collect();
        assert_eq!(all, union);
        assert_eq!(plan("core").unwrap().len(), 22);
        assert_eq!(plan("io").unwrap().len(), 22);
        assert_eq!(plan("smp").unwrap(), plan("ipc-wake-cross-vcpu").unwrap());
        assert_eq!(plan("smp").unwrap()[0].1, 2);
        assert_eq!(plan("memory-discard-4vcpu").unwrap().len(), 1);
        assert!(plan("unknown").is_err());
    }

    #[test]
    fn reports_keep_startup_and_runtime_separate() {
        let dir = tempfile::tempdir().unwrap();
        let rows = [
            json!({"domain":"cpu","metric":"cpu-integer","vcpus":1,"p50_ms":[2,4,8]}),
            json!({"domain":"startup","metric":DIRECT_START,"vcpus":4,"p50_ms":[2,4,8]}),
        ];
        write_reports(dir.path(), &rows, 6).unwrap();
        let read = |name| fs::read_to_string(dir.path().join(name)).unwrap();
        assert!(read("report.md").contains("## startup"));
        assert!(read("cpu.md").contains("2.000× | 0.500×"));
        assert!(!read("cpu.md").contains(DIRECT_START));
        assert!(!read("startup.md").contains("cpu-integer"));
    }
}
