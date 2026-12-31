// SPDX-License-Identifier: MPL-2.0

use core::{
    cell::Cell,
    sync::atomic::{AtomicUsize, Ordering},
};

use int_to_c_enum::TryFromInt;
use ostd::{
    cpu::num_cpus,
    sync::{PreemptDisabled, Waiter, Waker},
};
use smallvec::SmallVec;
use spin::Once;

use crate::{
    prelude::*,
    process::VmarSnapshot,
    time::wait::ManagedTimeout,
    vm::{page_cache::Vmo, perms::VmPerms, vmar::PageFaultInfo},
};

type FutexBitSet = u32;

const FUTEX_BITSET_MATCH_ANY: FutexBitSet = 0xFFFF_FFFF;

/// Specifies whether a futex is scoped to the current process or shared through
/// its backing mapping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FutexVisibility {
    /// Uses the calling process's private futex namespace.
    Private,
    /// Derives the futex identity from the backing mapping when possible, and
    /// otherwise falls back to a process-local shared identity.
    Shared,
}

impl From<FutexFlags> for FutexVisibility {
    fn from(flags: FutexFlags) -> Self {
        if flags.contains(FutexFlags::FUTEX_PRIVATE) {
            Self::Private
        } else {
            Self::Shared
        }
    }
}

pub(crate) fn futex_wait(
    futex_addr: u64,
    futex_val: i32,
    timeout: Option<ManagedTimeout>,
    ctx: &Context,
    visibility: FutexVisibility,
) -> Result<()> {
    futex_wait_bitset(
        futex_addr as _,
        futex_val,
        timeout,
        FUTEX_BITSET_MATCH_ANY,
        ctx,
        visibility,
    )
}

// Comparison and queue changes must share the same critical section.
// A user page fault must be resolved without any bucket locks held.
fn load_under_lock<G>(ctx: &Context, addr: Vaddr, lock: impl Fn() -> G) -> Result<(G, u32)> {
    let space = ctx.user_space();
    loop {
        let guard = lock();
        if let Some(value) = ctx
            .thread_local
            .with_page_fault_disabled(|| space.atomic_load::<u32>(addr))
        {
            return Ok((guard, value?));
        }
        drop(guard);
        space
            .vmar()
            .handle_page_fault(&PageFaultInfo::new(addr, VmPerms::READ))
            .map_err(|_| Error::new(Errno::EFAULT))?;
    }
}

pub(crate) struct WaitWord {
    pub addr: Vaddr,
    pub expected: u32,
    pub visibility: FutexVisibility,
}

pub(crate) fn wait_multiple(
    words: &[WaitWord],
    timeout: Option<ManagedTimeout>,
    ctx: &Context,
) -> Result<usize> {
    let space = ctx.user_space();
    let (waiter, waker) = Waiter::new_pair();
    let mut pending = Vec::with_capacity(words.len());
    let result = (|| -> Result<()> {
        for word in words {
            let key = FutexKey::new(word.addr, FUTEX_BITSET_MATCH_ANY, &space, word.visibility)?;
            let (index, bucket) = get_futex_bucket(&key);
            let registration = Arc::new(Registration {
                bucket: AtomicUsize::new(index),
                waker: waker.clone(),
            });
            let (mut bucket, value) = load_under_lock(ctx, word.addr, || bucket.lock())?;
            if value != word.expected {
                return_errno!(Errno::EAGAIN);
            }
            bucket.items.push_back(FutexItem {
                key,
                registration: registration.clone(),
            });
            pending.push(registration);
        }
        waiter.pause_until_or_timeout(
            || {
                pending
                    .iter()
                    .any(|item| item.bucket.load(Ordering::Acquire) == Registration::CLAIMED)
                    .then_some(())
            },
            timeout,
        )
    })();

    // A wake can win during registration or cleanup, even after a requeue.
    let mut winner = None;
    for (index, registration) in pending.iter().enumerate() {
        if !registration.cancel() {
            winner = Some(index);
        }
    }
    if let Some(index) = winner {
        return Ok(index);
    }
    result?;
    return_errno!(Errno::EINTR);
}

