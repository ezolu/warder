//! What is answered to plain HTTP requests when Warder serves TLS by itself.

use std::sync::{Arc, Mutex, PoisonError};

use axum::{
    Router,
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

use crate::BaseUrl;

/// What the authority asks for to see that the host is Warder's (RFC 8555, section 8.3), while it does.
/// Cloning it gives the same one.
#[derive(Clone, Default)]
pub struct Challenge(Arc<Mutex<Option<Expected>>>);

struct Expected {
    path: String,
    answer: String,
}

impl Challenge {
    pub fn expect(&self, token: &str, answer: &str) {
        self.set(Some(Expected {
            path: format!("/.well-known/acme-challenge/{token}"),
            answer: answer.to_owned(),
        }));
    }

    pub fn clear(&self) {
        self.set(None);
    }

    fn set(&self, expected: Option<Expected>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = expected;
    }

    fn answer(&self, path: &str) -> Option<String> {
        let expected = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let expected = expected.as_ref().filter(|it| it.path == path)?;
        Some(expected.answer.clone())
    }

    /// Answers the authority, and sends every other request to the same address at `base_url`'s origin.
    /// What the request says about its host is not used, so nobody can be sent elsewhere.
    pub fn or_redirect(self, base_url: &BaseUrl) -> Router {
        let origin = base_url.origin().to_owned();
        #[expect(
            clippy::disallowed_methods,
            reason = "there are no pages here, and everyone gets the same answer"
        )]
        Router::new().fallback(async move |address: Uri| -> Response {
            if let Some(answer) = self.answer(address.path()) {
                return answer.into_response();
            }
            let address = address.path_and_query().map_or("/", |it| it.as_str());
            // `OPTIONS *` is about the server, and not about any address on it.
            let address = if address.starts_with('/') {
                address
            } else {
                "/"
            };
            // Unlike 301, it keeps the method and the body.
            let location = [(header::LOCATION, format!("{origin}{address}"))];
            (StatusCode::PERMANENT_REDIRECT, location).into_response()
        })
    }
}
