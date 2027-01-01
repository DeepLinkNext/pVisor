//! Dedicated cgroup child. Wire as `pvisor-memory-worker`; never use Python.
#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    pvisor_benchmarks::memory::worker_main()
}
#[cfg(not(target_os = "linux"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("Linux cgroup worker is unavailable on this platform")
}
