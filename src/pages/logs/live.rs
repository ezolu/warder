//! The Stream view, and what it gets as long as it is open: Logs, as they arrive.
//!
//! The answer to [`of_project`] and [`of_all`] goes on until the person leaves, may no longer see it, or the
//! server stops. It is a stream of server-sent events, which a browser opens again when it has ended. Each
//! starts with the newest Logs, so nothing is missing if the view had those already.

use askama::{Template, filters::HtmlSafe};
use axum::{
    body::{Body, Bytes},
    extract::{Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::stream;
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use tokio::sync::oneshot;

use super::{
    asked::Asked,
    rows::{Rows, has_days},
    to_the_second,
};
use crate::{
    Clock,
    links::Link,
    logs::{LeftOut, Listed, New, Rest, Search, Watch},
    pages::{
        App, access::Staying, failure::Failure, frames::UNBUFFERED, projects::OpenProject,
        visit::Visit,
    },
    people::Member,
    projects::{Closed, Project},
};

/// The time from one message with new Logs to the next. What arrives meanwhile comes together, so that a burst
/// is a few messages for the browser to draw.
const BETWEEN: SignedDuration = SignedDuration::from_millis(500);

/// How long nothing is sent before a sign of life. Many proxies close a connection after a minute of silence.
const SILENCE: SignedDuration = SignedDuration::from_secs(40);

/// How long the browser may take for one piece.
const SLOWEST: SignedDuration = SignedDuration::from_secs(60);

/// A comment, which the browser ignores.
const SIGN_OF_LIFE: &str = ":\n\n";

/// The size of a piece, in bytes. One at a time waits to be sent.
const PIECE: usize = 64 * 1024;

/// The middle of the page, below what all views have.
#[derive(Template)]
#[template(path = "logs/stream.html")]
pub struct Streamed<'a> {
    pub visit: &'a Visit,
    /// Where the script gets new Logs, or `None` if there can be none.
    pub live: Option<Link>,
    pub reload: Link,
    pub list: Link,
    pub script: Link,
    pub is_search: bool,
    pub is_empty: bool,
    /// The time that was searched, in words.
    pub period: String,
    /// If there was no time to search everything: how far back it went.
    pub searched_to: Option<Timestamp>,
    pub rows: String,
}

impl HtmlSafe for Streamed<'_> {}

/// What the template uses.
impl Streamed<'_> {
    /// Of the part that stands there without Logs.
    fn kind(&self) -> &'static str {
        if self.is_search {
            "no-results"
        } else {
            "empty"
        }
    }

    /// The heading of that.
    fn nothing(&self) -> String {
        match (self.searched_to, self.is_search) {
            (Some(_), _) => "No Logs found yet".to_owned(),
            (None, true) => format!("No Logs match in {}", self.period),
            (None, false) => format!("No Logs in {}", self.period),
        }
    }
}

/// The address of the stream, if the page is at `page`.
pub fn address(page: &str) -> String {
    format!("{page}/live")
}

pub async fn of_project(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    start(app, &visit, member, Some(open.project), asked)
}

pub async fn of_all(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    start(app, &visit, member, None, asked)
}

fn start(
    app: App,
    visit: &Visit,
    member: Member,
    project: Option<Project>,
    asked: Asked,
) -> Result<Response, Failure> {
    // The page gives no address with a mistake in it.
    let search = Search::parse(&asked.q).map_err(|_| Failure::NotFound)?;
    let now = app.clock.now();
    if !asked.goes_on(now) {
        return Err(Failure::NotFound);
    }
    let staying = Staying::new(&app, visit, &member);
    let staying = staying.ok_or(Failure::Forbidden)?;
    let Some(watch) = app.logs.watch(&member.organisation, project.as_ref()) else {
        tracing::warn!("too many people watch Logs at once, so one more was refused");
        return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
    };
    let stream = Stream {
        clock: app.clock.clone(),
        staying,
        watch,
        reading: Reading {
            app,
            member,
            project,
            asked,
            search,
            next_at: now,
        },
        unsent: Bytes::new(),
        sending: None,
        quiet_until: now + SILENCE,
    };
    let pieces = stream::unfold(stream, |mut stream| async {
        stream.next().await.map(|piece| (piece, stream))
    });
    let headers = [
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        ),
        UNBUFFERED,
    ];
    Ok((headers, Body::from_stream(pieces)).into_response())
}

/// Cuts the connection at once, while the browser has not taken what was sent.
#[derive(Debug, thiserror::Error)]
#[error("the stream ended before the browser took all of it")]
struct Cut;

struct Stream {
    clock: Clock,
    staying: Staying,
    watch: Watch,
    reading: Reading,
    /// What is left of the last message.
    unsent: Bytes,
    /// The last piece. While it waits to be sent, nothing is read, and only positions gather.
    sending: Option<Sending>,
    /// When to send a sign of life.
    quiet_until: Timestamp,
}

struct Sending {
    since: Timestamp,
    /// Ends when the piece is dropped, which the HTTP library does once the system has all of it.
    is_sent: oneshot::Receiver<()>,
}

/// A piece of a message, and what tells when it is dropped.
struct Piece {
    bytes: Bytes,
    _sent: oneshot::Sender<()>,
}

