use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::storage;

/// Why there is no page to show. A handler returns it as its error, and the person gets a page
/// that says so, in the frame they would have had.
#[derive(Clone, Copy, Debug)]
pub enum Failure {
    /// Nothing is there, or nothing that this person may know of.
    NotFound,
    /// The Member's Role does not allow it.
    Forbidden,
    /// The form does not carry this browser's token.
    StaleForm,
    /// The form was sent from another site, or the base URL is not set right.
    WrongOrigin,
    FormTooLarge,
    /// The Organisation was made already.
    SetupClosed,
    /// A link to set a new password was used, is too old, or never was one.
    LinkEnded,
    /// The same for the link of an Invitation.
    InvitationEnded,
    /// The same for a link to change an email address, also if another User asked for it.
    AddressLinkEnded,
    /// Another User has the email address.
    AddressTaken,
    /// What it would change belongs to an Archived Project.
    Archived,
    /// It was logged where it happened.
    Internal,
}

impl Failure {
    pub fn status(self) -> StatusCode {
        match self {
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Forbidden | Self::StaleForm | Self::WrongOrigin => StatusCode::FORBIDDEN,
            Self::FormTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::SetupClosed | Self::AddressTaken | Self::Archived => StatusCode::CONFLICT,
            Self::LinkEnded | Self::InvitationEnded | Self::AddressLinkEnded => StatusCode::GONE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::NotFound => "Page not found",
            Self::Forbidden => "Your Role does not allow this",
            Self::StaleForm | Self::WrongOrigin | Self::FormTooLarge => "The form was not accepted",
            Self::SetupClosed => "Warder is already set up",
            Self::LinkEnded | Self::AddressLinkEnded => "This link does not work any more",
            Self::InvitationEnded => "This Invitation does not work any more",
            Self::AddressTaken => "Someone else signs in with this address",
            Self::Archived => "This Project is archived",
            Self::Internal => "Something went wrong",
        }
    }

    /// `origin` is the base URL's.
    pub fn explanation(self, origin: &str) -> String {
        let text = match self {
            Self::NotFound => "The address may be wrong, or what was there is gone.",
            Self::Forbidden => "An Owner of your Organisation can change your Role.",
            Self::StaleForm => {
                "It was open for too long, or your browser does not keep cookies. Nothing was \
                changed. Open the page again and retry."
            }
            Self::WrongOrigin => {
                return format!(
                    "It was not sent from {origin}, where this Warder expects to be opened. \
                    Nothing was changed. If you opened Warder at another address, whoever runs it \
                    needs to set BASE_URL to that address."
                );
            }
            Self::FormTooLarge => "It holds too much text. Nothing was changed.",
            Self::SetupClosed => {
                "Its Organisation exists, and there can be only one. If it is yours, sign in."
            }
            Self::LinkEnded => {
                "It works once, for one hour. If you still cannot sign in, ask for a new one."
            }
            Self::InvitationEnded => {
                "It works once, for 7 days, and only until it is revoked or sent again. If you have \
                joined already, sign in. If not, ask an Owner or Admin for a new one."
            }
            Self::AddressLinkEnded => {
                "It works once, for one hour, and only until you ask for another or change your \
                password. It also works only for whoever asked for it, so if you have another \
                sign-in, use that. Your address was not changed by this. You can ask for a new link \
                on your Account."
            }
            Self::AddressTaken => {
                "Nothing was changed, and you sign in with the same address as before. You can \
                choose another one on your Account."
            }
            Self::Archived => {
                "Nothing was changed. It can only be read until an Owner or Admin unarchives it in its settings."
            }
            Self::Internal => "Try again in a moment. The server's log says more.",
        };
        text.to_owned()
    }
}

impl IntoResponse for Failure {
    /// Only a note of what happened. `access::draw_failure` makes it a page.
    fn into_response(self) -> Response {
        let mut response = self.status().into_response();
        response.extensions_mut().insert(self);
        response
    }
}

impl From<storage::Error> for Failure {
    fn from(error: storage::Error) -> Self {
        tracing::error!(%error, "a page failed");
        Self::Internal
    }
}

impl From<askama::Error> for Failure {
    fn from(error: askama::Error) -> Self {
        tracing::error!(%error, "a page failed");
        Self::Internal
    }
}
