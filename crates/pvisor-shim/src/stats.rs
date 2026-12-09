//! cgroup v2 metrics for the containerd task and sandbox stats RPCs.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use anyhow::{Context, Result};
use containerd_shim_protos::cgroups_v2::metrics::{
    CPUStat, MemoryEvents, MemoryStat, Metrics, PidsStat,
};
use containerd_shim_protos::protobuf::well_known_types::any::Any;
use containerd_shim_protos::protobuf::{Message, MessageField};

/// Full protobuf name containerd registers for cgroup v2 task metrics.
pub(crate) const METRICS_TYPE_URL: &str = "io.containerd.cgroups.v2.Metrics";

/// Read the cgroup v2 files CRI consumes into the protobuf message containerd
/// expects. Missing optional files leave their fields unset; a directory with
/// no recognised controller file is reported as not found.
pub(crate) fn collect(dir: &Path) -> Result<Metrics> {
    let mut metrics = Metrics::new();
    let mut recognised = false;

    if let Some(current) = read_limit(dir, "pids.current")? {
        let limit = read_limit(dir, "pids.max")?.unwrap_or(0);
        metrics.pids = MessageField::some(PidsStat {
            current,
            limit,
            ..PidsStat::default()
        });
        recognised = true;
    }

    if let Some(cpu) = read_kv_file(dir, "cpu.stat")? {
        let mut stat = CPUStat::new();
        stat.usage_usec = cpu.get("usage_usec").copied().unwrap_or(0);
        stat.user_usec = cpu.get("user_usec").copied().unwrap_or(0);
        stat.system_usec = cpu.get("system_usec").copied().unwrap_or(0);
        stat.nr_periods = cpu.get("nr_periods").copied().unwrap_or(0);
        stat.nr_throttled = cpu.get("nr_throttled").copied().unwrap_or(0);
        stat.throttled_usec = cpu.get("throttled_usec").copied().unwrap_or(0);
        stat.nr_bursts = cpu.get("nr_bursts").copied().unwrap_or(0);
        stat.burst_usec = cpu.get("burst_usec").copied().unwrap_or(0);
        metrics.cpu = MessageField::some(stat);
        recognised = true;
    }

    let usage = read_limit(dir, "memory.current")?;
    let limit = read_limit(dir, "memory.max")?;
    let swap_usage = read_limit(dir, "memory.swap.current")?;
    let swap_limit = read_limit(dir, "memory.swap.max")?;
    let max_usage = read_limit(dir, "memory.peak")?;
    let swap_max_usage = read_limit(dir, "memory.swap.peak")?;
    let memory_stat = read_kv_file(dir, "memory.stat")?;
    if usage.is_some()
        || limit.is_some()
        || swap_usage.is_some()
        || swap_limit.is_some()
        || memory_stat.is_some()
    {
        let mut stat = MemoryStat::new();
        stat.usage = usage.unwrap_or(0);
        stat.usage_limit = limit.unwrap_or(0);
        stat.swap_usage = swap_usage.unwrap_or(0);
        stat.swap_limit = swap_limit.unwrap_or(0);
        stat.max_usage = max_usage.unwrap_or(0);
        stat.swap_max_usage = swap_max_usage.unwrap_or(0);
        if let Some(values) = memory_stat.as_ref() {
            fill_memory_stat(&mut stat, values);
        }
        metrics.memory = MessageField::some(stat);
        recognised = true;
    }

    if let Some(events) = read_kv_file(dir, "memory.events")? {
        let mut stat = MemoryEvents::new();
        stat.low = events.get("low").copied().unwrap_or(0);
        stat.high = events.get("high").copied().unwrap_or(0);
        stat.max = events.get("max").copied().unwrap_or(0);
        stat.oom = events.get("oom").copied().unwrap_or(0);
        stat.oom_kill = events.get("oom_kill").copied().unwrap_or(0);
        stat.oom_group_kill = events.get("oom_group_kill").copied().unwrap_or(0);
        metrics.memory_events = MessageField::some(stat);
        recognised = true;
    }

    if !recognised {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} has no cgroup v2 metrics files", dir.display()),
        ))
        .with_context(|| format!("collect cgroup metrics for {}", dir.display()));
    }
    Ok(metrics)
}

/// Encode metrics under containerd's registered type name.
pub(crate) fn encode(metrics: &Metrics) -> Result<Any> {
    let mut any = Any::new();
    any.type_url = METRICS_TYPE_URL.to_string();
    any.value = metrics.write_to_bytes().context("encode cgroup metrics")?;
    Ok(any)
}

fn fill_memory_stat(stat: &mut MemoryStat, values: &HashMap<String, u64>) {
    let get = |name: &str| values.get(name).copied().unwrap_or(0);
    stat.anon = get("anon");
    stat.file = get("file");
    stat.kernel_stack = get("kernel_stack");
    stat.slab = get("slab");
    stat.sock = get("sock");
    stat.shmem = get("shmem");
    stat.file_mapped = get("file_mapped");
    stat.file_dirty = get("file_dirty");
    stat.file_writeback = get("file_writeback");
    stat.anon_thp = get("anon_thp");
    stat.inactive_anon = get("inactive_anon");
    stat.active_anon = get("active_anon");
    stat.inactive_file = get("inactive_file");
    stat.active_file = get("active_file");
    stat.unevictable = get("unevictable");
    stat.slab_reclaimable = get("slab_reclaimable");
    stat.slab_unreclaimable = get("slab_unreclaimable");
    stat.pgfault = get("pgfault");
    stat.pgmajfault = get("pgmajfault");
    stat.workingset_refault = get("workingset_refault");
    stat.workingset_activate = get("workingset_activate");
    stat.workingset_nodereclaim = get("workingset_nodereclaim");
    stat.pgrefill = get("pgrefill");
    stat.pgscan = get("pgscan");
    stat.pgsteal = get("pgsteal");
    stat.pgactivate = get("pgactivate");
    stat.pgdeactivate = get("pgdeactivate");
    stat.pglazyfree = get("pglazyfree");
    stat.pglazyfreed = get("pglazyfreed");
    stat.thp_fault_alloc = get("thp_fault_alloc");
    stat.thp_collapse_alloc = get("thp_collapse_alloc");
}

