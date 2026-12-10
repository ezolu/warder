//! What SDKs are answered. Every answer is made here, as ADR 0005 has rules for all of them.

use axum::{
    Json,
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

use super::envelope::Malformed;
use crate::{
    cron_monitors::Mistake,
    extension::Scope,
    losses::{Kind, Reason},
    people::hex,
    projects::Closed,
};

/// Where SDKs look for what was wrong.
const ERROR: HeaderName = HeaderName::from_static("x-sentry-error");

/// Tells SDKs what to stop sending, as `<seconds>:<categories>:<scope>:<reason>`. The seconds must be
/// whole, and some SDKs ignore a limit without a scope. No categories would mean all of them, as would
/// a `429` or a `Retry-After` without this header.
const RATE_LIMITS: HeaderName = HeaderName::from_static("x-sentry-rate-limits");

/// The categories of what Warder does not store. They must never include `error`, `default`, `log_item`, `log_byte` or
/// `monitor`. [`super::envelope::is_stopped`] knows the items that belong to them.
macro_rules! stopped {
    () => {
        "transaction;span;replay;profile;profile_chunk;profile_chunk_ui;metric_bucket;metric;trace_metric;session;\
        attachment;feedback"
    };
}

/// What Warder does not store, for a day.
const STOP_LIST: &str = concat!("86400:", stopped!(), ":organization:unsupported");

/// Every category that SDKs know, for a Project that takes nothing (ADR 0012).
const EVERY_CATEGORY: &str = concat!("error;default;log_item;log_byte;monitor;", stopped!());

/// How long an SDK is told to wait when its Project is archived or pending deletion, in seconds.
const ARCHIVED_FOR: u32 = 60 * 60;

/// A browser lets scripts on any site read every answer, and these headers in it.
const FOR_SCRIPTS: [(HeaderName, HeaderValue); 2] = [
    (
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    ),
    (
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("x-sentry-rate-limits, retry-after, x-sentry-error"),
    ),
];

/// Something that the Project may not send for now. Everything else is still taken.
#[derive(Clone, Copy, Debug)]
pub struct Limit {
    pub kind: Kind,
    pub reason: Reason,
    /// How long the SDK is to wait.
    pub seconds: u32,
    /// For whom: the Project, unless an Extension says the whole Organisation.
    pub scope: Scope,
}

/// Why something was not taken, if sending it later would not help.
#[derive(Clone, Copy, Debug)]
pub enum Refusal {
    Address,
    Method,
    /// The same for the address of a Check-in, which also takes GET.
    CheckInMethod,
    /// There is no key, or it is not the active one of the Project in the address.
    Key,
    /// Warder does not know it, or it would take too much memory.
    Encoding,
    RequestTooLarge,
    /// It was not all there in time.
    TooSlow,
    /// The rest of the envelope was taken.
    EventTooLarge,
    /// The rest of the envelope was taken.
    LogsTooLarge,
    /// The rest of the envelope was taken.
    LogsMalformed,
    /// The rest of the envelope was taken.
    CheckInTooLarge,
    /// The rest of the envelope was taken.
    CheckInMalformed,
    /// A job without an SDK called a wrong address.
    CheckInAddress(Mistake),
    Malformed,
    /// The disk failed. It was logged where it happened.
    NotSaved,
    /// The Project is archived or pending deletion, or its Organisation is closed, so nothing is taken. SDKs are told to
    /// wait an hour.
    Closed(Closed),
}

impl Closed {
    /// Why something sent to such a Project was refused, which SDKs are told too.
    pub fn reason(self) -> Reason {
        match self {
            Self::Archived => Reason::Archived,
            Self::PendingDeletion => Reason::PendingDeletion,
            Self::Organisation => Reason::OrganisationClosed,
        }
    }

    /// For whom SDKs are to wait, in Sentry's word.
    fn scope(self) -> &'static str {
        match self {
            Self::Archived | Self::PendingDeletion => "project",
            Self::Organisation => "organization",
        }
    }
}