pub(crate) fn futex_wait_bitset(
    futex_addr: Vaddr,
    futex_val: i32,
    timeout: Option<ManagedTimeout>,
    bitset: FutexBitSet,
    ctx: &Context,
    visibility: FutexVisibility,
) -> Result<()> {
    debug!(
        "futex_wait_bitset: addr = {:#x}, val = {}, bitset = {:#x}",
        futex_addr, futex_val, bitset
    );

    if bitset == 0 {
        return_errno_with_message!(Errno::EINVAL, "at least one bit should be set");
    }

    let user_space = ctx.user_space();
    let futex_key = FutexKey::new(futex_addr, bitset, &user_space, visibility)?;
    let (index, futex_bucket_ref) = get_futex_bucket(&futex_key);
    let (waiter, registration) = if timeout.is_none() {
        ctx.futex_wait.prepare(index)
    } else {
        Registration::new_pair(index)
    };

    let (mut futex_bucket, val) = load_under_lock(ctx, futex_addr, || futex_bucket_ref.lock())?;

    if val != futex_val.cast_unsigned() {
        drop(futex_bucket);
        if timeout.is_none() {
            ctx.futex_wait.0.set(Some((waiter, registration)));
        }
        return_errno_with_message!(
            Errno::EAGAIN,
            "the futex word does not contain the expected value"
        );
    }

    futex_bucket.items.push_back(FutexItem {
        key: futex_key,
        registration: registration.clone(),
    });

    // Release the lock.
    drop(futex_bucket);

    let result = if let Some(timeout) = timeout {
        // Timer callbacks may retain the waker after cancellation. Never cache timed waits.
        waiter.pause_timeout(&timeout.into())
    } else {
        // A signal or a previous notification is not proof of a claim on this wait.
        let result = waiter.pause_until(|| {
            (registration.bucket.load(Ordering::Acquire) == Registration::CLAIMED).then_some(())
        });
        if result.is_ok() {
            ctx.futex_wait.0.set(Some((waiter, registration)));
            return Ok(());
        }
        result
    };

    // Removal under the current bucket lock decides the wake vs cancellation race.
    if !registration.cancel() {
        Ok(())
    } else if let Err(err) = result {
        Err(err)
    } else {
        // Spurious wakeups. Return `EINTR` anyway.
        return_errno_with_message!(
            Errno::EINTR,
            "the current thread is interrupted by a signal"
        );
    }
}

pub(crate) fn futex_wake(
    futex_addr: Vaddr,
    max_count: usize,
    visibility: FutexVisibility,
    user_space: &CurrentUserSpace<'_>,
) -> Result<usize> {
    futex_wake_bitset(
        futex_addr,
        max_count,
        FUTEX_BITSET_MATCH_ANY,
        visibility,
        user_space,
    )
}

pub(crate) fn futex_wake_bitset(
    futex_addr: Vaddr,
    max_count: usize,
    bitset: FutexBitSet,
    visibility: FutexVisibility,
    user_space: &CurrentUserSpace<'_>,
) -> Result<usize> {
    debug!(
        "futex_wake_bitset: addr = {:#x}, max_count = {}, bitset = {:#x}",
        futex_addr, max_count, bitset
    );

    if bitset == 0 {
        return_errno_with_message!(Errno::EINVAL, "at least one bit should be set");
    }

    let futex_key = FutexKey::new(futex_addr, bitset, user_space, visibility)?;
    let (_, futex_bucket_ref) = get_futex_bucket(&futex_key);
    if max_count == 1 {
        let claimed = futex_bucket_ref.lock().claim_one(&futex_key);
        if let Some(registration) = claimed {
            registration.waker.wake_up();
            return Ok(1);
        }
        return Ok(0);
    }
    let mut wakes = WakeList::default();
    futex_bucket_ref
        .lock()
        .claim(&futex_key, max_count, &mut wakes);
    Ok(wakes.deliver())
}

