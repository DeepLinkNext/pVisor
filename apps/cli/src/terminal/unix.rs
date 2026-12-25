//! Ordinary terminal availability and process output initialization.
use anyhow::ensure;

pub(crate) fn init_output() {
    pvisor::cache::progress::init_output(None);
    pvisor::diagnostics::init(None);
}

pub(crate) fn available() -> bool {
    (unsafe { libc::isatty(libc::STDIN_FILENO) == 1 && libc::isatty(libc::STDOUT_FILENO) == 1 })
        && std::env::var("TERM").is_ok_and(|term| term != "dumb")
}

pub(crate) fn terminal_size() -> [u16; 2] {
    current_terminal_size().unwrap_or([24, 80])
}

pub(crate) fn current_terminal_size() -> Option<[u16; 2]> {
    let size = winsize(libc::STDIN_FILENO)?;
    (size.ws_row > 0 && size.ws_col > 0).then_some([size.ws_row, size.ws_col])
}

pub(crate) fn winsize(fd: std::os::fd::RawFd) -> Option<libc::winsize> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: TIOCGWINSZ writes one winsize into the supplied live buffer.
    (unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) } == 0).then_some(size)
}

pub(crate) struct Terminal(Option<libc::termios>);
impl Terminal {
    pub(crate) fn new(tty: bool, interactive: bool) -> anyhow::Result<Self> {
        if !tty || !interactive {
            return Ok(Self(None));
        }
        ensure!(
            unsafe { libc::isatty(0) } == 1,
            "the input device is not a TTY"
        );
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe { libc::tcgetattr(0, &mut saved) } == 0,
            "cannot read terminal attributes"
        );
        let mut raw = saved;
        unsafe {
            libc::cfmakeraw(&mut raw);
        }
        ensure!(
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) } == 0,
            "cannot configure terminal"
        );
        Ok(Self(Some(saved)))
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(saved) = &self.0 {
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, saved);
            }
        }
    }
}
