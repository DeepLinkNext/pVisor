//! Opt-in management of one packed workspace cursor, not the store's main head.
use super::{LsmStage, OverlayCore, Revision, Storage, invalid, pack::Delta};
use std::{
    io,
    sync::{Arc, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

// Only automatic jobs compete for this slot. Foreground writes never wait on it.
static SLOT: Mutex<()> = Mutex::new(());

/// Admission limits for one background merge. Defaults are conservative
/// starting points, not hard OS limits on memory, CPU or I/O.
#[derive(Debug, Clone, Copy)]
pub struct CompactPolicy {
    /// Minimum consecutive delta packs; must be at least two.
    pub depth: usize,
    /// Quiet period after starting, resuming, activity or capture.
    pub idle: Duration,
    /// Interval between retries after resource pressure; at least 100 ms.
    pub retry: Duration,
    /// Maximum one-minute host load as a percentage of online CPUs (1–100).
    pub load_percent: u8,
    /// Minimum host MemAvailable in bytes, excluding the job allowance.
    pub reserve_memory: u64,
    /// Minimum free bytes on the store filesystem, excluding the output allowance.
    pub reserve_disk: u64,
    /// Maximum combined encoded size of input deltas. Excludes the full base.
    pub pack_bytes: usize,
    /// Maximum total stored payload bytes verified, counting aliases separately.
    pub verify_bytes: u64,
    /// Cooperative preparation deadline, checked between packs and files.
    /// Final publication and its syncs cannot be interrupted.
    pub prepare_time: Duration,
}

impl Default for CompactPolicy {
    fn default() -> Self {
        Self {
            depth: 16,
            idle: Duration::from_secs(30),
            retry: Duration::from_secs(15),
            load_percent: 50,
            reserve_memory: 1 << 30,
            reserve_disk: 2 << 30,
            pack_bytes: 4 << 20,
            verify_bytes: 32 << 20,
            prepare_time: Duration::from_millis(250),
        }
    }
}

/// Current state of the managed cursor. A deferred or skipped task never
/// publishes a receipt. A new capture starts a fresh idle period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompactStatus {
    /// Waiting for the workspace to go idle.
    Waiting,
    /// Preparing a merge outside the writer lock.
    Preparing,
    /// Below the depth threshold; no periodic wakeups.
    Shallow,
    /// Another job is running or host resources are insufficient. Retries automatically.
    Deferred,
    /// Size or preparation budget exceeded. No retries until new work or resume.
    OverBudget,
    /// Publication completed. Persist the new cursor and global receipt.
    Published,
    /// Paused by the owner. Foreground captures are still allowed.
    Paused,
    /// Worker stopped on an error. Stop the owner and reopen after uncertain publication.
    Failed(String),
}

struct State {
    store: LsmStage,
    tip: Revision,
    activity: Instant,
    status: CompactStatus,
    stopping: bool,
}

impl State {
    fn touch(&mut self) {
        self.activity = Instant::now();
        if !matches!(
            self.status,
            CompactStatus::Paused | CompactStatus::Failed(_)
        ) {
            self.status = CompactStatus::Waiting;
        }
    }
}

type Shared = Arc<Mutex<State>>;

fn lock(shared: &Shared) -> io::Result<MutexGuard<'_, State>> {
    shared
        .lock()
        .map_err(|_| io::Error::other("stage scheduler poisoned"))
}

/// Single-writer owner with one background thread. Dropping it cancels
/// preparation, joins the thread and closes the store. Keep the stage lease
/// through shutdown. Use `stop` to recover the writer and final cursor.
pub struct AutoCompact {
    shared: Shared,
    worker: Worker,
}

struct Worker {
    shared: Shared,
    handle: Option<JoinHandle<()>>,
}

impl AutoCompact {
    /// Manage `tip` (a full or delta pack) on Linux. Takes ownership of the
    /// writer; on startup failure reopen from the caller's trusted receipt.
    /// Host load and memory probes must be available. Existing heads never move.
    pub fn start(store: LsmStage, tip: Revision, policy: CompactPolicy) -> io::Result<Self> {
        Self::start_with(store, tip, policy, Resources::sample)
    }

