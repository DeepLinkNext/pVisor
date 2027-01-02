//! Index raw stdout/stderr by owner observation order. A generation starts
//! with a zero-length boundary carrying both previous raw file lengths.
use super::ContainerLogOptions as LogOptions;
use super::*;
use std::os::fd::AsRawFd;
use uuid::Uuid;

pub(super) const INDEX: &str = "log-index-v1";
const BLOCK: usize = 16 * 1024;
pub(super) const SIZE: u64 = 48;

#[derive(Clone, Copy)]
pub(super) struct Frame {
    pub(super) ends: [u64; 2],
    pub(super) nanos: i64,
    generation: Uuid,
    pub(super) len: u32,
    stream: usize,
    continuation: bool,
    lines: u16,
}

impl Frame {
    fn write(self, index: &mut File) -> io::Result<()> {
        let mut bytes = [0; SIZE as usize];
        bytes[..8].copy_from_slice(&self.ends[0].to_le_bytes());
        bytes[8..16].copy_from_slice(&self.ends[1].to_le_bytes());
        bytes[16..24].copy_from_slice(&self.nanos.to_le_bytes());
        bytes[24..40].copy_from_slice(self.generation.as_bytes());
        bytes[40..44].copy_from_slice(&self.len.to_le_bytes());
        bytes[44] = self.stream as u8;
        bytes[45] = u8::from(self.continuation);
        bytes[46..].copy_from_slice(&self.lines.to_le_bytes());
        index.write_all(&bytes)
    }

    pub(super) fn read(index: &File, pos: u64) -> anyhow::Result<Self> {
        let mut bytes = [0; SIZE as usize];
        index.read_exact_at(&mut bytes, pos)?;
        let frame = Self {
            ends: [
                u64::from_le_bytes(bytes[..8].try_into()?),
                u64::from_le_bytes(bytes[8..16].try_into()?),
            ],
            nanos: i64::from_le_bytes(bytes[16..24].try_into()?),
            generation: Uuid::from_slice(&bytes[24..40])?,
            len: u32::from_le_bytes(bytes[40..44].try_into()?),
            stream: bytes[44] as usize,
            continuation: bytes[45] != 0,
            lines: u16::from_le_bytes(bytes[46..].try_into()?),
        };
        ensure!(
            frame.stream < 2
                && frame.len as usize <= BLOCK
                && frame.ends[frame.stream] >= u64::from(frame.len)
                && u32::from(frame.lines) <= frame.len
                && bytes[45] <= 1,
            "invalid container log index at {pos}"
        );
        Ok(frame)
    }
}

pub(in crate::docker) struct Capture {
    files: [File; 2],
    index: File,
    last: Frame,
    partial: [Option<i64>; 2],
}

