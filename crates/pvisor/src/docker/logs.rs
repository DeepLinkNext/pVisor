//! Read container logs. Image launches share append-only logs; staged
//! Executions own independent, bounded captures and a completion receipt.
use super::*;
use crate::runtime::completion::Completion as Receipt;
use chrono::{DateTime, Utc};
use std::os::unix::fs::FileExt as _;

mod journal;
pub(super) use journal::{Capture, finish_capture};

/// Read options for a Compose service's append-only log streams.
#[derive(Clone, Copy, Default)]
pub struct LogOptions {
    /// Continue reading until cancellation or this service owner exits.
    pub follow: bool,
    /// Select initial stream offsets before following new bytes.
    pub start: LogStart,
    /// Prefix lines with their first host observation time, or `[unknown]`.
    pub timestamps: bool,
}

/// Initial position in a container's append-only stdout and stderr.
#[derive(Clone, Copy, Debug, Default)]
pub enum LogStart {
    /// All available history.
    #[default]
    All,
    /// Last N lines across both streams at admission.
    Tail(usize),
    /// Start at the latest indexed launch, or the beginning without an index.
    Current,
}

/// Selection for Docker-style container log replay. Defaults to all retained output.
#[derive(Clone, Debug, Default)]
pub struct ContainerLogOptions {
    /// Continue through owner teardown or the `until` deadline.
    pub follow: bool,
    /// Maximum initial lines across both streams; zero skips retained output.
    pub tail: Option<u64>,
    /// Prefix each line with its UTC capture time.
    pub timestamps: bool,
    /// Include an empty Docker details field; no log driver attributes are configured.
    pub details: bool,
    /// Include lines captured at or after this instant.
    pub since: Option<DateTime<Utc>>,
    /// Include lines captured at or before this instant.
    pub until: Option<DateTime<Utc>>,
    /// Select only the execution current when the container is resolved.
    pub latest_run: bool,
}

impl ContainerLogOptions {
    fn timed(&self) -> bool {
        self.timestamps || self.since.is_some() || self.until.is_some()
    }
}

struct Streams<T = File> {
    out: T,
    err: T,
}

// Count logical lines backwards, including an unterminated final line. Keep
// the cursor at the snapshot boundary for tail=0 so follow sees later appends.
fn seek_tail(file: &mut (impl Read + Seek), remaining: &mut u64) -> io::Result<()> {
    let end = file.seek(SeekFrom::End(0))?;
    if *remaining == 0 || end == 0 {
        return Ok(());
    }
    let mut buffer = [0; 16 * 1024];
    let mut pos = end;
    while pos > 0 {
        let len = pos.min(buffer.len() as u64) as usize;
        pos -= len as u64;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut buffer[..len])?;
        for (i, &byte) in buffer[..len].iter().enumerate().rev() {
            let next = pos + i as u64 + 1;
            if byte == b'\n' && next != end {
                *remaining -= 1;
                if *remaining == 0 {
                    file.seek(SeekFrom::Start(next))?;
                    return Ok(());
                }
            }
        }
    }
    *remaining -= 1;
    file.rewind()
}

impl<T: Read + Seek> Streams<T> {
    fn tail(&mut self, lines: Option<u64>) -> io::Result<()> {
        if let Some(mut remaining) = lines {
            // Reverse of drain order: the files have no shared event sequence.
            seek_tail(&mut self.err, &mut remaining)?;
            seek_tail(&mut self.out, &mut remaining)?;
        }
        Ok(())
    }

    fn drain(&mut self, stdout: &mut impl Write, stderr: &mut impl Write) -> io::Result<()> {
        io::copy(&mut self.out, stdout)?;
        io::copy(&mut self.err, stderr)?;
        stdout.flush()?;
        stderr.flush()
    }
}

