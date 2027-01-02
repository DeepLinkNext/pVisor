//! Read container logs. Image launches share append-only logs; staged
//! Executions own independent, bounded captures and a completion receipt.
use super::*;
use crate::runtime::completion::Completion as Receipt;

/// Read options for a Compose service's append-only log streams.
#[derive(Clone, Copy, Default)]
pub struct LogOptions {
    /// Continue reading until cancellation or this service owner exits.
    pub follow: bool,
    /// Select initial stream offsets before following new bytes.
    pub start: LogStart,
    /// Prefix lines with the UTC time their first bytes were observed by the
    /// host owner. Unindexed historical bytes are marked `[unknown]`.
    pub timestamps: bool,
}

/// Initial position in a container's append-only stdout and stderr.
#[derive(Clone, Copy, Debug, Default)]
pub enum LogStart {
    /// All available history.
    #[default]
    All,
    /// Last N lines in each stream at admission.
    Tail(usize),
    /// Start at the latest indexed launch. Containers without a known
    /// launch boundary retain their full history.
    Current,
}

// Preserve the raw descriptors used by the VM, attached starts and receipts.
// Each index record covers one observed batch: stdout end, stderr end, host ms.
const RECORD: u64 = 24;
const INDEX: &str = "compose-log-times";

pub(super) struct Clock {
    index: File,
    out: File,
    err: File,
    last: (u64, u64),
}

impl Clock {
    pub(super) fn open(directory: &Path, out: &File, err: &File) -> io::Result<Self> {
        let index = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(directory.join(INDEX))?;
        let metadata = index.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Compose time index",
            ));
        }
        let len = metadata.len();
        if !len.is_multiple_of(RECORD) {
            index.set_len(len - len % RECORD)?;
        }
        let mut clock = Self {
            index,
            out: out.try_clone()?,
            err: err.try_clone()?,
            last: (0, 0),
        };
        clock.record(0)?;
        Ok(clock)
    }

    pub(super) fn observe(&mut self) -> io::Result<()> {
        self.record(crate::unix_now_ms())
    }

    fn record(&mut self, ms: u64) -> io::Result<()> {
        let ends = (self.out.metadata()?.len(), self.err.metadata()?.len());
        if ends != self.last {
            let mut bytes = [0; RECORD as usize];
            bytes[..8].copy_from_slice(&ends.0.to_le_bytes());
            bytes[8..16].copy_from_slice(&ends.1.to_le_bytes());
            bytes[16..].copy_from_slice(&ms.to_le_bytes());
            self.index.write_all(&bytes)?;
            self.last = ends;
        }
        Ok(())
    }
}

fn read_record(file: &mut File) -> io::Result<(u64, u64, u64)> {
    let mut bytes = [0; RECORD as usize];
    file.read_exact(&mut bytes)?;
    let word = |start| u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap());
    Ok((word(0), word(8), word(16)))
}

fn seek_current(index: &mut File, streams: &mut Streams) -> io::Result<()> {
    // A zero timestamp separates previous output from a new launch.
    for i in (0..index.metadata()?.len() / RECORD).rev() {
        index.seek(SeekFrom::Start(i * RECORD))?;
        let (out, err, ms) = read_record(index)?;
        if ms == 0 {
            streams.out.seek(SeekFrom::Start(out))?;
            streams.err.seek(SeekFrom::Start(err))?;
            return Ok(());
        }
    }
    index.rewind()
}

fn seek_tail(file: &mut File, lines: usize) -> io::Result<()> {
    let end = file.seek(SeekFrom::End(0))?;
    if lines == 0 {
        return Ok(());
    }
    let mut pos = end;
    let mut remaining = lines;
    let mut buf = [0; 8192];
    while pos != 0 {
        let len = pos.min(buf.len() as u64) as usize;
        pos -= len as u64;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut buf[..len])?;
        for i in (0..len).rev() {
            let after = pos + i as u64 + 1;
            if buf[i] == b'\n' && after != end {
                remaining -= 1;
                if remaining == 0 {
                    file.seek(SeekFrom::Start(after))?;
                    return Ok(());
                }
            }
        }
    }
    file.rewind()
}

struct Stamped<W> {
    output: W,
    prefix: String,
    at_start: bool,
}

impl<W: Write> Stamped<W> {
    fn new(output: W) -> Self {
        Self {
            output,
            prefix: String::new(),
            at_start: true,
        }
    }

    fn drain(&mut self, file: &mut File, end: u64, ms: u64) -> io::Result<()> {
        let offset = file.stream_position()?;
        if end <= offset {
            return Ok(());
        }
        self.prefix = if ms == 0 {
            "[unknown] ".into()
        } else {
            format!("{} ", metadata::timestamp(ms))
        };
        io::copy(&mut file.take(end - offset), self)?;
        self.flush()
    }
}

