#[cfg(unix)]
pub(crate) mod diff;
#[cfg(unix)]
pub(crate) mod shell;
#[cfg(unix)]
pub(crate) mod unix;
#[cfg(any(windows, test))]
pub(crate) mod windows;
