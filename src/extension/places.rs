//! What an Extension puts into five places of the core's own pages (ADR 0019): a menu at the top of the
//! navigation, a banner, tabs, links, and the text on the page of a Closed Organisation (ADR 0018). It answers with data, never HTML:
//! the core draws it, escapes its text and builds its links.

use std::{future::Future, pin::Pin, time::Duration};

use super::{Role, Unreadable, pages::User};

/// How long the core waits for an answer of [`super::Extension::places`] before it draws the page without the
/// additions.
pub const PLACES_WAIT: Duration = Duration::from_millis(500);

/// The page that is being drawn, and who opens it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Viewing {
    /// Its address, without the path of the installation's base URL, with the query: `/projects/3/issues?state=all`.
    /// Where there are many Organisations, it is also without the `/o/<id>` of the Organisation in front, which
    /// `organisation` names. For a form that was sent, it is where the form was sent to.
    pub address: String,
    /// The User who is signed in.
    pub user: Option<User>,
    /// Every Organisation of which the User is a Member.
    pub organisations: Vec<Organisation>,
    /// The Organisation whose page it is: none outside any Organisation, where there are many.
    pub organisation: Option<Organisation>,
    /// The User's Role there.
    pub role: Option<Role>,
}

/// An Organisation, as [`Viewing`] names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Organisation {
    pub id: i64,
    pub name: String,
}

/// What goes into the places. By default, nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Places {
    /// A menu at the top of the navigation. Its label takes the place of Warder's name beside the logo.
    pub menu: Option<Menu>,
    /// A banner above the content of every page.
    pub banner: Option<Banner>,
    /// Tabs after the core's in the Organisation's area.
    pub organisation_tabs: Vec<Item>,
    /// Tabs after the core's in the Operator area, which only Operators see. With one Organisation, they are among the
    /// Organisation's tabs.
    pub operator_tabs: Vec<Item>,
    /// Links in the account menu, after the link to the Account. Buttons too, such as [`Item::button`] makes.
    pub account_links: Vec<Item>,
    /// Links under the form to sign in.
    pub sign_in_links: Vec<Item>,
    /// What the page that every address of a Closed Organisation answers says, below that it is closed. Only that page
    /// shows it.
    pub closed_organisation: Option<ClosedOrganisation>,
}

/// Why an Organisation is closed, or what opens it again, perhaps with a link after it. A link into the Organisation
/// leads to the same page, so it would lead to one outside it, or to another site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedOrganisation {
    pub text: String,
    pub link: Option<Item>,
}

/// A menu with a label, which opens its items: links, and buttons, such as [`Item::button`] makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Menu {
    pub label: String,
    pub items: Vec<Item>,
}

/// A line of text, perhaps with a link after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Banner {
    pub tone: Tone,
    pub text: String,
    pub link: Option<Item>,
}

/// How a banner looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Information,
    Success,
    Warning,
    Error,
}

impl Tone {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Information => "information",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// The icon of a banner of this tone, in the core's file.
    pub(crate) fn icon(self) -> &'static str {
        match self {
            Self::Information => "info",
            Self::Success => "circle-check",
            Self::Warning => "triangle-alert",
            Self::Error => "circle-x",
        }
    }
}

/// A link: its words, where it leads, and perhaps an icon in front, where the place shows icons (the menu and the
/// account menu). In those two, it can be a button instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    pub to: To,
    pub icon: Option<Icon>,
    /// Whether it is a button, which sends a form, as [`Item::button`] makes.
    pub is_button: bool,
}

impl Item {
    pub fn new(label: &str, to: To) -> Self {
        Self {
            label: label.to_owned(),
            to,
            icon: None,
            is_button: false,
        }
    }

    /// A button that sends a form with nothing in it but the form token, as the core's own forms do, to `to`, which is
    /// one of the Extension's [`super::Pages::post`]: one click does what that does, such as accepting an Invitation.
    /// It works without scripts, and by keyboard. Only the menu and the account menu draw it, and only to an address
    /// within Warder that one of the Extension's own forms answers; anywhere else it is left out, and that is logged.
    pub fn button(label: &str, to: To) -> Self {
        Self {
            is_button: true,
            ..Self::new(label, to)
        }
    }

    pub fn with_icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// Where a link leads. One that leads anywhere else, or that is no address, is left out, and that is logged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum To {
    /// An address within Warder that shows or changes the data of the current Organisation, such as `/billing`.
    /// Without one it is an address of the installation, where there is one Organisation; where there are many, the
    /// link is left out.
    InOrganisation(String),
    /// An address within Warder outside any Organisation, such as `/plans`.
    OfInstallation(String),
    /// An address on a site that [`super::Pages::links_lead_to`] or [`super::Pages::forms_lead_to`] lists, such as
    /// `https://docs.example.com/limits`.
    Site(String),
}

/// One of the core's icons, such as `folder`, or one of the file of [`super::Pages::icons`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Icon {
    Core(String),
    Own(String),
}

/// What [`super::Extension::places`] returns.
pub struct PlacesAnswer(pub(crate) Answering);

pub(crate) enum Answering {
    Now(Box<Result<Places, Unreadable>>),
    Later(Pin<Box<dyn Future<Output = Result<Places, Unreadable>> + Send>>),
}

impl PlacesAnswer {
    pub fn now(places: Result<Places, Unreadable>) -> Self {
        Self(Answering::Now(Box::new(places)))
    }

    /// Answered once `answer` has finished, if that is within [`PLACES_WAIT`].
    pub fn when(answer: impl Future<Output = Result<Places, Unreadable>> + Send + 'static) -> Self {
        Self(Answering::Later(Box::pin(answer)))
    }
}
