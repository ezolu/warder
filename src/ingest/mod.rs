//! Takes what SDKs send, and answers once it is safe in the Backlog. It is grouped and stored after
//! that, by [`crate::events`].

pub mod envelope;

use axum::{
    Json,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderName, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use url::{Url, form_urlencoded};

use self::envelope::{Items, Malformed};
use crate::{
    Clock,
    events::{hex_id, parse_payload},
    people::hex,
    projects::Projects,
    storage::{Envelope, Storage},
};

/// The most that one request may send, in bytes.
const LARGEST_REQUEST: usize = 20 * 1024 * 1024;
/// The largest payload of an Event, in bytes.
const LARGEST_EVENT: usize = 1024 * 1024;

const AUTH: HeaderName = HeaderName::from_static("x-sentry-auth");
/// Where SDKs look for what was wrong.
const ERROR: HeaderName = HeaderName::from_static("x-sentry-error");

/// Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Ingest {
    projects: Projects,
    storage: Storage,
    clock: Clock,
}

/// Why nothing was taken.
#[derive(Clone, Copy, Debug)]
pub enum Refusal {
    /// There is no key, or it is not the active one of the Project in the address.
    Key,
    Encoding,
    TooLarge,
    Malformed,
    /// The disk failed. It was logged where it happened.
    NotSaved,
}

impl From<Malformed> for Refusal {
    fn from(_: Malformed) -> Self {
        Self::Malformed
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Self::Key => (
                StatusCode::FORBIDDEN,
                "the DSN is wrong, or its key was revoked",
            ),
            Self::Encoding => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "the content encoding is not supported",
            ),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "the envelope is too large"),
            Self::Malformed => (StatusCode::BAD_REQUEST, "the envelope is malformed"),
            Self::NotSaved => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "the envelope could not be saved",
            ),
        };
        (status, [(ERROR, error)], Json(json!({ "detail": error }))).into_response()
    }
}

impl Ingest {
    pub fn new(projects: Projects, storage: Storage, clock: Clock) -> Self {
        Self {
            projects,
            storage,
            clock,
        }
    }

    /// The Organisation of the Project that `key` belongs to.
    fn organisation(&self, project: i64, key: &str) -> Result<i64, Refusal> {
        let organisation = self.projects.organisation_of_key(project, key);
        organisation.ok_or(Refusal::Key)
    }
}

/// Takes an envelope. `200` means that what Warder stores of it is safely on disk.
pub async fn take_envelope(
    State(ingest): State<Ingest>,
    Path(project): Path<String>,
    request: Request,
) -> Result<Json<Value>, Refusal> {
    let received_at = ingest.clock.now();
    let project_id = project.parse().map_err(|_| Refusal::Key)?;
    // Checked before the rest is received, if it is there.
    let organisation = key_of_request(&request)
        .map(|key| ingest.organisation(project_id, &key))
        .transpose()?;
    if is_encoded(request.headers()) {
        return Err(Refusal::Encoding);
    }
    let body = to_bytes(request.into_body(), LARGEST_REQUEST).await;
    let body = body.map_err(|_| Refusal::TooLarge)?;

    let header = envelope::header(&body);
    let organisation_id = match organisation {
        Some(organisation) => organisation,
        None => {
            let dsn = header.as_ref().ok().and_then(|(it, _)| it.dsn.as_deref());
            let dsn = dsn.and_then(|dsn| Url::parse(dsn).ok());
            ingest.organisation(project_id, dsn.ok_or(Refusal::Key)?.username())?
        }
    };
    let (header, items) = header?;
    let (event_id, items) = what_to_keep(header.event_id.as_deref(), items)?;
    if !items.is_empty() {
        let envelope = Envelope {
            organisation_id,
            project_id,
            received_at,
            event_id,
            items,
        };
        let saved = ingest.storage.accept(envelope).await;
        saved.map_err(|_| Refusal::NotSaved)?;
    }
    Ok(Json(match event_id {
        Some(id) => json!({ "id": hex(&id) }),
        None => json!({}),
    }))
}

/// The key in the headers or the query. Browsers use the query, as it needs no permission.
fn key_of_request(request: &Request) -> Option<String> {
    let headers = [AUTH, header::AUTHORIZATION].into_iter();
    let mut headers = headers.filter_map(|name| request.headers().get(name)?.to_str().ok());
    let in_headers = headers.find_map(|value| {
        // A proxy may have put something else there.
        let (scheme, fields) = value.trim().split_once(' ')?;
        let mut fields = fields.split(',').filter_map(|field| field.split_once('='));
        let key = fields.find(|(name, _)| name.trim() == "sentry_key");
        let key = key.filter(|_| scheme.eq_ignore_ascii_case("sentry"));
        key.map(|(_, key)| key.trim().to_owned())
    });
    in_headers.or_else(|| {
        let query = request.uri().query()?;
        let mut fields = form_urlencoded::parse(query.as_bytes());
        let key = fields.find(|(name, _)| name == "sentry_key");
        key.map(|(_, key)| key.into_owned())
    })
}

fn is_encoded(headers: &HeaderMap) -> bool {
    let mut encodings = headers.get_all(header::CONTENT_ENCODING).iter();
    encodings.any(|encoding| !encoding.is_empty() && encoding != "identity")
}

/// The id of the Event among the items, and the items that Warder stores, as they were sent.
///
/// An Event is read here in full, so that nothing is accepted that cannot be processed.
fn what_to_keep(
    id_in_header: Option<&str>,
    items: &[u8],
) -> Result<(Option<[u8; 16]>, Vec<u8>), Refusal> {
    let mut event_id = None;
    let mut kept = Vec::new();
    for item in Items::new(items) {
        let item = item?;
        if item.kind != envelope::EVENT {
            continue;
        }
        if item.payload.len() > LARGEST_EVENT {
            return Err(Refusal::TooLarge);
        }
        let event = parse_payload(item.payload).ok_or(Malformed)?;
        // The format allows one Event in an envelope.
        let (Value::Object(event), None) = (event, event_id) else {
            return Err(Refusal::Malformed);
        };
        let id = id_in_header.or_else(|| event.get("event_id")?.as_str());
        event_id = Some(match id {
            Some(id) => hex_id(id).ok_or(Malformed)?,
            None => {
                let mut id = [0; 16];
                getrandom::fill(&mut id).expect("the system has random bytes");
                id
            }
        });
        kept.extend_from_slice(item.whole);
    }
    Ok((event_id, kept))
}