/// This struct encodes the operation and comparison that are to be performed during
/// the futex operation with `FUTEX_WAKE_OP`.
///
/// The encoding is as follows:
///
/// +---+---+-----------+-----------+
/// |op |cmp|   oparg   |  cmparg   |
/// +---+---+-----------+-----------+
///   4   4       12          12    <== # of bits
///
/// Reference: <https://man7.org/linux/man-pages/man2/futex.2.html>.
struct FutexWakeOpEncode {
    op: FutexWakeOp,
    /// A flag indicating that the operation will use `1 << oparg`
    /// as the operand instead of `oparg` when it is set `true`.
    ///
    /// e.g. With this flag, [`FutexWakeOp::FUTEX_OP_ADD`] will be interpreted
    /// as `res = (1 << oparg) + oldval`.
    is_oparg_shift: bool,
    cmp: FutexWakeCmp,
    oparg: u32,
    cmparg: i32,
}

#[expect(non_camel_case_types)]
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, TryFromInt)]
enum FutexWakeOp {
    /// Calculate `res = oparg`.
    FUTEX_OP_SET = 0,
    /// Calculate `res = oparg + oldval`.
    FUTEX_OP_ADD = 1,
    /// Calculate `res = oparg | oldval`.
    FUTEX_OP_OR = 2,
    /// Calculate `res = oparg & !oldval`.
    FUTEX_OP_ANDN = 3,
    /// Calculate `res = oparg ^ oldval`.
    FUTEX_OP_XOR = 4,
}

#[expect(non_camel_case_types)]
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, TryFromInt)]
enum FutexWakeCmp {
    /// If (oldval == cmparg) do wake.
    FUTEX_OP_CMP_EQ = 0,
    /// If (oldval != cmparg) do wake.
    FUTEX_OP_CMP_NE = 1,
    /// If (oldval < cmparg) do wake.
    FUTEX_OP_CMP_LT = 2,
    /// If (oldval <= cmparg) do wake.
    FUTEX_OP_CMP_LE = 3,
    /// If (oldval > cmparg) do wake.
    FUTEX_OP_CMP_GT = 4,
    /// If (oldval >= cmparg) do wake.
    FUTEX_OP_CMP_GE = 5,
}

impl FutexWakeOpEncode {
    fn from_u32(bits: u32) -> Result<Self> {
        let is_oparg_shift = (bits >> 31) & 1 == 1;
        let op = FutexWakeOp::try_from((bits >> 28) & 0x7)?;
        let cmp = FutexWakeCmp::try_from((bits >> 24) & 0xf)?;
        // Both 12-bit fields are signed, including operands for wrapping ADD.
        let oparg = ((bits << 8).cast_signed() >> 20).cast_unsigned();
        let cmparg = (bits << 20).cast_signed() >> 20;

        Ok(FutexWakeOpEncode {
            op,
            is_oparg_shift,
            cmp,
            oparg,
            cmparg,
        })
    }

    fn calculate_new_val(&self, old_val: u32) -> u32 {
        let oparg = if self.is_oparg_shift {
            if self.oparg > 31 {
                // Linux might return EINVAL in the future
                // Reference: https://elixir.bootlin.com/linux/v6.15.2/source/kernel/futex/waitwake.c#L211-L222
                warn!("futex_wake_op: program tries to shift op by {}", self.oparg);
            }

            1 << (self.oparg & 31)
        } else {
            self.oparg
        };

        match self.op {
            FutexWakeOp::FUTEX_OP_SET => oparg,
            FutexWakeOp::FUTEX_OP_ADD => oparg.wrapping_add(old_val),
            FutexWakeOp::FUTEX_OP_OR => oparg | old_val,
            FutexWakeOp::FUTEX_OP_ANDN => !oparg & old_val,
            FutexWakeOp::FUTEX_OP_XOR => oparg ^ old_val,
        }
    }

    fn should_wake(&self, old_val: u32) -> bool {
        let old_val = old_val.cast_signed();
        match self.cmp {
            FutexWakeCmp::FUTEX_OP_CMP_EQ => old_val == self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_NE => old_val != self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_LT => old_val < self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_LE => old_val <= self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_GT => old_val > self.cmparg,
            FutexWakeCmp::FUTEX_OP_CMP_GE => old_val >= self.cmparg,
        }
    }
}

