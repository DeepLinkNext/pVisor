// SPDX-License-Identifier: MPL-2.0

use aster_rights::ReadWriteOp;
#[cfg(target_arch = "x86_64")]
use ostd::arch::cpu::context::{FsBase, GsBase};
use ostd::{
    arch::cpu::context::{FpuContext, UserContext},
    mm::VmIo,
    sync::Waiter,
    user::UserContextApi,
};

use super::process_vm::activate_vmar;
use crate::{
    fs::vfs::path::{Path, PerMountFlags},
    prelude::*,
    process::{
        ContextSetNsAdminApi, ContextUnshareAdminApi, Credentials, INIT_STACK_SIZE, Process,
        ResourceType,
        credentials::{ExecCred, FileCapabilities},
        pid_table,
        posix_thread::{
            AsPosixThread, ContextPthreadAdminApi, ThreadLocal, ThreadName, ptrace::PtraceEvent,
            sigkill_other_threads,
        },
        process_vm::{MAX_LEN_STRING_ARG, MAX_NR_STRING_ARGS, ProcessVm},
        program_loader::{ProgramToLoad, UndetectedExecutable, elf::ElfLoadInfo},
        signal::{
            HandlePendingSignal, PauseReason, SigStack,
            constants::{SIGCHLD, SIGKILL},
            signals::kernel::KernelSignal,
        },
    },
    vm::vmar::VmarHandle,
};

pub(crate) fn do_execve(
    executable: UndetectedExecutable,
    thread_name: ThreadName,
    argv_ptr_ptr: Vaddr,
    envp_ptr_ptr: Vaddr,
    ctx: &Context,
    user_context: &mut UserContext,
) -> Result<()> {
    // Linux bprm_stack_limits reserves at least ARG_MAX and at most 3/4 of _STK_LIM.
    let stack = ctx
        .process
        .resource_limits()
        .get_rlimit(ResourceType::RLIMIT_STACK)
        .get_cur();
    let limit = (stack as usize / 4).clamp(131_072, INIT_STACK_SIZE / 4 * 3);
    let mut remaining = limit
        .checked_sub(executable.execfn().as_bytes_with_nul().len())
        .ok_or(Errno::E2BIG)?;
    let mut argv = read_cstring_vec(argv_ptr_ptr, &mut remaining, ctx)?;
    if argv.is_empty() {
        remaining = remaining
            .checked_sub(size_of::<Vaddr>() + 1)
            .ok_or(Errno::E2BIG)?;
        argv.push(CString::default());
    }
    let envp = read_cstring_vec(envp_ptr_ptr, &mut remaining, ctx)?;
    let string_limit = limit - (argv.len() + envp.len()) * size_of::<Vaddr>();

    let fs_ref = ctx.thread_local.borrow_fs();
    let path_resolver = fs_ref.resolver().read();

    debug!(
        "file path: {:?}, argv = {:?}, envp = {:?}",
        path_resolver.make_abs_path(executable.path()).into_string(),
        argv,
        envp
    );

    let program_to_load = ProgramToLoad::from_executable(executable, &path_resolver, argv, envp)?;
    program_to_load.check_string_limit(string_limit)?;
    let no_new_privs = ctx.posix_thread.credentials().no_new_privs();
    let exec_cred = prepare_exec_cred(program_to_load.elf_path(), ctx)?;

    // /proc/self/exe identifies the interpreter, while AT_EXECFN retains the script path.
    let process_vm = ProcessVm::new(program_to_load.elf_path().clone());
    process_vm.set_dumpable(exec_cred.dumpable);
    process_vm.set_coredump_filter(ctx.user_space().vmar().process_vm().coredump_filter());
    let new_vmar = VmarHandle::new(process_vm);
    let elf_load_info = program_to_load.load_to_vmar(&new_vmar, &path_resolver)?;

    // Ensure no other thread is concurrently performing exit_group or execve.
    // If such an operation is in progress, return EAGAIN.
    let mut task_set = ctx.process.tasks().lock();
    // A concurrent seccomp TSYNC may have forbidden the prepared privilege gain.
    if no_new_privs != ctx.posix_thread.credentials().no_new_privs() {
        return_errno!(Errno::EAGAIN);
    }
    if task_set.has_exited_group() || task_set.in_execve() {
        return_errno_with_message!(
            Errno::EAGAIN,
            "the process has exited or has already executed a new program"
        );
    }
    task_set.start_execve();

    // Terminate all other threads
    sigkill_other_threads(ctx.task, &task_set);
    drop(task_set);

    let former_tid = ctx.posix_thread.tid();

    // After this point, failures in subsequent operations are fatal: the process
    // state may be left inconsistent and it can never return to user mode.

    let res = do_execve_no_return(
        ctx,
        user_context,
        thread_name,
        new_vmar,
        &elf_load_info,
        exec_cred,
    );

    if res.is_ok() {
        ctx.posix_thread
            .ptrace_may_stop_on(PtraceEvent::Exec(former_tid), ctx, user_context);
    } else {
        ctx.posix_thread
            .enqueue_signal(Box::new(KernelSignal::new(SIGKILL)));
    }

    ctx.process.tasks().lock().finish_execve();

    res
}

