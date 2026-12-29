use anyhow::{Context, ensure};
use pvisor::{OverlayHint, RunHandle};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use tokio::time::{Duration, sleep, timeout};

pub(super) const PAGE: usize = 4096;
const MIX: u64 = 0x9e3779b97f4a7c15;

pub(super) fn page(seed: u64, instance: u64, index: usize, random: bool) -> [u8; PAGE] {
    let mut out = [0; PAGE];
    if !random {
        for (i, b) in out.iter_mut().enumerate() {
            *b = (i % 256) as u8;
        }
    } else {
        let mut x =
            seed ^ instance.wrapping_mul(0xd1b54a32d192ed03) ^ (index as u64).wrapping_mul(MIX);
        for word in out.as_chunks_mut::<8>().0 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            word.copy_from_slice(&x.to_le_bytes());
        }
    }
    out
}

pub(super) fn persist(root: &Path, report: &Value) -> anyhow::Result<()> {
    fs::write(
        root.join("raw.json.tmp"),
        serde_json::to_vec_pretty(report)?,
    )?;
    fs::rename(root.join("raw.json.tmp"), root.join("raw.json"))?;
    Ok(())
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) struct Worker {
    pub(super) id: usize,
    pub(super) upper: PathBuf,
    handle: Option<RunHandle>,
    waiter: Option<tokio::task::JoinHandle<Result<pvisor_core::RunResult, pvisor::PVisorError>>>,
    cancellation: tokio_util::sync::CancellationToken,
    startup_heartbeat: u64,
    pub(super) heartbeat: u64,
    reaped: bool,
}

impl Worker {
    pub(super) fn new(
        id: usize,
        upper: PathBuf,
        handle: RunHandle,
        startup_heartbeat: u64,
    ) -> Self {
        let cancellation = handle.execution().cancellation();
        Self {
            id,
            upper,
            handle: Some(handle),
            waiter: None,
            cancellation,
            startup_heartbeat,
            heartbeat: 0,
            reaped: false,
        }
    }

    pub(super) fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub(super) fn handle(&self) -> anyhow::Result<&RunHandle> {
        self.handle.as_ref().context("worker already reaping")
    }

    fn alive(&self) -> bool {
        self.handle
            .as_ref()
            .is_some_and(|h| !h.execution().status().state.is_terminal())
    }

