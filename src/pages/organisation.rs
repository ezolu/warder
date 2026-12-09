//! The area of the Organisation: one link in the side rail, and a tab for each of its pages.

use askama::{Template, filters::HtmlSafe};

use super::{members, settings, visit::Visit};
use crate::{
    links::Link,
    people::{Member, Role},
};

/// One page of the area.
#[derive(Clone, Copy, PartialEq)]
pub enum Tab {
    Members,
    Settings,
}

impl Tab {
    const ALL: [Self; 2] = [Self::Members, Self::Settings];

    /// Its name, its address and the lowest Role that may open it. This only hides the tab. The route refuses it.
    fn details(self) -> (&'static str, &'static str, Role) {
        match self {
            Self::Members => ("Members", members::PAGE, Role::Viewer),
            Self::Settings => ("Settings", settings::PAGE, Role::Owner),
        }
    }
}

/// The links between the tabs. A page puts them below its heading.
#[derive(Template)]
#[template(path = "organisation/tabs.html")]
pub struct Tabs<'a> {
    pub visit: &'a Visit,
    pub member: &'a Member,
    pub open: Tab,
}

impl HtmlSafe for Tabs<'_> {}

impl Tabs<'_> {
    /// Each with its name, and whether it is this page.
    fn links(&self) -> impl Iterator<Item = (&'static str, Link, bool)> {
        Tab::ALL.into_iter().filter_map(|tab| {
            let (name, address, needed) = tab.details();
            let links = &self.visit.links;
            let link = links.in_organisation(&self.member.organisation, address);
            (self.member.role >= needed).then_some((name, link, tab == self.open))
        })
    }
}