fn read_cstring_vec(
    array_ptr: Vaddr,
    remaining: &mut usize,
    ctx: &Context,
) -> Result<Vec<CString>> {
    // On Linux, argv pointer and envp pointer can be specified as NULL.
    if array_ptr == 0 {
        return Ok(Vec::new());
    }

    let mut res = Vec::new();
    let mut read_addr = array_ptr;
    let mut pointers = [0usize; 16];
    let user_space = ctx.user_space();
    while res.len() < MAX_NR_STRING_ARGS {
        // Only a required, unaligned pointer may span two pages.
        let page_slots = (PAGE_SIZE - read_addr % PAGE_SIZE) / size_of::<Vaddr>();
        let count = page_slots
            .max(1)
            .min(pointers.len())
            .min(MAX_NR_STRING_ARGS - res.len());
        user_space.read_slice(read_addr, &mut pointers[..count])?;
        for &ptr in &pointers[..count] {
            if ptr == 0 {
                return Ok(res);
            }
            *remaining = remaining
                .checked_sub(size_of::<Vaddr>())
                .ok_or(Errno::E2BIG)?;
            let cstring = user_space
                .read_cstring(ptr, MAX_LEN_STRING_ARG.min(*remaining))
                .map_err(|err| {
                    if err.error() == Errno::ENAMETOOLONG {
                        Error::with_message(
                            Errno::E2BIG,
                            "there are too many bytes in the argument",
                        )
                    } else {
                        err
                    }
                })?;
            *remaining -= cstring.as_bytes_with_nul().len();
            res.push(cstring);
        }
        read_addr += count * size_of::<Vaddr>();
    }

    return_errno_with_message!(Errno::E2BIG, "there are too many arguments");
}

/// Prepares credential changes.
fn prepare_exec_cred(elf_path: &Path, ctx: &Context) -> Result<ExecCred> {
    let credentials = ctx.posix_thread.credentials();
    if elf_path
        .mount_node()
        .flags()
        .contains(PerMountFlags::NOSUID)
    {
        return credentials.prepare_exec_cred(None, None, None);
    }

    let current_user_ns_owner_uid = ctx.thread_local.borrow_user_ns().owner_uid()?;
    let file_capabilities =
        FileCapabilities::read_from_inode(elf_path.inode())?.filter(|file_capabilities| {
            file_capabilities
                .root_uid()
                .map_or(current_user_ns_owner_uid.is_root(), |root_uid| {
                    // FIXME: When creating new user namespaces is supported, compare file
                    // capability root IDs against the current namespace owner UID mapped into
                    // the initial user namespace.
                    root_uid == current_user_ns_owner_uid
                })
        });
    let elf_mode = elf_path.mode()?;
    let setuid = if elf_mode.has_set_uid() {
        Some(elf_path.owner()?)
    } else {
        None
    };
    let setgid = if elf_mode.has_set_gid() {
        Some(elf_path.group()?)
    } else {
        None
    };

    credentials.prepare_exec_cred(file_capabilities, setuid, setgid)
}

fn do_execve_no_return(
    ctx: &Context,
    user_context: &mut UserContext,
    thread_name: ThreadName,
    new_vmar: VmarHandle,
    elf_load_info: &ElfLoadInfo,
    exec_cred: ExecCred,
) -> Result<()> {
    let Context {
        process,
        thread_local,
        posix_thread,
        ..
    } = ctx;

    // Wait for all other threads to terminate,
    // then promote the current thread to be the process's main thread if necessary.
    wait_other_threads_exit(ctx)?;
    posix_thread.wake_robust_list(ctx);
    make_current_main_thread(ctx);

    // Activate the new VMAR in the current context and apply file-capability changes,
    // while holding the process VMAR lock.
    // This prevents race conditions when checking access permissions while opening
    // `/proc/[pid]/mem` or `/proc/[pid]/maps`.
    let (vmar_guard, old_vmar) = activate_vmar(ctx, new_vmar);
    apply_exec_cred(process, &ctx.credentials_mut(), exec_cred)?;
    drop(vmar_guard);
    drop(old_vmar);

    let new_proxy = thread_local.borrow_ns_proxy().unwrap().for_new_vm();
    if let Some(proxy) = new_proxy {
        ctx.set_ns_proxy(proxy);
    }

    thread_local.clear_child_tid().set(0);

    // Set up the CPU context.
    set_cpu_context(thread_local, user_context, elf_load_info);

    // If this was a vfork child, reset vfork-specific state.
    reset_vfork_child(process);

    // Unshare file descriptor table and close files with O_CLOEXEC flag.
    unshare_and_close_files(ctx);

    // Set the thread name.
    *posix_thread.thread_name().lock() = thread_name;

    // Unshare and reset signal dispositions to their default actions.
    unshare_and_reset_sigdispositions(process);
    // Reset the alternate signal stack to its default state.
    *thread_local.sig_stack().borrow_mut() = SigStack::default();
    // Restore the process exit signal to SIGCHLD.
    process.set_exit_signal(SIGCHLD);

    Ok(())
}