pub(crate) fn futex_wake_op(
    futex_addr_1: Vaddr,
    futex_addr_2: Vaddr,
    max_count_1: usize,
    max_count_2: usize,
    wake_op_bits: u32,
    ctx: &Context,
    visibility: FutexVisibility,
) -> Result<usize> {
    let wake_op = FutexWakeOpEncode::from_u32(wake_op_bits)?;

    let user_space = ctx.user_space();
    let futex_key_1 = FutexKey::new(
        futex_addr_1,
        FUTEX_BITSET_MATCH_ANY,
        &user_space,
        visibility,
    )?;
    let futex_key_2 = FutexKey::new(
        futex_addr_2,
        FUTEX_BITSET_MATCH_ANY,
        &user_space,
        visibility,
    )?;

    let (mut futex_bucket_1, mut futex_bucket_2, old_val) = loop {
        let (futex_bucket_1, futex_bucket_2) = lock_bucket_pairs(&futex_key_1, &futex_key_2);

        let pf_result = ctx.thread_local.with_page_fault_disabled(|| {
            user_space
                .atomic_fetch_update::<u32>(futex_addr_2, |val| wake_op.calculate_new_val(val))
        });
        if let Some(result) = pf_result {
            break (futex_bucket_1, futex_bucket_2, result?);
        }

        drop(futex_bucket_1);
        drop(futex_bucket_2);

        // The futex word is aligned on a 4-byte boundary, so it cannot cross the page boundary.
        user_space
            .vmar()
            .handle_page_fault(&PageFaultInfo::new(
                futex_addr_2,
                VmPerms::READ | VmPerms::WRITE,
            ))
            .map_err(|_| {
                Error::with_message(
                    Errno::EFAULT,
                    "the page fault of the futex word cannot be resolved",
                )
            })?;
    };

    let mut wakes = WakeList::default();
    futex_bucket_1.claim(&futex_key_1, max_count_1, &mut wakes);
    if wake_op.should_wake(old_val) {
        let bucket = futex_bucket_2.as_mut().unwrap_or(&mut futex_bucket_1);
        bucket.claim(&futex_key_2, max_count_2, &mut wakes);
    }

    drop((futex_bucket_1, futex_bucket_2));
    Ok(wakes.deliver())
}

pub(crate) fn futex_requeue(
    futex_addr: Vaddr,
    max_nwakes: usize,
    max_nrequeues: usize,
    futex_new_addr: Vaddr,
    expected: Option<u32>,
    ctx: &Context,
    visibility: FutexVisibility,
) -> Result<usize> {
    let user_space = ctx.user_space();
    let futex_key = FutexKey::new(futex_addr, FUTEX_BITSET_MATCH_ANY, &user_space, visibility)?;
    let futex_new_key = FutexKey::new(
        futex_new_addr,
        FUTEX_BITSET_MATCH_ANY,
        &user_space,
        visibility,
    )?;

    let mut wakes = WakeList::default();
    let lock = || lock_bucket_pairs(&futex_key, &futex_new_key);
    let (mut source, mut destination) = if let Some(expected) = expected {
        let (guards, value) = load_under_lock(ctx, futex_addr, lock)?;
        if value != expected {
            return_errno!(Errno::EAGAIN);
        }
        guards
    } else {
        lock()
    };
    source.claim(&futex_key, max_nwakes, &mut wakes);
    let mut moved = 0;
    let target = get_futex_bucket(&futex_new_key).0;
    if max_nrequeues != 0 {
        source.items.retain_mut(|item| {
            if moved == max_nrequeues || !item.key.match_up(&futex_key) {
                return true;
            }
            moved += 1;
            // The bitset belongs to the waiter, not the destination address.
            item.key.identity = futex_new_key.identity.clone();
            item.key.hash = futex_new_key.hash;
            if let Some(dest) = &mut destination {
                item.registration.bucket.store(target, Ordering::Release);
                dest.items.push_back(item.clone());
                false
            } else {
                true
            }
        });
    }
    drop((source, destination));
    Ok(wakes.deliver() + moved)
}

static FUTEX_BUCKETS: Once<FutexBucketVec> = Once::new();

