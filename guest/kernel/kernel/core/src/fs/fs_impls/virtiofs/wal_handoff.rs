// SPDX-License-Identifier: MPL-2.0
//! Live ranges of complete WAL blocks. The original offset remains the stable
//! checkpoint token for split extents and speculative reads spanning two writes.

extern crate alloc;
use self::alloc::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak},
    vec::Vec,
};
use super::WAL_BLOCK;

pub(crate) const INSTALL: u64 = u64::MAX - 1;
pub(crate) const READ: u64 = 1 << 63;
pub(in super::super) const MAX_BLOCKS: usize = 16;
pub(in super::super) const HEADER: usize = 24;
pub(in super::super) const ENTRY: usize = 32;
pub(in super::super) const MAX_REQUEST: usize = 16 << 10;
const MAX_ENTRIES: usize = 96;

struct Slice {
    live: Weak<()>,
    object: Option<u64>,
    wal: usize,
    file: u64,
    len: usize,
}

#[derive(Default)]
struct Block {
    slices: Vec<Slice>,
    skipped: bool,
}

#[derive(Default)]
pub(in super::super) struct Tracker {
    pending: BTreeMap<usize, Block>,
    switched: BTreeSet<usize>,
}

impl Tracker {
    pub(in super::super) fn track(
        &mut self,
        start: usize,
        len: usize,
        object: Option<u64>,
        offset: u64,
    ) -> Arc<()> {
        let live = Arc::new(());
        let mut pos = start;
        while pos < start + len {
            let id = pos / WAL_BLOCK;
            let end = (start + len).min((id + 1) * WAL_BLOCK);
            let block = self.pending.entry(id).or_default();
            if !block.skipped {
                if block.slices.len() >= MAX_ENTRIES || block.slices.try_reserve(1).is_err() {
                    block.skipped = true;
                    block.slices.clear();
                } else {
                    block.slices.push(Slice {
                        live: Arc::downgrade(&live),
                        object,
                        wal: pos,
                        file: offset + (pos - start) as u64,
                        len: end - pos,
                    });
                }
            }
            pos = end;
        }
        live
    }

    /// Transfer the right fragment to a distinct lifetime. Already offered
    /// blocks retain the immutable version that covered both fragments.
    pub(in super::super) fn split(&mut self, live: &Arc<()>, at: usize, end: usize) -> Arc<()> {
        let right = Arc::new(());
        let old = Arc::downgrade(live);
        for (_, block) in self
            .pending
            .range_mut(at / WAL_BLOCK..=(end - 1) / WAL_BLOCK)
        {
            let Some(i) = block.slices.iter().position(|s| s.live.ptr_eq(&old)) else {
                continue;
            };
            let s = &mut block.slices[i];
            if s.wal >= at {
                s.live = Arc::downgrade(&right);
            } else if s.wal + s.len > at {
                let left = at - s.wal;
                let tail = Slice {
                    live: Arc::downgrade(&right),
                    object: s.object,
                    wal: at,
                    file: s.file + left as u64,
                    len: s.len - left,
                };
                s.len = left;
                if block.slices.len() >= MAX_ENTRIES || block.slices.try_reserve(1).is_err() {
                    block.skipped = true;
                    block.slices.clear();
                } else {
                    block.slices.insert(i + 1, tail);
                }
            }
        }
        right
    }

    /// Only the publisher drains sealed blocks. A private or untracked byte
    /// keeps its whole block in the WAL. Later appends cannot reuse offsets.
    pub(in super::super) fn next(
        &mut self,
        through: usize,
        prefix: usize,
        out: &mut Vec<u8>,
    ) -> Option<core::ops::Range<usize>> {
        out.clear();
        out.try_reserve_exact(MAX_REQUEST).ok()?;
        out.resize(HEADER, 0);
        let mut range = 0..0;
        while let Some((&id, block)) = self.pending.first_key_value() {
            if id >= through / WAL_BLOCK {
                break;
            }
            if !range.is_empty()
                && (id != range.end
                    || range.len() >= MAX_BLOCKS
                    || out.len() + block.slices.len() * ENTRY > MAX_REQUEST)
            {
                break;
            }
            let (_, block) = self.pending.pop_first().unwrap();
            if block.skipped || id < prefix.div_ceil(WAL_BLOCK) {
                continue;
            }
            let mark = out.len();
            for s in block.slices {
                if s.live.strong_count() == 0 {
                    continue;
                }
                let Some(object) = s.object else {
                    out.truncate(mark);
                    break;
                };
                for word in [s.wal as u64, s.len as u64, object, s.file] {
                    out.extend_from_slice(&word.to_le_bytes());
                }
            }
            if mark == out.len() {
                continue;
            }
            if range.is_empty() {
                range.start = id;
            }
            range.end = id + 1;
        }
        if range.is_empty() {
            return None;
        }
        for (dst, value) in
            out[..HEADER]
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .zip([through, range.start, range.end])
        {
            dst.copy_from_slice(&(value as u64).to_le_bytes());
        }
        Some(range)
    }

    pub(in super::super) fn confirm(&mut self, range: core::ops::Range<usize>) {
        self.switched.extend(range);
    }
    pub(in super::super) fn forget(&mut self, id: usize) {
        self.switched.remove(&id);
    }
    pub(in super::super) fn address(&self, offset: usize) -> u64 {
        if self.switched.contains(&(offset / WAL_BLOCK)) {
            READ | offset as u64
        } else {
            offset as u64
        }
    }
}

/// Retry a locally encoded stale batch one block at a time. Reuse the
/// previous entry's space for the next header after the caller has returned.
pub(in super::super) fn retry_blocks(
    through: usize,
    request: &mut [u8],
    mut submit: impl FnMut(usize, &[u8]) -> bool,
) -> bool {
    let block =
        |entry: &[u8]| u64::from_le_bytes(entry[..8].try_into().unwrap()) as usize / WAL_BLOCK;
    let mut start = HEADER;
    while start < request.len() {
        let id = block(&request[start..]);
        let mut end = start + ENTRY;
        while end < request.len() && block(&request[end..]) == id {
            end += ENTRY;
        }
        let header = start - HEADER;
        for (dst, n) in request[header..start]
            .as_chunks_mut::<8>()
            .0
            .iter_mut()
            .zip([through, id, id + 1])
        {
            dst.copy_from_slice(&(n as u64).to_le_bytes());
        }
        if !submit(id, &request[header..end]) {
            return false;
        }
        start = end;
    }
    true
}
