// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use ostd::mm::VmIo;

use crate::{
    prelude::*,
    process::posix_thread::futex::{
        FutexFlags, FutexOp, FutexVisibility, WaitWord, futex_op_and_flags_from_u32, futex_requeue,
        futex_wait, futex_wait_bitset, futex_wake, futex_wake_bitset, futex_wake_op, wait_multiple,
    },
    syscall::SyscallReturn,
    time::{
        clocks::{MonotonicClock, RealTimeClock},
        timer::Timeout,
        timespec_t,
        wait::ManagedTimeout,
    },
};

pub(super) fn sys_futex(
    futex_addr: Vaddr,
    futex_op: i32,
    futex_val: u32,
    utime_addr: Vaddr,
    futex_new_addr: Vaddr,
    bitset: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let (futex_op, futex_flags) = futex_op_and_flags_from_u32(futex_op as _)?;
    debug!(
        "futex_op = {:?}, futex_flags = {:?}, futex_addr = 0x{:x}, futex_val = 0x{:x}",
        futex_op, futex_flags, futex_addr, futex_val
    );

    let get_futex_timeout = |timeout_addr: Vaddr| -> Result<Option<ManagedTimeout<'static>>> {
        if timeout_addr == 0 {
            return Ok(None);
        }

        let timeout = {
            let time_spec: timespec_t = ctx.user_space().read_val(timeout_addr)?;
            Duration::try_from(time_spec)?
        };

        let is_real_time = futex_flags.contains(FutexFlags::FUTEX_CLOCK_REALTIME);
        if is_real_time && futex_op == FutexOp::FUTEX_WAIT {
            // Reference:
            // <https://github.com/torvalds/linux/commit/4fbf5d6837bf81fd7a27d771358f4ee6c4f243f8>
            return_errno_with_message!(Errno::ENOSYS, "FUTEX_WAIT cannot use CLOCK_REALTIME");
        }

        let timeout = {
            // For `FUTEX_WAIT`, `timeout` is interpreted as a relative value. This differs from
            // other futex operations, where `timeout` is interpreted as an absolute value.
            // Reference: <https://www.man7.org/linux/man-pages/man2/FUTEX_WAIT.2const.html>
            if futex_op == FutexOp::FUTEX_WAIT {
                Timeout::After(timeout)
            } else {
                Timeout::When(timeout)
            }
        };

        let timer_manager = if is_real_time {
            debug!("futex timeout = {:?}, clock = CLOCK_REALTIME", timeout);
            RealTimeClock::timer_manager()
        } else {
            debug!("futex timeout = {:?}, clock = CLOCK_MONOTONIC", timeout);
            MonotonicClock::timer_manager()
        };

        Ok(Some(ManagedTimeout::new_with_manager(
            timeout,
            timer_manager,
        )))
    };

    let visibility = FutexVisibility::from(futex_flags);
    let res = match futex_op {
        FutexOp::FUTEX_WAIT => {
            let timeout = get_futex_timeout(utime_addr)?;
            futex_wait(futex_addr as _, futex_val as _, timeout, ctx, visibility).map(|_| 0)
        }
        FutexOp::FUTEX_WAIT_BITSET => {
            let timeout = get_futex_timeout(utime_addr)?;
            futex_wait_bitset(
                futex_addr as _,
                futex_val as _,
                timeout,
                bitset as _,
                ctx,
                visibility,
            )
            .map(|_| 0)
        }
        FutexOp::FUTEX_WAKE => {
            let max_count = futex_val_to_max_count(futex_val);
            futex_wake(futex_addr as _, max_count, visibility, &ctx.user_space())
        }
        FutexOp::FUTEX_WAKE_BITSET => {
            let max_count = futex_val_to_max_count(futex_val);
            futex_wake_bitset(
                futex_addr as _,
                max_count,
                bitset as _,
                visibility,
                &ctx.user_space(),
            )
        }
        FutexOp::FUTEX_REQUEUE | FutexOp::FUTEX_CMP_REQUEUE => {
            // Unlike WAKE, REQUEUE permits moving waiters without waking any.
            let max_nwakes = usize::try_from(futex_val.cast_signed()).map_err(|_| Errno::EINVAL)?;
            let max_nrequeues = usize::try_from(utime_addr as i32).map_err(|_| Errno::EINVAL)?;
            futex_requeue(
                futex_addr as _,
                max_nwakes,
                max_nrequeues,
                futex_new_addr as _,
                (futex_op == FutexOp::FUTEX_CMP_REQUEUE).then_some(bitset),
                ctx,
                visibility,
            )
        }
        FutexOp::FUTEX_WAKE_OP => {
            let futex_val_2 = utime_addr as u32;
            futex_wake_op(
                futex_addr,
                futex_new_addr,
                futex_val_to_max_count(futex_val),
                futex_val_to_max_count(futex_val_2),
                bitset,
                ctx,
                visibility,
            )
        }
        _ => {
            warn!("futex op = {:?}", futex_op);
            return_errno_with_message!(Errno::ENOSYS, "unsupported futex op");
        }
    }
    .map_err(wait_error)?;

    debug!("futex returns, tid = {}", ctx.posix_thread.tid());
    Ok(SyscallReturn::Return(res as _))
}