impl Capture {
    pub(in crate::docker) fn open(directory: &Path, generation: &str) -> anyhow::Result<Self> {
        let open = |name: &str| -> anyhow::Result<File> {
            let file = OpenOptions::new()
                .read(true)
                .append(true)
                .create(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .mode(0o600)
                .open(directory.join(name))?;
            let meta = file.metadata()?;
            ensure!(
                meta.is_file() && meta.nlink() == 1,
                "invalid container log file"
            );
            Ok(file)
        };
        let files = [open("stdout.log")?, open("stderr.log")?];
        let mut index = open(INDEX)?;
        let size = index.metadata()?.len();
        ensure!(size % SIZE == 0, "incomplete container log index");
        let ends = [files[0].metadata()?.len(), files[1].metadata()?.len()];
        if size == 0 {
            ensure!(
                ends == [0; 2],
                "missing container log index for existing output"
            );
        } else {
            ensure!(
                Frame::read(&index, size - SIZE)?.ends == ends,
                "container log index does not match raw output"
            );
        }
        let last = Frame {
            ends,
            nanos: 0,
            generation: Uuid::parse_str(generation)?,
            len: 0,
            stream: 0,
            continuation: false,
            lines: 0,
        };
        last.write(&mut index)?;
        Ok(Self {
            files,
            index,
            last,
            partial: [None; 2],
        })
    }

    pub(in crate::docker) fn stderr_offset(&self) -> u64 {
        self.last.ends[1]
    }

    pub(in crate::docker) fn append(
        &mut self,
        stream: usize,
        mut bytes: &[u8],
        now: i64,
    ) -> io::Result<()> {
        // A split line keeps the timestamp of its first byte, including when
        // a later read contains the start of another line.
        while !bytes.is_empty() {
            let partial = self.partial[stream];
            let len = if partial.is_some() {
                bytes
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(bytes.len(), |i| i + 1)
            } else {
                bytes.len()
            };
            let (chunk, rest) = bytes.split_at(len);
            let nanos = partial.unwrap_or(now);
            self.files[stream].write_all(chunk)?;
            self.last.ends[stream] += len as u64;
            self.last = Frame {
                stream,
                nanos,
                len: len as u32,
                continuation: partial.is_some(),
                lines: if partial.is_some() {
                    0
                } else {
                    chunk.split_inclusive(|&b| b == b'\n').count() as u16
                },
                ..self.last
            };
            self.last.write(&mut self.index)?;
            self.partial[stream] = (!chunk.ends_with(b"\n")).then_some(nanos);
            bytes = rest;
        }
        Ok(())
    }

    pub(in crate::docker) fn start(
        mut self,
        child: &mut std::process::Child,
    ) -> anyhow::Result<std::thread::JoinHandle<io::Result<()>>> {
        let mut stdout = child.stdout.take().context("missing VM stdout pipe")?;
        let mut stderr = child.stderr.take().context("missing VM stderr pipe")?;
        Ok(std::thread::Builder::new()
            .name("container-logs".into())
            .spawn(move || {
                let mut fds = [stdout.as_raw_fd(), stderr.as_raw_fd()].map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                let mut buf = [0; BLOCK];
                while fds.iter().any(|fd| fd.fd >= 0) {
                    // SAFETY: both pipe owners remain live and the array has exactly
                    // two writable pollfd entries. Negative descriptors are ignored.
                    if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(error);
                    }
                    for (stream, entry) in fds.iter_mut().enumerate() {
                        if entry.revents == 0 {
                            continue;
                        }
                        let input: &mut dyn Read = if stream == 0 {
                            &mut stdout
                        } else {
                            &mut stderr
                        };
                        match input.read(&mut buf) {
                            Ok(0) => entry.fd = -1,
                            Ok(n) => self.append(
                                stream,
                                &buf[..n],
                                Utc::now()
                                    .timestamp_nanos_opt()
                                    .ok_or_else(|| io::Error::other("log timestamp overflow"))?,
                            )?,
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) => return Err(e),
                        }
                    }
                }
                Ok(())
            })?)
    }
}

pub(in crate::docker) fn finish_capture(
    worker: &mut Option<std::thread::JoinHandle<io::Result<()>>>,
) -> anyhow::Result<()> {
    if let Some(worker) = worker.take() {
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("container log reader panicked"))?
            .context("capture container logs")?;
    }
    Ok(())
}

pub(super) struct Replay<'a> {
    index: File,
    options: &'a LogOptions,
    generation: Option<Uuid>,
    pos: u64,
    history_end: u64,
    skip: usize,
    partial: [bool; 2],
}

impl<'a> Replay<'a> {
    fn selected(&self, frame: &Frame) -> bool {
        let time = DateTime::from_timestamp_nanos(frame.nanos);
        frame.len != 0
            && self.generation.is_none_or(|id| id == frame.generation)
            && self.options.since.is_none_or(|start| time >= start)
            && self.options.until.is_none_or(|end| time <= end)
    }

