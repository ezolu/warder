//! The Notifications tab of a Project's settings, where Owners and Admins manage its Channels.
//!
//! A Channel's address and secret are never shown once they are saved. Only the answer to the form that makes a secret
//! shows it.

use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    App, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames::{self, Section},
    projects::{ChannelId, OpenProject, Tab, Tabs},
    redirect,
    visit::Visit,
    wait_to_see,
};
use crate::{
    links::Link,
    notifications::{
        Channel, Outcome, TestState,
        webhook::{Address, LONGEST_ADDRESS, Secret},
    },
    outbound::Problem,
    people::{LONGEST_NAME, Member, name_problem},
    projects::Project,
};

/// The address of the page in its Project.
pub const PAGE: &str = "notifications";

/// What was just done.
enum Done {
    Saved,
    Deleted,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    done: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Typed {
    name: String,
    address: String,
}

#[derive(Deserialize)]
pub struct Switch {
    on: bool,
}

/// What is wrong with what was typed.
#[derive(Default)]
struct Problems {
    name: Option<&'static str>,
    address: Option<&'static str>,
}

/// A form that was not accepted: what was typed, and what is wrong with it.
struct Refused {
    /// The Channel that it was about, or `None` for a new one.
    channel: Option<i64>,
    typed: Typed,
    problems: Problems,
}

/// What the page shows beside the list.
enum News {
    None,
    Done(Done),
    Refused(Refused),
    /// A secret that was just made, and whether it takes the place of another.
    Secret(Secret, bool),
}

#[derive(Template)]
#[template(path = "projects/notifications.html")]
struct Notifications<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    tabs: Tabs<'a>,
    channels: Vec<Channel>,
    news: News,
}

/// What the template uses.
impl Notifications<'_> {
    fn to(&self, address: &str) -> Link {
        let address = self.project.address(address);
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, &address)
    }

    fn manage(&self, channel: &Channel, action: &str) -> Link {
        self.to(&format!("channels/{}/{action}", channel.id))
    }

    /// The form for a new Channel if `channel` is `None`, when it was not accepted.
    fn refused(&self, channel: Option<i64>) -> Option<&Refused> {
        match &self.news {
            News::Refused(refused) if refused.channel == channel => Some(refused),
            _ => None,
        }
    }

    fn is_adding(&self) -> bool {
        self.channels.is_empty() || self.refused(None).is_some()
    }

    fn is_changing(&self, channel: &Channel) -> bool {
        self.refused(Some(channel.id)).is_some()
    }

    fn fields_to_add(&self) -> String {
        let refused = self.refused(None);
        let name = refused.map_or("", |it| &it.typed.name);
        draw_fields(refused, "", name, None)
    }

    fn fields_to_change(&self, channel: &Channel) -> String {
        let refused = self.refused(Some(channel.id));
        let name = refused.map_or(&channel.name, |it| &it.typed.name);
        let of_channel = format!("-{}", channel.id);
        draw_fields(refused, &of_channel, name, Some("Keep the one it has"))
    }
}

/// The fields for a Channel, whose ids end with `id`. The address is what was typed and not saved, never a saved one.
fn draw_fields(
    refused: Option<&Refused>,
    id: &str,
    name: &str,
    without_address: Option<&str>,
) -> String {
    let problem = |of: fn(&Problems) -> Option<&'static str>| of(&refused?.problems);
    let (name_id, address_id) = (format!("name{id}"), format!("address{id}"));
    let mut address = Field::new("Address", "address", "url", "off")
        .id(&address_id)
        .value(refused.map_or("", |it| &it.typed.address))
        .longest(LONGEST_ADDRESS)
        .help(
            "Where requests are sent, such as https://example.com/hooks/1. It is not shown again.",
        )
        .problem(problem(|it| it.address));
    if let Some(shown) = without_address {
        address = address.optional(shown);
    }
    let name = Field::new("Name", "name", "text", "off")
        .id(&name_id)
        .value(name)
        .longest(LONGEST_NAME)
        .problem(problem(|it| it.name));
    focus_on_problem([name, address])
        .iter()
        .map(ToString::to_string)
        .collect()
}

impl Outcome {
    fn is_delivered(self) -> bool {
        matches!(self, Self::Answered(200..=299))
    }

