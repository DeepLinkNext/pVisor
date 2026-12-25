// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use ostd::const_assert;

use super::termio::{CCtrlCharId, CTermios, CTermios2, CWinSize};
use crate::{
    device::tty::termio::{CInputFlags, CLocalFlags},
    prelude::*,
    process::signal::{
        constants::{SIGINT, SIGQUIT, SIGTSTP},
        sig_num::SigNum,
    },
    util::ring_buffer::RingBuffer,
};

// This implementation references the implementation of Linux:
// <https://elixir.bootlin.com/linux/latest/source/include/linux/tty_ldisc.h>

const LINE_CAPACITY: usize = 4095;
const BUFFER_CAPACITY: usize = 8192;

// `LINE_CAPACITY` must be less than `BUFFER_CAPACITY`. Otherwise, `write()` can be blocked
// indefinitely if both the current line and the buffer are full, so even the line terminator won't
// be accepted.
const_assert!(LINE_CAPACITY < BUFFER_CAPACITY);

#[derive(Clone, Copy)]
pub(super) enum ReadPolicy {
    Canonical,
    Raw {
        min: usize,
        interval: Option<Duration>,
    },
}

impl ReadPolicy {
    pub(super) fn complete(self, copied: usize, capacity: usize) -> bool {
        match self {
            Self::Canonical => copied != 0,
            Self::Raw { min: 0, interval } => copied != 0 || interval.is_none(),
            Self::Raw { min, .. } => copied >= min.min(capacity),
        }
    }

    pub(super) fn timeout(self, copied: usize) -> Option<Duration> {
        match self {
            Self::Raw { min, interval } if min == 0 || copied != 0 => interval,
            _ => None,
        }
    }

    fn poll_threshold(self) -> usize {
        match self {
            Self::Raw {
                min,
                interval: None,
            } => min.max(1),
            _ => 1,
        }
    }
}

pub(crate) struct LineDiscipline {
    /// Current line
    current_line: CurrentLine,
    /// Read buffer
    read_buffer: RingBuffer<u8>,
    // Record boundaries survive control-character changes. An empty record is EOF.
    records: VecDeque<u16>,
    literal_next: bool,
    /// Termios
    termios: CTermios2,
    /// Window size
    winsize: CWinSize,
}

struct CurrentLine {
    buffer: Box<[u8]>,
    len: usize,
}

impl Default for CurrentLine {
    fn default() -> Self {
        Self {
            buffer: vec![0; LINE_CAPACITY].into_boxed_slice(),
            len: 0,
        }
    }
}

impl CurrentLine {
    /// Pushes a character to the current line.
    fn push_char(&mut self, ch: u8) {
        // If the line is full, the character will be ignored, but other actions such as echoing
        // and signaling will work as normal. This will never block the caller, even if the input
        // comes from the pseduoterminal master.
        if self.len == self.buffer.len() {
            return;
        }

        self.buffer[self.len] = ch;
        self.len += 1;
    }

    /// Clears the current line and returns the bytes in it.
    fn drain(&mut self) -> &[u8] {
        let chs = &self.buffer[..self.len];
        self.len = 0;
        chs
    }

    fn erase(&mut self, termios: &CTermios, mut echo: impl FnMut(&[u8])) {
        let mut start = self.len - 1;
        if termios.input_flags().contains(CInputFlags::IUTF8) {
            while start > 0 && self.buffer[start] & 0xc0 == 0x80 {
                start -= 1;
            }
        }
        self.len = start;
        let flags = termios.local_flags();
        if !flags.contains(CLocalFlags::ECHO | CLocalFlags::ECHOE) {
            return;
        }
        let ch = self.buffer[start];
        if ch == b'\t' {
            let mut col = 0;
            for &byte in &self.buffer[..start] {
                if byte == b'\t' {
                    col += 8 - col % 8;
                } else if !termios.input_flags().contains(CInputFlags::IUTF8) || byte & 0xc0 != 0x80
                {
                    col += if caret_echo(byte, termios) { 2 } else { 1 };
                }
            }
            echo(&[8; 8][..8 - col % 8]);
        } else {
            if caret_echo(ch, termios) {
                echo(b"\x08 \x08");
            }
            echo(b"\x08 \x08");
        }
    }

    /// Returns the number of characters in the current line.
    fn len(&self) -> usize {
        self.len
    }
}

impl LineDiscipline {
    /// Creates a new line discipline.
    pub(crate) fn new() -> Self {
        Self {
            current_line: CurrentLine::default(),
            read_buffer: RingBuffer::new(BUFFER_CAPACITY),
            records: VecDeque::new(),
            literal_next: false,
            termios: CTermios2::default(),
            winsize: CWinSize::default(),
        }
    }

