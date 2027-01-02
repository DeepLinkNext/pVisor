// SPDX-License-Identifier: MPL-2.0

use core::ops::Range;

use ostd::task::disable_preempt;

use super::{RssDelta, Vmar, Vmo};
use crate::{
    prelude::*,
    vm::vmar::{VMAR_CAP_ADDR, interval_set::Interval, util::get_intersected_range},
};

impl Vmar {
    /// Detach only fragments of the same segment at the original base.
    /// A partial munmap or MAP_FIXED may have replaced intervening pages.
    pub(crate) fn detach_shm(&self, base: Vaddr) -> Result<Arc<Vmo>> {
        if !base.is_multiple_of(PAGE_SIZE) || base >= VMAR_CAP_ADDR {
            return_errno!(Errno::EINVAL);
        }
        let mut inner = self.inner.write();
        let mut segment = None;
        let mut ranges = Vec::new();
        for mapping in inner.vm_mappings.find(&(base..VMAR_CAP_ADDR)) {
            let Some(mapped) = mapping.vmo() else {
                continue;
            };
            if mapping.map_to_addr().checked_sub(mapped.offset()) != Some(base)
                || !mapped.vmo().is_sysv_shm()
            {
                continue;
            }
            let vmo = segment.get_or_insert_with(|| mapped.vmo().clone());
            if Arc::ptr_eq(vmo, mapped.vmo()) {
                ranges.push(mapping.range());
            }
        }
        let segment = segment.ok_or(Errno::EINVAL)?;
        let mut rss_delta = RssDelta::new(self);
        for range in ranges {
            inner.alloc_free_region_exact_truncate(self, range.start, range.len(), &mut rss_delta);
        }
        Ok(segment)
    }

    /// Clears all mappings.
    ///
    /// After being cleared, this VMAR will become an empty VMAR.
    pub(super) fn clear(&self) {
        let mut inner = self.inner.write();
        #[cfg(target_arch = "x86_64")]
        inner.revoke_redirect(self, 0..VMAR_CAP_ADDR);
        for vm_mapping in inner.vm_mappings.iter() {
            if let Some(mut rmap) = vm_mapping.lock_rmap() {
                rmap.remove(self.weak_self.clone(), vm_mapping.map_to_addr());
            }
        }
        inner.vm_mappings.clear();

        // Keep `inner` locked to avoid race conditions.
        let preempt_guard = disable_preempt();
        let full_range = 0..VMAR_CAP_ADDR;
        let mut cursor = self
            .vm_space
            .cursor_mut(&preempt_guard, &full_range)
            .unwrap();
        cursor.unmap(full_range.len());
        cursor.flusher().sync_tlb_flush();
    }

    /// Destroys all mappings that fall within the specified
    /// range in bytes.
    ///
    /// The range's start and end addresses must be page-aligned.
    ///
    /// Mappings may fall partially within the range; only the overlapped
    /// portions of the mappings are unmapped.
    pub(crate) fn remove_mapping(&self, range: Range<usize>) {
        debug_assert!(range.start.is_multiple_of(PAGE_SIZE));
        debug_assert!(range.end.is_multiple_of(PAGE_SIZE));

        let mut inner = self.inner.write();
        let mut rss_delta = RssDelta::new(self);
        inner.alloc_free_region_exact_truncate(self, range.start, range.len(), &mut rss_delta);
    }

    /// Discards all pages in the mappings that fall within the specified
    /// range in bytes.
    ///
    /// The pages will be reloaded from a clean state by the page fault
    /// handler if they are accessed later.
    ///
    /// The range's start and end addresses must be page-aligned.
    ///
    /// Mappings may fall partially within the range; only the pages in the
    /// overlapped portions of the mappings are discarded.
    ///
    /// If the range contains unmapped pages, an [`ENOMEM`] error will be returned.
    /// Note that all other pages are still discarded.
    ///
    /// [`ENOMEM`]: Errno::ENOMEM
    pub(crate) fn discard_pages(&self, range: Range<usize>) -> Result<()> {
        debug_assert!(range.start.is_multiple_of(PAGE_SIZE));
        debug_assert!(range.end.is_multiple_of(PAGE_SIZE));

        let inner = self.inner.read();
        let mut rss_delta = RssDelta::new(self);

        let mut last_mapping_end = range.start;
        let mut mappings = inner.vm_mappings.find(&range).peekable();
        while let Some(vm_mapping) = mappings.next() {
            if !vm_mapping.can_expand() {
                return_errno_with_message!(Errno::EINVAL, "device mappings cannot be discarded");
            }

            let rss_type = vm_mapping.rss_type();
            let mut span = get_intersected_range(&range, &vm_mapping.range());
            // One cursor, shootdown and RSS delta for adjacent compatible VMAs.
            // Bound additional page-table lock coverage when joining small VMAs.
            const MAX_JOINED_BYTES: usize = 2 * 1024 * 1024;
            while let Some(next) = mappings.peek() {
                if next.map_to_addr() != span.end
                    || !next.can_expand()
                    || next.rss_type() != rss_type
                    || next.map_end().min(range.end) - span.start > MAX_JOINED_BYTES
                {
                    break;
                }
                span.end = next.map_end().min(range.end);
                mappings.next();
            }
            // A hole stops the covered prefix, but later mappings are still discarded.
            if last_mapping_end == span.start {
                last_mapping_end = span.end;
            }

            let preempt_guard = disable_preempt();
            let vm_space = self.vm_space();
            let mut cursor = vm_space.cursor_mut(&preempt_guard, &span).unwrap();
            // unmap dispatches before returning. Keep the cursor locked through sync.
            rss_delta.add(rss_type, -(cursor.unmap(span.len()) as isize));
            cursor.flusher().sync_tlb_flush();
        }

        if last_mapping_end < range.end {
            return_errno_with_message!(
                Errno::ENOMEM,
                "the range contains pages that are not mapped"
            )
        }

        Ok(())
    }
}
