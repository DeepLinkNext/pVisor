//! Dedicated worker executable; all sampling remains in the Criterion entry.
#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    pvisor_benchmarks::storage::worker_main()
}

#[cfg(not(target_os = "linux"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("storage-worker requires Linux namespaces, cgroup v2 and private rootless Docker")
}
