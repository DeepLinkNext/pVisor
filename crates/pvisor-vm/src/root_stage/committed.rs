//! Read private confirmed offsets from the same file that made them durable.
use super::*;
use std::sync::RwLock;

pub(super) struct ReadIndex {
    base: u64,
    entries: RwLock<Index>,
}

#[derive(Default)]
struct Index {
    files: Vec<File>,
    spans: Vec<Span>,
    released: BTreeSet<u64>,
}

struct Span {
    end: u64,
    file_end: u64,
    segment: usize,
}

impl Branch {
    pub(in crate::root_stage) fn read(
        &self,
        root: &RootStage,
        window: &File,
        offset: u64,
        bytes: &mut [u8],
    ) -> io::Result<()> {
        self.index.read(root, window, offset, bytes)
    }
}

impl ReadIndex {
    pub(super) fn new(base: u64) -> Self {
        Self {
            base,
            entries: RwLock::default(),
        }
    }

    pub(super) fn prepare(&self, file: &File, number: u64) -> io::Result<()> {
        let mut idx = self.entries.write().unwrap();
        if number as usize == idx.files.len() {
            idx.files.push(file.try_clone()?);
        }
        if number as usize + 1 != idx.files.len() {
            return Err(invalid("fork WAL segment gap"));
        }
        idx.spans.try_reserve(1).map_err(io::Error::other)
    }

    pub(super) fn publish(
        &self,
        window: &File,
        start: u64,
        end: u64,
        number: u64,
        begin: u64,
    ) -> io::Result<()> {
        let mut idx = self.entries.write().unwrap();
        if idx.spans.last().map_or(self.base, |s| s.end) != start {
            return Err(invalid("fork WAL non-contiguous read index"));
        }
        idx.spans.push(Span {
            end,
            file_end: begin + (end - start),
            segment: number as usize,
        });
        // Readers holding the old view have drained. Leave the last partial
        // page intact: it may contain the start of the next guest transaction.
        let from = start.max(WAL_MAPPED_PAYLOAD as u64) / PAGE * PAGE;
        let to = end / PAGE * PAGE;
        if to > from {
            punch(window, wal_spool_offset(from), to - from)?;
        }
        Ok(())
    }

    pub(super) fn release(&self, ranges: &[std::ops::Range<u64>]) {
        let block = model::WAL_BLOCK as u64;
        let mut idx = self.entries.write().unwrap();
        for range in ranges {
            idx.released
                .extend(range.start.max(self.base) / block..range.end / block);
        }
    }

    fn read(
        &self,
        root: &RootStage,
        window: &File,
        mut off: u64,
        bytes: &mut [u8],
    ) -> io::Result<()> {
        let stop = off
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| invalid("fork WAL offset overflow"))?;
        let n = self.base.saturating_sub(off).min(bytes.len() as u64) as usize;
        let (shared, mut rest) = bytes.split_at_mut(n);
        if n != 0 {
            root.template.read_wal(window, off, shared)?;
            off += n as u64;
        }
        if rest.is_empty() {
            return Ok(());
        }
        let idx = self.entries.read().unwrap();
        let mut i = idx.spans.partition_point(|s| s.end <= off);
        let block = model::WAL_BLOCK as u64;
        while let Some(span) = idx.spans.get(i) {
            if rest.is_empty() {
                return Ok(());
            }
            let until = stop.min(span.end).min((off / block + 1) * block);
            let (part, tail) = rest.split_at_mut((until - off) as usize);
            if idx.released.contains(&(off / block)) {
                part.fill(0);
            } else {
                idx.files[span.segment].read_exact_at(part, span.file_end - (span.end - off))?;
            }
            rest = tail;
            off = until;
            if off == span.end {
                i += 1;
            }
        }
        read_staged_wal(window, 0, off, rest)
    }
}