/// Gets the futex hash bucket count.
///
/// This number is calculated the same way as Linux's:
/// <https://elixir.bootlin.com/linux/v6.17/source/kernel/futex/core.c#L1981>.
fn get_bucket_count() -> usize {
    ((1 << 8) * num_cpus()).next_power_of_two()
}

fn get_futex_bucket(key: &FutexKey) -> (usize, &'static SpinLock<FutexBucket>) {
    FUTEX_BUCKETS.get().unwrap().get_bucket(key)
}

/// Locks the futex buckets associated with a given pair of keys in a consistent
/// order to avoid deadlock.
///
/// The order is defined by comparing the respective bucket indices and then locking
/// the one with the lowest index first. If both keys belong to the same bucket,
/// lock it and return the second lock guard as `None`.
fn lock_bucket_pairs(
    futex_key_1: &FutexKey,
    futex_key_2: &FutexKey,
) -> (
    SpinLockGuard<'static, FutexBucket, PreemptDisabled>,
    Option<SpinLockGuard<'static, FutexBucket, PreemptDisabled>>,
) {
    let (index_1, futex_bucket_ref_1) = get_futex_bucket(futex_key_1);
    let (index_2, futex_bucket_ref_2) = get_futex_bucket(futex_key_2);

    match index_1.cmp(&index_2) {
        core::cmp::Ordering::Equal => (futex_bucket_ref_1.lock(), None),
        core::cmp::Ordering::Less => {
            let bucket_1 = futex_bucket_ref_1.lock();
            let bucket_2 = futex_bucket_ref_2.lock();
            (bucket_1, Some(bucket_2))
        }
        core::cmp::Ordering::Greater => {
            let bucket_2 = futex_bucket_ref_2.lock();
            let bucket_1 = futex_bucket_ref_1.lock();
            (bucket_1, Some(bucket_2))
        }
    }
}

/// Initializes the futex system.
pub(crate) fn init() {
    FUTEX_BUCKETS.call_once(|| FutexBucketVec::new(get_bucket_count()));
}

struct FutexBucketVec {
    vec: Vec<SpinLock<FutexBucket>>,
}

impl FutexBucketVec {
    pub(self) fn new(size: usize) -> FutexBucketVec {
        let mut buckets = FutexBucketVec {
            vec: Vec::with_capacity(size),
        };
        for _ in 0..size {
            let bucket = SpinLock::new(FutexBucket::default());
            buckets.vec.push(bucket);
        }
        buckets
    }

    pub(self) fn get_bucket(&self, key: &FutexKey) -> (usize, &SpinLock<FutexBucket>) {
        // Since `self.size()` is known to be a power of 2, the following is
        // equivalent to `key.hash % self.size()`, buf faster.
        let index = key.hash & (self.size() - 1);
        (index, &self.vec[index])
    }

    pub(self) fn size(&self) -> usize {
        self.vec.len()
    }
}

#[derive(Default)]
struct FutexBucket {
    items: VecDeque<FutexItem>,
}

impl FutexBucket {
    fn claim_one(&mut self, key: &FutexKey) -> Option<Arc<Registration>> {
        let i = self.items.iter().position(|item| item.key.match_up(key))?;
        Some(self.items.remove(i).unwrap().registration.claim())
    }

    fn claim(&mut self, key: &FutexKey, mut count: usize, wakes: &mut WakeList) {
        if count == 0 {
            return;
        }
        if count == 1 {
            if let Some(claimed) = self.claim_one(key) {
                wakes.0.push(claimed);
            }
            return;
        }
        self.items.retain(|item| {
            if count == 0 || !item.key.match_up(key) {
                return true;
            }
            count -= 1;
            wakes.0.push(item.registration.clone().claim());
            false
        });
    }
}

#[derive(Clone)]
struct FutexItem {
    key: FutexKey,
    registration: Arc<Registration>,
}

struct Registration {
    bucket: AtomicUsize,
    waker: Arc<Waker>,
}

/// One reusable wait per user task. No futex address or mapping survives the call.
#[derive(Default)]
pub(crate) struct FutexWaitCache(Cell<Option<(Waiter, Arc<Registration>)>>);

