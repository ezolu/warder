//! Takes what SDKs send, and answers once it is safe in the Backlog. It is grouped and stored after
//! that, by [`crate::events`].

mod answer;
mod body;
pub mod envelope;

use axum::{
    extract::{Request, State},
    http::{HeaderName, Method, header, request::Parts},
    response::{IntoResponse, Response},
};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::{Url, form_urlencoded};

use self::{
    answer::{Limit, Outcome, Refusal},
    body::{Body, End},
    envelope::{Header, ItemHeader, Malformed},
};
use crate::{
    Clock,
    events::{hex_id, parse_payload},
    losses::{Kind, Loss, Losses, Reason},
    projects::{OverLimit, Projects},
    storage::{Envelope, Storage},
};

/// The largest payload of an Event, in bytes.
const LARGEST_EVENT: usize = 1024 * 1024;
/// The largest batch of Logs, in bytes.
const LARGEST_LOGS: usize = 2 * 1024 * 1024;
/// The largest report of what an SDK dropped, in bytes. They have a few lines.
const LARGEST_REPORT: usize = 64 * 1024;
/// The longest header of an envelope or of an item, in bytes.
const LONGEST_HEADER: usize = 64 * 1024;

const AUTH: HeaderName = HeaderName::from_static("x-sentry-auth");

/// Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Ingest {
    projects: Projects,
    losses: Losses,
    storage: Storage,
    clock: Clock,
}

/// Whose data it is.
#[derive(Clone, Copy)]
struct Sender {
    organisation_id: i64,
    project_id: i64,
}

impl Ingest {
    pub fn new(projects: Projects, losses: Losses, storage: Storage, clock: Clock) -> Self {
        Self {
            projects,
            losses,
            storage,
            clock,
        }
    }

    /// Who sends to `project`, as the address names it, with `key`. This is answered from memory.
    fn sender(&self, project: &str, key: &str) -> Result<Sender, Refusal> {
        let project_id = project.parse().map_err(|_| Refusal::Key)?;
        let organisation = self.projects.organisation_of_key(project_id, key);
        Ok(Sender {
            organisation_id: organisation.ok_or(Refusal::Key)?,
            project_id,
        })
    }

    async fn envelope(
        &self,
        project: &str,
        parts: &Parts,
        body: &mut axum::body::Body,
    ) -> Result<Outcome, Refusal> {
        let received_at = self.clock.now();
        // Checked before anything is received, if it is there.
        let sender = key_of_request(parts)
            .map(|key| self.sender(project, &key))
            .transpose()?;
        let mut body = Body::new(&parts.headers, body).await?;
        let header: Result<Header, _> = read_header(&mut body).await;
        let sender = match sender {
            Some(sender) => sender,
            None => {
                let dsn = header.as_ref().ok().and_then(|it| it.dsn.as_deref());
                let dsn = dsn.and_then(|dsn| Url::parse(dsn).ok());
                self.sender(project, dsn.ok_or(Refusal::Key)?.username())?
            }
        };
        let id = header?.event_id;
        let (outcome, items) = self.what_to_keep(sender, id.as_deref(), &mut body).await?;
        self.accept(sender, received_at, outcome.event_id, items)
            .await?;
        Ok(outcome)
    }

    /// Takes an Event without an envelope, as SDKs sent it before there were any.
    async fn event(
        &self,
        project: &str,
        parts: &Parts,
        body: &mut axum::body::Body,
    ) -> Result<Outcome, Refusal> {
        let received_at = self.clock.now();
        let key = key_of_request(parts).ok_or(Refusal::Key)?;
        let sender = self.sender(project, &key)?;
        if let Err(over) = self.projects.check_rate_limit(sender.project_id) {
            return Ok(self.over_rate_limit(sender, over).into());
        }
        let mut body = Body::new(&parts.headers, body).await?;
        let mut payload = Vec::new();
        if body.read(End::OfBody, LARGEST_EVENT, &mut payload).await? > LARGEST_EVENT {
            self.count_refused(sender, Kind::Events, Reason::TooLarge, 1);
            return Err(Refusal::EventTooLarge);
        }
        let event_id = Some(check_event(None, &payload)?);
        if let Err(over) = self.projects.count_event(sender.project_id) {
            return Ok(self.over_rate_limit(sender, over).into());
        }
        let mut items = Vec::new();
        envelope::add_event(&mut items, &payload);
        self.accept(sender, received_at, event_id, items).await?;
        Ok(Outcome {
            event_id,
            ..Outcome::default()
        })
    }

