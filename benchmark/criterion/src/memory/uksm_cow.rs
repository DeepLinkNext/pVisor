//! Benchmark: B-UKSM-COW (benchmark/REGISTRY.md#b-uksm-cow), role engineering A/B.
//! Motivation: Does adaptive sharing still help after live fork?
//! Conclusion sought: signed group bytes saved at a fixed phase, with CPU and write costs.
//! Design: four fresh groups, identical split payloads, per-instance writes and readback.
use super::*;

const NAMES: [&str; 4] = ["vm1", "vm2", "vm3", "vm4"];

struct Product<'a> {
    root: &'a Path,
    inputs: &'a Path,
    kernel: &'a str,
    calls: usize,
}

impl Product<'_> {
    fn cli(&mut self, args: &[&str]) -> Result<String> {
        self.calls += 1;
        let dir = self.root.join(format!("call-{:03}", self.calls));
        fs::create_dir(&dir)?;
        save(&dir.join("argv.json"), args)?;
        let mut cmd = Command::new(self.inputs.join("pvisor"));
        cmd.current_dir(self.root)
            .args(args)
            .env("PVISOR_GUEST_KERNEL", self.kernel)
            .env("PVISOR_DOCKER_HOME", self.root.join("store"))
            .env("PVISOR_IMAGE_STORE", self.root.join("images"))
            .env("PVISOR_CACHE_LOCATION", self.root.join("cache"))
            .env("PVISOR_CACHE_SERVER", "off")
            .env_remove("PVISOR_REQUIRE_ROOT_WAL")
            .stdin(Stdio::null())
            .stdout(File::create(dir.join("stdout"))?)
            .stderr(File::create(dir.join("stderr"))?);
        if self.kernel == "rust-native" {
            cmd.env("PVISOR_REQUIRE_ROOT_WAL", "1");
        }
        let status = OwnedChild::spawn(&mut cmd)?.wait(30)?;
        fs::write(dir.join("status"), status.to_string())?;
        ensure!(status.success(), "{args:?} failed; see {dir:?}");
        Ok(fs::read_to_string(dir.join("stdout"))?.trim().to_owned())
    }

    fn log(&self, id: &str) -> Result<PathBuf> {
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "bad container ID"
        );
        Ok(self
            .root
            .join("store/instances")
            .join(id)
            .join("stdout.log"))
    }

    fn launch(&mut self, name: &str, options: &[&str]) -> Result<PathBuf> {
        let mut args = vec![
            "run",
            "-d",
            "--name",
            name,
            "--network",
            "none",
            "--cpus",
            "1",
            "--memory",
            "256m",
        ];
        args.extend_from_slice(options);
        args.push("memory:local");
        let id = self.cli(&args)?;
        let log = self.log(&id)?;
        wait_for(&log, "base")?;
        Ok(log)
    }

    fn guests(&mut self, fork: bool, pool: Option<&Path>, group: &Path) -> Result<Vec<PathBuf>> {
        let mut options = Vec::new();
        if let Some(path) = pool {
            options.extend(["--memory-pool", path.to_str().context("pool path")?]);
        }
        if !fork {
            return NAMES
                .iter()
                .map(|name| self.launch(name, &options))
                .collect();
        }
        self.launch("source", &["--branchable"])?;
        let leaves = NAMES.map(|name| group.join(name));
        let mut args = vec!["container", "branch", "source"];
        for leaf in &leaves {
            fs::create_dir(leaf)?;
            args.extend(["--pressure-cgroup", leaf.to_str().context("leaf path")?]);
        }
        args.extend(options);
        args.push("--names");
        args.extend(NAMES);
        self.cli(&args)?;
        self.cli(&["rm", "-f", "source"])?;
        NAMES
            .iter()
            .map(|name| {
                let info: Value =
                    serde_json::from_str(&self.cli(&["container", "inspect", name])?)?;
                self.log(info[0]["Id"].as_str().context("fork ID")?)
            })
            .collect()
    }

    fn barrier(&mut self, logs: &[PathBuf], step: &str, result: &mut Value) -> Result<()> {
        for (i, name) in NAMES.iter().enumerate() {
            let token = format!("{step}-{}", i + 1);
            self.cli(&["exec", name, "/probe", &token])?;
            wait_for(&logs[i], &token)?;
            result["checks"].as_array_mut().unwrap().push(json!(token));
        }
        Ok(())
    }
}

