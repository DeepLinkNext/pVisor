//! One deadline covers connection, request and acknowledgement on a short-lived stream.
use anyhow::Context;
use pvisor_guest::api::{GuestFrameWrite, MAX_FRAME, Reply, Request};
use std::{path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

pub(crate) async fn send(path: &Path, request: &Request) -> anyhow::Result<()> {
    send_with_timeout(path, request, Duration::from_secs(5)).await
}

async fn send_with_timeout(
    path: &Path,
    request: &Request,
    timeout: Duration,
) -> anyhow::Result<()> {
    let reply = tokio::time::timeout(timeout, async {
        let mut frame = Vec::new();
        frame.write_frame(request)?;
        let mut stream = UnixStream::connect(path).await?;
        stream.write_all(&frame).await?;
        let len = stream.read_u32().await? as usize;
        anyhow::ensure!(len <= MAX_FRAME, "oversized guest control reply");
        frame.resize(len, 0);
        stream.read_exact(&mut frame).await?;
        Ok::<_, anyhow::Error>(serde_json::from_slice::<Reply>(&frame)?)
    })
    .await
    .context("guest control timed out")??;
    match reply {
        Reply::Ready => Ok(()),
        Reply::Failure { errno, message } => {
            anyhow::bail!("guest control failed (errno {errno}): {message}")
        }
        Reply::Error { message } => anyhow::bail!("guest control: {message}"),
        other => anyhow::bail!("unexpected guest reply: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn short_control_closes_stalled_replies_and_accepts_ready() {
        for stalled in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("ctl");
            let listener = UnixListener::bind(&path).unwrap();
            let signal = Request::Signal {
                pid: 7,
                generation: 12,
                signal: 9,
            };
            let mut expected = Vec::new();
            expected.write_frame(&signal).unwrap();
            let peer = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut actual = vec![0; expected.len()];
                stream.read_exact(&mut actual).await.unwrap();
                assert_eq!(actual, expected);
                let mut frame = Vec::new();
                frame.write_frame(&Reply::Ready).unwrap();
                if stalled {
                    frame.truncate(5);
                }
                stream.write_all(&frame).await.unwrap();
                assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
            };
            let client = async {
                if stalled {
                    let error = send_with_timeout(&path, &signal, Duration::from_millis(250))
                        .await
                        .unwrap_err();
                    assert!(error.to_string().contains("timed out"), "{error}");
                } else {
                    send(&path, &signal).await.unwrap();
                }
            };
            tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(client, peer);
            })
            .await
            .unwrap();
        }
    }
}
