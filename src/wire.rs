//! Bounded newline framing, extracted from Soulsteads Agent Messaging's ACP
//! client. The upstream SDK still owns dispatch, IDs, and response routing.
use agent_client_protocol::Lines;
use futures::{Sink, Stream, StreamExt};
use std::io;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const MAX_FRAME: usize = 2 * 1024 * 1024;

pub(crate) fn lines<R, W>(
    stdout: R,
    stdin: W,
) -> Lines<
    impl Sink<String, Error = io::Error> + Send + Unpin,
    impl Stream<Item = io::Result<String>> + Send + Unpin,
>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let incoming = futures::stream::try_unfold(BufReader::new(stdout), |mut input| async move {
        let mut bytes = Vec::new();
        let count = (&mut input)
            .take(MAX_FRAME as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .await?;
        if count == 0 {
            return Ok(None);
        }
        if count > MAX_FRAME || bytes.pop() != Some(b'\n') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversized or incomplete ACP frame",
            ));
        }
        let line =
            String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(Some((line, input)))
    })
    .boxed();
    let outgoing = Box::pin(futures::sink::unfold(
        stdin,
        |mut output, line: String| async move {
            if line.len() >= MAX_FRAME || line.contains('\n') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "oversized or multiline ACP frame",
                ));
            }
            output.write_all(line.as_bytes()).await?;
            output.write_all(b"\n").await?;
            output.flush().await?;
            Ok::<_, io::Error>(output)
        },
    ));
    Lines::new(outgoing, incoming)
}
