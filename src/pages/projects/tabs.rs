//! The tabs of a Project's settings, which have one link in the navigation.

use askama::{Template, filters::HtmlSafe};

use crate::{links::Link, pages::visit::Visit, people::Member, projects::Project};

/// One page of them.
#[derive(Clone, Copy, PartialEq)]
pub enum Tab {
    Settings,
    Notifications,
}

impl Tab {
    const ALL: [Self; 2] = [Self::Settings, Self::Notifications];

    /// Its name, and its address in the Project.
    fn details(self) -> (&'static str, &'static str) {
        match self {
            Self::Settings => ("Settings", "settings"),
            Self::Notifications => ("Notifications", crate::pages::channels::PAGE),
        }
    }
}

/// The links between the tabs. A page puts them below its heading. Whoever may open only one sees none.
#[derive(Template)]
#[template(path = "projects/tabs.html")]
pub struct Tabs<'a> {
    pub visit: &'a Visit,
    pub member: &'a Member,
    pub project: &'a Project,
    pub open: Tab,
}

impl HtmlSafe for Tabs<'_> {}

impl Tabs<'_> {
    /// Each with its name, and whether it is this page.
    fn links(&self) -> impl Iterator<Item = (&'static str, Link, bool)> {
        Tab::ALL.into_iter().map(|tab| {
            let (name, page) = tab.details();
            let address = self.project.address(page);
            let links = &self.visit.links;
            let link = links.in_organisation(&self.member.organisation, &address);
            (name, link, tab == self.open)
        })
    }
}