    fn start_with(
        store: LsmStage,
        tip: Revision,
        policy: CompactPolicy,
        probe: impl Fn(&LsmStage) -> io::Result<Resources> + Send + 'static,
    ) -> io::Result<Self> {
        store.require_pack(tip)?;
        if store.poisoned
            || policy.depth < 2
            || policy.retry < Duration::from_millis(100)
            || !(1..=100).contains(&policy.load_percent)
            || policy.pack_bytes == 0
            || policy.prepare_time.is_zero()
        {
            return Err(invalid("invalid automatic compaction policy or writer"));
        }
        probe(&store)?;
        let shared = Arc::new(Mutex::new(State {
            store,
            tip,
            activity: Instant::now(),
            status: CompactStatus::Waiting,
            stopping: false,
        }));
        let state = shared.clone();
        let worker = thread::Builder::new()
            .name("stage-compact".into())
            .spawn(move || {
                if let Err(error) = run(&state, policy, probe)
                    && let Ok(mut owner) = lock(&state)
                {
                    owner.status = CompactStatus::Failed(error.to_string());
                }
            })?;
        Ok(Self {
            worker: Worker {
                shared: shared.clone(),
                handle: Some(worker),
            },
            shared,
        })
    }

    /// Snapshot the managed cursor, latest store receipt and status without
    /// resetting the idle timer. Save receipts externally before acknowledging them.
    pub fn snapshot(&self) -> io::Result<(Revision, Revision, CompactStatus)> {
        let owner = lock(&self.shared)?;
        Ok((owner.tip, owner.store.latest(), owner.status.clone()))
    }

    /// Signal foreground activity. Discards any unpublished preparation.
    /// Use `pause` across long operations requiring a fixed cursor.
    pub fn touch(&self) -> io::Result<()> {
        lock(&self.shared)?.touch();
        self.wake();
        Ok(())
    }

    /// Pause until resumed. Waits for publication if it already began.
    pub fn pause(&self) -> io::Result<()> {
        let mut owner = lock(&self.shared)?;
        if !matches!(owner.status, CompactStatus::Failed(_)) {
            owner.status = CompactStatus::Paused;
        }
        Ok(())
    }

    /// Restart the quiet period. Fatal errors require shutdown, not a retry.
    pub fn resume(&self) -> io::Result<()> {
        let mut owner = lock(&self.shared)?;
        if let CompactStatus::Failed(message) = &owner.status {
            return Err(io::Error::other(message.clone()));
        }
        owner.status = CompactStatus::Waiting;
        owner.touch();
        self.wake();
        Ok(())
    }

    /// Capture against the exact managed cursor under `LsmStage::capture_delta`'s
    /// authorization and quiescence requirements. Rejects stale receipts.
    pub fn capture_delta(&self, expected: Revision, core: &OverlayCore) -> io::Result<Revision> {
        let mut owner = lock(&self.shared)?;
        if owner.tip != expected || matches!(owner.status, CompactStatus::Failed(_)) {
            return Err(invalid("stale or failed managed workspace"));
        }
        let result = owner.store.capture_delta(expected, core);
        owner.touch();
        if let Ok(next) = result {
            owner.tip = next;
        } else if owner.store.poisoned {
            owner.status = CompactStatus::Failed("stage writer needs reopen".into());
        }
        self.wake();
        result
    }

    fn wake(&self) {
        if let Some(worker) = &self.worker.handle {
            worker.thread().unpark();
        }
    }

    /// Cancel preparation, join any publication in progress and return the
    /// writer and cursor. On worker failure reopen from the last trusted receipt.
    pub fn stop(mut self) -> io::Result<(LsmStage, Revision)> {
        self.worker.shutdown()?;
        drop(self.worker);
        let owner = Arc::try_unwrap(self.shared)
            .map_err(|_| invalid("worker still alive"))?
            .into_inner()
            .map_err(|_| io::Error::other("stage scheduler poisoned"))?;
        if let CompactStatus::Failed(message) = owner.status {
            return Err(io::Error::other(message));
        }
        Ok((owner.store, owner.tip))
    }
}

