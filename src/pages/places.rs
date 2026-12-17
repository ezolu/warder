//! The five places in the core's pages that an Extension fills (ADR 0019): the core asks it, checks what it answers, and
//! the frames and templates draw that, escaped.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};

use super::{App, frames::Markup, visit::Visit};
use crate::{
    extension::{
        Extension, Icon, Item, Organisation, PLACES_WAIT, Places, To, Tone, Viewing,
        pages::{self, User},
        places::Answering,
    },
    links::{Link, Links},
    people::{Member, Session},
};

/// What goes into the places of one page, checked and ready to draw. Its text is escaped as it is drawn.
#[derive(Debug)]
pub struct Filled {
    pub menu: Option<FilledMenu>,
    pub banner: Option<FilledBanner>,
    pub organisation_tabs: Vec<Drawn>,
    pub operator_tabs: Vec<Drawn>,
    pub account_links: Vec<Drawn>,
    pub sign_in_links: Vec<Drawn>,
    pub closed_organisation: Option<FilledText>,
}

/// Nothing anywhere, as without an Extension.
pub static NOTHING: Filled = Filled {
    menu: None,
    banner: None,
    organisation_tabs: Vec::new(),
    operator_tabs: Vec::new(),
    account_links: Vec::new(),
    sign_in_links: Vec::new(),
    closed_organisation: None,
};

#[derive(Debug)]
pub struct FilledMenu {
    pub label: String,
    pub items: Vec<Drawn>,
}

#[derive(Debug)]
pub struct FilledText {
    pub text: String,
    pub link: Option<Drawn>,
}

#[derive(Debug)]
pub struct FilledBanner {
    pub tone: &'static str,
    pub text: String,
    pub link: Option<Drawn>,
}

/// A link that leads where it may.
#[derive(Debug)]
pub struct Drawn {
    pub label: String,
    pub href: String,
    /// Whether it leads to the page that is drawn.
    pub is_here: bool,
    /// Empty where there is none.
    pub icon: Markup,
    /// Whether it is a button, which sends a form to `href`.
    pub is_button: bool,
}

impl Filled {
    /// Whether one of the tabs that someone sees leads to the page that is drawn. Only Operators see those of the
    /// Operator area.
    pub fn has_tab_here(&self, is_operator: bool) -> bool {
        let operator_tabs = if is_operator {
            &self.operator_tabs[..]
        } else {
            &[]
        };
        let mut tabs = self.organisation_tabs.iter().chain(operator_tabs);
        tabs.any(|tab| tab.is_here)
    }
}

/// What the Extension has to fill the places with.
pub struct Filling {
    extension: Arc<dyn Extension>,
    /// The origins of the sites that links may lead to.
    sites: Vec<String>,
    /// Its pages, whose forms its buttons may send.
    pages: Vec<pages::Page>,
    /// The file of its own icons, if it has one.
    own_icons: Option<Link>,
}

impl Filling {
    pub fn new(
        extension: Arc<dyn Extension>,
        sites: Vec<String>,
        pages: Vec<pages::Page>,
        own_icons: Option<Link>,
    ) -> Self {
        Self {
            extension,
            sites,
            pages,
            own_icons,
        }
    }

    /// Asks the Extension what goes into the places of the page at `address` that `visit` opens, and checks it.
    /// Whatever goes wrong, the page has nothing there, and that is logged.
    pub async fn ask(&self, app: &App, visit: &Visit, address: &str) -> Option<Arc<Filled>> {
        let member = visit.member();
        let viewing = viewing(address, visit.session.as_ref(), member);
        let answer = catch_unwind(AssertUnwindSafe(|| self.extension.places(&viewing)));
        let Ok(answer) = answer else {
            tracing::error!("the Extension panicked as it was asked what to put into a page");
            return None;
        };
        let answered = match answer.0 {
            Answering::Now(places) => *places,
            Answering::Later(answer) => {
                // A task of its own, so that a panic there is caught, and the page does not wait longer than this.
                let mut answer = tokio::spawn(answer);
                let deadline = app.clock.now() + PLACES_WAIT;
                tokio::select! {
                    biased;
                    answered = &mut answer => match answered {
                        Ok(places) => places,
                        Err(_) => {
                            tracing::error!("the Extension panicked as it was asked what to put into a page");
                            return None;
                        }
                    },
                    () = app.clock.sleep_until(deadline) => {
                        answer.abort();
                        tracing::error!("the Extension did not say in time what to put into a page");
                        return None;
                    }
                }
            }
        };
        let Ok(places) = answered else {
            tracing::error!("the Extension could not say what to put into a page");
            return None;
        };
        if places == Places::default() {
            return None;
        }
        let checking = Checking {
            filling: self,
            links: &visit.links,
            visit,
            member,
            here: path_of(address),
        };
        Some(Arc::new(checking.check(places)))
    }
}

/// What the Extension is told about the page at `address`, which `member` opens, if anyone, as one of the User of
/// `session`.
fn viewing(address: &str, session: Option<&Session>, member: Option<&Member>) -> Viewing {
    let organisation = |member: &Member| Organisation {
        id: member.organisation.id,
        name: member.organisation.name.clone(),
    };
    let memberships = session.map_or(&[][..], |session| &session.memberships[..]);
    Viewing {
        address: address.to_owned(),
        user: session.map(|session| User {
            id: session.user.id,
            name: session.user.name.clone(),
            email: session.user.email.clone(),
        }),
        organisations: memberships.iter().map(organisation).collect(),
        organisation: member.map(organisation),
        role: member.map(|member| member.role),
    }
}

