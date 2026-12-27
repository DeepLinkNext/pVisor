//! Rust subjects for B-FS-TOOLS and B-FS-ENG. No Python measurement adapters.
#[cfg(target_os = "linux")]
mod dax;
#[cfg(target_os = "linux")]
mod layered;
#[cfg(target_os = "linux")]
mod layered_prepare;
#[cfg(target_os = "linux")]
mod native;
#[cfg(target_os = "linux")]
pub(crate) mod support;

use anyhow::{Context, Result, bail, ensure};
use criterion::Criterion;

const MODES: [&str; 9] = [
    "native",
    "host",
    "staged",
    "vm",
    "vm-writeback",
    "docker",
    "fc-system",
    "qemu",
    "qemu-microvm",
];

fn cases(layer: Option<&str>) -> Vec<String> {
    [("micro", 'M', 12), ("capacity", 'R', 4), ("e2e", 'S', 3)]
        .into_iter()
        .filter(|(group, _, _)| layer.is_none_or(|name| name == *group))
        .flat_map(|(_, prefix, count)| (1..=count).map(move |i| format!("{prefix}{i:02}")))
        .collect()
}

pub(crate) enum Plan {
    Tools,
    Dax,
    Layered {
        case: String,
        backend: String,
        choices: Vec<String>,
    },
}

impl Plan {
    pub(crate) fn select(entry: &str, layer: Option<&str>, case: Option<String>) -> Result<Self> {
        if entry == "filesystem/user_workloads.json" {
            let choices = cases(layer);
            let default = if layer.is_some() {
                choices
                    .first()
                    .context("unknown filesystem layer")?
                    .as_str()
            } else {
                "S01"
            };
            let case = case
                .or_else(|| std::env::var("PVISOR_BENCH_CASE").ok())
                .unwrap_or_else(|| default.into());
            let backend = std::env::var("PVISOR_BENCH_BACKEND").unwrap_or_else(|_| "vm".into());
            ensure!(
                choices.contains(&case),
                "case {case:?} must be one of {}",
                choices.join(", ")
            );
            ensure!(
                MODES.contains(&backend.as_str()),
                "unknown filesystem backend {backend:?}"
            );
            return Ok(Self::Layered {
                case,
                backend,
                choices,
            });
        }
        ensure!(
            case.is_none(),
            "--case requires the layered filesystem protocol"
        );
        match entry {
            "filesystem/tools.md" => Ok(Self::Tools),
            "filesystem/dax_ab.json" => Ok(Self::Dax),
            _ => bail!("unknown filesystem entry {entry}"),
        }
    }

    pub(crate) fn list(&self) {
        if let Self::Layered {
            case,
            backend,
            choices,
        } = self
        {
            println!(
                "--case {} · selected: {case}/{backend} work + final sync",
                choices.join(" | ")
            );
            println!(
                "Each iteration still runs all 19 cases × 9 modes: {}",
                MODES.join(", ")
            );
        }
    }

    pub(crate) fn register(self, c: &mut Criterion) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = c;
            bail!("filesystem Criterion protocols require Linux namespace/cgroup support");
        }
        #[cfg(target_os = "linux")]
        {
            match self {
                Self::Tools => native::register(c),
                Self::Dax => dax::register(c),
                Self::Layered { case, backend, .. } => layered::register(c, case, backend),
            }
            Ok(())
        }
    }
}