impl Worker {
    fn shutdown(&mut self) -> io::Result<()> {
        if let Some(worker) = self.handle.take() {
            self.shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stopping = true;
            worker.thread().unpark();
            worker
                .join()
                .map_err(|_| io::Error::other("stage worker panicked"))?;
        }
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

struct Resources {
    load_percent: f64,
    memory: u64,
    disk: u64,
}

impl Resources {
    fn sample(store: &LsmStage) -> io::Result<Self> {
        if !cfg!(target_os = "linux") {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let load = std::fs::read_to_string("/proc/loadavg")?
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or_else(|| invalid("invalid host load"))?;
        let memory = std::fs::read_to_string("/proc/meminfo")?
            .lines()
            .find_map(|line| line.strip_prefix("MemAvailable:"))
            .and_then(|s| s.trim().strip_suffix(" kB"))
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|kb| kb.checked_mul(1024))
            .ok_or_else(|| invalid("invalid available memory"))?;
        // /proc/loadavg covers the host, not this thread's affinity mask.
        // SAFETY: sysconf takes a scalar selector and no pointers.
        let cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
        if cpus <= 0 {
            return Err(invalid("unknown online CPU count"));
        }
        Ok(Self {
            load_percent: load * 100.0 / cpus as f64,
            memory,
            disk: store.storage.available_space()?,
        })
    }

    fn admits(&self, policy: CompactPolicy, input: u64) -> bool {
        // Allow for decoded keys, metadata, output mapping and one verified file.
        let working = input
            .saturating_mul(8)
            .saturating_add(policy.verify_bytes.min(super::MAX_BYTES as u64));
        self.load_percent <= f64::from(policy.load_percent)
            && self.memory >= policy.reserve_memory.saturating_add(working)
            && self.disk
                >= policy
                    .reserve_disk
                    .saturating_add(input)
                    .saturating_add(64 << 10)
    }
}

fn run(
    shared: &Shared,
    policy: CompactPolicy,
    probe: impl Fn(&LsmStage) -> io::Result<Resources>,
) -> io::Result<()> {
    loop {
        let delay = {
            let owner = lock(shared)?;
            if owner.stopping {
                return Ok(());
            }
            match owner.status {
                CompactStatus::Waiting => {
                    Some(policy.idle.saturating_sub(owner.activity.elapsed()))
                }
                CompactStatus::Deferred => Some(policy.retry),
                _ => None,
            }
        };
        match delay {
            None => thread::park(),
            Some(d) if !d.is_zero() => thread::park_timeout(d),
            _ => {}
        }
        let mut owner = lock(shared)?;
        if owner.stopping {
            return Ok(());
        }
        if !matches!(
            owner.status,
            CompactStatus::Waiting | CompactStatus::Deferred
        ) || owner.activity.elapsed() < policy.idle
        {
            continue;
        }
        let _slot = match SLOT.try_lock() {
            Ok(slot) => slot,
            Err(std::sync::TryLockError::WouldBlock) => {
                owner.status = CompactStatus::Deferred;
                continue;
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(io::Error::other("stage worker slot poisoned"));
            }
        };
        owner.status = CompactStatus::Preparing;
        drop(owner);
        attempt(shared, policy, &probe)?;
    }
}

fn active(owner: &mut State, tip: Revision, start: Instant, policy: CompactPolicy) -> bool {
    if owner.stopping || owner.tip != tip || owner.status != CompactStatus::Preparing {
        return false;
    }
    if start.elapsed() >= policy.prepare_time {
        owner.status = CompactStatus::OverBudget;
        return false;
    }
    true
}

fn attempt(
    shared: &Shared,
    policy: CompactPolicy,
    probe: impl Fn(&LsmStage) -> io::Result<Resources>,
) -> io::Result<()> {
    let mut owner = lock(shared)?;
    let start = Instant::now();
    let tip = owner.tip;
    let current = |owner: &mut State| active(owner, tip, start, policy);
    if !current(&mut owner) {
        return Ok(());
    }
    let mut base = tip;
    let mut layers = Vec::new();
    let mut input = 0usize;
    loop {
        let pack = owner.store.index.pack(base.number)?;
        let Some(parent) = pack.base else { break };
        input = input.saturating_add(pack.encoded_len());
        if input > policy.pack_bytes {
            owner.status = CompactStatus::OverBudget;
            return Ok(());
        }
        layers.push(pack.clone());
        base = parent;
    }
    if layers.len() < policy.depth {
        owner.status = CompactStatus::Shallow;
        return Ok(());
    }
    if !probe(&owner.store)?.admits(policy, input as u64) {
        owner.status = CompactStatus::Deferred;
        return Ok(());
    }
    let data = owner.store.storage.reader()?;
    drop(owner);

    let mut merged = Delta::default();
    for layer in layers.into_iter().rev() {
        if !current(&mut *lock(shared)?) {
            return Ok(());
        }
        layer.merge(&mut merged)?;
    }
    merged.prune();
    let mut remaining = policy.verify_bytes;
    for extent in merged.entries.values() {
        let Some(left) = remaining.checked_sub(extent.length) else {
            let mut owner = lock(shared)?;
            if current(&mut owner) {
                owner.status = CompactStatus::OverBudget;
            }
            return Ok(());
        };
        remaining = left;
    }
    for extent in merged.entries.values() {
        if !current(&mut *lock(shared)?) {
            return Ok(());
        }
        Storage::payload(&data, extent)?;
    }
    // Cancellation, admission and publication share the cursor lock. Once
    // publication starts it must finish, including the durable WAL handoff.
    let mut owner = lock(shared)?;
    if !current(&mut owner) {
        return Ok(());
    }
    if !probe(&owner.store)?.admits(policy, input as u64) {
        owner.status = CompactStatus::Deferred;
        return Ok(());
    }
    if !current(&mut owner) {
        return Ok(());
    }
    owner.tip = owner.store.publish_delta(base, Some(tip), merged, &[])?;
    owner.status = CompactStatus::Published;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::lsm::{Edit, StagePack};
    use rstest::rstest;
    use std::{
        path::Path,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    fn fixture() -> io::Result<(tempfile::TempDir, LsmStage, Revision, Revision)> {
        let dir = tempfile::tempdir()?;
        let mut store = LsmStage::create(dir.path())?;
        let genesis = store.head();
        let initial = store.commit(&[Edit::Put(Path::new("old"), b"old")])?;
        let base = store.compact_range(genesis, initial)?;
        let lower = dir.path().join("lower");
        let upper = dir.path().join("upper");
        std::fs::create_dir(&lower)?;
        std::fs::create_dir(&upper)?;
        std::fs::write(upper.join(".wh.old"), [])?;
        let core = OverlayCore::open_existing(vec![lower], upper.clone(), None, vec![], None)?;
        let first = store.capture_delta(base, &core)?;
        std::fs::remove_file(upper.join(".wh.old"))?;
        std::fs::write(upper.join("new"), b"new")?;
        let tip = store.capture_delta(first, &core)?;
        Ok((dir, store, base, tip))
    }

    fn ample() -> Resources {
        Resources {
            load_percent: 0.0,
            memory: u64::MAX,
            disk: u64::MAX,
        }
    }

    fn policy() -> CompactPolicy {
        CompactPolicy {
            depth: 2,
            idle: Duration::ZERO,
            retry: Duration::from_millis(100),
            ..Default::default()
        }
    }

    #[rstest]
    #[case::cpu(51.0, u64::MAX, u64::MAX)]
    #[case::memory(1.0, 1 << 30, u64::MAX)]
    #[case::disk(1.0, u64::MAX, 2 << 30)]
    fn protects_reserves(#[case] load_percent: f64, #[case] memory: u64, #[case] disk: u64) {
        assert!(
            !Resources {
                load_percent,
                memory,
                disk
            }
            .admits(policy(), 1024)
        );
    }

    #[rstest]
    #[case::depth(CompactPolicy::default(), CompactStatus::Shallow)]
    #[case::metadata(CompactPolicy {pack_bytes: 1, ..policy()}, CompactStatus::OverBudget)]
    #[case::verification(CompactPolicy {verify_bytes: 2, ..policy()}, CompactStatus::OverBudget)]
    #[case::pressure_before_publish(policy(), CompactStatus::Deferred)]
    fn skips_without_publication(
        #[case] limits: CompactPolicy,
        #[case] expected: CompactStatus,
    ) -> io::Result<()> {
        let (_dir, store, _, tip) = fixture()?;
        let shared = Arc::new(Mutex::new(State {
            store,
            tip,
            activity: Instant::now(),
            status: CompactStatus::Preparing,
            stopping: false,
        }));
        let probes = AtomicUsize::new(0);
        attempt(&shared, limits, |_| {
            let mut sample = ample();
            if probes.fetch_add(1, Ordering::Relaxed) > 0 {
                sample.disk = 0;
            }
            Ok(sample)
        })?;
        let owner = lock(&shared)?;
        assert_eq!(owner.status, expected);
        assert_eq!(owner.store.latest(), tip);
        Ok(())
    }

    fn wait_for(owner: &AutoCompact, status: CompactStatus) -> io::Result<()> {
        let start = Instant::now();
        loop {
            let current = owner.snapshot()?.2;
            if current == status {
                return Ok(());
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "expected {status:?}, got {current:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[rstest]
    fn preparation_loses_authority_on_activity_pause_stop_or_timeout() -> io::Result<()> {
        let (_dir, store, base, tip) = fixture()?;
        let now = Instant::now();
        let mut owner = State {
            store,
            tip,
            activity: now,
            status: CompactStatus::Preparing,
            stopping: false,
        };
        assert!(active(&mut owner, tip, now, policy()));
        assert!(!active(&mut owner, base, now, policy()));
        owner.touch();
        assert!(!active(&mut owner, tip, now, policy()));
        owner.status = CompactStatus::Paused;
        assert!(!active(&mut owner, tip, now, policy()));
        owner.status = CompactStatus::Preparing;
        owner.stopping = true;
        assert!(!active(&mut owner, tip, now, policy()));
        owner.stopping = false;
        assert!(!active(
            &mut owner,
            tip,
            now - policy().prepare_time,
            policy()
        ));
        assert_eq!(owner.status, CompactStatus::OverBudget);
        Ok(())
    }

    #[rstest]
    fn occupied_slot_defers_and_shutdown_cancels_retry() -> io::Result<()> {
        let (_dir, store, _, tip) = fixture()?;
        let _slot = SLOT.lock().unwrap();
        let owner = AutoCompact::start_with(store, tip, policy(), |_| Ok(ample()))?;
        wait_for(&owner, CompactStatus::Deferred)?;
        let (store, head) = owner.stop()?;
        assert_eq!(head, tip);
        assert_eq!(store.latest(), tip);
        Ok(())
    }

    #[rstest]
    fn retries_when_pressure_clears_and_recovers_new_cursor() -> io::Result<()> {
        let (dir, store, base, tip) = fixture()?;
        let busy = Arc::new(AtomicBool::new(true));
        let flag = busy.clone();
        let owner = AutoCompact::start_with(store, tip, policy(), move |_| {
            let mut sample = ample();
            if flag.load(Ordering::Relaxed) {
                sample.load_percent = 99.0;
            }
            Ok(sample)
        })?;
        wait_for(&owner, CompactStatus::Deferred)?;
        assert_eq!(owner.snapshot()?.1, tip);
        busy.store(false, Ordering::Relaxed);
        wait_for(&owner, CompactStatus::Published)?;
        let (store, merged) = owner.stop()?;
        assert_eq!(merged.number(), tip.number() + 1);
        assert_eq!(store.baseline_range(merged)?, Some((base, tip)));
        assert!(store.diff(merged, tip)?.is_empty());
        drop(store);
        let store = LsmStage::open(dir.path(), merged)?;
        assert_eq!(store.latest(), merged);
        let pack = StagePack::open(dir.path(), merged)?;
        assert_eq!(pack.read(Path::new("old"))?, None);
        assert_eq!(pack.read(Path::new("new"))?.unwrap(), b"new");
        Ok(())
    }
}
