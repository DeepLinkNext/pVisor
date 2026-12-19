// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicBool, Ordering};

use aster_softirq::Taskless;
use osdk_frame_allocator::free_report::{self, ReservedBlock};
use ostd::{
    mm::{Daddr, HasDaddr},
    sync::{Mutex, WaitQueue},
};
use smallvec::SmallVec;
use spin::Once;

use crate::{
    device::VirtioDeviceError, dma_buf::DmaBuf, queue::VirtQueue, transport::DeviceTransport,
};

pub(super) const REPORTING: u64 = 1 << 5;
// Up to 2 MiB of idle blocks per request, with no heap allocation.
const BATCH: usize = 8;
const REPORT_QUEUE: u16 = 4;
static ENABLED: AtomicBool = AtomicBool::new(false);
aster_cmdline::define_flag_param!("pvisor_free_page_reporting", ENABLED);
static WAL_WINDOW: AtomicBool = AtomicBool::new(false);
aster_cmdline::define_flag_param!("pvisor_wal_window", WAL_WINDOW);
static DEVICE: Once<Mutex<(DeviceTransport, VirtQueue)>> = Once::new();
static REPORT_READY: WaitQueue = WaitQueue::new();
static REPORT_WAKE: Once<Arc<Taskless>> = Once::new();
static COMPLETED: WaitQueue = WaitQueue::new();

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(super) fn init(mut transport: DeviceTransport, selected: u64) -> Result<(), VirtioDeviceError> {
    if selected & REPORTING == 0
        || selected & (crate::Feature::ACCESS_PLATFORM.bits() | crate::Feature::RING_PACKED.bits())
            != 0
        || transport.is_legacy_version()
        || transport.device_config_mem().is_none()
        || DEVICE.get().is_some()
    {
        return Err(VirtioDeviceError::UnsupportedConfig);
    }
    let queue = VirtQueue::new(
        REPORT_QUEUE,
        if WAL_WINDOW.load(Ordering::Relaxed) {
            BATCH as u16
        } else {
            1
        },
        transport.as_mut(),
    )?;
    transport.register_queue_callback(
        REPORT_QUEUE,
        Box::new(|_| {
            COMPLETED.wake_one();
        }),
        false,
    )?;
    transport.finish_init();
    DEVICE.call_once(|| Mutex::new((transport, queue)));
    Ok(())
}

/// Indicates that a compatible reporting queue was negotiated.
pub fn has_free_page_reporter() -> bool {
    DEVICE.get().is_some()
}

/// Runs the sole reporter after scheduler initialization.
///
/// The sole selector waits for the first reservation. With blocks already
/// held, it must return immediately if no further idle block is available.
pub fn run_free_page_reporting(mut next: impl FnMut(&WaitQueue, usize) -> Option<ReservedBlock>) {
    let Some(device) = DEVICE.get() else {
        return;
    };
    REPORT_WAKE.call_once(|| {
        Taskless::new(|| {
            REPORT_READY.wake_one();
        })
    });
    free_report::enable(
        |_guard| {
            REPORT_WAKE.get().unwrap().schedule_urgent();
            // A tickless CPU may have no imminent interrupt to drain the softirq.
            #[cfg(target_arch = "x86_64")]
            ostd::smp::kick_local(_guard);
        },
        WAL_WINDOW.load(Ordering::Relaxed),
    );
    loop {
        let Some(first) = next(&REPORT_READY, 0) else {
            continue;
        };
        let idle = first.bytes() < free_report::REPORT_BYTES;
        let mut batch = SmallVec::<[ReportBuffer; BATCH]>::new();
        batch.push(ReportBuffer(first));
        while idle && batch.len() < BATCH {
            let Some(block) = next(&REPORT_READY, batch.len()) else {
                break;
            };
            batch.push(ReportBuffer(block));
        }
        let outputs: SmallVec<[&ReportBuffer; BATCH]> = batch.iter().collect();
        let token = {
            let mut device = device.lock();
            let queue = &mut device.1;
            let token = queue.add_output_bufs(&outputs[..]).unwrap();
            queue.notify();
            token
        };
        let returned = COMPLETED.wait_until(|| device.lock().1.pop_used().ok());
        assert_eq!(returned.0, token);
        // Keep every reservation until the entire chain is returned.
        drop(outputs);
        drop(batch);
    }
}

struct ReportBuffer(ReservedBlock);

impl HasDaddr for ReportBuffer {
    fn daddr(&self) -> Daddr {
        // pVisor VirtIO-MMIO without ACCESS_PLATFORM uses guest physical addresses.
        self.0.address()
    }
}

impl DmaBuf for ReportBuffer {
    fn len(&self) -> usize {
        self.0.bytes()
    }
}
