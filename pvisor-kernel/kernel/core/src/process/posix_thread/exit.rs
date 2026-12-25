// SPDX-License-Identifier: MPL-2.0

use ostd::{arch::cpu::context::UserContext, mm::VmIo, task::Task};

use super::{
    AsPosixThread, ThreadLocal,
    futex::{FutexVisibility, futex_wake},
    ptrace::PtraceEvent,
    robust_list::wake_robust_futex,
};
use crate::{
    fs::cgroupfs::CgroupMembership,
    prelude::*,
    process::{
        TermStatus,
        exit::{drop_after, exit_process},
        pid_table,
        signal::{constants::SIGKILL, signals::kernel::KernelSignal},
        task_set::TaskSet,
    },
    thread::AsThread,
};

/// Exits the current POSIX thread.
///
/// # Panics
///
/// If the current thread is not a POSIX thread, this method will panic.
pub(crate) fn do_exit(term_status: TermStatus, ctx: &Context, user_ctx: &mut UserContext) {
    exit_internal(term_status, false, ctx, user_ctx);
}

/// Kills all threads and exits the current POSIX process.
///
/// # Panics
///
/// If the current thread is not a POSIX thread, this method will panic.
pub(crate) fn do_exit_group(term_status: TermStatus, ctx: &Context, user_ctx: &mut UserContext) {
    exit_internal(term_status, true, ctx, user_ctx);
}

/// Exits the current POSIX thread or process.
//
// A mutable reference to `user_ctx` is needed because exiting a traced thread
// may trigger a "exit" ptrace-event-stop, which snapshots the current user
// register state and may later restore tracer-updated registers.
fn exit_internal(
    term_status: TermStatus,
    is_exiting_group: bool,
    ctx: &Context,
    user_ctx: &mut UserContext,
) {
    let exit_code = term_status.as_u32();
    ctx.posix_thread
        .ptrace_may_stop_on(PtraceEvent::Exit(exit_code), ctx, user_ctx);

    let current_task = Task::current().unwrap();
    let current_thread = current_task.as_thread().unwrap();
    let posix_thread = current_thread.as_posix_thread().unwrap();
    let thread_local = current_task.as_thread_local().unwrap();
    let posix_process = posix_thread.process();

    let membership = CgroupMembership::read_lock();
    let is_leader = posix_thread.tid() == posix_process.pid();
    let is_last_thread = {
        let mut tasks = posix_process.tasks().lock();
        let has_exited_group = tasks.has_exited_group();
        let in_evecve = tasks.in_execve();

        if is_exiting_group && !has_exited_group && !in_evecve {
            sigkill_other_threads(&current_task, &tasks);
            tasks.set_exited_group();
        }

        // According to Linux's behavior, the last thread's exit code will become the process's
        // exit code, so here we should just overwrite the old value (if any).
        if !has_exited_group && !in_evecve {
            posix_process.status().set_exit_code(exit_code);
        }

        posix_thread.set_exit_code(exit_code);

        // We should only change the thread status when running as the thread, so no race
        // conditions can occur in between.
        if current_thread.is_exited() {
            return;
        }
        current_thread.exit();

        tasks.remove_exited(&current_task)
    };
    // The leader stays charged until wait or a sibling's exec replaces it.
    if !is_leader {
        membership.release_thread(&posix_process);
        crate::process::rlimit::release_task(posix_thread);
    }
    drop(membership);

    // This is put after `current_thread.exit()`,
    // so `attach_tracee` will observe that the tracer has exited while
    // holding the `tracees` lock, and can not race with `clear_tracees`.
    posix_thread.clear_tracees();

    if let Some(tracer) = posix_thread.tracer() {
        let tracer = tracer.as_posix_thread().unwrap();
        tracer.process().children_wait_queue().wake_all();
    }

    // According to Linux behavior, the main thread shouldn't be removed from the table until the
    // process is reaped by its parent.
    if !is_leader {
        pid_table::pid_table_mut().remove_thread(posix_thread.tid());
    }

    wake_clear_ctid(thread_local);

    posix_thread.wake_robust_list(ctx);

    // Drop fields in `PosixThread`.
    drop_after!(posix_thread.file_table().lock().take());
    drop_after!(posix_thread.ns_proxy().lock().take());

    // Drop fields in `ThreadLocal`.
    drop_after!(thread_local.vmar().borrow_mut().take());
    drop_after!(thread_local.borrow_file_table_mut().remove());
    drop_after!(thread_local.borrow_ns_proxy_mut().remove());

    if is_last_thread {
        exit_process(&posix_process);
    }
}

/// Sends `SIGKILL` to all other threads in the current process.
pub(in crate::process) fn sigkill_other_threads(current_task: &Task, task_set: &TaskSet) {
    debug_assert!(
        task_set
            .as_slice()
            .iter()
            .any(|task| core::ptr::eq(current_task, task.as_ref()))
    );

    for task in task_set.as_slice() {
        if core::ptr::eq(current_task, task.as_ref()) {
            continue;
        }
        task.as_posix_thread()
            .unwrap()
            .enqueue_signal(Box::new(KernelSignal::new(SIGKILL)));
    }
}

/// Writes zero to `clear_child_tid` and performs a futex wake.
fn wake_clear_ctid(thread_local: &ThreadLocal) {
    let clear_ctid = thread_local.clear_child_tid().get();

    if clear_ctid == 0 {
        return;
    }

    let user_space = CurrentUserSpace::new(thread_local);
    let _ = user_space
        .write_val(clear_ctid, &0u32)
        .inspect_err(|err| debug!("exit: cannot clear the child TID: {:?}", err));
    let _ = futex_wake(clear_ctid, 1, FutexVisibility::Shared, &user_space)
        .inspect_err(|err| debug!("exit: cannot wake the futex on the child TID: {:?}", err));

    thread_local.clear_child_tid().set(0);
}

impl super::PosixThread {
    pub(in crate::process) fn wake_robust_list(&self, ctx: &Context) {
        let addr = self.robust_head();
        if addr == 0 {
            return;
        }
        self.set_robust_head(0);
        let Ok(head) = ctx.user_space().read_val::<super::RobustListHead>(addr) else {
            return;
        };
        for futex in head.futexes(addr) {
            if wake_robust_futex(futex, self.tid()).is_err() {
                break;
            }
        }
    }
}