fn wait_other_threads_exit(ctx: &Context) -> Result<()> {
    let is_main_thread = ctx.posix_thread.tid() == ctx.process.pid();

    let mut tasks = ctx.process.tasks().lock();
    loop {
        if is_main_thread {
            if tasks.as_slice().len() == 1 {
                return Ok(());
            }
        } else if tasks.as_slice().len() == 2 && tasks.has_exited_main() {
            return Ok(());
        }

        // Wait until any signal comes or any other thread exits.
        let (waiter, waker) = Waiter::new_pair();

        ctx.posix_thread
            .set_signalled_waker(waker.clone(), PauseReason::Sleep);
        if ctx.has_pending_sigkill() {
            ctx.posix_thread.clear_signalled_waker();
            return_errno_with_message!(Errno::EAGAIN, "the current thread has received SIGKILL");
        }

        tasks.set_execve_waker(waker);
        drop(tasks);

        waiter.wait();

        ctx.posix_thread.clear_signalled_waker();

        tasks = ctx.process.tasks().lock();
        tasks.clear_execve_waker();
    }
}

fn make_current_main_thread(ctx: &Context) {
    let pid = ctx.process.pid();
    let old_tid = ctx.posix_thread.tid();

    // The current thread is already the main thread.
    if old_tid == pid {
        return;
    }

    // The current thread is not the main thread.

    let membership = crate::fs::cgroupfs::CgroupMembership::read_lock();
    // Lock order: PID table -> tracer.tracees -> tasks of process
    let mut pid_table = pid_table::pid_table_mut();
    let tracer = ctx.posix_thread.tracer();
    let mut tracer_tracees = tracer
        .as_ref()
        .map(|tracer| tracer.as_posix_thread().unwrap().tracees().unwrap().lock());
    let mut tasks = ctx.process.tasks().lock();

    assert!(tasks.has_exited_main());
    assert!(tasks.in_execve());
    assert_eq!(tasks.as_slice().len(), 2);
    assert!(core::ptr::eq(ctx.task, tasks.as_slice()[1].as_ref()));

    super::rlimit::release_task(tasks.main().as_posix_thread().unwrap());
    membership.release_thread(&ctx.process);
    tasks.swap_main();
    ctx.posix_thread.set_main(pid);

    if let Some(tracer_tracees) = tracer_tracees.as_mut()
        && let Some(tracee) = tracer_tracees.remove(&old_tid)
    {
        tracer_tracees.insert(pid, tracee);
    }

    drop(tasks);
    drop(tracer_tracees);

    let thread = pid_table.take_thread(old_tid).unwrap();
    pid_table.replace_thread(pid, &thread);
}

fn set_cpu_context(
    thread_local: &ThreadLocal,
    user_context: &mut UserContext,
    elf_load_info: &ElfLoadInfo,
) {
    let supp = thread_local.supp_user_context();

    // Reset FPU context.
    supp.fpu().set(FpuContext::new());

    // Clear the TLS pointer.
    #[cfg(target_arch = "x86_64")]
    {
        supp.fs_base().set(FsBase::default());
        supp.gs_base().set(GsBase::default());
    }

    // Reset the user register context.
    *user_context = UserContext::default();

    // Set the new instruction pointer to the ELF entry point.
    user_context.set_instruction_pointer(elf_load_info.entry_point as _);
    debug!("entry_point: 0x{:x}", elf_load_info.entry_point);
    // Set the new user-space stack pointer.
    user_context.set_stack_pointer(elf_load_info.user_stack_top as _);
    debug!("user stack top: 0x{:x}", elf_load_info.user_stack_top);
}

/// Applies prepared credentials.
fn apply_exec_cred(
    process: &Process,
    credentials: &Credentials<ReadWriteOp>,
    exec_cred: ExecCred,
) -> Result<()> {
    if exec_cred.will_change_ids() {
        process.clear_parent_death_signal();
    }
    credentials.apply_exec_cred(exec_cred)?;

    Ok(())
}

fn reset_vfork_child(process: &Process) {
    if process.status().is_vfork_child() {
        // Resumes the parent process.
        process.status().set_vfork_child(false);
        let parent = process.parent().lock().process().upgrade().unwrap();
        parent.children_wait_queue().wake_all();
    }
}

fn unshare_and_close_files(ctx: &Context) {
    ctx.unshare_files();

    let closed_files = {
        let file_table = ctx.thread_local.borrow_file_table();
        let mut file_table_locked = file_table.unwrap().write();
        file_table_locked.close_files_on_exec()
    };
    drop(closed_files);
}

fn unshare_and_reset_sigdispositions(process: &Process) {
    let mut sig_dispositions = process.sig_dispositions().lock();

    let mut new = *sig_dispositions.lock();
    new.inherit();

    *sig_dispositions = Arc::new(Mutex::new(new));
}
