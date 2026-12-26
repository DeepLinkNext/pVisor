//! Benchmark: B-VM-MICRO (benchmark/REGISTRY.md#b-vm-micro), role diagnostic.
//! Motivation: check individual operations without container CLI and image costs.
//! Conclusion sought: per-domain guest timings and paired differences, not a gate.
//! Design: Linux FW, RNGK and Firecracker; direct boot and two CPU tiers.
use super::{
    publication::{self, Row},
    save,
    vm_matrix::domain,
};
use anyhow::Result;
use serde::Serialize;
use serde_json::json;
use std::{fmt::Write, fs, path::Path};

pub(crate) fn measure(
    batch: &Path,
    selector: &str,
    cases: Vec<(String, u32)>,
    count: usize,
) -> Result<Vec<MicroRow>> {
    let rows = publication::campaign(batch, Some(selector), cases, count)?;
    Ok(rows
        .into_iter()
        .map(|(timing, vcpus)| MicroRow::new(timing, vcpus))
        .collect())
}

#[derive(Serialize)]
pub(crate) struct MicroRow {
    domain: &'static str,
    vcpus: u32,
    #[serde(flatten)]
    timing: Row,
}

impl MicroRow {
    fn new(timing: Row, vcpus: u32) -> Self {
        Self {
            domain: domain(&timing.metric),
            vcpus,
            timing,
        }
    }
}

fn report(rows: &[MicroRow], blocks: usize) -> String {
    let mut text = format!(
        "# Local KVM microbenchmarks · {blocks} balanced blocks\n\n\
        256 MiB · median ms/workload · lower is better. Ratios use backend medians. \
        pVisor passthrough virtio-fs vs Firecracker ext4/virtio-blk; not a Stage regression gate.\n"
    );
    if blocks == 6 {
        text.push_str("\nExploratory only; no interval estimates.\n");
    } else {
        text.push_str("\nΔ = paired RNGK − reference, ms [95.72% sign interval].\n");
    }
    for group in rows.chunk_by(|a, b| a.domain == b.domain) {
        writeln!(text, "\n## {}\n\n| Workload | vCPU | Linux FW | RNGK | Firecracker | RNGK/FW | RNGK/FC | Δ vs FW | Δ vs FC |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|", group[0].domain).unwrap();
        for row in group {
            let [fw, rngk, fc] = row.timing.p50_ms;
            let metric = row.timing.metric.trim_end_matches("-4vcpu");
            writeln!(
                text,
                "| `{metric}` | {} | {fw:.3} | {rngk:.3} | {fc:.3} | {:.3}× | {:.3}× | {} | {} |",
                row.vcpus,
                rngk / fw,
                rngk / fc,
                row.timing.rust_minus_linux_ms,
                row.timing.rust_minus_firecracker_ms
            )
            .unwrap();
        }
    }
    text
}

pub(crate) fn write_reports(batch: &Path, rows: &[MicroRow]) -> Result<()> {
    let blocks = rows[0].timing.n;
    let text = report(rows, blocks);
    for group in rows.chunk_by(|a, b| a.domain == b.domain) {
        let name = group[0].domain;
        fs::write(batch.join(format!("{name}.md")), report(group, blocks))?;
    }
    save(batch.join("summary.json"), &json!(rows))?;
    fs::write(batch.join("report.md"), &text)?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm_matrix::DIRECT_START;

    #[test]
    fn reports_keep_startup_and_runtime_separate() {
        let dir = tempfile::tempdir().unwrap();
        let samples = [[2., 4., 8.]; 6];
        let rows = vec![
            MicroRow::new(publication::summarize("cpu-integer", &samples), 1),
            MicroRow::new(publication::summarize(DIRECT_START, &samples), 4),
        ];
        write_reports(dir.path(), &rows).unwrap();
        let read = |name| fs::read_to_string(dir.path().join(name)).unwrap();
        let summary: serde_json::Value = serde_json::from_str(&read("summary.json")).unwrap();
        assert_eq!(summary[0]["domain"], "cpu");
        assert_eq!(summary[0]["metric"], "cpu-integer");
        assert_eq!(summary[1]["vcpus"], 4);
        assert!(read("report.md").contains("## startup"));
        assert!(read("cpu.md").contains("2.000× | 0.500×"));
        assert!(read("cpu.md").contains("+2.000 | -4.000"));
        assert!(!read("cpu.md").contains(DIRECT_START));
        assert!(!read("startup.md").contains("cpu-integer"));
    }
}
