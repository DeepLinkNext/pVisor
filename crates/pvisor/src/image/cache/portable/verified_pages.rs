//! Session-private, reclaimable file pages for verified Image Pack chunks.
use super::{
    CHUNK_BYTES,
    aggregate::Chunk,
    content::{Cached, Slot},
    frames::Digest,
};
use lru::LruCache;
use std::{
    fs::File,
    ops::Range,
    os::unix::fs::FileExt,
    sync::{Arc, Mutex, RwLock, Weak},
};

const MAX_SLOTS: usize = 4096;

pub(super) struct VerifiedPages {
    history: Mutex<History>,
    backing: RwLock<Option<Backing>>,
}

struct History {
    observed: LruCache<Chunk, Weak<Cached>>,
    refaulting_files: LruCache<Digest, ()>,
}

impl History {
    fn admit(&mut self, file_index: &Digest, chunk: &Chunk, slot: &Slot) -> bool {
        if self.refaulting_files.get(file_index).is_some() {
            return true;
        }
        let frame = Arc::downgrade(slot.frame());
        match self.observed.get(chunk) {
            Some(previous) if Weak::ptr_eq(previous, &frame) => return false,
            None => {
                if self.observed.len() == MAX_SLOTS {
                    self.observed.pop_lru();
                }
                self.observed.put(chunk.clone(), frame);
                return false;
            }
            Some(_) => {}
        }
        // The same chunk has been decoded twice. Retain partial reads of this file.
        self.observed.pop(chunk);
        if self.refaulting_files.len() == MAX_SLOTS {
            self.refaulting_files.pop_lru();
        }
        self.refaulting_files.put(*file_index, ());
        true
    }
}

struct Backing {
    file: File,
    slots: LruCache<Chunk, u64>,
}

impl VerifiedPages {
    pub(super) fn new() -> Self {
        Self {
            history: Mutex::new(History {
                observed: LruCache::unbounded(),
                refaulting_files: LruCache::unbounded(),
            }),
            backing: RwLock::new(None),
        }
    }

    pub(super) fn read(&self, chunk: &Chunk, range: Range<u64>, out: &mut Vec<u8>) -> bool {
        let guard = self.backing.read().unwrap();
        let Some(backing) = guard.as_ref() else {
            return false;
        };
        let Some(base) = backing.slots.peek(chunk) else {
            return false;
        };
        // A shared lock pins the slot until its positional read completes.
        let start = out.len();
        out.resize(start + (range.end - range.start) as usize, 0);
        if backing
            .file
            .read_exact_at(&mut out[start..], base + range.start)
            .is_err()
        {
            out.truncate(start);
            return false;
        }
        true
    }

    pub(super) fn retain(&self, file_index: &Digest, chunk: &Chunk, bytes: &Slot) {
        if !self.history.lock().unwrap().admit(file_index, chunk, bytes) {
            return;
        }
        let mut guard = self.backing.write().unwrap();
        if guard.is_none() {
            let Ok(file) = tempfile::tempfile() else {
                return;
            };
            *guard = Some(Backing {
                file,
                slots: LruCache::unbounded(),
            });
        }
        let backing = guard.as_mut().unwrap();
        if backing.slots.contains(chunk) {
            return;
        }
        let base = if backing.slots.len() == MAX_SLOTS {
            backing.slots.pop_lru().unwrap().1
        } else {
            backing.slots.len() as u64 * u64::from(CHUNK_BYTES)
        };
        // A failed or partial write must never publish a slot or leave its old key live.
        if backing.file.write_all_at(bytes, base).is_err() {
            *guard = None;
            return;
        }
        backing.slots.put(chunk.clone(), base);
    }
}