impl FutexWaitCache {
    fn prepare(&self, index: usize) -> (Waiter, Arc<Registration>) {
        // Claim precedes delivery outside the bucket lock. An in-flight wake still
        // owns a registration and must never target the next generation.
        if let Some((waiter, mut registration)) = self.0.take()
            && let Some(slot) = Arc::get_mut(&mut registration)
        {
            *slot.bucket.get_mut() = index;
            return (waiter, registration);
        }
        Registration::new_pair(index)
    }
}

impl Registration {
    const CLAIMED: usize = usize::MAX;

    fn claim(self: Arc<Self>) -> Arc<Self> {
        self.bucket.store(Self::CLAIMED, Ordering::Release);
        self
    }

    fn new_pair(index: usize) -> (Waiter, Arc<Self>) {
        let (waiter, waker) = Waiter::new_pair();
        (
            waiter,
            Arc::new(Self {
                bucket: AtomicUsize::new(index),
                waker,
            }),
        )
    }

    fn cancel(self: &Arc<Self>) -> bool {
        loop {
            let index = self.bucket.load(Ordering::Acquire);
            if index == Self::CLAIMED {
                return false;
            }
            let mut bucket = FUTEX_BUCKETS.get().unwrap().vec[index].lock();
            // Requeue publishes the new index under both locks.
            if self.bucket.load(Ordering::Relaxed) != index {
                continue;
            }
            let i = bucket
                .items
                .iter()
                .position(|item| Arc::ptr_eq(&item.registration, self))
                .expect("a pending futex registration must be in its current bucket");
            bucket.items.remove(i);
            return true;
        }
    }
}

#[derive(Default)]
struct WakeList(SmallVec<[Arc<Registration>; 2]>);

impl WakeList {
    fn deliver(self) -> usize {
        let count = self.0.len();
        for registration in self.0 {
            // A concurrent signal or timer may have already made the task runnable.
            registration.waker.wake_up();
        }
        count
    }
}

/// The identity used for futex namespace and backing selection.
#[derive(Clone, Debug)]
enum FutexIdentity {
    Private { vmar: VmarSnapshot, addr: Vaddr },
    SharedLocal { vmar: VmarSnapshot, addr: Vaddr },
    Shared { vmo: Weak<Vmo>, offset: usize },
}

/// The lookup key used for futex bucket selection and matching.
#[derive(Clone, Debug)]
struct FutexKey {
    /// A hash value deterministically computed from the futex identity.
    hash: usize,
    identity: FutexIdentity,
    bitset: FutexBitSet,
}

impl FutexKey {
    pub(self) fn new(
        addr: Vaddr,
        bitset: FutexBitSet,
        user_space: &CurrentUserSpace<'_>,
        visibility: FutexVisibility,
    ) -> Result<Self> {
        // "On all platforms, futexes are four-byte integers that must be aligned on a four-byte
        // boundary."
        // Reference: <https://man7.org/linux/man-pages/man2/futex.2.html>.
        if !addr.is_multiple_of(align_of::<u32>()) {
            return_errno_with_message!(
                Errno::EINVAL,
                "the futex word is not aligned on a four-byte boundary"
            );
        }

        if addr >= crate::vm::vmar::VMAR_CAP_ADDR {
            return_errno!(Errno::EFAULT);
        }
        let identity = match visibility {
            FutexVisibility::Private => FutexIdentity::Private {
                vmar: user_space.vmar_snapshot(),
                addr,
            },
            FutexVisibility::Shared => {
                let backing = user_space
                    .vmar()
                    .query(addr..addr + 1)
                    .iter()
                    .next()
                    .map(|mapping| mapping.futex_backing(addr))
                    .transpose()?
                    .flatten();

                backing.map_or(
                    FutexIdentity::SharedLocal {
                        vmar: user_space.vmar_snapshot(),
                        addr,
                    },
                    |(vmo, offset)| FutexIdentity::Shared { vmo, offset },
                )
            }
        };

        let hash = identity.hash();

        Ok(Self {
            hash,
            identity,
            bitset,
        })
    }

    pub(self) fn match_up(&self, another: &Self) -> bool {
        self.identity.match_up(&another.identity) && (self.bitset & another.bitset) != 0
    }
}