    pub(super) fn open(
        directory: &Path,
        options: &'a LogOptions,
        execution: &str,
    ) -> anyhow::Result<Self> {
        let index =
            open_recording(&directory.join(INDEX))?.context("missing container log index")?;
        let size = index.metadata()?.len();
        ensure!(size >= SIZE, "incomplete container log index");
        let base = Frame::read(&index, 0)?;
        ensure!(
            base.len == 0 && base.ends == [0; 2],
            "invalid initial log boundary"
        );
        let generation = if options.latest_run {
            Some(Uuid::parse_str(execution)?)
        } else {
            None
        };
        let mut replay = Self {
            index,
            options,
            generation,
            pos: 0,
            history_end: size - size % SIZE,
            skip: 0,
            partial: [false; 2],
        };
        let mut remaining = options.tail;
        if remaining.is_some() || options.latest_run {
            replay.pos = replay.history_end;
            while replay.pos > 0 && remaining != Some(0) {
                replay.pos -= SIZE;
                let frame = Frame::read(&replay.index, replay.pos)?;
                if frame.len == 0 && generation == Some(frame.generation) {
                    break;
                }
                if generation.is_none_or(|id| id == frame.generation)
                    && let Some(count) = &mut remaining
                {
                    let lines = u64::from(frame.lines);
                    replay.skip = lines.saturating_sub(*count) as usize;
                    *count = count.saturating_sub(lines);
                }
            }
        }
        Ok(replay)
    }

    pub(super) fn drain(
        &mut self,
        streams: &mut Streams,
        stdout: &mut impl Write,
        stderr: &mut impl Write,
        finished: bool,
    ) -> anyhow::Result<()> {
        let mut outputs: [&mut dyn Write; 2] = [stdout, stderr];
        let files = [&mut streams.out, &mut streams.err];
        let size = self.index.metadata()?.len();
        ensure!(
            size >= self.history_end.max(self.pos),
            "truncated container log index"
        );
        if finished {
            ensure!(size % SIZE == 0, "incomplete container log index");
            let last = Frame::read(&self.index, size - SIZE)?;
            ensure!(
                last.ends == [files[0].metadata()?.len(), files[1].metadata()?.len()],
                "incomplete container log capture"
            );
        }
        let mut buf = [0; BLOCK];
        while self.pos + SIZE <= size {
            let frame = Frame::read(&self.index, self.pos)?;
            self.pos += SIZE;
            if frame.len == 0 {
                self.partial = [false; 2];
                continue;
            }
            let i = frame.stream;
            if !self.selected(&frame) {
                self.skip = 0;
                continue;
            }
            // A tail cut can omit the beginning of a line. Skip historical
            // fragments but deliver every new byte observed after subscription.
            if frame.continuation && !self.partial[i] && self.pos <= self.history_end {
                continue;
            }
            let bytes = &mut buf[..frame.len as usize];
            files[i].read_exact_at(bytes, frame.ends[i] - u64::from(frame.len))?;
            let out = &mut outputs[i];
            for line in bytes.split_inclusive(|&b| b == b'\n') {
                if self.skip > 0 {
                    self.skip -= 1;
                    continue;
                }
                if !frame.continuation || !self.partial[i] {
                    if self.options.timestamps {
                        let time = DateTime::from_timestamp_nanos(frame.nanos);
                        write!(
                            out,
                            "{} ",
                            time.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
                        )?;
                    }
                    if self.options.details {
                        out.write_all(b" ")?;
                    }
                }
                out.write_all(line)?;
            }
            self.partial[i] = !bytes.ends_with(b"\n");
            out.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replay(root: &Path, id: &str, options: LogOptions) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
        let mut streams = Streams::image(root)?;
        let mut journal = Replay::open(root, &options, id)?;
        let (mut out, mut err) = (vec![], vec![]);
        journal.drain(&mut streams, &mut out, &mut err, true)?;
        Ok((out, err))
    }

    #[test]
    fn follow_zero_keeps_new_bytes_of_an_incomplete_line() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id = Uuid::new_v4().to_string();
        let mut log = Capture::open(root, &id)?;
        log.append(0, b"before", 1)?;
        let mut streams = Streams::image(root)?;
        let options = LogOptions {
            follow: true,
            tail: Some(0),
            ..Default::default()
        };
        let mut replay = Replay::open(root, &options, &id)?;
        log.append(0, b" after\nnext\n", 2)?;
        let mut out = vec![];
        replay.drain(&mut streams, &mut out, &mut io::sink(), false)?;
        replay.drain(&mut streams, &mut out, &mut io::sink(), true)?;
        assert_eq!(out, b" after\nnext\n");
        Ok(())
    }

