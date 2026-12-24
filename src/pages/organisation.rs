//! The area of the Organisation: one link in the navigation, and a tab for each of its pages. Where there are many
//! Organisations, the Operator's pages are in an area of their own, with tabs of their own (ADR 0019).

use askama::{Template, filters::HtmlSafe};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};

use super::{
    failure::Failure,
    frames, members, self_health, settings,
    visit::{Area, Visit},
};
use crate::{
    links::Link,
    people::{Member, Role},
};

/// One page of the area.
#[derive(Clone, Copy, PartialEq)]
pub enum Tab {
    Members,
    Settings,
    SelfHealth,
}

/// Who may open a tab.
#[derive(Clone, Copy)]
enum Needed {
    Role(Role),
    /// One of the Operator area (ADR 0018).
    Operator,
    /// One with something for each.
    OwnerOrOperator,
}

impl Tab {
    const ALL: [Self; 3] = [Self::Members, Self::Settings, Self::SelfHealth];

    /// Its name, its address and who may open it. This only hides the tab. The route refuses it.
    fn details(self) -> (&'static str, &'static str, Needed) {
        match self {
            Self::Members => ("Members", members::PAGE, Needed::Role(Role::Viewer)),
            Self::Settings => ("Settings", settings::PAGE, Needed::OwnerOrOperator),
            Self::SelfHealth => ("Self-health", self_health::PAGE, Needed::Operator),
        }
    }
}

/// The links between the tabs. A page puts them below its heading.
#[derive(Template)]
#[template(path = "organisation/tabs.html")]
pub struct Tabs<'a> {
    pub visit: &'a Visit,
    pub member: &'a Member,
    /// Whether the Member is an Operator, as `People::is_operator` says.
    pub is_operator: bool,
    /// The core's tab of this page. An Extension's tab knows by itself whether it leads here.
    pub open: Option<Tab>,
}

impl HtmlSafe for Tabs<'_> {}

impl Tabs<'_> {
    /// Each with its name, and whether it is this page.
    fn links(&self) -> impl Iterator<Item = (&'static str, Link, bool)> {
        let area = self.visit.area;
        Tab::ALL.into_iter().filter_map(move |tab| {
            let (name, address, needed) = tab.details();
            let is_owner = self.member.role == Role::Owner;
            let may = match (needed, area) {
                (Needed::Role(_), Area::Outside) | (Needed::Operator, Area::Organisation) => false,
                (Needed::Role(role), _) => self.member.role >= role,
                (Needed::Operator, _) | (Needed::OwnerOrOperator, Area::Outside) => {
                    self.is_operator
                }
                (Needed::OwnerOrOperator, Area::Organisation) => is_owner,
                (Needed::OwnerOrOperator, Area::One) => is_owner || self.is_operator,
            };
            let links = &self.visit.links;
            let link = match (needed, area) {
                (Needed::Role(_) | Needed::OwnerOrOperator, Area::One | Area::Organisation) => {
                    links.in_organisation(&self.member.organisation, address)
                }
                _ => links.of_installation(address),
            };
            may.then_some((name, link, Some(tab) == self.open))
        })
    }

    /// Whether the Extension's tabs of the Organisation's area go here.
    fn has_organisation_tabs(&self) -> bool {
        self.visit.area != Area::Outside
    }

    /// Whether the Extension's tabs of the Operator area go here.
    fn has_operator_tabs(&self) -> bool {
        self.is_operator && self.visit.area != Area::Organisation
    }
}

#[derive(Template)]
#[template(path = "organisation/closed.html")]
struct Closed<'a> {
    visit: &'a Visit,
    member: &'a Member,
}

/// What every address of a Closed Organisation answers, whoever opens it (ADR 0018): only that it is closed, with what
/// the Extension says about it, if it could. The frame shows nothing of the Organisation either.
pub fn closed(visit: &Visit, member: &Member) -> Response {
    let title = format!("{} is closed", member.organisation.name);
    let drawn = Closed { visit, member }.render().map_err(Failure::from);
    let drawn =
        drawn.and_then(|middle| frames::outside_around(visit, &member.user, &title, &middle, None));
    match drawn {
        Ok(page) => (StatusCode::NOT_FOUND, page).into_response(),
        Err(failure) => failure.into_response(),
    }
}
