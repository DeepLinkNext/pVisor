//! Fixed three-arm comparisons. Each row is one block in canonical arm order.
use crate::filesystem::support::{Rng, save};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::json;
use std::{collections::BTreeSet, fmt, fs, path::Path};

pub const FULL: usize = 30;
pub const SEED: u64 = 0x7067_6b32_3032_3601;
const ORDERS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

fn allowed_cpus() -> Result<Vec<usize>> {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut set) } == 0,
        "query CPU affinity: {}",
        std::io::Error::last_os_error()
    );
    Ok((0..libc::CPU_SETSIZE as usize)
        .filter(|&cpu| unsafe { libc::CPU_ISSET(cpu, &set) })
        .collect())
}

fn distinct_cores(cpus: &[usize]) -> Result<Vec<usize>> {
    let mut cores = BTreeSet::new();
    let mut selected = Vec::new();
    for &cpu in cpus {
        let siblings = fs::read_to_string(format!(
            "/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list"
        ))?;
        if cores.insert(siblings) {
            selected.push(cpu);
            if selected.len() == 4 {
                break;
            }
        }
    }
    ensure!(selected.len() == 4, "bind to four distinct physical cores");
    Ok(selected)
}

pub fn physical_affinity() -> Result<Vec<usize>> {
    let cpus = allowed_cpus()?;
    ensure!(cpus.len() == 4, "bind to exactly four logical CPUs");
    distinct_cores(&cpus)
}

/// Narrow the local runner's inherited mask before launching any subjects.
pub fn bind_local() -> Result<Vec<usize>> {
    let allowed = allowed_cpus()?;
    let cpus = match std::env::var_os("CPU_LIST") {
        Some(list) => requested_cpus(list.to_str().context("invalid CPU_LIST")?, &allowed)?,
        None => distinct_cores(&allowed)?,
    };
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    for cpu in cpus {
        unsafe { libc::CPU_SET(cpu, &mut set) };
    }
    ensure!(
        unsafe { libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set) } == 0,
        "bind runner CPUs: {}",
        std::io::Error::last_os_error()
    );
    physical_affinity()
}

fn requested_cpus(list: &str, allowed: &[usize]) -> Result<Vec<usize>> {
    let mut cpus = Vec::new();
    for range in list.split(',') {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        let (first, last) = (first.parse::<usize>()?, last.parse::<usize>()?);
        ensure!(first <= last && last - first < 4, "invalid CPU_LIST");
        for cpu in first..=last {
            ensure!(
                allowed.contains(&cpu) && !cpus.contains(&cpu),
                "unavailable or repeated CPU {cpu}"
            );
            cpus.push(cpu);
        }
    }
    ensure!(cpus.len() == 4, "CPU_LIST must select exactly four CPUs");
    Ok(cpus)
}

fn schedule(rng: &mut Rng) -> Vec<[usize; 3]> {
    let mut result = Vec::with_capacity(FULL);
    for _ in 0..FULL / ORDERS.len() {
        let mut batch = ORDERS;
        rng.shuffle(&mut batch);
        result.extend(batch);
    }
    result
}

pub fn measure<T>(
    logs: &Path,
    arms: [&str; 3],
    count: usize,
    rng: &mut Rng,
    mut trial: impl FnMut(&Path, &str) -> Result<T>,
) -> Result<Vec<[T; 3]>> {
    ensure!(matches!(count, 6 | 18 | FULL), "invalid number of blocks");
    let mut run = |block: &str, order: [usize; 3]| -> Result<[T; 3]> {
        let path = logs.join(block);
        fs::create_dir_all(&path)?;
        save(path.join("order.json"), &json!(order.map(|i| arms[i])))?;
        let mut values = [None, None, None];
        for index in order {
            let arm = path.join(arms[index]);
            fs::create_dir(&arm)?;
            values[index] = Some(
                trial(&arm, arms[index])
                    .with_context(|| format!("trial failed: {}", arm.display()))?,
            );
        }
        Ok(values.map(|v| v.expect("each order visits all three arms")))
    };
    run("warmup", ORDERS[0])?;
    schedule(rng)
        .into_iter()
        .take(count)
        .enumerate()
        .map(|(i, order)| run(&format!("{i:02}"), order))
        .collect()
}

#[derive(Debug, Serialize)]
pub struct Estimate {
    pub median: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci95: Option<[f64; 2]>,
}

impl fmt::Display for Estimate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:+.3}", self.median)?;
        if let Some([low, high]) = self.ci95 {
            write!(f, " [{low:+.3}, {high:+.3}]")?;
        }
        Ok(())
    }
}

pub fn estimate(rows: &[[f64; 3]], select: impl Fn(&[f64; 3]) -> f64) -> Estimate {
    let n = rows.len();
    assert!(matches!(n, 6 | FULL));
    let mut values: Vec<_> = rows.iter().map(select).collect();
    values.sort_by(f64::total_cmp);
    Estimate {
        median: (values[n / 2 - 1] + values[n / 2]) / 2.,
        // For n=30, binomial sign coverage of ranks [10,21] is 95.72%.
        ci95: (n == FULL).then(|| [values[9], values[20]]),
    }
}

pub fn medians(rows: &[[f64; 3]]) -> [f64; 3] {
    std::array::from_fn(|i| estimate(rows, |v| v[i]).median)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_binding_cannot_escape_the_inherited_mask() {
        let allowed = [2, 3, 4, 5, 7];
        assert_eq!(requested_cpus("2-4,7", &allowed).unwrap(), [2, 3, 4, 7]);
        for bad in ["0-3", "2,3,3,4", "2-4", "2-5,7", "5-2", "2-7", ""] {
            assert!(requested_cpus(bad, &allowed).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_six_blocks_have_each_order_once() {
        let orders = schedule(&mut Rng(SEED));
        assert_eq!(orders.len(), FULL);
        let expected = BTreeSet::from(ORDERS);
        for group in orders.as_chunks::<6>().0 {
            assert_eq!(group.iter().copied().collect::<BTreeSet<_>>(), expected);
        }
        assert_ne!(orders, schedule(&mut Rng(SEED + 1)));
    }

    #[test]
    fn warmup_is_checked_but_excluded_and_columns_survive_shuffling() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let arms = ["a", "b", "c"];
        let mut calls = 0;
        let rows = measure(dir.path(), arms, 6, &mut Rng(SEED), |path, arm| {
            assert!(path.ends_with(arm));
            calls += 1;
            Ok(if calls <= 3 { "warmup" } else { arm }.to_owned())
        })?;
        assert_eq!(calls, 21);
        assert_eq!(rows, [arms; 6]);
        let result = measure(
            &dir.path().join("failed"),
            arms,
            FULL,
            &mut Rng(SEED),
            |_, arm| {
                ensure!(arm != "b", "bad warmup");
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!dir.path().join("failed/00").exists());
        Ok(())
    }
}