fn futex_val_to_max_count(futex_val: u32) -> usize {
    // Linux wakes one waiter even if `futex_val` is 0 or negative. To be
    // consistent with Linux, we set `max_count` to 1 if it is 0 or negative.
    // Reference: <https://elixir.bootlin.com/linux/v7.2/source/kernel/futex/waitwake.c#L219>
    (futex_val as i32).max(1) as usize
}

fn wait_error(err: Error) -> Error {
    match err.error() {
        Errno::ETIME => Error::new(Errno::ETIMEDOUT),
        Errno::EINTR => Error::new(Errno::ERESTARTSYS),
        _ => err,
    }
}

fn visibility(flags: u32) -> Result<FutexVisibility> {
    const FUTEX_32: u32 = 2;
    const PRIVATE_32: u32 = FUTEX_32 | 128;
    match flags {
        FUTEX_32 => Ok(FutexVisibility::Shared),
        PRIVATE_32 => Ok(FutexVisibility::Private),
        _ => return_errno!(Errno::EINVAL),
    }
}

fn word(value: u64) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::new(Errno::EINVAL))
}

fn deadline(addr: Vaddr, clock: i32, ctx: &Context) -> Result<Option<ManagedTimeout<'static>>> {
    if addr == 0 {
        return Ok(None);
    }
    let manager = match clock {
        0 => RealTimeClock::timer_manager(),
        1 => MonotonicClock::timer_manager(),
        _ => return_errno!(Errno::EINVAL),
    };
    let time = Duration::try_from(ctx.user_space().read_val::<timespec_t>(addr)?)?;
    Ok(Some(ManagedTimeout::new_with_manager(
        Timeout::When(time),
        manager,
    )))
}

pub(super) fn sys_futex_wait(
    addr: Vaddr,
    value: u64,
    mask: u64,
    flags: u32,
    time: Vaddr,
    clock: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let scope = visibility(flags)?;
    let value = word(value)?;
    let mask = word(mask)?;
    let timeout = deadline(time, clock, ctx)?;
    futex_wait_bitset(addr, value.cast_signed(), timeout, mask, ctx, scope).map_err(wait_error)?;
    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_futex_wake(
    addr: Vaddr,
    mask: u64,
    count: i32,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let scope = visibility(flags)?;
    // Unlike FUTEX_WAKE_BITSET, the dedicated call honors a zero wake count.
    let count = if count == 0 { 0 } else { count.max(1) as usize };
    let n = futex_wake_bitset(addr, count, word(mask)?, scope, &ctx.user_space())?;
    Ok(SyscallReturn::Return(n as _))
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Debug)]
struct FutexWaitV {
    value: u64,
    addr: Vaddr,
    flags: u32,
    reserved: u32,
}

fn read_words(addr: Vaddr, count: usize, ctx: &Context) -> Result<Vec<WaitWord>> {
    let space = ctx.user_space();
    let mut words = Vec::with_capacity(count);
    for i in 0..count {
        let ptr = addr
            .checked_add(i * size_of::<FutexWaitV>())
            .ok_or(Errno::EFAULT)?;
        let entry = space.read_val::<FutexWaitV>(ptr)?;
        if entry.reserved != 0 {
            return_errno!(Errno::EINVAL);
        }
        words.push(WaitWord {
            addr: entry.addr,
            visibility: visibility(entry.flags)?,
            expected: word(entry.value)?,
        });
    }
    Ok(words)
}

pub(super) fn sys_futex_waitv(
    addr: Vaddr,
    count: u32,
    flags: u32,
    time: Vaddr,
    clock: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if addr == 0 || flags != 0 || !(1..=128).contains(&count) {
        return_errno!(Errno::EINVAL);
    }
    let timeout = deadline(time, clock, ctx)?;
    let words = read_words(addr, count as usize, ctx)?;
    let index = wait_multiple(&words, timeout, ctx).map_err(wait_error)?;
    Ok(SyscallReturn::Return(index as _))
}

pub(super) fn sys_futex_requeue(
    addr: Vaddr,
    flags: u32,
    wake: i32,
    move_count: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if flags != 0 || addr == 0 {
        return_errno!(Errno::EINVAL);
    }
    let words = read_words(addr, 2, ctx)?;
    let (from, to) = (&words[0], &words[1]);
    if from.visibility != to.visibility || wake < 0 || move_count < 0 {
        return_errno!(Errno::EINVAL);
    }
    let n = futex_requeue(
        from.addr,
        wake as usize,
        move_count as usize,
        to.addr,
        Some(from.expected),
        ctx,
        from.visibility,
    )?;
    Ok(SyscallReturn::Return(n as _))
}