fn wait_for(log: &Path, token: &str) -> Result<()> {
    let marker = format!("UKSM-COW {token}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(log)?.lines().any(|line| line == marker) {
        ensure!(Instant::now() < deadline, "missing {marker} in {log:?}");
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn vmm_pids(group: &Path) -> Result<Vec<u32>> {
    let mut pids = Vec::new();
    for pid in group_pids(group)? {
        let args = fs::read(format!("/proc/{pid}/cmdline"))?;
        if args.split(|&b| b == 0).nth(1) == Some(b"--pvisor-internal-docker-vm") {
            pids.push(pid);
        }
    }
    ensure!(
        pids.len() == NAMES.len(),
        "expected four live VMMs: {pids:?}"
    );
    Ok(pids)
}

// MAP_PRIVATE may already have faulted a private page. Matching slots are
// evidence of common backing, not a count of resident or saved bytes.
fn backing(pids: &[u32], fork: bool, pooled: bool) -> Result<Value> {
    let mut base = BTreeSet::new();
    let mut slots = BTreeMap::new();
    for &pid in pids {
        let mut local = BTreeSet::new();
        let mut restored = false;
        for map in mappings(pid)? {
            if map.path.contains("memfd:pvisor-live-fork") {
                base.insert((map.device, map.inode));
                restored = true;
            }
            if map.path.contains("memfd:pvisor-shared-ram") {
                for delta in (0..map.high - map.low).step_by(4096) {
                    local.insert((map.device, map.inode, map.offset + delta));
                }
            }
        }
        ensure!(restored == fork, "unexpected fork mapping for {pid}");
        for slot in local {
            *slots.entry(slot).or_insert(0usize) += 1;
        }
    }
    ensure!(!fork || base.len() == 1, "unshared fork baseline");
    ensure!(pooled || slots.is_empty(), "unexpected pool mapping");
    Ok(json!({"base":base,"pool_slots":slots.len(),
        "cross_vm_slots":slots.values().filter(|&&count| count > 1).count()}))
}

pub(super) fn worker(cfg: &Value) -> Result<()> {
    let root = Path::new(cfg["root"].as_str().context("condition root")?);
    let inputs = Path::new(cfg["inputs"].as_str().context("inputs")?);
    let arm = cfg["arm"].as_str().context("arm")?;
    let kernel = cfg["kernel"].as_str().context("guest kernel")?;
    let group = own_group()?;
    let mut product = Product {
        root,
        inputs,
        kernel,
        calls: 0,
    };
    let mut result = json!({
        "condition": cfg, "checks": [], "phases": [], "exits": [],
        "kernel_before": state()?, "before": snapshot(&group, "before", &[], true)?
    });
    let tree = root.join("context/tree");
    for sub in ["dev", "proc", "sys", "etc", "run", "tmp"] {
        fs::create_dir_all(tree.join(sub))?;
    }
    fs::copy(inputs.join("guest"), tree.join("probe"))?;
    fs::write(
        root.join("context/Dockerfile"),
        "FROM scratch\nCOPY tree/ /\nENTRYPOINT [\"/probe\"]\n",
    )?;
    product.cli(&[
        "build",
        "--network",
        "none",
        "-t",
        "memory:local",
        "context",
    ])?;
    let mut pool = arm
        .ends_with("-uksm")
        .then(|| start_pool(root, &inputs.join("pvisor-daemon"), "physical"))
        .transpose()?;
    result["pool_pid"] = json!(pool.as_ref().map(|(child, _)| child.0.id()));
    let logs = product.guests(
        arm.starts_with("cow"),
        pool.as_ref().map(|(_, p)| p.as_path()),
        &group,
    )?;
    product.barrier(&logs, "start", &mut result)?;
    let pids = vmm_pids(&group)?;
    let mut origin = now();
    result["all_ready_ns"] = json!(origin);
    for name in CURVE_PHASES {
        match name {
            "readback" => product.barrier(&logs, "read", &mut result)?,
            "cow-25" => product.barrier(&logs, "quarter", &mut result)?,
            "cow-100" => {
                product.barrier(&logs, "full", &mut result)?;
                origin = now();
                result["post_write_origin_ns"] = json!(origin);
            }
            _ => {
                let seconds = name.rsplit('-').next().unwrap().parse::<u64>()?;
                thread::sleep(Duration::from_nanos(
                    (origin + seconds * 1_000_000_000).saturating_sub(now()),
                ));
            }
        }
        phase(root, &mut result, &group, name, &pids)?;
        if name == "idle-60" {
            result["backing"] = backing(&pids, arm.starts_with("cow"), pool.is_some())?;
        }
    }
    product.barrier(&logs, "verify", &mut result)?;
    for name in NAMES {
        let code = product.cli(&["wait", name])?;
        ensure!(code == "0", "{name} exited {code}");
        result["exits"].as_array_mut().unwrap().push(json!(code));
        product.cli(&["rm", name])?;
    }
    if let Some((child, _)) = &mut pool {
        ensure!(child.running()?, "physical pool exited early");
        child.kill_and_wait()?;
    }
    result["after"] = snapshot(&group, "after", &[], true)?;
    ensure!(
        group_pids(&group)? == [std::process::id()],
        "unreaped product process"
    );
    result["status"] = json!("passed");
    save(&root.join("worker.json"), &result)
}

pub(super) fn validate(raw: &Value, cfg: &Value) -> Result<()> {
    let expected: Vec<_> = ["start", "read", "quarter", "full", "verify"]
        .into_iter()
        .flat_map(|step| (1..=4).map(move |id| format!("{step}-{id}")))
        .collect();
    ensure!(
        raw["checks"] == json!(expected) && raw["exits"] == json!(["0", "0", "0", "0"]),
        "incomplete guest verification"
    );
    let pooled = cfg["arm"].as_str().context("arm")?.ends_with("-uksm");
    ensure!(
        raw["backing"]["cross_vm_slots"].is_u64(),
        "missing backing audit"
    );
    ensure!(
        pooled == raw["pool_pid"].is_u64(),
        "pool configuration mismatch"
    );
    if pooled {
        for row in raw["phases"].as_array().context("phases")? {
            ensure!(
                row["processes"]
                    .as_array()
                    .context("processes")?
                    .iter()
                    .any(|p| p["pid"] == raw["pool_pid"] && p["pss_bytes"].is_u64()),
                "missing physical pool"
            );
        }
    }
    Ok(())
}

fn write_curves(path: &Path, rows: &[Value]) -> Result<()> {
    let mut output = File::create(path)?;
    writeln!(
        output,
        "kernel,arm,phase,elapsed_ns,charged_bytes,pss_bytes,cpu_usec"
    )?;
    for row in rows {
        let raw = &row["raw"];
        let start = raw["all_ready_ns"].as_u64().context("ready clock")?;
        let phases = raw["phases"].as_array().context("phase data")?;
        let mut first = None;
        for phase in phases {
            let elapsed = phase["monotonic_ns"]
                .as_u64()
                .context("phase clock")?
                .checked_sub(start)
                .context("phase before ready")?;
            let cpu = *numbers(phase["counters"]["cpu.stat"].as_str().context("cpu.stat")?)
                .get("usage_usec")
                .context("CPU usage")?;
            let charged = phase["counters"]["memory.current"]
                .as_str()
                .context("memory.current")?
                .parse::<u64>()?;
            let pss = phase["processes"]
                .as_array()
                .context("processes")?
                .iter()
                .filter_map(|p| p["pss_bytes"].as_u64())
                .sum::<u64>();
            writeln!(
                output,
                "{},{},{},{elapsed},{charged},{pss},{}",
                row["pattern"].as_str().context("kernel")?,
                row["arm"].as_str().context("arm")?,
                phase["name"].as_str().context("phase")?,
                cpu.checked_sub(*first.get_or_insert(cpu))
                    .context("CPU counter regressed")?
            )?;
        }
    }
    Ok(())
}

pub(super) fn round(cfg: &Config, root: &Path, index: u64) -> Result<f64> {
    let kernel = cfg.metric.split('/').next().unwrap();
    for name in ["pvisor", "pvisor-daemon", "guest"] {
        ensure!(cfg.inputs.join(name).is_file(), "missing prepared {name}");
    }
    let mut arms = UKSM_ARMS;
    Rng(cfg.seed.wrapping_add(index)).shuffle(&mut arms);
    save(&root.join("order.json"), &arms)?;
    let initial = state()?;
    let mut rows = Vec::new();
    for (i, arm) in arms.into_iter().enumerate() {
        eprintln!("UKSM/CoW round {index}: {kernel} {arm} ({}/4)", i + 1);
        let raw = execution(
            json!({"experiment":"uksm_cow","root":root.join(i.to_string()),
            "inputs":cfg.inputs,"arm":arm,"kernel":kernel}),
        )?;
        stable(&initial, &raw["kernel_before"])?;
        rows.push(json!({"pattern":kernel,"arm":arm,"raw":raw}));
        save(&root.join("samples.json"), &rows)?;
    }
    write_curves(&root.join("curves.csv"), &rows)?;
    let delta = curve_metric(&rows, &cfg.metric)?;
    if cfg.preflight {
        eprintln!("Preflight verified: {}", root.join("curves.csv").display());
    }
    Ok(delta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_bytes_and_cpu_are_not_lifetime_peaks_or_command_times() {
        let phase = |name: &str, time: u64, cpu: u64, bytes: u64| {
            json!({
                "name":name,"monotonic_ns":time,
                "counters":{"memory.current":bytes.to_string(),"memory.peak":"999","cpu.stat":format!("usage_usec {cpu}")},
                "processes":[{"pss_bytes":3},{"pss_bytes":bytes}]
            })
        };
        let row = |arm: &str, bytes: u64| {
            json!({"pattern":"linux","arm":arm,"raw":{
            "all_ready_ns":10,"phases":[phase("idle-0",11,50,40),phase("idle-60",90,67,bytes)]}})
        };
        let rows = [row("cow-uksm", 30), row("cow", 20)];
        assert_eq!(
            curve_metric(&rows, "linux/cow/cow-uksm/idle-60/charged").unwrap(),
            -10.
        );
        assert_eq!(
            curve_metric(&rows, "linux/cow-uksm/cow/idle-60/pss").unwrap(),
            10.
        );
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("curves.csv");
        write_curves(&file, &rows).unwrap();
        let csv = fs::read_to_string(file).unwrap();
        assert!(csv.contains("linux,cow-uksm,idle-60,80,30,33,17\n"));
        assert!(csv.contains("linux,cow,idle-0,1,40,43,0\n"));
    }

    #[test]
    fn zero_merges_are_valid_but_missing_guests_or_pool_are_not() {
        let cfg = json!({"arm":"cow-uksm"});
        let mut raw = json!({"checks":[],"exits":["0","0","0","0"],"pool_pid":42,
            "backing":{"cross_vm_slots":0},"phases":[{"processes":[{"pid":42,"pss_bytes":1024}]}]});
        for phase in ["start", "read", "quarter", "full", "verify"] {
            for id in 1..=4 {
                raw["checks"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(format!("{phase}-{id}")));
            }
        }
        validate(&raw, &cfg).unwrap();
        let mut missing = raw.clone();
        missing["checks"].as_array_mut().unwrap().pop();
        assert!(validate(&missing, &cfg).is_err());
        raw["phases"][0]["processes"][0]["pid"] = json!(43);
        assert!(validate(&raw, &cfg).is_err());
    }
}
