//! B-VM-GUEST-ENG: separate kernel mechanisms from storage without splitting paired arms.
pub const GROUP: &str = "vm_guest_private_stage";
pub const STARTUP_GROUP: &str = "vm_guest_command_start";
pub const DIRECT_START: &str = "direct-command-start";
pub const WARM_START: &str = "linux-warm-command-start";
pub const REFERENCE: &str = "firecracker";
pub const BACKENDS: [&str; 3] = ["linux", "rust-native", REFERENCE];
const CROSS_VCPU_WAKE: &str = "ipc-wake-cross-vcpu";
const SMP_VCPUS: u32 = 4;
pub const GUEST_VCPU_COUNTS: [u32; 3] = [1, 2, SMP_VCPUS];
// The published B-GUEST-KERNEL cohort also depends on this order.
pub const ORIGINAL: [&str; 17] = [
    "cpu-integer",
    "syscall-getpid",
    "ipc-pipe-roundtrip",
    "memory-copy",
    "memory-map-touch",
    "disk-write-fsync",
    "disk-warm-read",
    "disk-shuffled-read",
    "disk-shuffled-overwrite-fsync",
    "tmpfs-write",
    "tmpfs-read",
    "tmpfs-shuffled-read",
    "tmpfs-shuffled-overwrite",
    "tmpfs-metadata",
    "tmpfs-dirscan",
    CROSS_VCPU_WAKE,
    "fs-metadata-tree",
];
const MECHANISMS: [&str; 5] = [
    "process-fork-wait",
    "sync-futex-roundtrip",
    "timer-arm-cancel",
    "fd-dup-close",
    "memory-discard",
];

pub fn domain(metric: &str) -> &'static str {
    match metric.strip_suffix("-4vcpu").unwrap_or(metric) {
        DIRECT_START => "startup",
        CROSS_VCPU_WAKE => "smp",
        "tmpfs-metadata" | "tmpfs-dirscan" | "fs-metadata-tree" | "fd-dup-close" => "vfs",
        name if name.starts_with("disk-") => "storage",
        name if name.starts_with("tmpfs-") => "tmpfs",
        name if name.starts_with("memory-") => "memory",
        "cpu-integer" => "cpu",
        "syscall-getpid" => "syscall",
        "process-fork-wait" => "process",
        "sync-futex-roundtrip" => "sync",
        "ipc-pipe-roundtrip" => "ipc",
        "timer-arm-cancel" => "timer",
        other => panic!("missing microbenchmark domain: {other}"),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tier {
    All,
    Core,
    Io,
}

impl Tier {
    pub fn selected() -> anyhow::Result<Self> {
        match std::env::var_os("PVISOR_BENCH_GUEST_TIER") {
            None => Ok(Self::All),
            Some(value) if value == "core" => Ok(Self::Core),
            Some(value) if value == "io" => Ok(Self::Io),
            Some(value) => anyhow::bail!("unknown VM guest tier: {value:?}"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Core => "core",
            Self::Io => "io",
        }
    }
}

type Cell = (&'static str, String, String, u32);

pub fn workloads(tier: Tier) -> impl Iterator<Item = (String, u32)> {
    let metrics = ORIGINAL
        .into_iter()
        .chain(MECHANISMS)
        .filter(move |metric| {
            let io = metric.starts_with("disk-")
                || metric.starts_with("tmpfs-")
                || metric.starts_with("fs-");
            match tier {
                Tier::All => true,
                Tier::Core => !io,
                Tier::Io => io,
            }
        });
    let original = metrics.clone().map(|metric| {
        let vcpus = if metric == CROSS_VCPU_WAKE { 2 } else { 1 };
        (metric.to_owned(), vcpus)
    });
    let smp = metrics.map(|metric| (format!("{metric}-{SMP_VCPUS}vcpu"), SMP_VCPUS));
    original.chain(smp)
}

pub fn cells(tier: Tier) -> impl Iterator<Item = Cell> {
    BACKENDS.into_iter().flat_map(move |backend| {
        workloads(tier)
            .map(move |(metric, vcpus)| (backend, format!("{backend}-{metric}"), metric, vcpus))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn tiers_partition_the_gate_without_changing_publication() {
        let names = |tier| cells(tier).collect::<BTreeSet<_>>();
        let (core, io) = (names(Tier::Core), names(Tier::Io));
        assert_eq!((core.len(), io.len()), (66, 66));
        assert!(core.is_disjoint(&io));
        assert_eq!(&core | &io, names(Tier::All));
        assert_eq!(ORIGINAL.len(), 17);
        assert!(
            core.iter()
                .any(|(_, _, m, n)| m == CROSS_VCPU_WAKE && *n == 2)
        );
    }
}
