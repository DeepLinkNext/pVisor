// SPDX-License-Identifier: MPL-2.0

use ostd::{
    arch::cpu::context::UserContext,
    irq::DisabledLocalIrqGuard,
    mm::VmIo,
    sync::Waiter,
    task::{Task, TaskOptions},
    user::{ReturnReason, UserContextApi, UserMode, UserModeHooks},
};

use super::{Thread, oops};
use crate::{
    context::current_userspace,
    cpu::LinuxAbi,
    prelude::*,
    process::{
        posix_thread::{AsPosixThread, FIRST_POSIX_TID, ThreadLocal},
        signal::{HandlePendingSignal, PauseReason, handle_pending_signal},
    },
    syscall::handle_syscall,
    thread::{AsThread, exception::handle_exception},
    vm::vmar::is_userspace_vaddr,
};

/// Prepares task options for a user thread.
pub(crate) fn user_task_options(
    user_ctx: Box<UserContext>,
    thread_ref: Arc<Thread>,
    thread_local: ThreadLocal,
) -> TaskOptions {
    let user_task_entry = move |user_ctx: UserContext| {
        let current_task = Task::current().unwrap();
        let current_thread = current_task.as_thread().unwrap();
        let current_posix_thread = current_thread.as_posix_thread().unwrap();
        let current_thread_local = current_task.as_thread_local().unwrap();
        let current_process = current_posix_thread.process();
        let (stop_waiter, _) = Waiter::new_pair();

        let mut user_mode = UserMode::new(user_ctx);
        debug!(
            "task entry: rip = {:#x}, rsp = {:#x}, rax = {:#x}",
            user_mode.context().instruction_pointer(),
            user_mode.context().stack_pointer(),
            user_mode.context().syscall_ret(),
        );

        // The `clone` syscall may require the child process to write its thread TID to the
        // specified address. Make sure that the store operation completes before we return control
        // to user space in the child process.
        let child_tid_ptr = current_thread_local.set_child_tid().get();
        if is_userspace_vaddr(child_tid_ptr) {
            // At this point, we can do almost nothing if the address is not valid and the store
            // operation fails. So we ignore the error here.
            let _ = current_userspace!().write_val(child_tid_ptr, &current_posix_thread.tid());
        }

        // A cached waker owns the task, so keep it on the entry stack, not in Task.
        let futex_wait = Default::default();
        let ctx = Context {
            process: current_process,
            futex_wait: &futex_wait,
            thread_local: current_thread_local,
            posix_thread: current_posix_thread,
            thread: current_thread.as_ref(),
            task: &current_task,
        };

        // The startup method is only executed when the first user thread starts up.
        if ctx.posix_thread.tid() == FIRST_POSIX_TID {
            crate::init::on_first_process_startup(&ctx);
        }

        run_user(&ctx, &mut user_mode, &stop_waiter);
    };

    let user_task_func = move || user_task_entry(*user_ctx);

    TaskOptions::new(move || {
        // TODO: If a kernel "oops" is caught, we should kill the entire
        // process rather than just ending the thread.
        let _ = oops::catch_panics_as_oops(user_task_func);
    })
    .data(thread_ref)
    .local_data(thread_local)
}

// Keep the syscall loop independent of the task initialization stack frame.
#[inline(never)]
fn run_user(ctx: &Context, user_mode: &mut UserMode, stop_waiter: &Waiter) {
    if ctx.thread.is_exited() {
        return;
    }
    loop {
        let return_reason = user_mode.execute(ctx);
        let user_ctx = user_mode.context_mut();
        match return_reason {
            ReturnReason::UserException => {
                let exception = user_ctx.take_exception().unwrap();
                ctx.thread_local.set_orig_syscall_ret(None);
                handle_exception(ctx, user_ctx, exception)
            }
            ReturnReason::UserSyscall => {
                ctx.thread_local
                    .set_orig_syscall_ret(Some(user_ctx.syscall_ret()));

                if !ctx.posix_thread.syscall_stop_interrupted(ctx, user_ctx) {
                    handle_syscall(ctx, user_ctx);

                    // A tracer can attach while the syscall is blocked.
                    ctx.posix_thread.syscall_stop_interrupted(ctx, user_ctx);
                }
            }
            ReturnReason::KernelEvent => {
                ctx.thread_local.set_orig_syscall_ret(None);
            }
        };

        // Only this thread can exit itself. A remote kill arrives as a signal.
        if ctx.thread.is_exited() || handle_pending_signal(user_ctx, ctx) {
            return;
        }

        // FIXME: Defer user handlers while stopped, but still process SIGKILL.
        while ctx.process.is_stopped() {
            let _ = stop_waiter.pause_until_by(
                || (!ctx.process.is_stopped()).then_some(()),
                PauseReason::StopBySignal,
            );
            if handle_pending_signal(user_ctx, ctx) {
                return;
            }
        }
    }
}

impl UserModeHooks for Context<'_> {
    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn syscall_redirect(&self) -> Option<ostd::user::SyscallRedirect> {
        crate::syscall::redirect::repeat(self)
    }

    fn has_kernel_event(&self) -> bool {
        self.has_pending()
    }

    #[inline]
    fn pre_user_run(&self, guard: &DisabledLocalIrqGuard) -> impl FnOnce(ostd::user::UserRunEnd) {
        self.thread_local
            .supp_user_context()
            .before_user_exec(guard);
        let finish = crate::time::cpu_runtime::begin_user(self.task, guard);
        move |end: ostd::user::UserRunEnd| {
            #[cfg(target_arch = "x86_64")]
            if end.redirect_hits != [0; 8] && crate::syscall::profile::enabled() {
                crate::syscall::profile::record_gateway(end.redirect_hits);
            }
            finish(end);
        }
    }
}
