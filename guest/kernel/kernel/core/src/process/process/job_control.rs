// SPDX-License-Identifier: MPL-2.0

use ostd::sync::LocalIrqDisabled;

use super::{ProcessGroup, Session};
use crate::{
    prelude::*,
    process::{
        posix_thread::AsPosixThread,
        signal::{
            constants::{SIGCONT, SIGHUP, SIGTTIN, SIGTTOU},
            sig_num::SigNum,
            signals::kernel::KernelSignal,
        },
    },
};

/// The job control for terminals like TTY and pty.
///
/// This structure is used to support the shell job control, allowing users to
/// run commands in the foreground or in the background. To achieve this, this
/// structure internally manages the session and the foreground process group
/// for a terminal.
pub(crate) struct JobControl {
    inner: SpinLock<Inner, LocalIrqDisabled>,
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
        foreground
    }

    /// Detach the controlling terminal on the last PTY master close.
    pub(crate) fn hangup(&self) {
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
    }

    /// Check a controlling TTY read before consuming input.
    pub(crate) fn check_read(&self) -> Result<()> {
        self.check_access(SIGTTIN)
    }

    /// Check a controlling TTY write when TOSTOP is enabled.
    pub(crate) fn check_write(&self) -> Result<()> {
        self.check_access(SIGTTOU)
    }

    fn check_access(&self, signal: SigNum) -> Result<()> {
        let current = current!();
        let group = {
            let membership = current.process_group.lock();
            let group = membership.as_ref().unwrap();
            let inner = self.inner.lock();
            if inner.session.as_ptr() != Arc::as_ptr(group.session())
                || inner.foreground.as_ptr() == Arc::as_ptr(group)
            {
                return Ok(());
            }
            group.clone()
        };

        let blocked = current_thread!()
            .as_posix_thread()
            .unwrap()
            .sig_mask()
            .contains(signal);
        let ignored = current
            .sig_dispositions()
            .lock()
            .lock()
            .get(signal)
            .will_ignore(signal);
        if blocked || ignored {
            if signal == SIGTTOU {
                return Ok(());
            }
            return_errno!(Errno::EIO);
        }
        if group.is_orphaned() {
            return_errno!(Errno::EIO);
        }
        group.broadcast_signal(KernelSignal::new(signal));
        return_errno!(Errno::ERESTARTSYS);
    }
}

impl Default for JobControl {
    fn default() -> Self {
        Self::new()
    }
}
