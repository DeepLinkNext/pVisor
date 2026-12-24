// SPDX-License-Identifier: MPL-2.0

use ostd::sync::{LocalIrqDisabled, WaitQueue};

use super::{ProcessGroup, Session};
use crate::prelude::*;

/// The job control for terminals like TTY and pty.
///
/// This structure is used to support the shell job control, allowing users to
/// run commands in the foreground or in the background. To achieve this, this
/// structure internally manages the session and the foreground process group
/// for a terminal.
pub(crate) struct JobControl {
    inner: SpinLock<Inner, LocalIrqDisabled>,
    wait_queue: WaitQueue,
}

#[derive(Default)]
struct Inner {
    session: Weak<Session>,
    foreground: Weak<ProcessGroup>,
    hung_up: bool,
}

impl JobControl {
    /// Creates a new `JobControl`.
    pub(crate) fn new() -> Self {
        Self {
            inner: SpinLock::new(Inner::default()),
            wait_queue: WaitQueue::new(),
        }
    }

    // *************** Session ***************

    /// Returns the session whose controlling terminal is this terminal.
    pub(super) fn session(&self) -> Option<Arc<Session>> {
        self.inner.lock().session.upgrade()
    }

    /// Sets the session whose controlling terminal is this terminal.
    ///
    /// # Errors
    ///
    /// This method will fail with `EPERM` if the terminal is already a controlling terminal of
    /// another session.
    ///
    /// # Panics
    ///
    /// The caller needs to ensure that the foreground process group actually belongs to the
    /// session. Otherwise, this method may panic.
    pub(super) fn set_session(
        &self,
        session: &Arc<Session>,
        foreground: &Arc<ProcessGroup>,
    ) -> Result<()> {
        let mut inner = self.inner.lock();

        if inner.hung_up {
            return_errno!(Errno::EIO);
        }
        if inner.session.upgrade().is_some() {
            return_errno_with_message!(
                Errno::EPERM,
                "the terminal is already a controlling terminal of another session"
            );
        }

        inner.session = Arc::downgrade(session);
        inner.foreground = Arc::downgrade(foreground);

        Ok(())
    }

    /// Unsets the session because its controlling terminal is no longer this terminal.
    ///
    /// This method will return the foreground process group before the session is cleared.
    ///
    /// # Panics
    ///
    /// The caller needs to ensure that the session was previously set. Otherwise this method may
    /// panic.
    pub(super) fn unset_session(&self) -> Option<Arc<ProcessGroup>> {
        let mut inner = self.inner.lock();

        debug_assert!(inner.session.upgrade().is_some());

        let foreground = inner.foreground.upgrade();
        inner.session = Weak::new();
        inner.foreground = Weak::new();
        drop(inner);
        self.wait_queue.wake_all();

        foreground
    }

    /// Detach the controlling terminal on the last PTY master close.
    pub(crate) fn hangup(&self) {
        use crate::process::signal::{
            constants::{SIGCONT, SIGHUP},
            signals::kernel::KernelSignal,
        };

        let session = {
            let mut inner = self.inner.lock();
            inner.hung_up = true;
            inner.session.upgrade()
        };
        let Some(session) = session else { return };
        // Recheck after acquiring the locks in session -> job control order.
        let mut guard = session.lock();
        if !guard
            .terminal()
            .is_some_and(|tty| core::ptr::eq(tty.job_control(), self))
        {
            return;
        }
        guard.set_terminal(None);
        self.unset_session();
        drop(guard);
        if let Some(leader) = session.leader() {
            leader.enqueue_signal(Box::new(KernelSignal::new(SIGHUP)));
            leader.enqueue_signal(Box::new(KernelSignal::new(SIGCONT)));
        }
    }

    // *************** Foreground process group ***************

    /// Returns the foreground process group.
    pub(crate) fn foreground(&self) -> Option<Arc<ProcessGroup>> {
        self.inner.lock().foreground.upgrade()
    }

    /// Sets the foreground process group.
    ///
    /// # Panics
    ///
    /// The caller needs to ensure that foreground process group actually belongs to the session
    /// whose controlling terminal is this terminal. Otherwise this method may panic.
    pub(super) fn set_foreground(&self, process_group: &Arc<ProcessGroup>) {
        let mut inner = self.inner.lock();

        debug_assert!(Arc::ptr_eq(
            process_group.session(),
            &inner.session.upgrade().unwrap()
        ));
        inner.foreground = Arc::downgrade(process_group);

        self.wait_queue.wake_all();
    }

    /// Waits until the current process is in the foreground process group.
    ///
    /// Note that we only wait if the terminal is the our controlling terminal. If it isn't, the
    /// method returns immediately without an error. This should match the Linux behavior where the
    /// SIGTTIN won't be sent if we're reading the terminal that is the controlling terminal of
    /// another session.
    ///
    /// # Panics
    ///
    /// This method will panic if it is not called in the process context.
    pub(crate) fn wait_until_in_foreground(&self) -> Result<()> {
        let current = current!();

        self.wait_queue.pause_until(|| {
            let process_group_mut = current.process_group.lock();
            let process_group = process_group_mut.as_ref().unwrap();
            let session = process_group.session();

            let inner = self.inner.lock();
            if !inner
                .session
                .upgrade()
                .is_some_and(|terminal_session| Arc::ptr_eq(&terminal_session, session))
            {
                // The terminal is not our controlling terminal. Don't wait.
                return Some(());
            }

            inner
                .foreground
                .upgrade()
                .is_some_and(|terminal_foregroup| Arc::ptr_eq(&terminal_foregroup, process_group))
                .then_some(())
        })
    }
}

impl Default for JobControl {
    fn default() -> Self {
        Self::new()
    }
}
