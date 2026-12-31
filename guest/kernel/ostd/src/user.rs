// SPDX-License-Identifier: MPL-2.0

//! User mode.

use crate::{
    arch::{cpu::context::UserContext, trap::TrapFrame},
    irq::DisabledLocalIrqGuard,
};

/// The internal interface that every CPU architecture-specific [`UserContext`] implements.
///
/// This should only used in [`UserMode`]. It is only visible in `ostd`.
pub(crate) trait UserContextApiInternal {
    /// Starts executing in the user mode.
    fn execute<T: UserModeHooks>(&mut self, hooks: &T) -> ReturnReason;

    /// Uses the information inside CpuContext to build a trapframe
    fn as_trap_frame(&self) -> TrapFrame;
}

/// The common interface that every CPU architecture-specific [`UserContext`] implements.
pub trait UserContextApi {
    /// Sets the instruction pointer
    fn set_instruction_pointer(&mut self, ip: usize);

    /// Gets the instruction pointer
    fn instruction_pointer(&self) -> usize;

    /// Sets the stack pointer
    fn set_stack_pointer(&mut self, sp: usize);

    /// Gets the stack pointer
    fn stack_pointer(&self) -> usize;
}

/// Code execution in the user mode.
///
/// This type enables executing the code in user space from a task in the kernel
/// space safely.
///
/// Here is a sample code on how to use `UserMode`.
///
/// ```no_run
/// # fn handle_return(_reason: crate::user::ReturnReason) {}
/// #
/// use crate::{
///     arch::cpu::context::UserContext,
///     user::{DummyUserHooks, UserMode},
/// };
///
/// let user_ctx = UserContext::default();
/// let mut user_mode = UserMode::new(user_ctx);
///
/// // Note: Users should activate a suitable `VmSpace` before to support
/// // user-mode execution.
///
/// loop {
///     // Execute in the user space until some interesting events occur.
///     let return_reason = user_mode.execute(&DummyUserHooks);
///     // Handle the event, e.g., a system call.
///     handle_return(return_reason);
/// }
/// ```
pub struct UserMode {
    context: UserContext,
}

// An instance of `UserMode` is bound to the current task. So it must not be sent to other tasks.
impl !Send for UserMode {}
// Note that implementing `!Sync` is unnecessary
// because entering the user space via `UserMode` requires taking a mutable reference.

impl UserMode {
    /// Creates a new `UserMode`.
    pub fn new(context: UserContext) -> Self {
        Self { context }
    }

    /// Starts executing in the user mode. Make sure current task is the task in `UserMode`.
    ///
    /// The method returns for one of three possible reasons indicated by [`ReturnReason`].
    /// 1. A system call is issued by the user space;
    /// 2. A CPU exception is triggered by the user space;
    /// 3. A kernel event is pending, as indicated by the given closure.
    ///
    /// After handling whatever user or kernel events that
    /// cause the method to return
    /// and updating the user-mode CPU context,
    /// this method can be invoked again to go back to the user space.
    #[track_caller]
    #[inline(always)]
    pub fn execute<T: UserModeHooks>(&mut self, hooks: &T) -> ReturnReason {
        // On x86 the entry check shares its RFLAGS read with the IRQ guard.
        #[cfg(not(target_arch = "x86_64"))]
        crate::task::atomic_mode::might_sleep();
        #[cfg(target_arch = "x86_64")]
        let report = crate::mm::tlb::backlog::needs_progress();
        #[cfg(not(target_arch = "x86_64"))]
        let report = true;
        if report {
            crate::sync::report_before_user_entry();
        }
        self.context.execute(hooks)
    }

    /// Returns an immutable reference the user-mode CPU context.
    pub fn context(&self) -> &UserContext {
        &self.context
    }

    /// Returns a mutable reference the user-mode CPU context.
    pub fn context_mut(&mut self) -> &mut UserContext {
        &mut self.context
    }
}

/// A reason as to why the control of the CPU is returned from
/// the user space to the kernel.
#[derive(Debug, Eq, PartialEq)]
pub enum ReturnReason {
    /// A system call is issued by the user space.
    UserSyscall,
    /// A CPU exception is triggered by the user space.
    UserException,
    /// A kernel event is pending
    KernelEvent,
}

/// Architecture-specific timing information for one return from user space.
/// Consumed by the matching completion hook while local IRQs are disabled.
pub struct UserRunEnd {
    /// Start of this user interval, shared with gateway steal-time validation.
    /// Absent when execution-clock accounting is disabled.
    #[cfg(target_arch = "x86_64")]
    pub start: Option<crate::timer::RuntimeSample>,
    #[cfg(target_arch = "x86_64")]
    pub(crate) tsc: u64,
    /// Cycles spent in completed in-entry redirects, excluding interrupted samples.
    #[cfg(target_arch = "x86_64")]
    pub redirect_cycles: u64,
    /// Completed calls by selector. The last byte is reserved and always zero.
    #[cfg(target_arch = "x86_64")]
    pub redirect_hits: [u8; 8],
}

/// Register-only redirects for the next uninterrupted user run.
#[cfg(target_arch = "x86_64")]
pub struct SyscallRedirect {
    /// Indexed by syscall number. Selector 0 requires a null first argument;
    /// 1..=6 select consecutive u32 fields. All other values mean fallback.
    pub selectors: &'static [u8; 256],
    /// Low canonical continuation for selector zero. Zero disables it.
    pub null_target: usize,
    /// Low canonical continuation for word reads. Zero disables them.
    pub word_target: usize,
    /// Byte offset of the first word, encoded with field displacement in
    /// the high 16 bits of RAX. The low 48 bits carry the caller's PC.
    pub offset: u16,
}

/// Hooks that will be called during [`UserMode::execute`].
pub trait UserModeHooks {
    /// Selects repeatable redirects with IRQs masked on a uniprocessor.
    /// The selection expires on the next full trap. Default: normal dispatch.
    #[cfg(target_arch = "x86_64")]
    fn syscall_redirect(&self) -> Option<SyscallRedirect> {
        None
    }

    /// Checks whether a kernel event is pending.
    ///
    /// This method will be called after user space is interrupted
    /// by external interrupts. If the result is `true`,
    /// [`UserMode::execute`] will return with [`ReturnReason::KernelEvent`].
    fn has_kernel_event(&self) -> bool {
        false
    }

    /// Prepares user space execution and returns the completion hook.
    ///
    /// This method will be called just before entering user space.
    /// Local IRQs are disabled and will only be enabled after entering user space.
    /// The hook runs once on the same CPU before handling the trap or enabling IRQs.
    fn pre_user_run(&self, _guard: &DisabledLocalIrqGuard) -> impl FnOnce(UserRunEnd) {
        |_| {}
    }
}

/// A struct that provides dummy (no-op) user mode hooks.
pub struct DummyUserHooks;

impl UserModeHooks for DummyUserHooks {}