impl FutexIdentity {
    fn hash(&self) -> usize {
        // Use a distinct `initval` salt for each futex namespace so that
        // `Private`, `SharedLocal`, and `Shared` keys do not collapse into the
        // same buckets when their folded key material happens to match.
        match self {
            FutexIdentity::Private { vmar, addr } => {
                let vmar_id = vmar.as_ptr() as u64;
                let vmar_mix = (vmar_id as u32) ^ ((vmar_id >> 32) as u32).rotate_left(16);
                jhash::jhash_3vals(*addr as u32, (*addr >> 32) as u32, vmar_mix, 0) as usize
            }
            FutexIdentity::SharedLocal { vmar, addr } => {
                let vmar_id = vmar.as_ptr() as u64;
                let vmar_mix = (vmar_id as u32) ^ ((vmar_id >> 32) as u32).rotate_left(16);
                jhash::jhash_3vals(*addr as u32, (*addr >> 32) as u32, vmar_mix, 1) as usize
            }
            FutexIdentity::Shared { vmo, offset } => {
                let vmo_id = Weak::as_ptr(vmo) as u64;
                let vmo_mix = (vmo_id as u32) ^ ((vmo_id >> 32) as u32).rotate_left(16);
                jhash::jhash_3vals(*offset as u32, (*offset >> 32) as u32, vmo_mix, 2) as usize
            }
        }
    }

    fn match_up(&self, another: &Self) -> bool {
        match (self, another) {
            (
                FutexIdentity::Private {
                    vmar: left_vmar,
                    addr: left_addr,
                },
                FutexIdentity::Private {
                    vmar: right_vmar,
                    addr: right_addr,
                },
            )
            | (
                FutexIdentity::SharedLocal {
                    vmar: left_vmar,
                    addr: left_addr,
                },
                FutexIdentity::SharedLocal {
                    vmar: right_vmar,
                    addr: right_addr,
                },
            ) => left_addr == right_addr && left_vmar.ptr_eq(right_vmar),
            (
                FutexIdentity::Shared {
                    vmo: left_vmo,
                    offset: left_offset,
                },
                FutexIdentity::Shared {
                    vmo: right_vmo,
                    offset: right_offset,
                },
            ) => left_offset == right_offset && Weak::ptr_eq(left_vmo, right_vmo),
            _ => false,
        }
    }
}

// Reference: <https://elixir.bootlin.com/linux/v6.18.2/source/include/uapi/linux/futex.h#L11>
#[expect(non_camel_case_types)]
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, TryFromInt)]
pub(crate) enum FutexOp {
    FUTEX_WAIT = 0,
    FUTEX_WAKE = 1,
    FUTEX_FD = 2,
    FUTEX_REQUEUE = 3,
    FUTEX_CMP_REQUEUE = 4,
    FUTEX_WAKE_OP = 5,
    FUTEX_LOCK_PI = 6,
    FUTEX_UNLOCK_PI = 7,
    FUTEX_TRYLOCK_PI = 8,
    FUTEX_WAIT_BITSET = 9,
    FUTEX_WAKE_BITSET = 10,
}

bitflags! {
    // Reference: <https://elixir.bootlin.com/linux/v6.18.2/source/include/uapi/linux/futex.h#L26>
    pub(crate) struct FutexFlags : u32 {
        const FUTEX_PRIVATE         = 128;
        const FUTEX_CLOCK_REALTIME  = 256;
    }
}

pub(crate) fn futex_op_and_flags_from_u32(bits: u32) -> Result<(FutexOp, FutexFlags)> {
    const FUTEX_OP_MASK: u32 = 0x0000_000F;
    const FUTEX_FLAGS_MASK: u32 = 0xFFFF_FFF0;

    let op = {
        let op_bits = bits & FUTEX_OP_MASK;
        FutexOp::try_from(op_bits)?
    };

    let flags = {
        let flags_bits = bits & FUTEX_FLAGS_MASK;
        FutexFlags::from_bits(flags_bits)
            .ok_or_else(|| Error::with_message(Errno::EINVAL, "invalid futex flags"))?
    };

    Ok((op, flags))
}
