//! B-STARTUP: the offline plan is also the execution and evidence inventory.
use anyhow::{Result, ensure};
use clap::ValueEnum;
use serde::Serialize;

pub const ENTRY: &str = "startup/timing.json";
pub const GROUP: &str = "startup";
pub const WARMUPS: usize = 3;
pub const SAMPLES: usize = 60;
pub const WARMUP_SECS: u64 = 1;
pub const MEASUREMENT_SECS: u64 = 5;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    Native,
    PvisorHost,
    PvisorStaged,
    PvisorVm,
    Docker,
    FcSystem,
    Qemu,
    QemuMicrovm,
}

impl Backend {
    pub fn name(self) -> String {
        self.to_possible_value().unwrap().get_name().to_owned()
    }

    pub fn legacy_entry(entry: &str) -> Option<Self> {
        let name = entry.strip_prefix("startup/").unwrap_or(entry);
        let stem = name
            .strip_suffix(".json")
            .unwrap_or(name)
            .strip_suffix("_timing")?;
        Self::value_variants()
            .iter()
            .copied()
            .find(|backend| backend.name().replace('-', "_") == stem)
    }

    pub fn pvisor(self) -> bool {
        matches!(self, Self::PvisorHost | Self::PvisorStaged | Self::PvisorVm)
    }

    pub fn staged(self) -> bool {
        matches!(self, Self::PvisorStaged | Self::PvisorVm)
    }

    pub fn needs_assets(self) -> bool {
        self != Self::Native
    }

    pub fn stock_guest(self) -> bool {
        matches!(self, Self::FcSystem | Self::Qemu | Self::QemuMicrovm)
    }

    pub fn needs_initrd(self) -> bool {
        matches!(self, Self::Qemu | Self::QemuMicrovm)
    }

    pub fn host_program(self) -> Option<&'static str> {
        match self {
            Self::Native | Self::PvisorHost | Self::PvisorStaged => Some("/bin/sh"),
            Self::PvisorVm => None,
            Self::Docker => Some("docker"),
            Self::FcSystem => Some("firecracker"),
            Self::Qemu | Self::QemuMicrovm => Some("qemu-system-x86_64"),
        }
    }

    fn inputs(self) -> String {
        let mut inputs = Vec::new();
        if let Some(program) = self.host_program() {
            inputs.push(program);
        }
        if self.needs_assets() {
            inputs.push("assets");
        }
        if self.pvisor() {
            inputs.push("pvisor");
        }
        if self == Self::Docker {
            inputs.push("local-image");
        }
        if self.stock_guest() {
            inputs.push("stock-kernel-receipt");
        }
        if self.needs_initrd() {
            inputs.push("initrd");
        }
        inputs.join(", ")
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Clock {
    Ready,
    Exit,
}

impl Clock {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Exit => "exit",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Stream {
    pub backend: Backend,
    pub clock: Clock,
}

impl Stream {
    pub fn function_id(self) -> String {
        format!("{}/{}", self.backend.name(), self.clock.name())
    }

    pub fn id(self) -> String {
        format!("{GROUP}/{}", self.function_id())
    }
}

#[derive(Debug)]
pub struct Plan {
    pub backends: Vec<Backend>,
}

impl Plan {
    pub fn select(names: &[String]) -> Result<Self> {
        let mut selected = Vec::new();
        for name in names {
            let backend = Backend::from_str(&name.to_ascii_lowercase().replace(' ', "-"), false)
                .map_err(|_| {
                    anyhow::anyhow!("unknown startup backend {name:?}; use startup/timing --list")
                })?;
            ensure!(
                !selected.contains(&backend),
                "duplicate startup backend {name:?}"
            );
            selected.push(backend);
        }
        let backends = Backend::value_variants()
            .iter()
            .copied()
            .filter(|b| selected.is_empty() || selected.contains(b))
            .collect();
        Ok(Self { backends })
    }

    pub fn streams(&self) -> impl Iterator<Item = Stream> + '_ {
        self.backends
            .iter()
            .flat_map(|&backend| [Clock::Ready, Clock::Exit].map(|clock| Stream { backend, clock }))
    }

    pub fn list(&self) {
        println!(
            "B-STARTUP · prepared command · {WARMUPS} checked warmups/backend · {SAMPLES} Criterion samples/stream"
        );
        println!("{:<16} {:<34} Inputs", "Backend", "Criterion ID");
        for stream in self.streams() {
            println!(
                "{:<16} {:<34} {}",
                stream.backend.name(),
                stream.id(),
                stream.backend.inputs()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn full_inventory_and_legacy_entries_keep_wire_names() {
        let names = [
            "native",
            "pvisor-host",
            "pvisor-staged",
            "pvisor-vm",
            "docker",
            "fc-system",
            "qemu",
            "qemu-microvm",
        ];
        let plan = Plan::select(&[]).unwrap();
        assert_eq!(json!(plan.backends), json!(names));
        assert_eq!(plan.streams().count(), 16);
        for (backend, name) in plan.backends.iter().zip(names) {
            assert_eq!(backend.name(), name);
            let old = format!("{}_timing", name.replace('-', "_"));
            for entry in [
                old.clone(),
                format!("startup/{old}"),
                format!("startup/{old}.json"),
            ] {
                assert_eq!(Backend::legacy_entry(&entry), Some(*backend));
            }
        }
        for invalid in [
            "other/native_timing",
            "startup/unknown_timing",
            "startup/timing.json",
        ] {
            assert_eq!(Backend::legacy_entry(invalid), None);
        }
    }

    #[test]
    fn subsets_are_ordered_and_cannot_change_the_clock_pair() {
        let plan = Plan::select(&["docker".into(), "native".into()]).unwrap();
        assert_eq!(
            plan.streams().map(Stream::id).collect::<Vec<_>>(),
            [
                "startup/native/ready",
                "startup/native/exit",
                "startup/docker/ready",
                "startup/docker/exit"
            ]
        );
        assert_eq!(
            Plan::select(&["pvisor vm".into()]).unwrap().backends,
            [Backend::PvisorVm]
        );
        for name in ["", "native", "firecracker", "unknown"] {
            assert!(Plan::select(&["native".into(), name.into()]).is_err());
        }
    }
}
