//! Read an estimate produced by Criterion, never recompute it from callbacks.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{fs, path::Path};

pub fn median(path: &Path) -> Result<f64> {
    let value: Value = serde_json::from_slice(
        &fs::read(path).with_context(|| format!("read {}", path.display()))?,
    )?;
    let point = value["median"]["point_estimate"]
        .as_f64()
        .context("Criterion median estimate missing")?;
    ensure!(point.is_finite() && point > 0.0, "invalid Criterion median");
    Ok(point)
}