impl AsRef<[u8]> for Piece {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Stream {
    /// What to send next. Returns `None` at the end.
    async fn next(&mut self) -> Option<Result<Bytes, Cut>> {
        if let Some(sending) = &mut self.sending {
            tokio::select! {
                biased;
                _ = &mut sending.is_sent => {}
                // A clean end would have to wait for the browser too.
                () = self.staying.ended() => return Some(Err(Cut)),
                () = self.watch.closed() => return Some(Err(Cut)),
                () = self.clock.sleep_until(sending.since + SLOWEST) => return Some(Err(Cut)),
            }
            self.sending = None;
        }
        if self.unsent.is_empty() {
            let reading = self
                .reading
                .message(&self.clock, &self.watch, self.quiet_until);
            self.unsent = tokio::select! {
                biased;
                () = self.staying.ended() => return None,
                () = self.watch.closed() => return None,
                message = reading => message.ok()?.into(),
            };
            // They may have lost access while it was read.
            if self.unsent != SIGN_OF_LIFE && !self.staying.is_allowed().await {
                return None;
            }
            // Nothing of a Project that is pending deletion is shown to anyone (ADR 0013).
            if let Some(project) = &self.reading.project
                && self.reading.app.projects.closed(project.id) == Some(Closed::PendingDeletion)
            {
                return None;
            }
        }
        let now = self.clock.now();
        self.quiet_until = now + SILENCE;
        let bytes = self.unsent.split_to(self.unsent.len().min(PIECE));
        let (sent, is_sent) = oneshot::channel();
        self.sending = Some(Sending {
            since: now,
            is_sent,
        });
        Some(Ok(Bytes::from_owner(Piece { bytes, _sent: sent })))
    }
}

struct Reading {
    app: App,
    member: Member,
    /// `None` for all Projects.
    project: Option<Project>,
    asked: Asked,
    search: Search,
    /// When new Logs can be read again.
    next_at: Timestamp,
}

/// What the script gets, as JSON.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    /// In HTML, the newest first.
    rows: String,
    /// That Logs were left out.
    note: Option<String>,
    /// Whether the note is wrong if the view has any of the rows already.
    note_if_new: bool,
}

impl Reading {
    /// Waits for Logs that the search finds, and returns them as they are sent; or a sign of life, if there are
    /// none until `quiet_until`.
    async fn message(
        &mut self,
        clock: &Clock,
        watch: &Watch,
        quiet_until: Timestamp,
    ) -> Result<String, Failure> {
        loop {
            let arrived = async {
                watch.arrived().await;
                clock.sleep_until(self.next_at).await;
            };
            tokio::select! {
                biased;
                () = arrived => {}
                () = clock.sleep_until(quiet_until) => return Ok(SIGN_OF_LIFE.to_owned()),
            }
            if let Some(message) = self.read(clock, watch.take()).await? {
                let json = serde_json::to_string(&message).expect("it is made of text");
                return Ok(format!("data: {json}\n\n"));
            }
        }
    }

    async fn read(&mut self, clock: &Clock, new: New) -> Result<Option<Message>, Failure> {
        let now = clock.now();
        let period = self.asked.period(now).map_err(|_| Failure::NotFound)?;
        // Read each time, because someone can add one.
        let projects = match &self.project {
            Some(project) => vec![project.clone()],
            None => self.app.projects.all(&self.member.organisation).await?,
        };
        let search = self.search.clone();
        let logs = &self.app.logs;
        let (listed, note, note_if_new) = match new {
            New::Newest => {
                let (listed, rest) = logs.newest(&projects, search, period).await?;
                let missing = match rest {
                    Rest::More(position) => Some((position, "are")),
                    Rest::NotSearched(position) if !listed.is_empty() => Some((position, "may be")),
                    _ => None,
                };
                let note = match missing {
                    Some((position, are)) => {
                        let time = to_the_second(&position.happened_at()?);
                        Some(format!("Some Logs from before {time} {are} missing here."))
                    }
                    None => None,
                };
                (listed, note, true)
            }
            New::Stored {
                positions,
                has_dropped,
            } => {
                self.next_at = now + BETWEEN;
                let arrived = logs.arrived(&projects, search, period, positions, has_dropped);
                let arrived = arrived.await?;
                let were = match arrived.left_out {
                    LeftOut::None => None,
                    LeftOut::Perhaps => Some("may have been"),
                    LeftOut::Some => Some("were"),
                };
                let note = were.map(|were| {
                    let time = now.strftime("%H:%M:%S UTC");
                    format!("Many Logs arrived at {time}, and some {were} left out here.")
                });
                (arrived.logs, note, false)
            }
        };
        if listed.is_empty() && note.is_none() {
            return Ok(None);
        }
        let rows = self.rows(&projects, &listed, has_days(&period)).render()?;
        Ok(Some(Message {
            rows,
            note,
            note_if_new,
        }))
    }

    fn rows<'a>(&'a self, projects: &'a [Project], logs: &'a [Listed], has_days: bool) -> Rows<'a> {
        Rows {
            links: &self.app.links,
            organisation: &self.member.organisation,
            project: self.project.as_ref(),
            projects,
            asked: &self.asked,
            logs,
            has_days,
            is_stream: true,
        }
    }
}
