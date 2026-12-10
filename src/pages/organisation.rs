//! The area of the Organisation: one link in the side rail, and a tab for each of its pages.

use askama::{Template, filters::HtmlSafe};

use super::{members, self_health, settings, visit::Visit};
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
        Tab::ALL.into_iter().filter_map(|tab| {
            let (name, address, needed) = tab.details();
            let links = &self.visit.links;
            let link = links.in_organisation(&self.member.organisation, address);
            let may = match needed {
                Needed::Role(role) => self.member.role >= role,
                Needed::Operator => self.is_operator,
                Needed::OwnerOrOperator => self.member.role == Role::Owner || self.is_operator,
            };
            may.then_some((name, link, Some(tab) == self.open))
        })
    }
}
