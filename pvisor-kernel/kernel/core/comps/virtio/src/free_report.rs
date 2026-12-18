// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicBool, Ordering};

use aster_softirq::Taskless;
use osdk_frame_allocator::free_report::{self, ReservedBlock};
use ostd::{
    mm::{Daddr, HasDaddr},
    sync::{Mutex, WaitQueue},
};
use spin::Once;

use crate::{
    device::VirtioDeviceError, dma_buf::DmaBuf, queue::VirtQueue, transport::DeviceTransport,
};

pub(super) const REPORTING: u64 = 1 << 5;
const REPORT_QUEUE: u16 = 4;
static ENABLED: AtomicBool = AtomicBool::new(false);
aster_cmdline::define_flag_param!("pvisor_free_page_reporting", ENABLED);
static WAL_FORK: AtomicBool = AtomicBool::new(false);
aster_cmdline::define_flag_param!("pvisor_wal_fork", WAL_FORK);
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
    let queue = VirtQueue::new(REPORT_QUEUE, 1, transport.as_mut())?;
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
/// The selector must wait on the supplied queue and return an exclusively
/// reserved block. Only one selector may consume allocator reservations.
pub fn run_free_page_reporting(mut next: impl FnMut(&WaitQueue) -> ReservedBlock) {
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
        WAL_FORK.load(Ordering::Relaxed),
    );
    loop {
        let block = next(&REPORT_READY);
        let token = {
            let mut device = device.lock();
            let queue = &mut device.1;
            let token = queue.add_output_bufs(&[&ReportBuffer(&block)]).unwrap();
            queue.notify();
            token
        };
        let returned = COMPLETED.wait_until(|| device.lock().1.pop_used().ok());
        assert_eq!(returned.0, token);
        drop(block);
    }
}

struct ReportBuffer<'a>(&'a ReservedBlock);

impl HasDaddr for ReportBuffer<'_> {
    fn daddr(&self) -> Daddr {
        // pVisor VirtIO-MMIO without ACCESS_PLATFORM uses guest physical addresses.
        self.0.address()
    }
}

impl DmaBuf for ReportBuffer<'_> {
    fn len(&self) -> usize {
        self.0.bytes()
    }
}
