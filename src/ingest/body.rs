//! Reads the body of a request piece by piece, decompressed, so that what is not kept never takes
//! any memory.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

use async_compression::tokio::bufread::{BrotliDecoder, GzipDecoder, ZlibDecoder};
use axum::{
    body::{self, Bytes, HttpBody},
    http::{HeaderMap, header},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader, ReadBuf},
    task::coop::consume_budget,
};

use super::Refusal;

/// The most that one request may send, in bytes: as it is received, and again once decompressed. A
/// small body can expand to a thousand times its size and more.
const LARGEST_REQUEST: usize = 20 * 1024 * 1024;

/// What is being received.
pub struct Body<'a> {
    decompressed: Box<dyn AsyncBufRead + Send + Unpin + 'a>,
    /// How many bytes were read of it.
    read: usize,
}

/// Where to stop reading.
#[derive(Clone, Copy)]
pub enum End {
    /// After so many bytes, which must be there.
    After(usize),
    /// After the line. Its line break is read too.
    OfLine,
    OfBody,
}

impl<'a> Body<'a> {
    pub async fn new(headers: &HeaderMap, body: &'a mut body::Body) -> Result<Self, Refusal> {
        let mut encodings = headers.get_all(header::CONTENT_ENCODING).iter();
        let encoding = match (encodings.next(), encodings.next()) {
            (None, _) => "",
            (Some(encoding), None) => encoding.to_str().map_err(|_| Refusal::Encoding)?.trim(),
            (Some(_), Some(_)) => return Err(Refusal::Encoding),
        };
        let mut received = Received::new(body);
        let decompressed: Box<dyn AsyncBufRead + Send + Unpin> =
            match encoding.to_ascii_lowercase().as_str() {
                // Some SDKs leave it empty or name the character set.
                "" | "identity" | "utf-8" => Box::new(received),
                "gzip" => {
                    let mut decoder = GzipDecoder::new(received);
                    // The format allows several in a row.
                    decoder.multiple_members(true);
                    Box::new(BufReader::new(decoder))
                }
                "deflate" => Box::new(BufReader::new(ZlibDecoder::new(received))),
                "br" => {
                    let start = received.fill_buf().await.map_err(refusal)?;
                    if start.first().copied().is_some_and(has_large_window) {
                        return Err(Refusal::Encoding);
                    }
                    Box::new(BufReader::new(BrotliDecoder::new(received)))
                }
                _ => return Err(Refusal::Encoding),
            };
        Ok(Self {
            decompressed,
            read: 0,
        })
    }

    /// Reads up to `end`, and returns how many bytes there were. They are added to `kept` if they
    /// are at most `limit`. If there are more, all of them are dropped as they are read.
    pub async fn read(
        &mut self,
        end: End,
        limit: usize,
        kept: &mut Vec<u8>,
    ) -> Result<usize, Refusal> {
        let start = kept.len();
        let mut size = 0;
        loop {
            let wanted = match end {
                End::After(length) => length - size,
                End::OfLine | End::OfBody => usize::MAX,
            };
            if wanted == 0 {
                return Ok(size);
            }
            let next = self.next().await?;
            if next.is_empty() {
                return match end {
                    End::After(_) => Err(Refusal::Malformed),
                    End::OfLine | End::OfBody => Ok(size),
                };
            }
            let line_break = match end {
                End::OfLine => next.iter().position(|byte| *byte == b'\n'),
                End::After(_) | End::OfBody => None,
            };
            let length = line_break.unwrap_or(next.len().min(wanted));
            size += length;
            if size <= limit {
                kept.extend_from_slice(&next[..length]);
            } else {
                kept.truncate(start);
            }
            self.consume(length + usize::from(line_break.is_some()));
            if line_break.is_some() {
                return Ok(size);
            }
        }
    }

    /// The next byte, which stays there to be read.
    pub async fn peek(&mut self) -> Result<Option<u8>, Refusal> {
        Ok(self.next().await?.first().copied())
    }

    pub async fn skip_line_breaks(&mut self) -> Result<(), Refusal> {
        while self.peek().await? == Some(b'\n') {
            self.consume(1);
        }
        Ok(())
    }

    /// What can be read without waiting, and at least something unless the body has ended.
    async fn next(&mut self) -> Result<&[u8], Refusal> {
        // What is received already can take long to decompress. Others get their turn meanwhile.
        consume_budget().await;
        let next = self.decompressed.fill_buf().await.map_err(refusal)?;
        if next.len() > LARGEST_REQUEST - self.read {
            return Err(Refusal::RequestTooLarge);
        }
        Ok(next)
    }

    fn consume(&mut self, length: usize) {
        self.read += length;
        self.decompressed.consume(length);
    }
}

fn refusal(error: io::Error) -> Refusal {
    match error.kind() {
        io::ErrorKind::FileTooLarge => Refusal::RequestTooLarge,
        _ => Refusal::Malformed,
    }
}

/// Whether a brotli body that starts with `first` needs more than 4 MB to be decompressed in, however
/// small it is. SDKs use at most that, which is the usual setting, but the format allows 16 MB.
///
/// RFC 7932, section 9.1: if the lowest bit is set and the next three are not all zero, those plus 17
/// are the power of two. Every other start means less.
fn has_large_window(first: u8) -> bool {
    first & 1 == 1 && 17 + (first >> 1 & 0b111) > 22
}

/// Receives what is left of `body` and drops it. If Warder closed the connection while the SDK is
/// still sending, the SDK might never see its answer.
pub async fn discard(body: &mut body::Body) {
    let mut received = Received::new(body);
    while let Ok(next) = received.fill_buf().await
        && !next.is_empty()
    {
        let length = next.len();
        received.consume(length);
    }
}

/// The body as it comes in, up to [`LARGEST_REQUEST`].
struct Received<'a> {
    body: &'a mut body::Body,
    next: Bytes,
    size: usize,
}

impl<'a> Received<'a> {
    fn new(body: &'a mut body::Body) -> Self {
        Self {
            body,
            next: Bytes::new(),
            size: 0,
        }
    }
}

impl AsyncBufRead for Received<'_> {
    fn poll_fill_buf(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        while this.next.is_empty() {
            let Some(frame) = ready!(Pin::new(&mut *this.body).poll_frame(context)) else {
                break;
            };
            if let Ok(data) = frame.map_err(io::Error::other)?.into_data() {
                this.size += data.len();
                this.next = data;
            }
            if this.size > LARGEST_REQUEST {
                return Poll::Ready(Err(io::ErrorKind::FileTooLarge.into()));
            }
        }
        Poll::Ready(Ok(&this.next))
    }

    fn consume(self: Pin<&mut Self>, length: usize) {
        drop(self.get_mut().next.split_to(length));
    }
}

impl AsyncRead for Received<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        into: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let next = ready!(self.as_mut().poll_fill_buf(context))?;
        let length = next.len().min(into.remaining());
        into.put_slice(&next[..length]);
        self.consume(length);
        Poll::Ready(Ok(()))
    }
}
