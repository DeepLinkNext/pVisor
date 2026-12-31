// SPDX-License-Identifier: MPL-2.0

//! A global allocator implementation of many slab caches.

use core::{
    alloc::{AllocError, Layout},
    cell::RefCell,
};

use ostd::{
    cpu_local, irq,
    mm::{
        PAGE_SIZE,
        heap::{GlobalHeapAllocator, HeapSlot, SlabSlotList, SlotInfo},
    },
    sync::SpinLock,
};

use crate::slab_cache::{ClassPool, SlabCache};

#[repr(usize)]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum CommonSizeClass {
    Bytes8 = 8,
    Bytes16 = 16,
    Bytes32 = 32,
    Bytes64 = 64,
    Bytes128 = 128,
    Bytes256 = 256,
    Bytes512 = 512,
    Bytes1024 = 1024,
    Bytes2048 = 2048,
}

impl CommonSizeClass {
    pub(crate) const fn from_layout(layout: Layout) -> Option<Self> {
        let size_class = match layout.size() {
            0..=8 => CommonSizeClass::Bytes8,
            9..=16 => CommonSizeClass::Bytes16,
            17..=32 => CommonSizeClass::Bytes32,
            33..=64 => CommonSizeClass::Bytes64,
            65..=128 => CommonSizeClass::Bytes128,
            129..=256 => CommonSizeClass::Bytes256,
            257..=512 => CommonSizeClass::Bytes512,
            513..=1024 => CommonSizeClass::Bytes1024,
            1025..=2048 => CommonSizeClass::Bytes2048,
            _ => return None,
        };
        // Alignment must be non-zero and power-of-two.
        let align_class = match layout.align() {
            1 | 2 | 4 | 8 => CommonSizeClass::Bytes8,
            16 => CommonSizeClass::Bytes16,
            32 => CommonSizeClass::Bytes32,
            64 => CommonSizeClass::Bytes64,
            128 => CommonSizeClass::Bytes128,
            256 => CommonSizeClass::Bytes256,
            512 => CommonSizeClass::Bytes512,
            1024 => CommonSizeClass::Bytes1024,
            2048 => CommonSizeClass::Bytes2048,
            _ => return None,
        };
        Some(if (size_class as usize) < (align_class as usize) {
            align_class
        } else {
            size_class
        })
    }

    pub(crate) const fn from_size(size: usize) -> Option<Self> {
        match size {
            8 => Some(CommonSizeClass::Bytes8),
            16 => Some(CommonSizeClass::Bytes16),
            32 => Some(CommonSizeClass::Bytes32),
            64 => Some(CommonSizeClass::Bytes64),
            128 => Some(CommonSizeClass::Bytes128),
            256 => Some(CommonSizeClass::Bytes256),
            512 => Some(CommonSizeClass::Bytes512),
            1024 => Some(CommonSizeClass::Bytes1024),
            2048 => Some(CommonSizeClass::Bytes2048),
            _ => None,
        }
    }
}

/// Get the type of the slot from the layout.
///
/// It should be used to define [`ostd::global_heap_allocator_slot_map`].
pub const fn type_from_layout(layout: Layout) -> Option<SlotInfo> {
    if let Some(class) = CommonSizeClass::from_layout(layout) {
        return Some(SlotInfo::SlabSlot(class as usize));
    }
    if layout.size() > PAGE_SIZE / 2 && layout.align() <= PAGE_SIZE {
        return Some(SlotInfo::LargeSlot(
            layout.size().div_ceil(PAGE_SIZE) * PAGE_SIZE,
        ));
    }
    None
}

static SLAB8: ClassPool<8> = SpinLock::new(SlabCache::new());
static SLAB16: ClassPool<16> = SpinLock::new(SlabCache::new());
static SLAB32: ClassPool<32> = SpinLock::new(SlabCache::new());
static SLAB64: ClassPool<64> = SpinLock::new(SlabCache::new());
static SLAB128: ClassPool<128> = SpinLock::new(SlabCache::new());
static SLAB256: ClassPool<256> = SpinLock::new(SlabCache::new());
static SLAB512: ClassPool<512> = SpinLock::new(SlabCache::new());
static SLAB1024: ClassPool<1024> = SpinLock::new(SlabCache::new());
static SLAB2048: ClassPool<2048> = SpinLock::new(SlabCache::new());

struct ObjectCache<const SLOT_SIZE: usize> {
    list: SlabSlotList<SLOT_SIZE>,
    count: usize,
}

impl<const SLOT_SIZE: usize> ObjectCache<SLOT_SIZE> {
    // Bound work under the class lock by both slot count and bytes.
    const BATCH: usize = {
        let slots = 2 * PAGE_SIZE / SLOT_SIZE;
        if slots > 64 { 64 } else { slots }
    };

    const fn new() -> Self {
        Self {
            list: SlabSlotList::new(),
            count: 0,
        }
    }

    fn alloc(&mut self, pool: &ClassPool<SLOT_SIZE>) -> Result<HeapSlot, AllocError> {
        if let Some(slot) = self.list.pop() {
            self.count -= 1;
            return Ok(slot);
        }

        let (requested, mut pool) = SlabCache::alloc(pool)?;
        for _ in 1..Self::BATCH {
            let Some(slot) = pool.alloc_cached() else {
                break;
            };
            self.list.push(slot);
            self.count += 1;
        }
        Ok(requested)
    }