    /// What to know about a test that was not delivered, and what to do.
    fn explained(self) -> String {
        let text = match self {
            Self::Answered(status @ 300..=399) => {
                return format!(
                    "The receiver sent Warder on to another address (status {status}), and Warder does not \
                    follow. Enter the address that it leads to."
                );
            }
            Self::Answered(status) => {
                return format!("The receiver refused it with the status {status}.");
            }
            Self::Failed(problem) => match problem {
                Problem::Blocked => {
                    "The address is blocked, because it is not a public one. The Operator of this server can \
                    allow it with the setting CHANNEL_HOSTS."
                }
                Problem::Unencrypted => {
                    "Connections without encryption are blocked. Use an address that starts with https. The \
                    Operator of this server can also allow it with the setting CHANNEL_HOSTS."
                }
                Problem::NotListed => {
                    "The address is blocked, because this server sends only to hosts that are listed. The \
                    Operator of this server can allow it with the setting CHANNEL_HOSTS."
                }
                Problem::NoAddress => "The host in the address was not found.",
                Problem::NoConnection => "The receiver could not be reached.",
                Problem::Certificate => {
                    "The receiver’s certificate is not valid for the host in the address, or this server does \
                    not trust it."
                }
                Problem::NoEncryption => "No encrypted connection to the receiver could be made.",
                Problem::NoAnswer => "The receiver did not give a valid answer.",
                Problem::TimeIsUp => "The receiver took longer than 10 seconds.",
            },
        };
        text.to_owned()
    }
}

impl Typed {
    /// The name and the address. The latter may only be empty if the Channel `has_one`.
    fn read(&self, has_one: bool) -> Result<(String, Option<Address>), Problems> {
        let name = self.name.trim();
        let address = match self.address.trim() {
            "" if has_one => Ok(None),
            typed => typed.parse().map(Some),
        };
        match (name_problem(name), address) {
            (None, Ok(address)) => Ok((name.to_owned(), address)),
            (name, address) => Err(Problems {
                name,
                address: address.err(),
            }),
        }
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    let news = match asked.done.as_str() {
        "saved" => News::Done(Done::Saved),
        "deleted" => News::Done(Done::Deleted),
        _ => News::None,
    };
    draw(&app, &visit, &member, &open, news).await
}

async fn draw(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    news: News,
) -> Result<Response, Failure> {
    let project = &open.project;
    let is_refused = matches!(news, News::Refused(_));
    let middle = Notifications {
        visit,
        member,
        project,
        tabs: Tabs {
            visit,
            member,
            project,
            open: Tab::Notifications,
        },
        channels: app.channels.all(project).await?,
        news,
    };
    let title = format!("{} Notifications", project.name);
    let section = Some(Section::ProjectSettings(open));
    let page = frames::signed_in(visit, member, section, &title, &middle)?;
    Ok(match is_refused {
        true => (StatusCode::UNPROCESSABLE_ENTITY, page).into_response(),
        false => page,
    })
}

pub async fn add(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(typed): Form<Typed>,
) -> Result<Response, Failure> {
    let news = match typed.read(false) {
        Ok((name, Some(address))) => {
            let adding = app
                .channels
                .add_webhook(&member, &open.project, name, address);
            News::Secret(adding.await?, false)
        }
        // Without one it was refused.
        Ok((_, None)) => return Err(Failure::NotFound),
        Err(problems) => News::Refused(Refused {
            channel: None,
            typed,
            problems,
        }),
    };
    draw(&app, &visit, &member, &open, news).await
}

pub async fn change(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    ChannelId(channel): ChannelId,
    Form(typed): Form<Typed>,
) -> Result<Response, Failure> {
    match typed.read(true) {
        Ok((name, address)) => {
            let project = &open.project;
            let changing = app
                .channels
                .change(&member, project, channel, name, address);
            found(changing.await?)?;
            Ok(back(&app, &member, &open, "?done=saved"))
        }
        Err(problems) => {
            let refused = Refused {
                channel: Some(channel),
                typed,
                problems,
            };
            draw(&app, &visit, &member, &open, News::Refused(refused)).await
        }
    }
}

pub async fn renew_secret(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    ChannelId(channel): ChannelId,
) -> Result<Response, Failure> {
    let renewing = app.channels.renew_secret(&member, &open.project, channel);
    let secret = renewing.await?.ok_or(Failure::NotFound)?;
    draw(&app, &visit, &member, &open, News::Secret(secret, true)).await
}

pub async fn test(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    ChannelId(channel): ChannelId,
) -> Result<Response, Failure> {
    let testing = app.channels.test(&member, &open.project, channel);
    let settled = testing.await?.ok_or(Failure::NotFound)?;
    wait_to_see(&app, settled).await;
    Ok(back(&app, &member, &open, ""))
}

pub async fn turn(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    ChannelId(channel): ChannelId,
    Form(Switch { on }): Form<Switch>,
) -> Result<Response, Failure> {
    let turning = app.channels.turn(&member, &open.project, channel, on);
    found(turning.await?)?;
    Ok(back(&app, &member, &open, ""))
}

pub async fn delete(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    ChannelId(channel): ChannelId,
) -> Result<Response, Failure> {
    let deleting = app.channels.delete(&member, &open.project, channel);
    found(deleting.await?)?;
    Ok(back(&app, &member, &open, "?done=deleted"))
}

fn found(found: bool) -> Result<(), Failure> {
    found.then_some(()).ok_or(Failure::NotFound)
}

fn back(app: &App, member: &Member, open: &OpenProject, query: &str) -> Response {
    let address = open.project.address(&format!("{PAGE}{query}"));
    redirect(&app.links.in_organisation(&member.organisation, &address))
}