    /// Reads the items of an envelope. Returns what became of them, and those that Warder stores,
    /// framed for the Backlog. The others are dropped as they are read.
    async fn what_to_keep(
        &self,
        sender: Sender,
        id_in_header: Option<&str>,
        body: &mut Body<'_>,
    ) -> Result<(Outcome, Vec<u8>), Refusal> {
        let mut outcome = Outcome::default();
        let mut kept = Vec::new();
        loop {
            // Some SDKs end with more than one line break.
            body.skip_line_breaks().await?;
            if body.peek().await?.is_none() {
                return Ok((outcome, kept));
            }
            let item: ItemHeader = read_header(body).await?;
            let end = item.length.map_or(End::OfLine, End::After);
            let mut payload = Vec::new();
            match item.r#type.as_str() {
                envelope::EVENT => {
                    // Asked before it is read, so that a refusal costs almost nothing.
                    let may_send = self.projects.check_rate_limit(sender.project_id);
                    let limit = if may_send.is_ok() { LARGEST_EVENT } else { 0 };
                    let size = body.read(end, limit, &mut payload).await?;
                    if let Err(over) = may_send {
                        outcome.add_limit(self.over_rate_limit(sender, over));
                    } else if size > LARGEST_EVENT {
                        self.count_refused(sender, Kind::Events, Reason::TooLarge, 1);
                        outcome.refusal.get_or_insert(Refusal::EventTooLarge);
                    } else if outcome.event_id.is_some() {
                        // The format allows one Event in an envelope.
                        return Err(Refusal::Malformed);
                    } else {
                        let id = check_event(id_in_header, &payload)?;
                        // Others may have been taken while this one was read.
                        match self.projects.count_event(sender.project_id) {
                            Ok(()) => {
                                outcome.event_id = Some(id);
                                envelope::add_event(&mut kept, &payload);
                            }
                            Err(over) => outcome.add_limit(self.over_rate_limit(sender, over)),
                        }
                    }
                }
                envelope::LOGS => {
                    if body.read(end, 0, &mut payload).await? > LARGEST_LOGS {
                        self.count_refused(sender, Kind::Logs, Reason::TooLarge, item.logs());
                        outcome.refusal.get_or_insert(Refusal::LogsTooLarge);
                    }
                }
                envelope::CLIENT_REPORT => {
                    body.read(end, LARGEST_REPORT, &mut payload).await?;
                    for loss in envelope::dropped(&payload) {
                        let (organisation, project) = (sender.organisation_id, sender.project_id);
                        self.losses.dropped(organisation, project, loss);
                    }
                }
                kind => {
                    outcome.has_stopped |= envelope::is_stopped(kind);
                    body.read(end, 0, &mut payload).await?;
                }
            }
            if item.length.is_some() && !matches!(body.peek().await?, None | Some(b'\n')) {
                return Err(Refusal::Malformed);
            }
        }
    }

    /// Returns once `items` are safely on disk.
    async fn accept(
        &self,
        sender: Sender,
        received_at: Timestamp,
        event_id: Option<[u8; 16]>,
        items: Vec<u8>,
    ) -> Result<(), Refusal> {
        if items.is_empty() {
            return Ok(());
        }
        let envelope = Envelope {
            organisation_id: sender.organisation_id,
            project_id: sender.project_id,
            received_at,
            event_id,
            items,
        };
        let saved = self.storage.accept(envelope).await;
        saved.map_err(|_| {
            if event_id.is_some() {
                self.count_refused(sender, Kind::Events, Reason::NotSaved, 1);
            }
            Refusal::NotSaved
        })
    }

    /// Refuses one Event.
    fn over_rate_limit(&self, sender: Sender, over: OverLimit) -> Limit {
        let (kind, reason) = (Kind::Events, Reason::RateLimit);
        self.count_refused(sender, kind, reason, 1);
        Limit {
            kind,
            reason,
            seconds: over.seconds,
        }
    }

    /// Counts what is refused, for the Project's pages.
    fn count_refused(&self, sender: Sender, kind: Kind, reason: Reason, quantity: i64) {
        let (organisation, project) = (sender.organisation_id, sender.project_id);
        let loss = Loss {
            quantity,
            kind,
            reason,
        };
        self.losses.refused(organisation, project, loss);
    }
}

