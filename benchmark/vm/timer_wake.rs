// Benchmark: B-VM-GUEST-ENG (benchmark/REGISTRY.md#b-vm-guest-eng), diagnostic.
// Motivation: Separate recurring guest tick costs from synchronized application wakes.
// Conclusion sought: Host CPU, vCPU scheduling and deadline clustering by VM count.
// Design: One bounded Firecracker or pVisor cohort at a time, with a common post-ready window.
// See timer-wake.md. Linux x86_64 only.
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

unsafe extern "C" {
    fn clock_gettime(clock: i32, ts: *mut [i64; 2]) -> i32;
}

fn ns(clock: i32) -> i64 {
    let mut ts = [0; 2];
    // SAFETY: Linux x86_64 timespec is two signed longs. ts is writable.
    assert_eq!(unsafe { clock_gettime(clock, &mut ts) }, 0);
    ts[0] * 1_000_000_000 + ts[1]
}

fn now() -> i64 {
    ns(1) // CLOCK_MONOTONIC
}

fn value(path: impl AsRef<Path>, key: &str) -> i64 {
    let text = fs::read_to_string(path).unwrap();
    let row = text.lines().find(|l| l.starts_with(key)).unwrap();
    row[key.len()..]
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

struct Budget {
    group: PathBuf,
    stop_mib: i64,
    swap: i64,
    log: File,
}

impl Budget {
    fn new(group: PathBuf, n: usize, pvisor: bool) -> Self {
        let (mut max_mib, mut max_tasks) = match n {
            1 | 2 | 4 | 8 | 16 => (2304, 96),
            32 => (2304, 192),
            64 => (4096, 352),
            128 => (8192, 672),
            _ => panic!("unsupported VM count"),
        };
        if pvisor {
            // The pVisor runner also owns virtio-fs workers and stdio threads.
            max_tasks = 32 + 24 * n as i64;
            max_mib = match n {
                32 => 4096,
                64 => 8192,
                128 => 11264,
                _ => 2304,
            };
        }
        assert!(value("/proc/meminfo", "MemAvailable:") / 1024 >= 8192 + max_mib);
        assert_eq!(value(group.join("memory.swap.max"), ""), 0);
        assert_eq!(value(group.join("memory.max"), ""), max_mib << 20);
        assert_eq!(value(group.join("pids.max"), ""), max_tasks);
        let cpu = fs::read_to_string(group.join("cpu.max")).unwrap();
        assert_eq!(cpu.trim(), "180000 100000");
        Self {
            group,
            stop_mib: max_mib * 85 / 100,
            swap: value("/proc/vmstat", "pswpout "),
            log: File::create_new("pressure.tsv").unwrap(),
        }
    }

    fn check(&mut self) {
        let pressure = |resource| {
            let data = fs::read_to_string(format!("/proc/pressure/{resource}")).unwrap();
            data.split_once("avg10=")
                .unwrap()
                .1
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<f64>()
                .unwrap()
        };
        let load = fs::read_to_string("/proc/loadavg")
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<f64>()
            .unwrap();
        let free = value("/proc/meminfo", "MemAvailable:") / 1024;
        let used = value(self.group.join("memory.current"), "") >> 20;
        let swap = value("/proc/vmstat", "pswpout ") - self.swap;
        let (cpu, mem, io) = (pressure("cpu"), pressure("memory"), pressure("io"));
        writeln!(
            self.log,
            "{} {load} {free} {used} {swap} {cpu} {mem} {io}",
            now()
        )
        .unwrap();
        assert!(
            load < 8.
                && free >= 8192
                && used < self.stop_mib
                && swap < 4096
                && cpu < 10.
                && mem < 0.5
                && io < 5.,
            "host pressure limit"
        );
    }

    fn until(&mut self, end: i64) {
        loop {
            let left = end - now();
            if left <= 0 {
                return;
            }
            thread::sleep(Duration::from_nanos(left.min(200_000_000) as u64));
            if left > 210_000_000 {
                self.check();
            }
        }
    }
}

struct Vm {
    child: Child,
    lines: Receiver<String>,
    sched: PathBuf,
}

impl Drop for Vm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Vm {
    fn start(config: &str, id: usize, pvisor: bool) -> Self {
        let prefix = format!("{config}-{id}");
        let mut log = File::create_new(format!("{prefix}.out")).unwrap();
        let mut cmd = if pvisor {
            let root = format!("{prefix}.root");
            fs::create_dir(&root).unwrap();
            fs::create_dir(format!("{root}/dev")).unwrap();
            fs::copy("../probe", format!("{root}/probe")).unwrap();
            let mut cmd = Command::new("../vm_api_case");
            cmd.env_clear().env("PVISOR_GUEST_KERNEL", config).args([
                "--cpus",
                "1",
                "--memory",
                "96",
                "--task-stdio",
                "--rootfs",
                &root,
            ]);
            if config == "linux" {
                cmd.args(["--firmware", "../libkrunfw.so"]);
            }
            cmd.args(["--", "/probe"]);
            cmd
        } else {
            let mut cmd = Command::new("/usr/bin/firecracker");
            cmd.args(["--no-api", "--config-file", config]);
            cmd
        };
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create_new(format!("{prefix}.err")).unwrap())
            .spawn()
            .unwrap();
        let (tx, lines) = mpsc::channel();
        let mut vm = Self {
            child,
            lines,
            sched: PathBuf::new(),
        };
        let stdout = vm.child.stdout.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                writeln!(log, "{line}").unwrap();
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let ready = vm.receive("READY ");
        if pvisor {
            let (_, release) = ready.split_once(' ').unwrap();
            assert_eq!(
                release,
                if config == "linux" {
                    "6.12.109"
                } else {
                    "5.13.0"
                }
            );
        }
        vm.sched = fs::read_dir(format!("/proc/{}/task", vm.child.id()))
            .unwrap()
            .map(|t| t.unwrap().path())
            .find(|p| {
                fs::read_to_string(p.join("comm"))
                    .unwrap()
                    .starts_with("fc_vcpu")
            })
            .unwrap()
            .join("schedstat");
        vm
    }

    fn receive(&self, marker: &str) -> String {
        for _ in 0..64 {
            let line = self.lines.recv_timeout(Duration::from_secs(3)).unwrap();
            if let Some(tail) = line.strip_prefix(marker) {
                return tail.to_owned();
            }
        }
        panic!("missing {marker}");
    }

    fn send(&mut self, line: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    fn offset(&mut self) -> (i64, i64) {
        // Guest timestamp lies between host send and receipt. Keep the tightest bracket.
        (0..7)
            .map(|_| {
                let a = now();
                self.send("T");
                let guest = self.receive("TIME ").parse::<i64>().unwrap();
                let b = now();
                (b - a, guest - (a + b) / 2)
            })
            .min()
            .unwrap()
    }

    fn counters(&self) -> [i64; 3] {
        let row = fs::read_to_string(&self.sched).unwrap();
        let fields: Vec<i64> = row.split_whitespace().map(|s| s.parse().unwrap()).collect();
        // Linux MAKE_PROCESS_CPUCLOCK(pid, CPUCLOCK_SCHED).
        [
            ns((!(self.child.id() as i32) << 3) | 2),
            fields[1],
            fields[2],
        ]
    }
}

fn main() {
    let n: usize = std::env::args().nth(1).unwrap().parse().unwrap();
    let kernel = std::env::args().nth(2);
    if let Some(name) = kernel.as_deref() {
        assert!(matches!(name, "linux" | "rust-native"));
    }
    let cg = fs::read_to_string("/proc/self/cgroup").unwrap();
    let group = PathBuf::from(format!(
        "/sys/fs/cgroup{}",
        cg.trim().strip_prefix("0::").unwrap()
    ));
    let mut budget = Budget::new(group.clone(), n, kernel.is_some());
    let mut data = File::create_new("samples.tsv").unwrap();
    let configs = match kernel.as_deref() {
        Some(name) => vec![name],
        None => vec!["default.json", "periodic.json"],
    };
    for config in configs {
        let mut vms = Vec::new();
        for id in 0..n {
            budget.check();
            vms.push(Vm::start(config, id, kernel.is_some()));
            budget.until(now() + 120_000_000);
        }
        budget.until(now() + 1_000_000_000);
        if kernel.is_some() {
            let mut memory = File::create_new("ready.tsv").unwrap();
            for (id, vm) in vms.iter().enumerate() {
                let proc = PathBuf::from(format!("/proc/{}", vm.child.id()));
                let pss = value(proc.join("smaps_rollup"), "Pss:");
                let threads = value(proc.join("status"), "Threads:");
                writeln!(memory, "{id} {pss} {threads}").unwrap();
            }
            memory.sync_data().unwrap();
        }
        let modes: &[&str] = if config == "periodic.json" {
            &["periodic"]
        } else {
            &["idle", "sync", "spread"]
        };
        for round in 0..3 {
            let busy = kernel.is_some() && n == 1;
            for shift in 0..modes.len() + usize::from(busy) {
                let mode = if shift == modes.len() {
                    "busy"
                } else {
                    modes[(round + shift) % modes.len()]
                };
                budget.check();
                let mut offsets = Vec::with_capacity(n);
                for (id, vm) in vms.iter_mut().enumerate() {
                    if id % 8 == 0 {
                        budget.check();
                    }
                    offsets.push(vm.offset());
                }
                let base = now() + 350_000_000;
                for (id, vm) in vms.iter_mut().enumerate() {
                    let phase = match mode {
                        "busy" => -2,
                        "sync" => 5_000_000,
                        "spread" => (2 * id as i64 + 1) * 5_000_000 / n as i64,
                        _ => -1,
                    };
                    vm.send(&format!("W {} {phase}", base + offsets[id].1));
                }
                budget.until(base);
                let start = now();
                let before: Vec<_> = vms.iter().map(Vm::counters).collect();
                budget.until(base + 2_000_000_000);
                let after: Vec<_> = vms.iter().map(Vm::counters).collect();
                let end = now();
                assert!(start - base < 5_000_000 && end - base - 2_000_000_000 < 5_000_000);
                budget.until(base + 2_100_000_000);
                for (id, vm) in vms.iter_mut().enumerate() {
                    if id % 8 == 0 {
                        budget.check();
                    }
                    vm.send("R");
                    let result = vm.receive("RESULT ");
                    let count = result.split_whitespace().count();
                    assert_eq!(
                        count,
                        if mode == "spread" || mode == "sync" {
                            201
                        } else {
                            1
                        }
                    );
                    let (rtt, offset) = offsets[id];
                    let (rtt2, offset2) = vm.offset();
                    let delta = |i: usize| after[id][i] - before[id][i];
                    writeln!(
                        data,
                        "{mode} {round} {id} {} {} {} {} {rtt} {rtt2} {} {result}",
                        end - start,
                        delta(0),
                        delta(1),
                        delta(2),
                        offset2 - offset
                    )
                    .unwrap();
                }
                data.sync_data().unwrap();
                budget.log.sync_data().unwrap();
            }
        }
        for vm in &mut vms {
            vm.send("Q");
            vm.receive("DONE");
            assert!(vm.child.wait().unwrap().success());
        }
        budget.check();
        println!("{n} {config}: clean shutdown");
    }
    for key in [
        "memory.peak",
        "memory.events",
        "cpu.stat",
        "memory.swap.current",
    ] {
        fs::copy(group.join(key), key).unwrap();
    }
    assert_eq!(value("memory.events", "oom "), 0);
    assert_eq!(value("memory.swap.current", ""), 0);
}
