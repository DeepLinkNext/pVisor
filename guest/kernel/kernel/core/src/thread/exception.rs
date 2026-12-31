// SPDX-License-Identifier: MPL-2.0

#[cfg(not(target_arch = "loongarch64"))]
use ostd::arch::cpu::context::CpuException;
#[cfg(target_arch = "loongarch64")]
use ostd::arch::cpu::context::CpuExceptionInfo as CpuException;
use ostd::{arch::cpu::context::UserContext, task::Task};

use crate::{
    prelude::*,
    process::signal::{
        constants::{BUS_ADRERR, SIGBUS},
        signals::fault::FaultSignal,
    },
    thread::kernel_thread::AsKernelThread,
    vm::vmar::{PageFaultInfo, Vmar},
};

#[inline(never)]
pub(super) fn handle_exception(ctx: &Context, user_ctx: &UserContext, exception: CpuException) {
    debug!("handle exception: {:#x?}", exception);

    if let Ok(page_fault_info) = PageFaultInfo::try_from(&exception) {
        let user_space = ctx.user_space();
        let vmar = user_space.vmar();
        match handle_user_page_fault(vmar, &page_fault_info) {
            Ok(()) => return,
            Err(e) if matches!(e.error(), Errno::ENXIO | Errno::ENOSPC) => {
                ctx.posix_thread.enqueue_signal(Box::new(FaultSignal::new(
                    SIGBUS,
                    BUS_ADRERR,
                    Some(page_fault_info.address() as u64),
                )));
                return;
            }
            Err(_) => (),
        }
    }

    // We cannot handle most exceptions. Send a fault signal to the current thread before returning
    // to user space.
    generate_fault_signal(exception, ctx, user_ctx);
}

/// A dying process may have woken its parent before its page tables and
/// deferred TLB references have been released. Allow one short interval for
/// teardown, with all VMAR locks dropped. Kernel copies can hold other locks
/// and must never take this path.
fn handle_user_page_fault(vmar: &Vmar, info: &PageFaultInfo) -> Result<()> {
    use core::time::Duration;

    use ostd::sync::Waiter;

    let Err(err) = vmar.handle_page_fault(info) else {
        return Ok(());
    };
    if err.error() != Errno::ENOMEM {
        return Err(report_fault(info, err));
    }
    if crate::vm::check_page_headroom().is_err() {
        crate::fs::reclaim_for_fault();
        if crate::vm::check_page_headroom().is_err() {
            let (waiter, _) = Waiter::new_pair();
            let _ = waiter.wait_until_or_timeout(
                || crate::vm::check_page_headroom().ok(),
                &Duration::from_millis(20),
            );
        }
    }
    handle_page_fault_from_vmar(vmar, info)
}

/// Handles the page fault occurs in the VMAR.
fn handle_page_fault_from_vmar(vmar: &Vmar, page_fault_info: &PageFaultInfo) -> Result<()> {
    vmar.handle_page_fault(page_fault_info)
        .map_err(|err| report_fault(page_fault_info, err))
}

fn report_fault(info: &PageFaultInfo, err: Error) -> Error {
    debug!(
        "page fault handler failed: info: {:#x?}, err: {:?}",
        info, err
    );
    err
}

/// A trait that converts CPU exceptions into fault signals.
///
/// This trait should be implemented by architecture-specific code for [`CpuException`].
pub(crate) trait ToFaultSignal {
    /// Converts a CPU exception into a fault signal.
    ///
    /// Returns `None` if the exception must be handled earlier and cannot be delivered as a signal.
    ///
    /// POSIX [requires] `SIGILL` and `SIGFPE` to report the address of the faulting instruction,
    /// and `SIGSEGV` and `SIGBUS` to report the address of the faulting memory reference. Linux
    /// behavior, however, is highly architecture-specific and does not always follow POSIX: for
    /// some exceptions, it reports neither the expected code nor the expected address. Linux may
    /// also attach an instruction address to `SIGTRAP`, but this behavior is not consistent across
    /// architectures.
    ///
    /// [requires]: https://pubs.opengroup.org/onlinepubs/009695399/basedefs/signal.h.html
    fn to_fault_signal(&self, user_ctx: &UserContext) -> Option<FaultSignal>;
}

/// Generates a fault signal for the current thread.
fn generate_fault_signal(exception: CpuException, ctx: &Context, user_ctx: &UserContext) {
    let Some(signal) = exception.to_fault_signal(user_ctx) else {
        panic!("`{:?}` cannot be handled via signals", exception);
    };
    ctx.posix_thread.enqueue_signal(Box::new(signal));
}

pub(super) fn page_fault_handler(info: &CpuException) -> Result<(), ()> {
    let task = Task::current().unwrap();
    let page_fault_info = PageFaultInfo::try_from(info).unwrap().for_kernel_access();

    if let Some(thread_local) = task.as_thread_local() {
        if thread_local.is_page_fault_disabled() {
            // Do nothing if the page fault handler is disabled. This will typically cause the
            // fallible memory operation to report EFAULT errors immediately.
            return Err(());
        }

        let user_space = CurrentUserSpace::new(thread_local);
        handle_page_fault_from_vmar(user_space.vmar(), &page_fault_info).map_err(|_| ())
    } else {
        let vmar = task
            .as_kernel_thread()
            .and_then(|kernel_thread| kernel_thread.vmar())
            .ok_or(())?;
        handle_page_fault_from_vmar(vmar, &page_fault_info).map_err(|_| ())
    }
}