/// `address` without its query.
fn path_of(address: &str) -> &str {
    address.split(['?', '#']).next().unwrap_or_default()
}

struct Checking<'a> {
    filling: &'a Filling,
    links: &'a Links,
    visit: &'a Visit,
    member: Option<&'a Member>,
    here: &'a str,
}

impl Checking<'_> {
    fn check(&self, places: Places) -> Filled {
        let menu = places.menu.and_then(|menu| {
            let label = self.label(menu.label, "menu")?;
            let items = self.items_or_buttons(menu.items, "menu");
            Some(FilledMenu { label, items })
        });
        let banner = places.banner.and_then(|banner| {
            let text = self.label(banner.text, "banner")?;
            let link = match banner.link {
                Some(link) => Some(self.item(link, "banner", false)?),
                None => None,
            };
            Some(FilledBanner {
                tone: Tone::name(banner.tone),
                text,
                link,
            })
        });
        let closed_organisation = places.closed_organisation.and_then(|closed| {
            let place = "page of a Closed Organisation";
            let text = self.label(closed.text, place)?;
            let link = match closed.link {
                Some(link) => Some(self.item(link, place, false)?),
                None => None,
            };
            Some(FilledText { text, link })
        });
        Filled {
            menu,
            banner,
            closed_organisation,
            organisation_tabs: self.items(places.organisation_tabs, "tabs"),
            operator_tabs: self.items(places.operator_tabs, "tabs"),
            account_links: self.items_or_buttons(places.account_links, "account menu"),
            sign_in_links: self.items(places.sign_in_links, "sign-in page"),
        }
    }

    /// The links of a place that has no buttons.
    fn items(&self, items: Vec<Item>, place: &'static str) -> Vec<Drawn> {
        let drawn = items
            .into_iter()
            .filter_map(|it| self.item(it, place, false));
        drawn.collect()
    }

    /// The links and buttons of a menu.
    fn items_or_buttons(&self, items: Vec<Item>, place: &'static str) -> Vec<Drawn> {
        let drawn = items
            .into_iter()
            .filter_map(|it| self.item(it, place, true));
        drawn.collect()
    }

    /// `item`, or `None` if it may not be drawn: a button only where the place `takes_buttons`, and only to one of the
    /// Extension's own forms. It sends a form, which the core's pages let go only to Warder.
    fn item(&self, item: Item, place: &'static str, takes_buttons: bool) -> Option<Drawn> {
        let is_button = item.is_button;
        if is_button && (!takes_buttons || matches!(item.to, To::Site(_))) {
            tracing::error!(
                place,
                "the Extension gave a button that may not be drawn there, which was left out"
            );
            return None;
        }
        let takes_form = |address: &str| pages::takes_form_at(&self.filling.pages, address);
        if let (true, To::InOrganisation(address) | To::OfInstallation(address)) =
            (is_button, &item.to)
            && !takes_form(address)
        {
            tracing::error!(
                place,
                "the Extension gave a button to an address where it takes no form, which was left out"
            );
            return None;
        }
        let label = self.label(item.label, place)?;
        let (href, is_here) = match item.to {
            To::InOrganisation(address) | To::OfInstallation(address)
                if !self.links.stays_here(&address) =>
            {
                tracing::error!(
                    place,
                    "the Extension gave a link that leads out of Warder, which was left out"
                );
                return None;
            }
            To::InOrganisation(address) => {
                let link = match self.member {
                    Some(member) => self.links.in_organisation(&member.organisation, &address),
                    // Outside any Organisation, where there are many, it would lead nowhere.
                    None if self.links.holds_many() => return None,
                    None => self.links.of_installation(&address),
                };
                (
                    link.to_string(),
                    !is_button && path_of(&address) == self.here,
                )
            }
            To::OfInstallation(address) => {
                let link = self.links.of_installation(&address);
                (
                    link.to_string(),
                    !is_button && path_of(&address) == self.here,
                )
            }
            To::Site(address) => match pages::origin_of(&address) {
                Some((url, origin)) if self.filling.sites.contains(&origin) => {
                    (url.to_string(), false)
                }
                _ => {
                    tracing::error!(
                        place,
                        "the Extension gave a link to a site that it did not list, which was left out"
                    );
                    return None;
                }
            },
        };
        let icon = match item.icon {
            None => Markup::empty(),
            Some(Icon::Core(name)) if is_name(&name) => self.visit.icon(&name),
            Some(Icon::Own(name)) if is_name(&name) => match &self.filling.own_icons {
                Some(file) => Markup::icon(file, &name),
                None => Markup::empty(),
            },
            Some(_) => {
                tracing::error!(
                    place,
                    "the Extension named an icon that is no name, which was left out"
                );
                Markup::empty()
            }
        };
        Some(Drawn {
            label,
            href,
            is_here,
            icon,
            is_button,
        })
    }

    /// `label`, unless it is only white space.
    fn label(&self, label: String, place: &'static str) -> Option<String> {
        if label.trim().is_empty() {
            tracing::error!(
                place,
                "the Extension gave no words for something, which was left out"
            );
            return None;
        }
        Some(label)
    }
}

/// Whether `name` can stand after `#` in an address as it is.
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|it| it.is_ascii_lowercase() || it.is_ascii_digit() || it == b'-' || it == b'_')
}
