//! Snapshot only the selected Criterion streams before a shared baseline directory is reused.
use super::evidence::{read, save};
use crate::{
    estimates,
    startup_plan::{ENTRY, GROUP, SAMPLES, Stream},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::json;
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

const FILES: [&str; 3] = ["benchmark.json", "sample.json", "estimates.json"];

pub(super) struct Files {
    stream: Stream,
    source: PathBuf,
    previous: [Option<SystemTime>; FILES.len()],
}

#[derive(Serialize)]
pub(super) struct Row {
    #[serde(flatten)]
    stream: Stream,
    criterion_id: String,
    median_ns: f64,
    evidence: PathBuf,
}

impl Files {
    pub(super) fn before(root: &Path, stream: Stream) -> Result<Self> {
        // Criterion 0.7 stores a slash in a function ID as an underscore.
        let source = root
            .join(GROUP)
            .join(stream.function_id().replace('/', "_"))
            .join("new");
        let mut previous = [None; FILES.len()];
        for (i, name) in FILES.iter().enumerate() {
            let path = source.join(name);
            if path.try_exists()? {
                previous[i] = Some(fs::metadata(path)?.modified()?);
            }
        }
        Ok(Self {
            stream,
            source,
            previous,
        })
    }

    pub(super) fn collect(self, output: &Path) -> Result<Row> {
        let id = self.stream.id();
        let evidence = Path::new("estimates").join(self.stream.function_id());
        let dest = output.join(&evidence);
        fs::create_dir_all(&dest)?;
        for (name, previous) in FILES.into_iter().zip(self.previous) {
            let path = self.source.join(name);
            let meta = path
                .symlink_metadata()
                .with_context(|| format!("missing {}", path.display()))?;
            ensure!(
                meta.is_file() && Some(meta.modified()?) != previous,
                "expected fresh Criterion output for {id}: {name}"
            );
            fs::copy(path, dest.join(name))?;
        }
        let benchmark = read(dest.join("benchmark.json"))?;
        ensure!(
            benchmark["full_id"] == id,
            "wrong Criterion stream for {id}"
        );
        let sample = read(dest.join("sample.json"))?;
        ensure!(
            sample["sampling_mode"] == "Flat"
                && ["times", "iters"].iter().all(|key| {
                    sample[*key].as_array().is_some_and(|values| {
                        values.len() == SAMPLES
                            && values.iter().all(|v| {
                                v.as_f64().is_some_and(|x| {
                                    x > 0.0 && (*key != "iters" || x.fract() == 0.0)
                                })
                            })
                    })
                }),
            "invalid Criterion samples for {id}"
        );
        Ok(Row {
            stream: self.stream,
            criterion_id: id,
            median_ns: estimates::median(&dest.join("estimates.json"))?,
            evidence,
        })
    }
}

pub(super) fn write(output: &Path, rows: &[Row]) -> Result<()> {
    let mut text = format!(
        "# B-STARTUP · Prepared command startup\n\n\
        Criterion median (ms per invocation), {SAMPLES} statistical samples per stream. \
        Ready ends at the first correct marker; Exit includes normal completion. \
        Both start before spawn. Separate streams use fresh invocations, not paired comparisons.\n\n\
        | Backend | Clock | Median (ms) | Criterion evidence |\n\
        |---|---|---:|---|\n"
    );
    for row in rows {
        writeln!(
            text,
            "| {} | {} | {:.4} | [{}]({}/estimates.json) |",
            row.stream.backend.name(),
            row.stream.clock.name(),
            row.median_ns / 1e6,
            row.criterion_id,
            row.evidence.display()
        )?;
    }
    save(
        output.join("summary.json"),
        &json!({
            "benchmark":"B-STARTUP", "entry":ENTRY, "samples_per_stream":SAMPLES,
            "statistic":"Criterion median.point_estimate", "rows":rows,
        }),
    )?;
    fs::write(output.join("report.md"), &text)?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::startup_plan::{Backend, Clock};

    fn fixture(source: &Path) -> Result<()> {
        fs::create_dir_all(source)?;
        save(
            source.join("benchmark.json"),
            &json!({"full_id":"startup/native/ready"}),
        )?;
        save(
            source.join("sample.json"),
            &json!({
                "sampling_mode":"Flat", "times":vec![6_000_000.; SAMPLES], "iters":vec![3.; SAMPLES]
            }),
        )?;
        save(
            source.join("estimates.json"),
            &json!({"median":{"point_estimate":2_000_000.}}),
        )
    }

    #[test]
    fn missing_estimates_or_partial_samples_are_not_reported() -> Result<()> {
        let stream = Stream {
            backend: Backend::Native,
            clock: Clock::Ready,
        };
        for file in FILES {
            let root = tempfile::tempdir()?;
            let files = Files::before(root.path(), stream)?;
            fixture(&files.source)?;
            fs::remove_file(files.source.join(file))?;
            assert!(files.collect(root.path()).is_err(), "{file}");
        }
        for (key, value) in [
            ("times", json!(vec![42.; SAMPLES - 1])),
            ("iters", json!(vec![0.; SAMPLES])),
            ("iters", json!(vec![1.5; SAMPLES])),
            ("sampling_mode", json!("Linear")),
        ] {
            let root = tempfile::tempdir()?;
            let files = Files::before(root.path(), stream)?;
            fixture(&files.source)?;
            let path = files.source.join("sample.json");
            let mut sample = read(&path)?;
            sample[key] = value;
            save(&path, &sample)?;
            assert!(files.collect(root.path()).is_err(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn snapshot_uses_the_estimate_and_refuses_stale_or_mismatched_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stream = Stream {
            backend: Backend::Native,
            clock: Clock::Ready,
        };
        let before = Files::before(root.path(), stream)?;
        let source = root.path().join("startup/native_ready/new");
        fixture(&source)?;
        let batch = root.path().join("batch");
        let row = before.collect(&batch)?;
        write(&batch, &[row])?;
        assert!(
            fs::read_to_string(batch.join("report.md"))?.contains("| native | ready | 2.0000 |")
        );
        let stale = Files::before(root.path(), stream)?;
        assert!(stale.collect(&root.path().join("other")).is_err());
        let another = root.path().join("fresh");
        let wrong = Files::before(&another, stream)?;
        fixture(&wrong.source)?;
        save(
            wrong.source.join("benchmark.json"),
            &json!({"full_id":"startup/native/exit"}),
        )?;
        assert!(wrong.collect(&another).is_err());
        assert!(!another.join("summary.json").exists());
        Ok(())
    }
}