    #[test]
    fn incomplete_index_or_raw_output_is_not_a_successful_replay() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id = Uuid::new_v4().to_string();
        let mut log = Capture::open(root, &id)?;
        log.append(0, b"message\n", 1)?;
        log.index.write_all(&[0; 3])?;
        assert!(replay(root, &id, LogOptions::default()).is_err());
        log.index.set_len(2 * SIZE)?;
        log.files[0].set_len(2)?;
        assert!(replay(root, &id, LogOptions::default()).is_err());
        Ok(())
    }

    #[test]
    fn tail_precedes_inclusive_time_window_and_keeps_split_lines() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id = Uuid::new_v4().to_string();
        let mut log = Capture::open(root, &id)?;
        log.append(0, b"old\nsplit", 1)?;
        log.append(1, b"err\n", 2)?;
        log.append(0, b" line\nnew\nlast", 3)?;
        let (out, err) = replay(
            root,
            &id,
            LogOptions {
                since: Some(DateTime::from_timestamp_nanos(1)),
                until: Some(DateTime::from_timestamp_nanos(2)),
                timestamps: true,
                tail: Some(4),
                ..Default::default()
            },
        )?;
        assert_eq!(out, b"1970-01-01T00:00:00.000000001Z split line\n");
        assert_eq!(err, b"1970-01-01T00:00:00.000000002Z err\n");
        let (out, err) = replay(
            root,
            &id,
            LogOptions {
                tail: Some(2),
                until: Some(DateTime::from_timestamp_nanos(2)),
                ..Default::default()
            },
        )?;
        assert!(out.is_empty() && err.is_empty());
        let (out, err) = replay(
            root,
            &id,
            LogOptions {
                tail: Some(1),
                ..Default::default()
            },
        )?;
        assert_eq!(out, b"last");
        assert!(err.is_empty());
        Ok(())
    }

    #[test]
    fn restart_does_not_resurface_old_errors() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let first = Uuid::new_v4().to_string();
        let next = Uuid::new_v4().to_string();
        Capture::open(root, &first)?.append(1, b"failure\n", 1)?;
        let mut log = Capture::open(root, &next)?;
        let latest = LogOptions {
            latest_run: true,
            ..Default::default()
        };
        assert_eq!(replay(root, &next, latest.clone())?, (vec![], vec![]));
        log.append(0, b"ok\n", 2)?;
        for options in [
            latest,
            LogOptions {
                tail: Some(1),
                ..Default::default()
            },
        ] {
            assert_eq!(replay(root, &next, options)?, (b"ok\n".to_vec(), vec![]));
        }
        assert_eq!(
            replay(root, &next, LogOptions::default())?,
            (b"ok\n".to_vec(), b"failure\n".to_vec())
        );
        Ok(())
    }

    #[test]
    fn missing_index_never_fabricates_stream_order() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id = Uuid::new_v4().to_string();
        fs::write(root.join("stdout.log"), b"old\n")?;
        fs::write(root.join("stderr.log"), b"old error\n")?;
        assert!(replay(root, &id, LogOptions::default()).is_err());
        assert!(Capture::open(root, &id).is_err());
        assert_eq!(fs::read(root.join("stdout.log"))?, b"old\n");
        Ok(())
    }
}