impl<W: Write> Write for Stamped<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut batch = Vec::new();
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            if self.at_start {
                batch.extend_from_slice(self.prefix.as_bytes());
            }
            batch.extend_from_slice(part);
            self.at_start = part.ends_with(b"\n");
        }
        self.output.write_all(&batch)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

struct Streams {
    out: File,
    err: File,
}

impl Streams {
    fn drain(&mut self, stdout: &mut impl Write, stderr: &mut impl Write) -> io::Result<()> {
        io::copy(&mut self.out, stdout)?;
        io::copy(&mut self.err, stderr)?;
        stdout.flush()?;
        stderr.flush()
    }
}

impl Store {
    /// Stream the selected Compose member, optionally tailing and timestamping
    /// each raw stream. Follows automatic retries, not a new owner epoch.
    /// Cancellation stops reading without stopping the service. Errors may
    /// follow partial output. Historical lines without observations are marked.
    pub fn compose_logs(
        &self,
        member: &Instance,
        options: LogOptions,
        stdout: &mut impl Write,
        stderr: &mut impl Write,
        cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<()> {
        let current = self.resolve(&member.id)?;
        ensure!(
            current.id == member.id
                && current.compose.is_some()
                && current.owner_epoch == member.owner_epoch,
            "Compose service changed before log attachment"
        );
        let directory = self.directory(&member.id);
        let mut streams = Streams::image(&directory)?;
        let mut index = if options.timestamps || matches!(options.start, LogStart::Current) {
            open_recording(&directory.join(INDEX))?
        } else {
            None
        };
        match options.start {
            LogStart::Tail(lines) => {
                seek_tail(&mut streams.out, lines)?;
                seek_tail(&mut streams.err, lines)?;
            }
            LogStart::Current => {
                if let Some(index) = &mut index {
                    seek_current(index, &mut streams)?;
                }
            }
            LogStart::All => {}
        }
        let mut out = Stamped::new(stdout);
        let mut err = Stamped::new(stderr);
        loop {
            if cancelled() {
                return Ok(());
            }
            let active = options.follow
                && self.active(member)?
                && self
                    .observe_instance_by_id(&member.id)?
                    .is_some_and(|i| i.owner_epoch == member.owner_epoch);
            let out_end = streams.out.metadata()?.len();
            let err_end = streams.err.metadata()?.len();
            if options.timestamps {
                if let Some(index) = &mut index {
                    let limit = index.metadata()?.len() / RECORD * RECORD;
                    while index.stream_position()? < limit {
                        if cancelled() {
                            return Ok(());
                        }
                        let (out_limit, err_limit, ms) = read_record(index)?;
                        out.drain(&mut streams.out, out_limit, ms)?;
                        err.drain(&mut streams.err, err_limit, ms)?;
                    }
                }
                if !active || index.is_none() {
                    out.drain(&mut streams.out, out_end, 0)?;
                    err.drain(&mut streams.err, err_end, 0)?;
                }
            } else {
                Output::drain(&mut streams.out, out_end, &mut out.output)?;
                Output::drain(&mut streams.err, err_end, &mut err.output)?;
            }
            if !active {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Open output at the current log ends before starting a container, retaining
    /// descriptors through automatic removal.
    pub fn output(&self, instance: &Instance) -> anyhow::Result<Output> {
        let directory = self.directory(&instance.id);
        let mut streams = Streams::image(&directory)?;
        streams.out.seek(SeekFrom::End(0))?;
        streams.err.seek(SeekFrom::End(0))?;
        Ok(Output {
            stdout: streams.out,
            stderr: streams.err,
            directory,
            auto_remove: instance.config.auto_remove,
            store: self.clone(),
            id: instance.id.clone(),
        })
    }

    /// Stream the selected launch's stdout/stderr. Following ends after owner
    /// teardown and a final drain. Staged logs are bounded by the capture
    /// budget; interactive streams without a recording return an error.
    pub fn logs(
        &self,
        selector: &str,
        follow: bool,
        stdout: &mut impl Write,
        stderr: &mut impl Write,
    ) -> anyhow::Result<i32> {
        self.logs_until(selector, follow, stdout, stderr, &|| false)
    }

    /// Stream logs as in [`Self::logs`], checking cancellation before each drain
    /// and at most every 20 ms while idle. Cancellation returns zero without
    /// stopping the container or claiming its exit status. Writers can block;
    /// the callback does not interrupt an in-progress write. Errors may follow
    /// partial output. Useful for cancelling sibling service log readers.
    pub fn logs_until(
        &self,
        selector: &str,
        follow: bool,
        stdout: &mut impl Write,
        stderr: &mut impl Write,
        cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<i32> {
        let instance = match self.resolve_container(selector)? {
            Container::Image(instance) => instance,
            Container::Staged(staged) => return staged.logs(follow, stdout, stderr, cancelled),
        };
        let directory = self.directory(&instance.id);
        let mut streams = Streams::image(&directory)?;
        loop {
            if cancelled() {
                return Ok(0);
            }
            streams.drain(stdout, stderr)?;
            let active = directory.exists() && self.active(&instance)?;
            if !follow || !active {
                streams.drain(stdout, stderr)?;
                return Ok(self
                    .observe_instance_by_id(&instance.id)
                    .ok()
                    .flatten()
                    .and_then(|i| i.exit_code)
                    .unwrap_or(0));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Streams {
    fn image(directory: &Path) -> io::Result<Self> {
        let open = |name: &str| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(directory.join(name))
        };
        Ok(Self {
            out: open("stdout.log")?,
            err: open("stderr.log")?,
        })
    }

    fn staged(stage: &Path, waiting: bool) -> anyhow::Result<Option<Self>> {
        let [out, err] = crate::executor::logs::FILES;
        match (
            open_recording(&stage.join(out))?,
            open_recording(&stage.join(err))?,
        ) {
            (Some(out), Some(err)) => Ok(Some(Self { out, err })),
            (None, None) => Ok(None),
            _ if waiting => Ok(None),
            _ => bail!("incomplete container log streams"),
        }
    }
}

fn open_recording(path: &Path) -> anyhow::Result<Option<File>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & 0o077 == 0
            && meta.nlink() == 1,
        "invalid container log"
    );
    Ok(Some(file))
}

impl StagedContainer {
    pub(super) fn logs(
        &self,
        follow: bool,
        stdout: &mut impl Write,
        stderr: &mut impl Write,
        cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<i32> {
        let record = self.record()?;
        let stage = record.stage_dir();
        let mut streams = None;
        loop {
            if cancelled() {
                return Ok(0);
            }
            let active = crate::is_live(&stage)?;
            if streams.is_none() {
                streams = Streams::staged(&stage, active && follow)?;
            }
            if let Some(streams) = &mut streams {
                streams.drain(stdout, stderr)?;
            } else if active
                && crate::Session::read(&record)?
                    .is_some_and(|s| s.config().task.stdio == crate::TaskStdio::Inherit)
            {
                bail!("interactive output was not recorded");
            }
            if !active {
                let result = Receipt::load(&record)?
                    .context("container completion unavailable")?
                    .result;
                let output = result.output;
                if streams.is_none() {
                    ensure!(
                        output.stdout.is_some() || output.stderr.is_some(),
                        "no captured output for this Execution"
                    );
                    stdout.write_all(output.stdout.as_deref().unwrap_or_default().as_bytes())?;
                    stderr.write_all(output.stderr.as_deref().unwrap_or_default().as_bytes())?;
                }
                if output.stdout_truncated || output.stderr_truncated {
                    writeln!(
                        stderr,
                        "pvisor: container logs truncated at the capture limit"
                    )?;
                }
                return result
                    .exit_code
                    .context("container has no recorded exit code");
            }
            if !follow {
                ensure!(streams.is_some(), "no captured output for this Execution");
                return Ok(0);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::empty(b"", 3, b"")]
    #[case::none(b"first\nlast\n", 0, b"")]
    #[case::more_than_present(b"one\n", 8, b"one\n")]
    #[case::blank(b"first\n\n", 1, b"\n")]
    #[case::partial(b"first\nsecond\nlast", 2, b"second\nlast")]
    #[case::binary(b"\xff\n\0\xff\n", 1, b"\0\xff\n")]
    fn compose_logs_tail(#[case] bytes: &[u8], #[case] lines: usize, #[case] expected: &[u8]) {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        seek_tail(&mut file, lines).unwrap();
        let mut read = vec![];
        file.read_to_end(&mut read).unwrap();
        assert_eq!(read, expected);
    }

    #[test]
    fn compose_foreground_starts_at_the_latest_launch_in_both_streams() {
        let dir = tempfile::tempdir().unwrap();
        let mut streams = Streams::image(dir.path()).unwrap();
        for line in ["first", "second", "current"] {
            let mut clock = Clock::open(dir.path(), &streams.out, &streams.err).unwrap();
            writeln!(streams.out, "{line}").unwrap();
            writeln!(streams.err, "error:{line}").unwrap();
            clock.observe().unwrap();
        }
        streams.out.rewind().unwrap();
        streams.err.rewind().unwrap();
        let mut index = File::open(dir.path().join(INDEX)).unwrap();
        seek_current(&mut index, &mut streams).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        streams.drain(&mut out, &mut err).unwrap();
        assert_eq!(out, b"current\n");
        assert_eq!(err, b"error:current\n");
    }

    #[test]
    fn compose_logs_keep_first_observation_across_fragmented_lines() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"partial\nnext\n").unwrap();
        file.rewind().unwrap();
        let mut stamped = Stamped::new(Vec::new());
        stamped.drain(&mut file, 3, 1000).unwrap();
        stamped.drain(&mut file, 13, 2000).unwrap();
        assert_eq!(
            stamped.output,
            b"1970-01-01T00:00:01.000Z partial\n1970-01-01T00:00:02.000Z next\n"
        );
    }
}