/// Read one scalar cgroup file. `max` is the kernel's unlimited sentinel and
/// is reported as `u64::MAX`, matching containerd's cgroup2 converter.
fn read_limit(dir: &Path, name: &str) -> Result<Option<u64>> {
    match fs::read_to_string(dir.join(name)) {
        Ok(contents) => Ok(parse_limit(contents.trim())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", dir.join(name).display())),
    }
}

fn parse_limit(value: &str) -> Option<u64> {
    if value == "max" {
        return Some(u64::MAX);
    }
    value.parse().ok()
}

fn read_kv_file(dir: &Path, name: &str) -> Result<Option<HashMap<String, u64>>> {
    match fs::read_to_string(dir.join(name)) {
        Ok(contents) => Ok(Some(parse_kv(&contents))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", dir.join(name).display())),
    }
}

fn parse_kv(contents: &str) -> HashMap<String, u64> {
    contents
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(' ')?;
            Some((key.to_string(), value.trim().parse().ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, name: &str, contents: &str) {
        fs::write(dir.join(name), contents).unwrap();
    }

    #[test]
    fn collects_cgroup_v2_counters_and_max_sentinel() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "pids.current", "7\n");
        write(dir.path(), "pids.max", "max\n");
        write(
            dir.path(),
            "cpu.stat",
            "usage_usec 11\nuser_usec 7\nsystem_usec 4\nnr_periods 3\nnr_throttled 2\nthrottled_usec 9\n",
        );
        write(dir.path(), "memory.current", "4096\n");
        write(dir.path(), "memory.max", "max\n");
        write(dir.path(), "memory.swap.current", "512\n");
        write(dir.path(), "memory.swap.max", "1024\n");
        write(dir.path(), "memory.peak", "8192\n");
        write(dir.path(), "memory.swap.peak", "2048\n");
        write(
            dir.path(),
            "memory.stat",
            "anon 1024\nfile 2048\ninactive_file 512\nactive_file 256\npgfault 5\n",
        );
        write(
            dir.path(),
            "memory.events",
            "low 1\nhigh 2\nmax 3\noom 4\noom_kill 5\noom_group_kill 6\n",
        );

        let metrics = collect(dir.path()).unwrap();
        let pids = metrics.pids.as_ref().unwrap();
        assert_eq!(pids.current, 7);
        assert_eq!(pids.limit, u64::MAX);
        let cpu = metrics.cpu.as_ref().unwrap();
        assert_eq!(cpu.usage_usec, 11);
        assert_eq!(cpu.user_usec, 7);
        assert_eq!(cpu.system_usec, 4);
        assert_eq!(cpu.nr_throttled, 2);
        let memory = metrics.memory.as_ref().unwrap();
        assert_eq!(memory.usage, 4096);
        assert_eq!(memory.usage_limit, u64::MAX);
        assert_eq!(memory.swap_usage, 512);
        assert_eq!(memory.swap_limit, 1024);
        assert_eq!(memory.max_usage, 8192);
        assert_eq!(memory.swap_max_usage, 2048);
        assert_eq!(memory.anon, 1024);
        assert_eq!(memory.file, 2048);
        assert_eq!(memory.inactive_file, 512);
        assert_eq!(memory.active_file, 256);
        assert_eq!(memory.pgfault, 5);
        let events = metrics.memory_events.as_ref().unwrap();
        assert_eq!(events.oom_kill, 5);
        assert_eq!(events.oom_group_kill, 6);
    }

    #[test]
    fn missing_optional_files_leave_fields_unset() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "pids.current", "1\n");

        let metrics = collect(dir.path()).unwrap();
        assert_eq!(metrics.pids.as_ref().unwrap().current, 1);
        assert!(metrics.cpu.is_none());
        assert!(metrics.memory.is_none());
        assert!(metrics.memory_events.is_none());
    }

    #[test]
    fn empty_directory_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let error = collect(dir.path()).unwrap_err();
        assert!(
            format!("{error:#}").contains("no cgroup v2 metrics files"),
            "{error:#}"
        );
    }

    #[test]
    fn malformed_scalars_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "pids.current", "not-a-number\n");
        write(dir.path(), "memory.current", "12\n");

        let metrics = collect(dir.path()).unwrap();
        assert!(metrics.pids.is_none());
        assert_eq!(metrics.memory.as_ref().unwrap().usage, 12);
    }

    #[test]
    fn encode_uses_containerd_type_url() {
        let mut metrics = Metrics::new();
        metrics.pids = MessageField::some(PidsStat {
            current: 1,
            ..PidsStat::default()
        });
        let any = encode(&metrics).unwrap();
        assert_eq!(any.type_url, METRICS_TYPE_URL);
        assert!(!any.value.is_empty());
    }
}
