//! Opt-in aggregate filesystem profiling. Nested spans are inclusive and must
//! not be summed. Disabled profiles do not read clocks, lock, or allocate per
//! operation. No filenames or file contents are recorded.
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io::{self, Write},
    os::fd::AsRawFd,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

// Virtio console duplicates can put the shared stderr pipe in nonblocking mode.
// Resume partial writes under the same lock, but never wait indefinitely for a reader.
fn write_record(output: &mut (impl Write + AsRawFd), mut bytes: &[u8]) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(250);
    while !bytes.is_empty() {
        match output.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut fd = libc::pollfd {
                    fd: output.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let timeout = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis();
                // SAFETY: output owns the descriptor and fd is a live one-element array.
                let ready = unsafe { libc::poll(&mut fd, 1, timeout as i32) };
                if ready < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                } else if ready == 0 {
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            Err(error) => return Err(error),
        }
        if !bytes.is_empty() && Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
    }
    Ok(())
}

/// Emit a synchronous diagnostic ioctl record. Report incomplete writes to the caller.
pub fn emit_phase(record: &serde_json::Value) -> io::Result<()> {
    let line = format!("pvisor-fs-profile-phase {record}\n");
    write_record(&mut io::stderr().lock(), line.as_bytes())
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Measurement {
    pub calls: u64,
    pub total_ns: u64,
    /// Largest completed span; inclusive, like total_ns.
    pub max_ns: u64,
    /// Counts in <=1 ms, <=10 ms, <=100 ms, <=1 s, >1 s buckets.
    /// These are cumulative counts, not percentile estimates.
    pub latency_buckets: [u64; 5],
    pub units: u64,
}

impl Measurement {
    fn observe_ns(&mut self, elapsed: u64) {
        const LIMITS_NS: [u64; 4] = [1_000_000, 10_000_000, 100_000_000, 1_000_000_000];
        self.calls = self.calls.saturating_add(1);
        self.total_ns = self.total_ns.saturating_add(elapsed);
        self.max_ns = self.max_ns.max(elapsed);
        let bucket = LIMITS_NS.partition_point(|limit| elapsed > *limit);
        self.latency_buckets[bucket] = self.latency_buckets[bucket].saturating_add(1);
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ProfileReport {
    pub schema: u32,
    pub pid: u32,
    pub component: String,
    pub instance: u64,
    pub inclusive_spans: bool,
    /// Periodic records are cumulative checkpoints, not a completed run.
    pub final_record: bool,
    pub measurements: BTreeMap<String, Measurement>,
}

#[derive(Debug)]
struct State {
    component: String,
    instance: u64,
    emit_on_drop: bool,
    measurements: Mutex<BTreeMap<&'static str, Measurement>>,
    last_emission: Mutex<Instant>,
}
impl State {
    fn report(&self) -> ProfileReport {
        ProfileReport {
            schema: 2,
            pid: std::process::id(),
            component: self.component.clone(),
            instance: self.instance,
            inclusive_spans: true,
            final_record: false,
            measurements: self
                .measurements
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .map(|(k, v)| ((*k).into(), v.clone()))
                .collect(),
        }
    }

    fn emit(&self, final_record: bool) {
        let mut report = self.report();
        report.final_record = final_record;
        if let Ok(json) = serde_json::to_string(&report) {
            let line = format!("pvisor-fs-profile {json}\n");
            let _ = write_record(&mut io::stderr().lock(), line.as_bytes());
        }
    }

    fn register(&self) {
        let registration = serde_json::json!({
            "schema": 1,
            "pid": std::process::id(),
            "component": self.component,
            "instance": self.instance,
        });
        let line = format!("pvisor-fs-profile-start {registration}\n");
        let _ = write_record(&mut io::stderr().lock(), line.as_bytes());
    }
}
impl Drop for State {
    fn drop(&mut self) {
        if self.emit_on_drop {
            self.emit(true);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Profile(Option<Arc<State>>);
impl Profile {
    pub fn from_env(component: &str) -> Self {
        if std::env::var("PVISOR_FS_PROFILE").as_deref() == Ok("1") {
            Self::configured(component, true)
        } else {
            Self::default()
        }
    }
    /// Explicit opt-in for deterministic tests and benchmarks. Does not log.
    pub fn enabled(component: &str) -> Self {
        Self::configured(component, false)
    }
    fn configured(component: &str, emit_on_drop: bool) -> Self {
        let state = Arc::new(State {
            component: component.into(),
            instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            emit_on_drop,
            measurements: Mutex::new(BTreeMap::new()),
            last_emission: Mutex::new(Instant::now()),
        });
        if emit_on_drop {
            state.register();
        }
        Self(Some(state))
    }
    pub fn report(&self) -> Option<ProfileReport> {
        self.0.as_ref().map(|s| s.report())
    }
    pub fn span(&self, label: &'static str) -> Span<'_> {
        Span {
            profile: self,
            label,
            started: self.0.as_ref().map(|_| Instant::now()),
        }
    }
    /// Diagnostic timestamp for an asynchronous stage. Disabled profiling
    /// performs no clock read.
    pub fn timestamp(&self) -> Option<Instant> {
        self.0.as_ref().map(|_| Instant::now())
    }

    /// Record a stage that started on another thread or at queue admission.
    pub fn record_since(&self, label: &'static str, started: Option<Instant>) {
        drop(Span {
            profile: self,
            label,
            started,
        });
    }

    pub fn add(&self, label: &'static str, units: u64) {
        if let Some(state) = &self.0 {
            let mut measurements = state.measurements.lock().unwrap_or_else(|p| p.into_inner());
            let value = measurements.entry(label).or_default();
            value.units = value.units.saturating_add(units);
        }
    }

    /// Emit a cumulative checkpoint when explicitly requested, e.g. at freeze.
    pub fn emit_checkpoint(&self) {
        if let Some(state) = &self.0
            && state.emit_on_drop
        {
            state.emit(false);
        }
    }
}
pub struct Span<'a> {
    profile: &'a Profile,
    label: &'static str,
    started: Option<Instant>,
}
impl Drop for Span<'_> {
    fn drop(&mut self) {
        if let (Some(state), Some(started)) = (&self.profile.0, self.started) {
            let elapsed = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            let mut measurements = state.measurements.lock().unwrap_or_else(|p| p.into_inner());
            let value = measurements.entry(self.label).or_default();
            value.observe_ns(elapsed);
            drop(measurements);
            // VMM shutdown can use _exit, bypassing destructors. Periodic
            // cumulative records retain evidence without logging every request.
            if state.emit_on_drop {
                let mut last = state
                    .last_emission
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if last.elapsed() >= Duration::from_millis(250) {
                    *last = Instant::now();
                    drop(last);
                    state.emit(false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[test]
    fn stalled_diagnostic_reader_cannot_wedge_a_worker() {
        let (_reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        let block = [0u8; 16384];
        loop {
            match writer.write(&block) {
                Ok(0) => panic!("closed stream"),
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(
            write_record(&mut writer, b"profile\n").unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn nonblocking_records_resume_without_repeating_a_prefix() {
        use std::{io::Read, os::unix::net::UnixStream};
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        let payload = (0..(1 << 20)).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        let drain = std::thread::spawn(move || {
            let mut received = Vec::new();
            reader.read_to_end(&mut received).unwrap();
            received
        });
        write_record(&mut writer, &payload).unwrap();
        drop(writer);
        assert_eq!(drain.join().unwrap(), payload);
    }

    #[rstest]
    #[case::zero(0, 0)]
    #[case::one_ms(1_000_000, 0)]
    #[case::above_one_ms(1_000_001, 1)]
    #[case::ten_ms(10_000_000, 1)]
    #[case::above_ten_ms(10_000_001, 2)]
    #[case::hundred_ms(100_000_000, 2)]
    #[case::above_hundred_ms(100_000_001, 3)]
    #[case::one_second(1_000_000_000, 3)]
    #[case::above_one_second(1_000_000_001, 4)]
    #[case::outlier(u64::MAX, 4)]
    fn latency_bucket_selects_exactly_one_interval(#[case] elapsed: u64, #[case] bucket: usize) {
        let mut measurement = Measurement::default();
        measurement.observe_ns(elapsed);
        assert_eq!(measurement.calls, 1);
        assert_eq!(measurement.total_ns, elapsed);
        assert_eq!(measurement.max_ns, elapsed);
        let mut expected = [0; 5];
        expected[bucket] = 1;
        assert_eq!(measurement.latency_buckets, expected);
    }

    #[test]
    fn latency_buckets_preserve_boundaries_and_large_outliers() {
        let durations = [
            0,
            1_000_000,
            1_000_001,
            10_000_000,
            10_000_001,
            100_000_000,
            100_000_001,
            1_000_000_000,
            1_000_000_001,
        ];
        let mut measurement = Measurement::default();
        for duration in durations {
            measurement.observe_ns(duration);
        }
        assert_eq!(measurement.calls, durations.len() as u64);
        assert_eq!(measurement.total_ns, durations.iter().sum::<u64>());
        assert_eq!(measurement.max_ns, 1_000_000_001);
        assert_eq!(measurement.latency_buckets, [2, 2, 2, 2, 1]);
        measurement.observe_ns(u64::MAX);
        assert_eq!(measurement.max_ns, u64::MAX);
        assert_eq!(measurement.total_ns, u64::MAX);
        assert_eq!(measurement.latency_buckets, [2, 2, 2, 2, 2]);
    }

    #[test]
    fn disabled_and_shared_profiles_preserve_counts() {
        let disabled = Profile::default();
        disabled.add("bytes", 7);
        drop(disabled.span("read"));
        assert!(disabled.report().is_none());
        let profile = Profile::enabled("test");
        let clone = profile.clone();
        profile.add("bytes", 7);
        clone.add("bytes", 11);
        drop(profile.span("read"));
        drop(clone.span("read"));
        let report = profile.report().unwrap();
        assert_eq!(report.measurements["bytes"].units, 18);
        assert_eq!(report.measurements["read"].calls, 2);
        assert_eq!(
            report.measurements["read"]
                .latency_buckets
                .iter()
                .sum::<u64>(),
            2
        );
        assert!(report.measurements["read"].max_ns <= report.measurements["read"].total_ns);
        assert_eq!(report.schema, 2);
        assert!(report.inclusive_spans);
    }
}
