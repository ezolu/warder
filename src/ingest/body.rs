//! Reads the body of a request piece by piece, decompressed, so that what is not kept never takes
//! any memory.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
    time::Duration,
};

use async_compression::tokio::bufread::{BrotliDecoder, GzipDecoder, ZlibDecoder};
use axum::{
    body::{self, Bytes, HttpBody},
    http::{HeaderMap, header},
};
use jiff::Timestamp;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader, ReadBuf},
    task::coop::consume_budget,
};

use super::Refusal;
use crate::Clock;

/// The most that one request may send, in bytes: as it is received, and again once decompressed. A
/// small body can expand to a thousand times its size and more.
const LARGEST_REQUEST: usize = 20 * 1024 * 1024;

/// How long one request may take to arrive. Otherwise a sender that stalls would keep its room for as
/// long as it likes. Many SDKs give up sooner.
const LONGEST_REQUEST: Duration = Duration::from_secs(30);

/// What is being received.
pub struct Body<'a> {
    decompressed: Box<dyn AsyncBufRead + Send + Unpin + 'a>,
    window: usize,
    /// How many bytes there are at most, once decompressed.
    size: usize,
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
    pub async fn new(
        headers: &HeaderMap,
        body: &'a mut body::Body,
        deadline: &Deadline,
    ) -> Result<Self, Refusal> {
        let mut encodings = headers.get_all(header::CONTENT_ENCODING).iter();
        let encoding = match (encodings.next(), encodings.next()) {
            (None, _) => "",
            (Some(encoding), None) => encoding.to_str().map_err(|_| Refusal::Encoding)?.trim(),
            (Some(_), Some(_)) => return Err(Refusal::Encoding),
        };
        let mut received = Received::new(body, deadline);
        let mut window = 0;
        let mut size = LARGEST_REQUEST;
        let decompressed: Box<dyn AsyncBufRead + Send + Unpin> =
            match encoding.to_ascii_lowercase().as_str() {
                // Some SDKs leave it empty or name the character set.
                "" | "identity" | "utf-8" => {
                    let length = received.body.size_hint().upper();
                    let length = length.and_then(|it| usize::try_from(it).ok());
                    size = size.min(length.unwrap_or(size));
                    Box::new(received)
                }
                "gzip" => {
                    let mut decoder = GzipDecoder::new(received);
                    // The format allows several in a row.
                    decoder.multiple_members(true);
                    Box::new(BufReader::new(decoder))
                }
                "deflate" => Box::new(BufReader::new(ZlibDecoder::new(received))),
                "br" => {
                    let start = received.fill_buf().await.map_err(refusal)?;
                    window = start.first().map_or(0, |first| window_size(*first));
                    if window > LARGEST_WINDOW {
                        return Err(Refusal::Encoding);
                    }
                    Box::new(BufReader::new(BrotliDecoder::new(received)))
                }
                _ => return Err(Refusal::Encoding),
            };
        Ok(Self {
            decompressed,
            window,
            size,
            read: 0,
        })
    }

    /// How many bytes of memory it takes to decompress it, if that is a lot. Nothing is decompressed
    /// before something is read.
    pub fn window(&self) -> usize {
        self.window
    }

    /// The most bytes there can be up to `end`.
    pub fn at_most(&self, end: End) -> usize {
        match end {
            End::After(length) => length,
            End::OfLine | End::OfBody => self.size.saturating_sub(self.read),
        }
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
                let (needed, capacity) = (kept.len() + length, kept.capacity());
                if needed > capacity {
                    // Twice as much each time, so that little is copied, but never above the limit.
                    let larger = needed.max((capacity * 2).min(start + limit));
                    kept.reserve_exact(larger - kept.len());
                }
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
        io::ErrorKind::TimedOut => Refusal::TooSlow,
        _ => Refusal::Malformed,
    }
}

/// The most that a brotli body may need to be decompressed in, in bytes. SDKs use at most that, which
/// is the usual setting, but the format allows 16 MB.
const LARGEST_WINDOW: usize = 4 * 1024 * 1024;

/// How many bytes a brotli body that starts with `first` may need to be decompressed in, however small
/// it is. RFC 7932, section 9.1, says which power of two each start means.
fn window_size(first: u8) -> usize {
    let power = match (first & 1, first >> 1 & 0b111, first >> 4 & 0b111) {
        (0, ..) => 16,
        // The second of them is not valid, and is refused when it is decompressed.
        (_, 0, 0 | 1) => 17,
        (_, 0, more) => 8 + more,
        (_, more, _) => 17 + more,
    };
    1 << power
}

/// When a request must be all there.
#[derive(Clone)]
pub struct Deadline {
    clock: Clock,
    at: Timestamp,
}

impl Deadline {
    /// For a request that starts to arrive now.
    pub fn new(clock: Clock) -> Self {
        let at = clock.now() + LONGEST_REQUEST;
        Self { clock, at }
    }

    async fn passes(self) {
        self.clock.sleep_until(self.at).await;
    }
}

/// Receives what is left of `body` and drops it. If Warder closed the connection while the SDK is
/// still sending, the SDK might never see its answer.
pub async fn discard(body: &mut body::Body, deadline: &Deadline) {
    let mut received = Received::new(body, deadline);
    while let Ok(next) = received.fill_buf().await
        && !next.is_empty()
    {
        let length = next.len();
        received.consume(length);
    }
}

/// The body as it comes in, up to [`LARGEST_REQUEST`] and for as long as the deadline allows.
struct Received<'a> {
    body: &'a mut body::Body,
    deadline: Deadline,
    /// Waits for the deadline, once there was nothing to read.
    too_late: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    next: Bytes,
    size: usize,
}

impl<'a> Received<'a> {
    fn new(body: &'a mut body::Body, deadline: &Deadline) -> Self {
        Self {
            body,
            deadline: deadline.clone(),
            too_late: None,
            next: Bytes::new(),
            size: 0,
        }
    }
}

impl AsyncBufRead for Received<'_> {
    fn poll_fill_buf(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        while this.next.is_empty() {
            let Poll::Ready(frame) = Pin::new(&mut *this.body).poll_frame(context) else {
                let deadline = &this.deadline;
                let too_late = this
                    .too_late
                    .get_or_insert_with(|| Box::pin(deadline.clone().passes()));
                ready!(too_late.as_mut().poll(context));
                this.too_late = None;
                return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
            };
            this.too_late = None;
            let Some(frame) = frame else {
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
