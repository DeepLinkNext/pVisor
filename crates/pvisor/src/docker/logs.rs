//! Read container logs. Image launches share append-only logs; staged
//! Executions own independent, bounded captures and a completion receipt.
use super::*;
use crate::runtime::completion::Completion as Receipt;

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
