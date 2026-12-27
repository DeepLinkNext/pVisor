//! Benchmark: B-STARTUP (benchmark/REGISTRY.md#b-startup), role user-facing.
//! Motivation: how long does a command take in a prepared environment?
//! Conclusion sought: separate time to first correct output and normal exit.
//! Design: fresh launches per Criterion stream, both clocks retained per launch.

mod evidence;
mod images;
mod observer;
mod prepared;
mod report;
mod subjects;
mod warm_pool;

#[cfg(target_arch = "x86_64")]
pub(crate) use {
    observer::{guest_command_start, observe as observe_ready},
    warm_pool::startup_hits,
};

use crate::{
    command::measured_total,
    startup_plan::{self, Clock, Plan, Stream},
};
use anyhow::{Context, Result, bail};
use criterion::{Criterion, SamplingMode};
use serde_json::json;
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};

/// Run a private image-worker reexecution before the shared CLI parses args or
/// overwrites entry environment variables. `None` means an ordinary CLI turn;
/// `Some(code)` means the owned worker finished and the caller should exit.
pub fn worker_dispatch() -> Option<i32> {
    images::worker_dispatch()
}

pub fn register(criterion: &mut Criterion, entry: &str) -> Result<()> {
    match entry {
        "startup/daemon_warm_pool.json" => warm_pool::register(criterion),
        "startup/image_compare.json"
        | "startup/image_lazy_compare.json"
        | "startup/stage_lazy_compare.json" => images::register(criterion),
        _ => bail!("unknown startup experiment {entry:?}"),
    }
}

pub fn criterion_directory() -> PathBuf {
    env::var_os("CRITERION_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
                .join("criterion")
        })
}

pub fn timing(criterion: &mut Criterion, plan: &Plan, directory: &Path) -> Result<()> {
    let output = PathBuf::from(
        env::var_os("PVISOR_BENCH_OUTPUT")
            .context("PVISOR_BENCH_OUTPUT must name a new evidence directory under .data")?,
    );
    let mut cohort = prepared::Cohort::new(output.clone(), plan)?;
    println!("Evidence: {}", output.display());
    let result = (|| {
        for &backend in &plan.backends {
            cohort.trial(backend, "preflight")?;
            for _ in 0..startup_plan::WARMUPS {
                cohort.trial(backend, "protocol-warmup")?;
            }
        }
        let mut group = criterion.benchmark_group(startup_plan::GROUP);
        group
            .sample_size(startup_plan::SAMPLES)
            .sampling_mode(SamplingMode::Flat)
            .warm_up_time(Duration::from_secs(startup_plan::WARMUP_SECS))
            .measurement_time(Duration::from_secs(startup_plan::MEASUREMENT_SECS));
        let mut rows = Vec::new();
        for stream in plan.streams() {
            let files = report::Files::before(directory, stream)?;
            let mut callbacks = 0;
            group.bench_function(stream.function_id(), |bencher| {
                bencher.iter_custom(|iterations| {
                    callbacks += 1;
                    callback(&mut cohort, stream, iterations, callbacks).unwrap_or_else(|error| {
                        let _ = cohort.fail(&format!("{error:#}"));
                        panic!("{} correctness gate failed: {error:#}", stream.id());
                    })
                });
            });
            cohort.record(
                &format!("criterion-{}-{}-scope.json",stream.backend.name(),stream.clock.name()),
                &json!({"callback_count":callbacks,
                    "sampling":"Criterion controls warmup, calibration and statistical samples",
                    "phase_mapping":"not exposed by Criterion callback API; no inferred formal subset",
                    "statistics":"Criterion output only; raw callbacks include framework calibration"}),
            )?;
            rows.push(files.collect(&output)?);
        }
        group.finish();
        cohort.finish(|path| report::write(path, &rows))
    })();
    if let Err(error) = &result {
        cohort.fail(&format!("{error:#}"))?;
    }
    result
}

fn callback(
    cohort: &mut prepared::Cohort,
    stream: Stream,
    iterations: u64,
    index: u64,
) -> Result<Duration> {
    let first = cohort.trial_index();
    let metric = stream.clock.name();
    let phase = format!("criterion-{metric}");
    let measured = measured_total(iterations, || {
        let observation = cohort.trial(stream.backend, &phase)?;
        Ok(Duration::from_nanos(match stream.clock {
            Clock::Ready => observation.ready_ns,
            Clock::Exit => observation.exit_ns,
        }))
    })?;
    cohort.record(
        &format!(
            "criterion-{}-{metric}-{index:06}.json",
            stream.backend.name()
        ),
        &json!({"first_trial_index":first,"last_trial_exclusive":cohort.trial_index(),
            "iterations_requested":iterations,"returned_ns":measured.as_nanos().to_string(),
            "metric":metric,"both_raw_clocks_retained":true,"includes_framework_calibration":true}),
    )?;
    Ok(measured)
}
