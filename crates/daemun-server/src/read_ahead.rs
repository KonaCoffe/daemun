//! Keeps reading a channel while its server is busy writing (docs/DESIGN.md §8.2).
//!
//! russh reads a connection and fills each channel's short queue in one loop. An SFTP server
//! that waits for the client's window stops emptying its queue; once that is full the loop
//! waits too, and never gets to the message that opens the window.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, BufReader, DuplexStream, ReadBuf, ReadHalf, WriteHalf};
use tokio::task::JoinHandle;

/// Requests held for one channel. A read request is about 30 bytes, so only a client that
/// uploads faster than the disk takes it fills this, and then it has to wait.
const LIMIT: usize = 4 * 1024 * 1024;

/// `S`, with up to `LIMIT` bytes of its input read ahead. Dropping it drops `S`.
pub struct ReadAhead<S> {
    input: DuplexStream,
    output: WriteHalf<S>,
    pump: JoinHandle<()>,
}

impl<S: AsyncRead + AsyncWrite + Send + 'static> ReadAhead<S> {
    pub fn new(stream: S) -> Self {
        let (read, output): (ReadHalf<S>, _) = tokio::io::split(stream);
        let (mut buffer, input) = tokio::io::duplex(LIMIT);
        let pump = tokio::spawn(async move {
            let mut read = BufReader::with_capacity(32 * 1024, read);
            // Either end closing ends it; the reader sees the end of input after the rest.
            let _ = tokio::io::copy_buf(&mut read, &mut buffer).await;
        });
        Self {
            input,
            output,
            pump,
        }
    }
}

impl<S> Drop for ReadAhead<S> {
    fn drop(&mut self) {
        // It holds the other half of `S`, and may be waiting for input that never comes.
        self.pump.abort();
    }
}

impl<S> AsyncRead for ReadAhead<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite> AsyncWrite for ReadAhead<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.output).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.output).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.output).poll_shutdown(cx)
    }
}
