// SPDX-License-Identifier: MPL-2.0

//! Bounded ownership transfer of free buddy blocks to a page reporter.

use ostd::{
    cpu::PinCurrentCpu,
    irq,
    mm::Paddr,
    sync::{LocalIrqDisabled, SpinLock},
};

use super::{TOTAL_FREE_SIZE, chunk::BuddyOrder, pools};

pub(super) const REPORT_ORDER: BuddyOrder = 9;
/// The size and physical alignment of one reported block.
pub const REPORT_BYTES: usize = 2 << 20;

// No heap allocation or task wakeups while a pool lock is held. Count
// producers and the in-flight descriptor as well as queued blocks.
const CAPACITY: usize = 24;
type Notifier = fn(&irq::DisabledLocalIrqGuard);
struct Pending {
    notify: Option<Notifier>,
    limit: usize,
    reserved: usize,
    head: usize,
    len: usize,
    blocks: [Paddr; CAPACITY],
}
static PENDING: SpinLock<Pending, LocalIrqDisabled> = SpinLock::new(Pending {
    notify: None,
    limit: 0,
    reserved: 0,
    head: 0,
    len: 0,
    blocks: [0; CAPACITY],
});

/// Enables free-block collection. Call once, from the single reporting worker.
///
/// `notify` runs on the frame-free path with IRQs disabled and possibly with the
/// heap locked. It must only queue deferred work, not wake tasks or use the heap.
/// Use a bounded backlog for bursty frees in live-fork guests. The device
/// still receives only one descriptor at a time.
pub fn enable(notify: Notifier, backlog: bool) {
    let mut queue = PENDING.lock();
    assert!(queue.notify.is_none());
    queue.notify = Some(notify);
    queue.limit = if backlog { CAPACITY } else { 1 };
}

pub(super) fn try_reserve() -> bool {
    let mut queue = PENDING.lock();
    if queue.reserved == queue.limit {
        return false;
    }
    let free = super::load_total_free_size();
    // Preserve the original single-slot threshold on small guests. Count
    // pending producers too, even before they debit the per-CPU counters.
    if free < 4 * REPORT_BYTES
        || (queue.reserved != 0 && (queue.reserved + 1) * REPORT_BYTES > free / 12)
    {
        return false;
    }
    queue.reserved += 1;
    true
}

pub(super) fn publish(guard: &irq::DisabledLocalIrqGuard, address: Paddr) {
    TOTAL_FREE_SIZE.sub(guard.current_cpu(), REPORT_BYTES);
    let mut queue = PENDING.lock();
    let tail = (queue.head + queue.len) % CAPACITY;
    queue.blocks[tail] = address;
    queue.len += 1;
    if queue.len == 1 {
        let notify = queue.notify.unwrap();
        drop(queue);
        notify(guard);
    }
}

/// A removed buddy block that the allocator cannot reuse until this token is dropped.
///
/// The reporter must retain it until the device returns the descriptor.
pub struct ReservedBlock(Paddr);

impl ReservedBlock {
    /// Returns the start GPA of the reserved block.
    pub fn address(&self) -> Paddr {
        self.0
    }
}

impl Drop for ReservedBlock {
    fn drop(&mut self) {
        let guard = irq::disable_local();
        TOTAL_FREE_SIZE.add(guard.current_cpu(), REPORT_BYTES);
        pools::return_report(&guard, self.0, REPORT_BYTES);
        PENDING.lock().reserved -= 1;
    }
}

/// Takes a pending block without sleeping. Only the reporting worker calls this.
pub fn take_block() -> Option<ReservedBlock> {
    let mut queue = PENDING.lock();
    if queue.len == 0 {
        return None;
    }
    let address = queue.blocks[queue.head];
    queue.head = (queue.head + 1) % CAPACITY;
    queue.len -= 1;
    Some(ReservedBlock(address))
}