    fn dealloc(&mut self, slot: HeapSlot, pool: &ClassPool<SLOT_SIZE>) -> Result<(), AllocError> {
        if self.count < 2 * Self::BATCH - 1 {
            self.list.push(slot);
            self.count += 1;
            return Ok(());
        }

        let mut pool = pool.lock();
        pool.dealloc(slot)?;
        for _ in 1..Self::BATCH {
            let slot = self.list.pop().unwrap();
            self.count -= 1;
            pool.dealloc(slot)?;
        }

        Ok(())
    }
}

#[cfg(ktest)]
#[ostd::prelude::ktest]
fn bounded_object_cache_transfers() {
    let pool = ClassPool::<8>::new(SlabCache::new());
    let mut local = ObjectCache::<8>::new();
    let mut slots = alloc::vec::Vec::with_capacity(192);
    for _ in 0..192 {
        slots.push(local.alloc(&pool).unwrap());
        assert!(local.count < 64);
    }
    assert_eq!(local.count, 0);
    for slot in slots {
        local.dealloc(slot, &pool).unwrap();
        assert!(local.count < 128);
    }
    assert_eq!(local.count, 64);
    while let Some(slot) = local.list.pop() {
        pool.lock().dealloc(slot).unwrap();
    }
}

struct LocalCache {
    cache8: ObjectCache<8>,
    cache16: ObjectCache<16>,
    cache32: ObjectCache<32>,
    cache64: ObjectCache<64>,
    cache128: ObjectCache<128>,
    cache256: ObjectCache<256>,
    cache512: ObjectCache<512>,
    cache1024: ObjectCache<1024>,
    cache2048: ObjectCache<2048>,
}

impl LocalCache {
    const fn new() -> Self {
        Self {
            cache8: ObjectCache::new(),
            cache16: ObjectCache::new(),
            cache32: ObjectCache::new(),
            cache64: ObjectCache::new(),
            cache128: ObjectCache::new(),
            cache256: ObjectCache::new(),
            cache512: ObjectCache::new(),
            cache1024: ObjectCache::new(),
            cache2048: ObjectCache::new(),
        }
    }

    fn alloc(&mut self, class: CommonSizeClass) -> Result<HeapSlot, AllocError> {
        match class {
            CommonSizeClass::Bytes8 => self.cache8.alloc(&SLAB8),
            CommonSizeClass::Bytes16 => self.cache16.alloc(&SLAB16),
            CommonSizeClass::Bytes32 => self.cache32.alloc(&SLAB32),
            CommonSizeClass::Bytes64 => self.cache64.alloc(&SLAB64),
            CommonSizeClass::Bytes128 => self.cache128.alloc(&SLAB128),
            CommonSizeClass::Bytes256 => self.cache256.alloc(&SLAB256),
            CommonSizeClass::Bytes512 => self.cache512.alloc(&SLAB512),
            CommonSizeClass::Bytes1024 => self.cache1024.alloc(&SLAB1024),
            CommonSizeClass::Bytes2048 => self.cache2048.alloc(&SLAB2048),
        }
    }

    fn dealloc(&mut self, slot: HeapSlot, class: CommonSizeClass) -> Result<(), AllocError> {
        match class {
            CommonSizeClass::Bytes8 => self.cache8.dealloc(slot, &SLAB8),
            CommonSizeClass::Bytes16 => self.cache16.dealloc(slot, &SLAB16),
            CommonSizeClass::Bytes32 => self.cache32.dealloc(slot, &SLAB32),
            CommonSizeClass::Bytes64 => self.cache64.dealloc(slot, &SLAB64),
            CommonSizeClass::Bytes128 => self.cache128.dealloc(slot, &SLAB128),
            CommonSizeClass::Bytes256 => self.cache256.dealloc(slot, &SLAB256),
            CommonSizeClass::Bytes512 => self.cache512.dealloc(slot, &SLAB512),
            CommonSizeClass::Bytes1024 => self.cache1024.dealloc(slot, &SLAB1024),
            CommonSizeClass::Bytes2048 => self.cache2048.dealloc(slot, &SLAB2048),
        }
    }
}

cpu_local! {
    static LOCAL_POOL: RefCell<LocalCache> = RefCell::new(LocalCache::new());
}

/// The global heap allocator provided by OSDK.
///
/// It is a singleton that provides heap allocation for the kernel. If
/// multiple instances of this struct are created, all the member functions
/// will eventually access the same allocator.
pub struct HeapAllocator;

impl GlobalHeapAllocator for HeapAllocator {
    fn alloc(&self, layout: Layout) -> Result<HeapSlot, AllocError> {
        let Some(class) = CommonSizeClass::from_layout(layout) else {
            let size = layout.size().div_ceil(PAGE_SIZE) * PAGE_SIZE;
            return HeapSlot::alloc_large(size);
        };

        let irq_guard = irq::disable_local();
        let this_cache = LOCAL_POOL.get_with(&irq_guard);
        let mut local_cache = this_cache.borrow_mut();

        local_cache.alloc(class)
    }

    fn dealloc(&self, slot: HeapSlot) -> Result<(), AllocError> {
        let Some(class) = CommonSizeClass::from_size(slot.size()) else {
            slot.dealloc_large();
            return Ok(());
        };

        let irq_guard = irq::disable_local();
        let this_cache = LOCAL_POOL.get_with(&irq_guard);
        let mut local_cache = this_cache.borrow_mut();

        local_cache.dealloc(slot, class)
    }
}
