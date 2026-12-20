//! Bounded newline framing, extracted from Soulsteads Agent Messaging's ACP
//! client. The upstream SDK still owns dispatch, IDs, and response routing.
use agent_client_protocol::Lines;
use futures::{Sink, Stream, StreamExt};
use std::io;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

pub(crate) const MAX_FRAME: usize = 2 * 1024 * 1024;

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
    let incoming = incoming(stdout);
    let outgoing = Box::pin(futures::sink::unfold(
        stdin,
        |mut output, line: String| async move {
            write(&mut output, &line).await?;
            Ok::<_, io::Error>(output)
        },
    ));
    Lines::new(outgoing, incoming)
}

pub(crate) fn incoming<R>(reader: R) -> futures::stream::BoxStream<'static, io::Result<String>>
where
    R: AsyncRead + Send + Unpin + 'static,
{
    futures::stream::try_unfold(BufReader::new(reader), |mut input| async move {
        Ok(read(&mut input).await?.map(|line| (line, input)))
    })
    .boxed()
}

async fn read(reader: &mut (impl tokio::io::AsyncBufRead + Unpin)) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    let count = reader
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
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub(crate) async fn write(writer: &mut (impl AsyncWrite + Unpin), line: &str) -> io::Result<()> {
    if line.len() >= MAX_FRAME || line.contains('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized or multiline ACP frame",
        ));
    }
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}
