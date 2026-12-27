//! Non-interactive foreground containers mirror raw output while retaining
//! at most the Execution's existing capture budget per stream.
use super::ExecutionContext;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use tokio::io::{AsyncWrite, AsyncWriteExt};

pub(crate) const FILES: [&str; 2] = ["container-stdout.log", "container-stderr.log"];

pub(super) struct Stream {
    file: Option<tokio::fs::File>,
    terminal: Option<Box<dyn AsyncWrite + Send + Unpin>>,
}

pub(super) fn prepare(context: &ExecutionContext) -> io::Result<[Option<Stream>; 2]> {
    if !context.foreground_logs {
        return Ok([None, None]);
    }
    let record = context
        .drivers
        .as_ref()
        .and_then(|drivers| drivers.checkpoint_record())
        .ok_or_else(|| io::Error::other("container logs require a staged Execution"))?;
    let stream = |name: &str, terminal| -> io::Result<Option<Stream>> {
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(record.stage_dir().join(name))?;
        Ok(Some(Stream {
            file: Some(tokio::fs::File::from_std(file)),
            terminal: Some(terminal),
        }))
    };
    Ok([
        stream(FILES[0], Box::new(tokio::io::stdout()))?,
        stream(FILES[1], Box::new(tokio::io::stderr()))?,
    ])
}

impl Stream {
    pub(super) async fn forward(&mut self, bytes: &[u8], keep: usize) {
        if let Some(file) = &mut self.file
            && keep != 0
        {
            let write = async {
                file.write_all(&bytes[..keep]).await?;
                file.flush().await
            };
            if let Err(error) = write.await {
                tracing::warn!(%error, "container log retention interrupted");
                self.file = None;
            }
        }
        if let Some(terminal) = &mut self.terminal {
            let write = async {
                terminal.write_all(bytes).await?;
                terminal.flush().await
            };
            if write.await.is_err() {
                self.terminal = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn foreground_keeps_every_byte_after_retention_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILES[0]);
        let (mut reader, writer) = tokio::io::duplex(64);
        let stream = Stream {
            file: Some(tokio::fs::File::create(&path).await.unwrap()),
            terminal: Some(Box::new(writer)),
        };
        let bytes = b"hello\0\xffafter";
        let captured = super::super::drain_output(&bytes[..], 6, None, Some(stream))
            .await
            .unwrap();
        let mut output = Vec::new();
        reader.read_to_end(&mut output).await.unwrap();
        assert_eq!(output, bytes);
        assert_eq!(std::fs::read(path).unwrap(), &bytes[..6]);
        assert_eq!(captured.text, "hello\0");
        assert!(captured.truncated);
    }
}