    pub(super) async fn wait_until_ready(&self) -> anyhow::Result<()> {
        timeout(Duration::from_secs(20), async {
            while !heartbeat_advanced(&self.upper, self.startup_heartbeat) {
                ensure!(
                    self.alive(),
                    "VM {} exited before protocol startup",
                    self.id
                );
                sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("guest startup timeout")?
    }

    pub(super) async fn exchange(
        &self,
        req: &Value,
        token: &str,
        digest: &str,
    ) -> anyhow::Result<Value> {
        fs::write(
            self.upper.join("request.host.tmp"),
            serde_json::to_vec(req)?,
        )?;
        fs::rename(
            self.upper.join("request.host.tmp"),
            self.upper.join("request"),
        )?;
        timeout(Duration::from_secs(20), async {
            loop {
                if let Ok(bytes) = fs::read(self.upper.join("ack"))
                    && let Ok(ack) = serde_json::from_slice::<Value>(&bytes)
                    && ack["token"] == token
                {
                    ensure!(
                        ack["digest"] == digest,
                        "VM {} full payload mismatch at {token}: {ack}",
                        self.id
                    );
                    return Ok(ack);
                }
                ensure!(self.alive(), "VM {} exited before {token}", self.id);
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("guest command timeout")?
    }

    pub(super) async fn wait_for_progress(&mut self, previous: u64) -> anyhow::Result<u64> {
        timeout(Duration::from_secs(20), async {
            loop {
                ensure!(self.alive(), "VM {} exited before resume progress", self.id);
                if let Some(n) = heartbeat_value(&self.upper)
                    && n > previous
                {
                    ensure!(
                        n >= self.heartbeat,
                        "VM {} resume heartbeat regressed",
                        self.id
                    );
                    self.heartbeat = n;
                    return Ok(n);
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("guest resume progress timeout")?
    }

    fn begin_wait(&mut self) {
        if let Some(h) = self.handle.take() {
            self.waiter = Some(tokio::spawn(h.wait()));
        }
    }

    pub(super) async fn reap(
        &mut self,
        root: &Path,
        report: &mut Value,
    ) -> anyhow::Result<pvisor_core::RunResult> {
        self.begin_wait();
        // Keep the JoinHandle in Worker if this caller's deadline expires.
        let waited = self.waiter.as_mut().context("already reaped")?.await;
        self.waiter = None;
        let result = waited??;
        self.reaped = true;
        fs::write(
            root.join(format!("guest-{}.stderr", self.id)),
            result.output.stderr.as_deref().unwrap_or_default(),
        )?;
        fs::write(
            root.join(format!("guest-{}.stdout", self.id)),
            result.output.stdout.as_deref().unwrap_or_default(),
        )?;
        report["guests"]
            .as_array_mut()
            .unwrap()
            .push(json!({"instance":self.id,"result":result}));
        Ok(result)
    }
}

pub(super) fn network_profile() -> pvisor::NetworkDriverConfig {
    // Auto installs a VM NIC even for deny policies, which excludes native capture.
    pvisor::NetworkDriverConfig::new(
        pvisor::OverlayNetMode::Off,
        pvisor_core::NetworkConfig {
            mode: pvisor_core::NetworkMode::NoNetwork,
            ..Default::default()
        },
    )
}

fn heartbeat_value(upper: &Path) -> Option<u64> {
    fs::read_to_string(upper.join("heartbeat"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
}

pub(super) fn heartbeat_advanced(upper: &Path, previous: u64) -> bool {
    heartbeat_value(upper).is_some_and(|n| n > previous)
}

pub(super) fn ack_heartbeat(ack: &Value, previous: u64) -> anyhow::Result<u64> {
    // A command can finish within one heartbeat tick. Liveness is checked separately.
    let n = ack["heartbeat"].as_u64().context("missing heartbeat")?;
    ensure!(
        n >= previous,
        "guest heartbeat regressed from {previous}: {ack}"
    );
    Ok(n)
}

pub(super) fn protocol_upper(overlay: &OverlayHint) -> anyhow::Result<PathBuf> {
    // Restore projects its writable upper independently of the metadata stage.
    overlay
        .upper_dir
        .clone()
        .or_else(|| overlay.stage_dir.as_ref().map(|stage| stage.join("upper")))
        .context("workspace overlay has neither an explicit upper nor a stage")
}

pub(super) fn evidence_file(path: &Path) -> Value {
    match fs::read_to_string(path) {
        Ok(s) => json!({"raw":s}),
        Err(e) => json!({"error":e.to_string()}),
    }
}

pub(super) fn cgroup_root() -> anyhow::Result<PathBuf> {
    let membership = fs::read_to_string("/proc/self/cgroup")?;
    let relative = membership
        .lines()
        .find_map(|s| s.strip_prefix("0::"))
        .context("requires cgroup v2")?;
    Ok(Path::new("/sys/fs/cgroup").join(relative.trim_start_matches('/')))
}

pub(super) fn collect_pids(root: &Path, pids: &mut BTreeSet<u32>, errors: &mut Vec<String>) {
    match fs::read_to_string(root.join("cgroup.procs")) {
        Ok(s) => pids.extend(s.lines().filter_map(|s| s.parse::<u32>().ok())),
        Err(e) => errors.push(format!("{}: {e}", root.display())),
    }
    match fs::read_dir(root) {
        Ok(entries) => {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    collect_pids(&entry.path(), pids, errors);
                }
            }
        }
        Err(e) => errors.push(format!("{}: {e}", root.display())),
    }
}

pub(super) fn heartbeats(group: &[Worker]) -> anyhow::Result<Vec<u64>> {
    group
        .iter()
        .map(|w| {
            Ok(fs::read_to_string(w.upper.join("heartbeat"))?
                .trim()
                .parse()?)
        })
        .collect()
}

pub(super) async fn cleanup(
    workers: &mut [Worker],
    root: &Path,
    report: &mut Value,
) -> anyhow::Result<()> {
    for w in workers.iter_mut() {
        if w.handle.is_some() || w.waiter.is_some() {
            w.cancel();
            w.begin_wait();
        }
    }
    timeout(Duration::from_secs(20), async {
        let mut errors = Vec::new();
        for w in workers.iter_mut() {
            if w.waiter.is_some()
                && let Err(e) = w.reap(root, report).await
            {
                errors.push(format!("VM {}: {e:#}", w.id));
            }
        }
        ensure!(
            workers.iter().all(|w| w.reaped),
            "not every owned VM has a terminal reaping receipt; {}",
            errors.join("; ")
        );
        ensure!(errors.is_empty(), "cleanup errors: {}", errors.join("; "));
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