impl Refusal {
    /// The status, and what to tell whoever set up the SDK.
    fn explained(self) -> (StatusCode, &'static str) {
        match self {
            Self::Address => (StatusCode::NOT_FOUND, "nothing is sent to this address"),
            Self::Method => (
                StatusCode::METHOD_NOT_ALLOWED,
                "this address only takes POST",
            ),
            Self::CheckInMethod => (
                StatusCode::METHOD_NOT_ALLOWED,
                "this address only takes GET and POST",
            ),
            Self::Key => (
                StatusCode::FORBIDDEN,
                "the DSN is wrong, or its key was revoked",
            ),
            Self::Encoding => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "the content encoding is not supported",
            ),
            Self::RequestTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "the request is larger than 20 MB",
            ),
            Self::TooSlow => (
                StatusCode::REQUEST_TIMEOUT,
                "the request took more than 30 seconds to arrive",
            ),
            Self::EventTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "the Event is larger than 1 MB",
            ),
            Self::LogsTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "the batch of Logs is larger than 2 MB",
            ),
            Self::LogsMalformed => (StatusCode::BAD_REQUEST, "the batch of Logs is malformed"),
            Self::CheckInTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "the Check-in is larger than 100 KB",
            ),
            Self::CheckInMalformed => (
                StatusCode::BAD_REQUEST,
                "the Check-in is malformed, or lacks a slug or a status",
            ),
            Self::CheckInAddress(mistake) => {
                let why = match mistake {
                    Mistake::Slug => "the slug of the Check-in is missing or too long",
                    Mistake::Status => {
                        "the status of the Check-in must be in_progress, ok or error, as in ?status=ok"
                    }
                    Mistake::Environment => "the environment of the Check-in is too long",
                    Mistake::Id => {
                        "the check_in_id of the Check-in must be 32 hexadecimal digits, such as a UUID"
                    }
                    Mistake::Duration => {
                        "the duration of the Check-in must be in seconds, such as 12.5, and at most a year"
                    }
                };
                (StatusCode::BAD_REQUEST, why)
            }
            Self::Malformed => (StatusCode::BAD_REQUEST, "what was sent is malformed"),
            Self::NotSaved => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "what was sent could not be saved",
            ),
            Self::Closed(Closed::Archived) => (
                StatusCode::TOO_MANY_REQUESTS,
                "the Project is archived, and takes nothing until it is unarchived",
            ),
            Self::Closed(Closed::PendingDeletion) => (
                StatusCode::TOO_MANY_REQUESTS,
                "the Project is pending deletion, and takes nothing unless it is restored",
            ),
            Self::Closed(Closed::Organisation) => (
                StatusCode::TOO_MANY_REQUESTS,
                "the Organisation is closed, and takes nothing until it is opened again",
            ),
        }
    }
}

impl From<Malformed> for Refusal {
    fn from(_: Malformed) -> Self {
        Self::Malformed
    }
}

/// What became of a request.
#[derive(Debug, Default)]
pub struct Outcome {
    /// The id of the Event that was taken.
    pub event_id: Option<[u8; 16]>,
    /// Why something in it was not taken. SDKs do not send it again, so the rest can be taken.
    pub refusal: Option<Refusal>,
    /// What was not taken because of a limit. The answer is then `429`, whatever else was refused,
    /// because some SDKs look for limits in no other refusal. [`Outcome::add_limit`] adds one.
    pub limits: Vec<Limit>,
    /// What the SDK is to wait with although nothing in the request was refused for it, as an Extension said. It goes
    /// into the header, and is no refusal.
    pub told: Vec<Limit>,
    /// Whether it carried something that the Stop list names.
    pub has_stopped: bool,
}

impl Outcome {
    /// Something was not taken because of `limit`. SDKs are told once, however much it was.
    pub fn add_limit(&mut self, limit: Limit) {
        let known = self.limits.iter_mut().find(|it| it.kind == limit.kind);
        match known {
            Some(known) if known.seconds >= limit.seconds => {}
            Some(known) => *known = limit,
            None => self.limits.push(limit),
        }
    }

    /// Something was not taken, as `refused` says.
    pub fn add_refused(&mut self, refused: Self) {
        for limit in refused.limits {
            self.add_limit(limit);
        }
        self.told.extend(refused.told);
        self.refusal = self.refusal.or(refused.refusal);
    }

    /// The status of a refusal, and what to tell whoever set up the SDK.
    fn refused(&self) -> Option<(StatusCode, String)> {
        if self.limits.is_empty() {
            let (status, why) = self.refusal?.explained();
            return Some((status, why.to_owned()));
        }
        let limits = self.limits.iter();
        let limits = limits.map(|it| format!("{} {}", it.kind.words().1, it.reason.words()));
        let why = format!("refused: {}", limits.collect::<Vec<_>>().join(", "));
        Some((StatusCode::TOO_MANY_REQUESTS, why))
    }
}

