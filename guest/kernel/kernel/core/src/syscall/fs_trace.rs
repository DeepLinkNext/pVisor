// SPDX-License-Identifier: MPL-2.0

//! One bounded capture per boot. A first read seals each CPU independently.

use aster_virtio::device::filesystem::device::{RequestEvent, set_request_trace};
use ostd::{
    boot::boot_info,
    cpu::{self, PinCurrentCpu},
    sync::LocalIrqDisabled,
    task::Task,
    util::id_set::Id,
};
use spin::Once;

use crate::{prelude::*, process::posix_thread::AsPosixThread};

// Monotonic ns, FUSE unique, tid, packed (cpu:16, kind:16, detail:32).
type Event = [u64; 4];
struct Buffer {
    events: Vec<Event>,
    dropped: u64,
}

static BUFFERS: Once<Vec<SpinLock<Buffer, LocalIrqDisabled>>> = Once::new();
static SNAPSHOT: Once<Vec<Vec<Event>>> = Once::new();

pub(crate) fn init() {
    if !boot_info()
        .kernel_cmdline
        .split_ascii_whitespace()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "pvisor_fs_trace=1")
    {
        return;
    }
    let n = cpu::num_cpus();
    let capacity = (32768 / n).min(8192);
    BUFFERS.call_once(|| {
        (0..n)
            .map(|_| {
                SpinLock::new(Buffer {
                    events: Vec::with_capacity(capacity),
                    dropped: 0,
                })
            })
            .collect()
    });
    set_request_trace(|id, event| match event {
        RequestEvent::Submit(op) => {
            let tid = Task::current()
                .and_then(|task| task.as_posix_thread().map(|t| t.tid()))
                .unwrap_or(0);
            record(id, tid, 3, op);
        }
        RequestEvent::Complete => record(id, 0, 4, 0),
        RequestEvent::Resume => record(id, 0, 5, 0),
        RequestEvent::Interrupt => record(id, 0, 6, 0),
    });
}

#[inline]
pub(crate) fn switched(task: &Task, incoming: bool) {
    if enabled()
        && let Some(thread) = task.as_posix_thread()
    {
        record(0, thread.tid(), if incoming { 8 } else { 7 }, 0);
    }
}

pub(crate) fn wake(tid: u32, target: cpu::CpuId) {
    record(0, tid, 9, target.into());
}

#[inline]
pub(super) fn enter(tid: u32, nr: u64) {
    record(0, tid, 1, nr.try_into().unwrap_or(u32::MAX));
}

pub(super) fn leave(tid: u32) {
    record(0, tid, 2, 0);
}

#[inline]
pub(crate) fn enabled() -> bool {
    BUFFERS.get().is_some()
}

fn record(id: u64, tid: u32, kind: u16, detail: u32) {
    let guard = ostd::irq::disable_local();
    let cpu = guard.current_cpu().as_usize();
    let mut buf = BUFFERS.get().unwrap()[cpu].lock();
    if buf.events.len() + 1 >= buf.events.capacity() {
        buf.dropped += 1;
        return;
    }
    let tag = ((cpu as u64) << 48) | (u64::from(kind) << 32) | u64::from(detail);
    let ns = aster_time::read_monotonic_time().as_nanos() as u64;
    buf.events.push([ns, id, u64::from(tid), tag]);
}

pub(crate) fn read(mut offset: usize, writer: &mut VmWriter) -> Result<usize> {
    let snapshot = SNAPSHOT.call_once(|| {
        BUFFERS
            .get()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(cpu, buffer)| {
                let mut buf = buffer.lock();
                let mut events = core::mem::take(&mut buf.events);
                events.push([0, buf.dropped, 0, (cpu as u64) << 48]);
                events
            })
            .collect()
    });
    let before = writer.avail();
    for events in snapshot {
        let bytes = events.as_slice().as_bytes();
        if offset >= bytes.len() {
            offset -= bytes.len();
            continue;
        }
        writer
            .write_fallible(&mut VmReader::from(&bytes[offset..]))
            .map_err(|(e, _)| Error::from(e))?;
        offset = 0;
        if writer.avail() == 0 {
            break;
        }
    }
    Ok(before - writer.avail())
}
