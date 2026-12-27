use super::{
    subjects::{ARMS, Sample},
    workload::Case,
};
use crate::blocks::{self, Estimate};
use anyhow::Result;
use serde::Serialize;
use std::{fmt::Write, fs, path::Path};

#[derive(Serialize)]
pub struct Row {
    layer: &'static str,
    workload: String,
    context: &'static str,
    controls: &'static [&'static str],
    clock: &'static str,
    n: usize,
    p50_ms: [f64; 3],
    linux_minus_docker_ms: Estimate,
    rngk_minus_docker_ms: Estimate,
    rngk_minus_linux_ms: Estimate,
}

pub fn summarize(case: &Case, samples: &[[Sample; 3]]) -> Vec<Row> {
    let row = |clock, select: fn(Sample) -> u64| {
        let values: Vec<_> = samples
            .iter()
            .map(|s| s.map(|v| select(v) as f64 / 1e6))
            .collect();
        Row {
            layer: case.layer(),
            workload: case.name().to_owned(),
            context: case.question(),
            controls: case.controls(),
            clock,
            n: values.len(),
            p50_ms: blocks::medians(&values),
            linux_minus_docker_ms: blocks::estimate(&values, |v| v[1] - v[0]),
            rngk_minus_docker_ms: blocks::estimate(&values, |v| v[2] - v[0]),
            rngk_minus_linux_ms: blocks::estimate(&values, |v| v[2] - v[1]),
        }
    };
    match case {
        Case::Micro(_) => vec![row("guest", |s| s.guest_ns.unwrap())],
        Case::Run | Case::RunBind => vec![
            row("ready", |s| s.ready_ns.unwrap()),
            row("completion", |s| s.exit_ns),
        ],
        Case::Repair | Case::Pack => vec![row("completion", |s| s.exit_ns)],
    }
}

fn markdown(rows: &[Row]) -> String {
    let n = rows[0].n;
    let mut text = format!(
        "# B-PATHS · Docker / pVisor + Linux FW / pVisor + RNGK\n\n\
        {n} balanced blocks per workload · 4 CPUs · 256 MiB · prepared image. \
        P50 and paired median differences in ms; lower is better. \
        A negative Δ means less time for the first named arm.\n\n"
    );
    if n == blocks::FULL {
        text.push_str(
            "Brackets: 95.72% sign interval. If it includes zero, no difference detected. \
            Review distributions before interpreting; no multiple-comparison adjustment.\n",
        );
    } else {
        text.push_str("Exploratory only; no confidence intervals or regression decisions.\n");
    }
    for group in rows.chunk_by(|a, b| a.layer == b.layer) {
        let layer = group[0].layer;
        let description = match layer {
            "micro" => "Time inside the probe, excluding CLI and boot",
            "runtime" => "CLI spawn to marker and normal exit, from the same invocation",
            _ => "CLI spawn through verified task and exit, including startup",
        };
        writeln!(text, "\n## {layer} · {description}\n").unwrap();
        for row in group.iter().filter(|r| r.layer == "e2e") {
            writeln!(
                text,
                "- `{}`: {}. Check `run-bind` first, then `{}`.",
                row.workload,
                row.context,
                row.controls.join("`, `")
            )
            .unwrap();
        }
        text.push_str("\n| Workload | Clock | Docker | Linux FW | RNGK | Δ FW − Docker | Δ RNGK − Docker | Δ RNGK − FW |\n\
            |---|---|---:|---:|---:|---:|---:|---:|\n");
        for row in group {
            let [docker, fw, rngk] = row.p50_ms;
            writeln!(
                text,
                "| [{}]({}/{}/) | {} | {docker:.3} | {fw:.3} | {rngk:.3} | {} | {} | {} |",
                row.workload,
                layer,
                row.workload,
                row.clock,
                row.linux_minus_docker_ms,
                row.rngk_minus_docker_ms,
                row.rngk_minus_linux_ms
            )
            .unwrap();
        }
    }
    text.push_str(
        "\nCompare arms within a row only. Do not add or subtract layer medians. \
        Docker limits and VM budgets are not equivalent isolation or memory costs. \
        See [manifest](manifest.json) and [summary](summary.json).\n",
    );
    text
}

pub fn write(batch: &Path, rows: &[Row]) -> Result<()> {
    let text = markdown(rows);
    let summary = serde_json::json!({"benchmark":"B-PATHS", "arms": ARMS, "rows": rows});
    fs::write(
        batch.join("summary.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    fs::write(batch.join("report.md"), &text)?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_and_contrast_directions_are_distinct() {
        let sample = |ms: u64| Sample {
            guest_ns: Some(ms * 100_000),
            ready_ns: Some(ms * 1_000_000),
            exit_ns: ms * 10_000_000,
        };
        let samples = [[sample(2), sample(1), sample(4)]; 30];
        let runtime = summarize(&Case::Run, &samples);
        assert_eq!(runtime[0].p50_ms, [2., 1., 4.]);
        assert_eq!(runtime[0].linux_minus_docker_ms.median, -1.);
        assert_eq!(runtime[0].rngk_minus_docker_ms.ci95, Some([2., 2.]));
        assert_eq!(runtime[0].rngk_minus_linux_ms.median, 3.);
        assert_eq!(runtime[1].p50_ms, [20., 10., 40.]);
        let quick = summarize(&Case::Repair, &samples[..6]);
        assert_eq!(quick.len(), 1);
        assert_eq!(quick[0].p50_ms, runtime[1].p50_ms);
        assert!(markdown(&quick).contains("Exploratory"));
        assert!(quick[0].rngk_minus_linux_ms.ci95.is_none());
        let micro = summarize(&Case::Micro("cpu-integer-4vcpu".into()), &samples);
        assert_eq!(micro[0].p50_ms, [0.2, 0.1, 0.4]);
    }
}