impl Limit {
    /// What SDKs call what they are not to send, in their header.
    fn categories(&self) -> &'static str {
        match self.kind {
            // Some SDKs look for the one, and some for the other.
            Kind::Logs => "log_item;log_byte",
            kind => kind.name(),
        }
    }

    /// The same limit for `other` as well. Nothing was taken.
    pub fn with(self, other: Kind) -> Outcome {
        let other = Self {
            kind: other,
            ..self
        };
        Outcome {
            limits: vec![self, other],
            ..Outcome::default()
        }
    }
}

impl From<Limit> for Outcome {
    /// Nothing was taken.
    fn from(limit: Limit) -> Self {
        Self {
            limits: vec![limit],
            ..Self::default()
        }
    }
}

impl From<Refusal> for Outcome {
    /// Nothing was taken.
    fn from(refusal: Refusal) -> Self {
        Self {
            refusal: Some(refusal),
            ..Self::default()
        }
    }
}

impl IntoResponse for Outcome {
    fn into_response(self) -> Response {
        let mut body = json!({});
        if let Some(id) = self.event_id {
            body["id"] = hex(&id).into();
        }
        // Some SDKs take nothing but exactly 200 for a success.
        let mut status = StatusCode::OK;
        let mut error = None;
        if let Some((refused, why)) = self.refused() {
            status = refused;
            body["detail"] = why.as_str().into();
            error = Some([(ERROR, why)]);
        }
        let mut limits = Vec::new();
        let mut wait = self.limits.iter().map(|limit| limit.seconds).max();
        if let Some(Refusal::Closed(closed)) = self.refusal {
            let (scope, reason) = (closed.scope(), closed.reason().name());
            limits.push(format!("{ARCHIVED_FOR}:{EVERY_CATEGORY}:{scope}:{reason}"));
            wait = Some(ARCHIVED_FOR);
        }
        let refused = |kind| self.limits.iter().any(|limit| limit.kind == kind);
        let mut told: Vec<&Limit> = Vec::new();
        for limit in self.told.iter().filter(|limit| !refused(limit.kind)) {
            match told.iter_mut().find(|known| known.kind == limit.kind) {
                Some(known) if known.seconds >= limit.seconds => {}
                Some(known) => *known = limit,
                None => told.push(limit),
            }
        }
        for limit in self.limits.iter().chain(told) {
            let (seconds, reason) = (limit.seconds, limit.reason.name());
            let scope = match limit.scope {
                Scope::Project => "project",
                // Sentry's word, which SDKs know.
                Scope::Organisation => "organization",
            };
            limits.push(format!("{seconds}:{}:{scope}:{reason}", limit.categories()));
        }
        // Never on every answer: the .NET SDK sends less and less while it keeps seeing the header.
        if self.has_stopped || status != StatusCode::OK {
            limits.push(STOP_LIST.to_owned());
        }
        let limits = (!limits.is_empty()).then(|| [(RATE_LIMITS, limits.join(","))]);
        // For whatever does not know the header above. The Stop list is no reason to wait.
        let wait = wait.map(|seconds| [(header::RETRY_AFTER, seconds.to_string())]);
        let allow = match self.refusal {
            Some(Refusal::Method) => Some([(header::ALLOW, "POST, OPTIONS")]),
            Some(Refusal::CheckInMethod) => Some([(header::ALLOW, "GET, POST, OPTIONS")]),
            _ => None,
        };
        (status, FOR_SCRIPTS, limits, wait, error, allow, Json(body)).into_response()
    }
}

/// Answers a browser that asks whether a script may send here. It asks without a key.
pub fn preflight() -> Response {
    let allowed = [
        (header::ACCESS_CONTROL_ALLOW_METHODS, "POST"),
        (
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            // The star stands for all but `authorization`, and for nothing in older browsers.
            "*, authorization, content-type, content-encoding, x-sentry-auth, sentry-trace, baggage",
        ),
        (header::ACCESS_CONTROL_MAX_AGE, "86400"),
    ];
    (FOR_SCRIPTS, allowed).into_response()
}
