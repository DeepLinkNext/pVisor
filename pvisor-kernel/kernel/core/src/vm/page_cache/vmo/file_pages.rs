// SPDX-License-Identifier: MPL-2.0

use core::{
    ops::Range,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

use super::{CachePage, CachePageExt, Vmo, get_page_idx_range};
use crate::prelude::*;

/// Reserved pages consume space but remain holes until written or mapped.
/// When both locks are needed, acquire the resident page array first.
pub(in crate::vm::page_cache) struct FilePages {
    free: Option<Arc<AtomicUsize>>,
    allocated: AtomicUsize,
    reserved: SpinLock<BTreeMap<usize, CachePage>>,
}

impl FilePages {
    pub(in crate::vm::page_cache) fn new(free: Option<Arc<AtomicUsize>>) -> Self {
        Self {
            free,
            allocated: AtomicUsize::new(0),
            reserved: SpinLock::new(BTreeMap::new()),
        }
    }

    fn allocate(&self) -> Result<CachePage> {
        if let Some(free) = &self.free {
            free.try_update(Relaxed, Relaxed, |n| n.checked_sub(1))
                .map_err(|_| Error::new(Errno::ENOSPC))?;
        }
        self.allocated.fetch_add(1, Relaxed);
        CachePage::alloc_zero().inspect_err(|_| self.release(1))
    }

    pub(super) fn commit(&self, index: usize) -> Result<CachePage> {
        if let Some(page) = self.reserved.lock().remove(&index) {
            return Ok(page);
        }
        self.allocate()
    }

    pub(super) fn release(&self, count: usize) {
        self.allocated.fetch_sub(count, Relaxed);
        if let Some(free) = &self.free {
            free.fetch_add(count, Relaxed);
        }
    }
}

impl Drop for FilePages {
    fn drop(&mut self) {
        self.release(self.allocated.load(Relaxed));
    }
}

impl Vmo {
    pub(crate) fn is_ram_file(&self) -> bool {
        self.file_pages.is_some()
    }

    pub(in crate::vm::page_cache) fn allocated_file_pages(&self) -> usize {
        self.file_pages.as_ref().unwrap().allocated.load(Relaxed)
    }

    /// The file write lock excludes truncate and other reservations. A mapping
    /// fault may consume a reservation; rollback must preserve such pages.
    pub(in crate::vm::page_cache) fn reserve_file_pages(
        &self,
        range: Range<usize>,
        keep_size: bool,
    ) -> Result<()> {
        let file = self.file_pages.as_ref().unwrap();
        let indices = get_page_idx_range(&range);
        if let Some(free) = &file.free
            && indices.len()
                > free
                    .load(Relaxed)
                    .saturating_add(file.allocated.load(Relaxed))
        {
            return_errno!(Errno::ENOSPC);
        }
        let mut added = Vec::new();
        let mut initialize = Vec::new();
        for index in indices {
            let pages = self.pages.lock();
            if pages.load(index as u64).is_some() {
                continue;
            }
            let mut reserved = file.reserved.lock();
            if reserved.contains_key(&index) {
                if !keep_size || index < self.size().div_ceil(PAGE_SIZE) {
                    initialize.push(index);
                }
                continue;
            }
            let page = match file.allocate() {
                Ok(page) => page,
                Err(err) => {
                    drop(reserved);
                    drop(pages);
                    for idx in added {
                        if file.reserved.lock().remove(&idx).is_some() {
                            file.release(1);
                        }
                    }
                    return Err(err);
                }
            };
            reserved.insert(index, page);
            added.push(index);
        }
        // A second fallocate initializes previously unwritten tmpfs pages.
        for index in initialize {
            let mut pages = self.pages.lock();
            if let Some(page) = file.reserved.lock().remove(&index) {
                pages.cursor_mut(index as u64).store(page);
            }
        }
        Ok(())
    }

    pub(in crate::vm::page_cache) fn discard_reservations(&self, indices: Range<usize>) {
        let Some(file) = &self.file_pages else { return };
        let mut reserved = file.reserved.lock();
        while let Some((&idx, _)) = reserved.range(indices.clone()).next() {
            reserved.remove(&idx);
            file.release(1);
        }
    }
}