    /// Pushes a character to the line discipline.
    pub(crate) fn push_char<F1: FnMut(SigNum), F2: FnMut(&[u8])>(
        &mut self,
        ch: u8,
        mut signal_callback: F1,
        mut echo_callback: F2,
    ) -> Result<()> {
        let input = *self.termios.input_flags();
        let flags = *self.termios.local_flags();
        let ch = if input.contains(CInputFlags::ISTRIP) {
            ch & 0x7f
        } else {
            ch
        };
        if self.literal_next && !self.is_full() {
            self.literal_next = false;
            self.current_line.push_char(ch);
            if flags.contains(CLocalFlags::ECHO) {
                self.output_char(ch, echo_callback);
            }
            return Ok(());
        }

        if let Some(signum) = char_to_signal(ch, &self.termios) {
            signal_callback(signum);

            // Unless `NOFLSH` is set, pending input is discarded.
            //
            // TODO: Linux discards pending output here as well. The driver's output buffer is
            // locked by the echo callback for the whole duration of the caller's character loop,
            // so draining it needs an operation on the callback itself.
            if !self.termios.local_flags().contains(CLocalFlags::NOFLSH) {
                self.drain_input();
            }

            if self.termios.local_flags().contains(CLocalFlags::ECHO) {
                self.output_char(ch, echo_callback);
            }

            // The signal character itself is consumed, not delivered to readers.
            return Ok(());
        }

        let ch = match ch {
            b'\r' if input.contains(CInputFlags::IGNCR) => return Ok(()),
            b'\r' if input.contains(CInputFlags::ICRNL) => b'\n',
            b'\n' if input.contains(CInputFlags::INLCR) => b'\r',
            _ => ch,
        };

        if self.is_full() {
            // If the buffer is full, we should not push the character into the buffer. The caller
            // can silently ignore the error (if the input comes from the keyboard) or block the
            // user space (if the input comes from the pseduoterminal master).
            return_errno_with_message!(Errno::EAGAIN, "the buffer is full");
        }

        // Raw mode
        if !self.termios.is_canonical_mode() {
            if flags.contains(CLocalFlags::ECHO) {
                self.output_char(ch, echo_callback);
            }
            self.read_buffer.push(ch).unwrap();
            return Ok(());
        }

        let special = |id| ch != 0 && ch == self.termios.special_char(id);
        let extended = flags.contains(CLocalFlags::IEXTEN);
        if extended && special(CCtrlCharId::VLNEXT) {
            self.literal_next = true;
            if flags.contains(CLocalFlags::ECHO | CLocalFlags::ECHOCTL) {
                echo_callback(b"^\x08");
            }
            return Ok(());
        }

        let kill = special(CCtrlCharId::VKILL);
        let word = extended && special(CCtrlCharId::VWERASE);
        if kill || word || special(CCtrlCharId::VERASE) {
            if self.current_line.len == 0 {
                return Ok(());
            }
            let visual = flags.contains(CLocalFlags::ECHOE)
                && (!kill || flags.contains(CLocalFlags::ECHOK | CLocalFlags::ECHOKE));
            if !visual && flags.contains(CLocalFlags::ECHO) {
                self.output_char(ch, &mut echo_callback);
                if kill && flags.contains(CLocalFlags::ECHOK) {
                    echo_callback(self.termios.output_bytes(&b'\n'));
                }
            }
            if kill && !visual {
                self.current_line.drain();
                return Ok(());
            }
            let mut in_word = false;
            while self.current_line.len != 0 {
                if word {
                    let last = self.current_line.buffer[self.current_line.len - 1];
                    if last.is_ascii_alphanumeric() || last == b'_' {
                        in_word = true;
                    } else if in_word {
                        break;
                    }
                }
                self.current_line.erase(&self.termios, &mut echo_callback);
                if !kill && !word {
                    break;
                }
            }
            return Ok(());
        }

        let eof = special(CCtrlCharId::VEOF);
        let end =
            ch == b'\n' || special(CCtrlCharId::VEOL) || (extended && special(CCtrlCharId::VEOL2));
        if !eof
            && (flags.contains(CLocalFlags::ECHO)
                || (ch == b'\n' && flags.contains(CLocalFlags::ECHONL)))
        {
            if ch == b'\n' {
                echo_callback(self.termios.output_bytes(&ch));
            } else {
                self.output_char(ch, echo_callback);
            }
        }
        if eof || end {
            let len = self.current_line.len() + usize::from(!eof);
            self.flush_line().unwrap();
            if !eof {
                self.read_buffer.push(ch).unwrap();
            }
            self.records.push_back(len as u16);
        } else {
            self.current_line.push_char(ch);
        }

        Ok(())
    }

