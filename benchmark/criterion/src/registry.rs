//! Shared registration for measurement and regression comparison.
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use std::collections::BTreeSet;

pub const CSV: &str = include_str!("../../registry.csv");
pub const LAYERS: [&str; 4] = ["micro", "runtime", "e2e", "capacity"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Gate {
    Process,
    ProcessNightly,
    VmGuest,
    VmStartup,
}

impl std::fmt::Display for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.to_possible_value().unwrap().get_name())
    }
}

#[derive(Debug)]
pub struct Entry {
    pub id: &'static str,
    pub role: &'static str,
    pub path: &'static str,
    pub implementation: &'static str,
    pub workloads: &'static str,
    pub gate: Option<Gate>,
    pub question: &'static str,
}

impl Entry {
    pub fn ready(&self) -> bool {
        !self.implementation.is_empty()
    }

    pub fn layer(&self, requested: &str) -> Option<&'static str> {
        let name = self.workloads.split('|').find(|&name| name == requested)?;
        Some(name.split_once('/')?.0)
    }

    fn matches(&self, name: &str) -> bool {
        let stem = self
            .path
            .strip_suffix(".json")
            .or_else(|| self.path.strip_suffix(".md"))
            .unwrap_or(self.path);
        self.path == name
            || stem == name
            || stem.rsplit('/').next() == Some(name)
            || self.layer(name).is_some()
    }
}

pub fn entries() -> Result<Vec<Entry>> {
    let mut names = BTreeSet::new();
    let mut entries = Vec::new();
    for line in CSV.lines().skip(1) {
        let fields: Vec<_> = line.split(',').collect();
        let &[
            id,
            role,
            path,
            status,
            implementation,
            workloads,
            gate,
            question,
        ] = fields.as_slice()
        else {
            anyhow::bail!("invalid registry row: {line}")
        };
        ensure!(
            !question.is_empty() && !line.contains('"'),
            "invalid registry fields for {path}"
        );
        ensure!(
            (status == "criterion-rust" && !implementation.is_empty())
                || (status == "requires-single-condition-command" && implementation.is_empty()),
            "inconsistent implementation status for {path}"
        );
        for name in workloads.split('|') {
            let (layer, slug) = name.split_once('/').context("expected layer/workload")?;
            ensure!(
                LAYERS.contains(&layer)
                    && !slug.is_empty()
                    && slug
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && names.insert(name),
                "invalid or duplicate workload: {name}"
            );
        }
        let gate = if gate.is_empty() {
            None
        } else {
            ensure!(
                role == "engineering A/B" && !implementation.is_empty(),
                "only implemented engineering experiments can gate: {path}"
            );
            Some(
                Gate::from_str(gate, false)
                    .map_err(|_| anyhow::anyhow!("unknown gate for {path}"))?,
            )
        };
        entries.push(Entry {
            id,
            role,
            path,
            implementation,
            workloads,
            gate,
            question,
        });
    }
    Ok(entries)
}

pub fn resolve(requested: &str) -> Result<Entry> {
    let name = match requested {
        "smoke" => "process/smoke.md",
        "nightly" => "process/nightly.md",
        "replay" => "replay/replay.md",
        "suite" => "suite/paths.md",
        other => other,
    };
    let mut matches = entries()?.into_iter().filter(|entry| entry.matches(name));
    let entry = matches
        .next()
        .with_context(|| format!("unknown benchmark {requested:?}; use --list"))?;
    ensure!(
        matches.next().is_none(),
        "ambiguous benchmark {requested:?}; use --list"
    );
    ensure!(
        entry.ready(),
        "{} is registered but unprepared; no measurement performed",
        entry.path
    );
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workload_routes_and_legacy_paths_have_one_owner() -> Result<()> {
        for entry in entries()? {
            for name in entry.workloads.split('|').chain([entry.path]) {
                if entry.ready() {
                    let resolved = resolve(name)?;
                    assert_eq!(resolved.path, entry.path);
                    assert_eq!(resolved.gate, entry.gate);
                } else {
                    assert!(
                        resolve(name)
                            .unwrap_err()
                            .to_string()
                            .contains("unprepared")
                    );
                }
            }
        }
        assert_eq!(resolve("smoke")?.path, "process/smoke.md");
        for unknown in ["typo", "gate/guest", "e2e/pool", "micro/../../smoke"] {
            assert!(resolve(unknown).is_err(), "{unknown}");
        }
        Ok(())
    }
}