fn seek_current(index: &File, streams: &mut Streams) -> anyhow::Result<u64> {
    for i in (0..index.metadata()?.len() / journal::SIZE).rev() {
        let frame = journal::Frame::read(index, i * journal::SIZE)?;
        if frame.len == 0 {
            streams.out.seek(SeekFrom::Start(frame.ends[0]))?;
            streams.err.seek(SeekFrom::Start(frame.ends[1]))?;
            return Ok((i + 1) * journal::SIZE);
        }
    }
    Ok(0)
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

impl Store {
    /// Stream the selected Compose member, optionally tailing across both
    /// channels. Follows automatic retries, not a new owner epoch.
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
        let index = if options.timestamps || !matches!(options.start, LogStart::All) {
            open_recording(&directory.join(journal::INDEX))?
        } else {
            None
        };
        let tail = ContainerLogOptions {
            tail: match options.start {
                LogStart::Tail(lines) => Some(lines as u64),
                _ => None,
            },
            timestamps: options.timestamps,
            follow: options.follow,
            ..Default::default()
        };
        let mut replay = None;
        let mut pos = 0;
        match options.start {
            LogStart::Tail(_) if index.is_some() => {
                replay = Some(journal::Replay::open(
                    &directory,
                    &tail,
                    &member.generation,
                )?);
            }
            LogStart::Tail(_) => streams.tail(tail.tail)?,
            LogStart::Current => {
                if let Some(index) = &index {
                    pos = seek_current(index, &mut streams)?;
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
            let active = self.active(member)?
                && self
                    .observe_instance_by_id(&member.id)?
                    .is_some_and(|i| i.owner_epoch == member.owner_epoch);
            let out_end = streams.out.metadata()?.len();
            let err_end = streams.err.metadata()?.len();
            if let Some(replay) = &mut replay {
                replay.drain(&mut streams, &mut out.output, &mut err.output, !active)?;
            } else if options.timestamps {
                if let Some(index) = &index {
                    let limit = index.metadata()?.len();
                    while pos + journal::SIZE <= limit {
                        if cancelled() {
                            return Ok(());
                        }
                        let frame = journal::Frame::read(index, pos)?;
                        pos += journal::SIZE;
                        let ms = u64::try_from(frame.nanos / 1_000_000)?;
                        out.drain(&mut streams.out, frame.ends[0], ms)?;
                        err.drain(&mut streams.err, frame.ends[1], ms)?;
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
            if !options.follow || !active {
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
        self.read_logs(
            selector,
            &ContainerLogOptions {
                follow,
                ..Default::default()
            },
            stdout,
            stderr,
            cancelled,
        )
    }

    /// Replay log lines in owner capture order, keeping each output channel.
    /// Time selection filters the requested tail. Image output requires its
    /// capture index. Staged recordings do not support time queries.
    /// Returns the observed exit code as in [`Self::logs`]. A follow deadline
    /// returns zero without stopping the container. I/O errors can follow output.
    pub fn logs_with_options(
        &self,
        selector: &str,
        options: &ContainerLogOptions,
        stdout: &mut impl Write,
        stderr: &mut impl Write,
    ) -> anyhow::Result<i32> {
        self.read_logs(selector, options, stdout, stderr, &|| false)
    }

    fn read_logs(
        &self,
        selector: &str,
        options: &ContainerLogOptions,
        stdout: &mut impl Write,
        stderr: &mut impl Write,
        cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<i32> {
        let follow = options.follow;
        let instance = match self.resolve_container(selector)? {
            Container::Image(instance) => instance,
            Container::Staged(staged) => {
                ensure!(
                    !options.timed() && !options.details,
                    "staged logs have no recorded timestamps or details"
                );
                return staged.logs(follow, options.tail, stdout, stderr, cancelled);
            }
        };
        let directory = self.directory(&instance.id);
        if instance.state == "created" && !directory.join(journal::INDEX).try_exists()? {
            return Ok(0);
        }
        let mut journal = journal::Replay::open(&directory, options, &instance.generation)?;
        let mut streams = Streams::image(&directory)?;
        loop {
            if cancelled() {
                return Ok(0);
            }
            let active = directory.exists() && self.active(&instance)?;
            let replaced = options.latest_run && active && !self.generation_active(&instance)?;
            let expired = options.until.is_some_and(|end| Utc::now() >= end);
            journal.drain(&mut streams, stdout, stderr, !active)?;
            if !follow || !active || expired || replaced {
                if expired {
                    return Ok(0);
                }
                if options.latest_run {
                    return Ok(self
                        .completion(&instance)?
                        .map_or(0, |receipt| receipt.code));
                }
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
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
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
        mut lines: Option<u64>,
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
                if let Some(streams) = &mut streams {
                    streams.tail(lines)?;
                } else if active && follow {
                    // A recording created after subscription is all new output.
                    lines = None;
                }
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
                    let mut captured = Streams {
                        out: io::Cursor::new(
                            output.stdout.as_deref().unwrap_or_default().as_bytes(),
                        ),
                        err: io::Cursor::new(
                            output.stderr.as_deref().unwrap_or_default().as_bytes(),
                        ),
                    };
                    captured.tail(lines)?;
                    captured.drain(stdout, stderr)?;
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
        seek_tail(&mut file, &mut (lines as u64)).unwrap();
        let mut read = vec![];
        file.read_to_end(&mut read).unwrap();
        assert_eq!(read, expected);
    }

    #[test]
    fn compose_foreground_starts_at_the_latest_launch_in_both_streams() {
        let dir = tempfile::tempdir().unwrap();
        let mut streams = Streams::image(dir.path()).unwrap();
        for line in ["first", "second", "current"] {
            let mut capture = Capture::open(dir.path(), &uuid()).unwrap();
            capture
                .append(0, format!("{line}\n").as_bytes(), 1_000_000)
                .unwrap();
            capture
                .append(1, format!("error:{line}\n").as_bytes(), 1_000_000)
                .unwrap();
        }
        let index = File::open(dir.path().join(journal::INDEX)).unwrap();
        seek_current(&index, &mut streams).unwrap();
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

    #[rstest::rstest]
    #[case::empty(b"", 1, b"")]
    #[case::last(b"one\ntwo\n", 1, b"two\n")]
    #[case::partial(b"one\ntwo", 1, b"two")]
    #[case::blank(b"x\n\n", 1, b"\n")]
    #[case::binary(b"a\n\xff\0\r\n", 1, b"\xff\0\r\n")]
    #[case::all(b"a\nb", u64::MAX, b"a\nb")]
    #[case::zero(b"one\ntwo", 0, b"")]
    fn tail_boundaries(#[case] bytes: &[u8], #[case] lines: u64, #[case] expected: &[u8]) {
        let mut input = io::Cursor::new(bytes);
        let mut remaining = lines;
        seek_tail(&mut input, &mut remaining).unwrap();
        assert_eq!(&bytes[input.position() as usize..], expected);
    }

    #[test]
    fn tail_crosses_blocks_and_preserves_append_positions() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("stdout.log");
        let long = vec![b'x'; 65536];
        fs::write(&path, [b"omit\n".as_slice(), &long].concat()).unwrap();
        fs::write(directory.path().join("stderr.log"), b"failure\n").unwrap();
        let mut streams = Streams::image(directory.path()).unwrap();
        streams.tail(Some(2)).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        streams.drain(&mut out, &mut err).unwrap();
        assert_eq!(out, long);
        assert_eq!(err, b"failure\n");

        let mut streams = Streams::image(directory.path()).unwrap();
        streams.tail(Some(0)).unwrap();
        OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b"new\n")
            .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        streams.drain(&mut out, &mut err).unwrap();
        assert_eq!(out, b"new\n");
        assert!(err.is_empty());
    }
}