/// Answers everything below `/api/`. `200` means that what Warder stores of it is safely on disk.
pub async fn take(State(ingest): State<Ingest>, request: Request) -> Response {
    let (parts, mut body) = request.into_parts();
    let address: Vec<_> = parts.uri.path().split('/').collect();
    let taken = match address[..] {
        ["", "api", project, endpoint @ ("envelope" | "store"), ""] if !project.is_empty() => {
            match (&parts.method, endpoint) {
                (&Method::OPTIONS, _) => return answer::preflight(),
                (&Method::POST, "store") => ingest.event(project, &parts, &mut body).await,
                (&Method::POST, _) => ingest.envelope(project, &parts, &mut body).await,
                _ => Err(Refusal::Method),
            }
        }
        _ => Err(Refusal::Address),
    };
    // If it was refused, there may be more to come.
    body::discard(&mut body).await;
    taken.unwrap_or_else(Outcome::from).into_response()
}

/// The key in the headers or the query. Browsers use the query, as it needs no permission.
fn key_of_request(request: &Parts) -> Option<String> {
    let headers = [AUTH, header::AUTHORIZATION].into_iter();
    let mut headers = headers.filter_map(|name| request.headers.get(name)?.to_str().ok());
    let in_headers = headers.find_map(|value| {
        // A proxy may have put something else there.
        let (scheme, fields) = value.trim().split_once(' ')?;
        let mut fields = fields.split(',').filter_map(|field| field.split_once('='));
        let key = fields.find(|(name, _)| name.trim() == "sentry_key");
        let key = key.filter(|_| scheme.eq_ignore_ascii_case("sentry"));
        key.map(|(_, key)| key.trim().to_owned())
    });
    in_headers.or_else(|| {
        let query = request.uri.query()?;
        let mut fields = form_urlencoded::parse(query.as_bytes());
        let key = fields.find(|(name, _)| name == "sentry_key");
        key.map(|(_, key)| key.into_owned())
    })
}

/// Reads the header of an envelope or of an item, which is one line.
async fn read_header<T: DeserializeOwned>(body: &mut Body<'_>) -> Result<T, Refusal> {
    let mut line = Vec::new();
    // Nothing is kept of one that is too long, and that is not JSON either.
    body.read(End::OfLine, LONGEST_HEADER, &mut line).await?;
    serde_json::from_slice(&line).map_err(|_| Refusal::Malformed)
}

/// Reads an Event in full, so that nothing is accepted that cannot be processed, and returns its id.
fn check_event(id_in_header: Option<&str>, payload: &[u8]) -> Result<[u8; 16], Malformed> {
    let Some(Value::Object(event)) = parse_payload(payload) else {
        return Err(Malformed);
    };
    let id = id_in_header.or_else(|| event.get("event_id")?.as_str());
    match id {
        Some(id) => hex_id(id).ok_or(Malformed),
        None => {
            let mut id = [0; 16];
            getrandom::fill(&mut id).expect("the system has random bytes");
            Ok(id)
        }
    }
}
