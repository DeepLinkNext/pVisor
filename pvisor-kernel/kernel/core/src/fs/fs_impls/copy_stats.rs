// SPDX-License-Identifier: MPL-2.0

//! Guest-wide counters. A fork inherits the current values, so use interval deltas.

use core::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

use aster_util::printer::VmPrinter;

use crate::{prelude::*, time::clocks::MonotonicClock};

pub(super) static DATA_BYTES: AtomicU64 = AtomicU64::new(0);
pub(super) static METADATA: AtomicU64 = AtomicU64::new(0);
pub(super) static REQUESTS: AtomicU64 = AtomicU64::new(0);
pub(super) static COPY: Timing = Timing::new();
pub(super) static SYNC: Timing = Timing::new();

pub(super) struct Timing {
    calls: AtomicU64,
    nanos: AtomicU64,
}

impl Timing {
    const fn new() -> Self {
        Self {
            calls: AtomicU64::new(0),
            nanos: AtomicU64::new(0),
        }
    }

    pub(super) fn start(&'static self) -> Sample {
        Sample(self, MonotonicClock::get().read_time())
    }
}

pub(super) struct Sample(&'static Timing, Duration);

impl Drop for Sample {
    fn drop(&mut self) {
        let elapsed = MonotonicClock::get().read_time().saturating_sub(self.1);
        self.0.calls.fetch_add(1, Relaxed);
        self.0.nanos.fetch_add(elapsed.as_nanos() as u64, Relaxed);
    }
}

pub(super) fn print(printer: &mut VmPrinter) -> Result<()> {
    for (key, value) in [
        ("copyup_calls", &COPY.calls),
        ("copyup_ns", &COPY.nanos),
        ("copyup_bytes", &DATA_BYTES),
        ("metadata_updates", &METADATA),
        ("wal_sync_calls", &SYNC.calls),
        ("wal_sync_ns", &SYNC.nanos),
        ("wal_sync_requests", &REQUESTS),
    ] {
        writeln!(printer, "pvisor_{} {}", key, value.load(Relaxed))?;
    }
    Ok(())
}