    fn output_char<F: FnMut(&[u8])>(&self, ch: u8, mut echo_callback: F) {
        if caret_echo(ch, &self.termios) {
            echo_callback(&[b'^', ch ^ 0x40]);
        } else {
            echo_callback(self.termios.output_bytes(&ch));
        }
    }

    /// Canonical input is queued only after a line terminator or EOF.
    pub(super) fn read_policy(&self) -> ReadPolicy {
        if self.termios.is_canonical_mode() {
            return ReadPolicy::Canonical;
        }
        let time = self.termios.special_char(CCtrlCharId::VTIME);
        ReadPolicy::Raw {
            min: self.termios.special_char(CCtrlCharId::VMIN) as usize,
            interval: (time != 0).then(|| Duration::from_millis(u64::from(time) * 100)),
        }
    }

    pub(super) fn readable(&self) -> bool {
        match self.read_policy() {
            ReadPolicy::Canonical => !self.records.is_empty(),
            policy => self.buffer_len() >= policy.poll_threshold(),
        }
    }

    /// `None` means no input; `Some(0)` represents a consumed canonical EOF.
    pub(super) fn read_available(&mut self, dst: &mut [u8]) -> Option<usize> {
        let len = if self.termios.is_canonical_mode() {
            let record = self.records.front_mut()?;
            let len = dst.len().min(*record as usize);
            *record -= len as u16;
            if *record == 0 {
                self.records.pop_front();
            }
            len
        } else {
            if self.read_buffer.is_empty() {
                return None;
            }
            dst.len().min(self.buffer_len())
        };
        self.read_buffer.pop_slice(&mut dst[..len]).unwrap();
        Some(len)
    }

    pub(crate) fn drain_input(&mut self) {
        self.literal_next = false;
        self.records.clear();
        self.current_line.drain();
        self.read_buffer.clear();
    }

    pub(crate) fn buffer_len(&self) -> usize {
        self.read_buffer.len()
    }

    pub(crate) fn is_full(&self) -> bool {
        self.records.len() >= BUFFER_CAPACITY
            || self.read_buffer.len() + self.current_line.len() >= self.read_buffer.capacity()
    }

    pub(crate) fn termios(&self) -> &CTermios2 {
        &self.termios
    }

    pub(super) fn set_termios(&mut self, termios2: CTermios2) {
        if self.termios.is_canonical_mode() != termios2.is_canonical_mode() {
            self.literal_next = false;
            self.records.clear();
            if termios2.is_canonical_mode() {
                if !self.read_buffer.is_empty() {
                    self.records.push_back(self.read_buffer.len() as u16);
                }
            } else {
                self.flush_line().unwrap();
            }
        }
        self.termios = termios2;
    }

    /// Flushes the bytes in the current line into the read buffer.
    fn flush_line(&mut self) -> Option<()> {
        let bytes = self.current_line.drain();
        self.read_buffer.push_slice(bytes)
    }

    pub(crate) fn window_size(&self) -> CWinSize {
        self.winsize
    }

    pub(crate) fn set_window_size(&mut self, winsize: CWinSize) -> bool {
        let changed = self.winsize != winsize;
        self.winsize = winsize;
        changed
    }
}

fn caret_echo(ch: u8, termios: &CTermios) -> bool {
    ch != b'\t' && ch.is_ascii_control() && termios.local_flags().contains(CLocalFlags::ECHOCTL)
}

fn char_to_signal(ch: u8, termios: &CTermios) -> Option<SigNum> {
    // A special character whose value is `_POSIX_VDISABLE` is disabled, so NUL input must not
    // match one.
    //
    // Reference: <https://elixir.bootlin.com/linux/v7.1/source/drivers/tty/n_tty.c#L1831>
    if ch == b'\0' || !termios.local_flags().contains(CLocalFlags::ISIG) {
        return None;
    }

    match ch {
        ch if ch == termios.special_char(CCtrlCharId::VINTR) => Some(SIGINT),
        ch if ch == termios.special_char(CCtrlCharId::VQUIT) => Some(SIGQUIT),
        ch if ch == termios.special_char(CCtrlCharId::VSUSP) => Some(SIGTSTP),
        _ => None,
    }
}
