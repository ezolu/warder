//! The Notifications tab of a Project's settings, where Owners and Admins manage its Channels and Alert rules.
//!
//! A Channel's address and secret are never shown once they are saved. Only the answer to the form that makes a secret
//! shows it.

use askama::{Template, filters::HtmlSafe};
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
    projects::{ChannelId, OpenProject, RuleId, Tab, Tabs},
    redirect,
    visit::Visit,
    wait_to_see,
};
use crate::{
    links::Link,
    notifications::{
        AlertRule, Channel, Happenings, Outcome, Saved, Settings, TestState,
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
    RuleSaved,
    RuleDeleted,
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

/// What was chosen for an Alert rule.
#[derive(Default)]
struct RuleTyped {
    name: String,
    happenings: Happenings,
    channels: Vec<i64>,
}

impl RuleTyped {
    /// From the fields of a form. A box that is ticked is sent as `on`.
    fn read(fields: &[(String, String)]) -> Self {
        let mut typed = Self::default();
        for (name, value) in fields {
            let is_on = value == "on";
            match name.as_str() {
                "name" => value.trim().clone_into(&mut typed.name),
                "new_issues" => typed.happenings.new_issues = is_on,
                "regressions" => typed.happenings.regressions = is_on,
                "ended_mutes" => typed.happenings.ended_mutes = is_on,
                other => {
                    let channel = other
                        .strip_prefix("channel-")
                        .and_then(|id| id.parse().ok());
                    if let Some(channel) = channel.filter(|_| is_on) {
                        typed.channels.push(channel);
                    }
                }
            }
        }
        typed
    }

    fn of(rule: &AlertRule) -> Self {
        Self {
            name: rule.name.clone(),
            happenings: rule.happenings,
            channels: rule.channels.clone(),
        }
    }

    fn problems(&self) -> RuleProblems {
        RuleProblems {
            name: name_problem(&self.name),
            happenings: self.happenings.is_none().then_some(CHOOSE_HAPPENING),
            channels: self.channels.is_empty().then_some(CHOOSE_CHANNEL),
        }
    }

    fn settings(self) -> Settings {
        Settings {
            name: self.name,
            happenings: self.happenings,
            channels: self.channels,
        }
    }
}

const CHOOSE_HAPPENING: &str = "Choose at least one happening.";
const CHOOSE_CHANNEL: &str = "Choose at least one Channel.";

#[derive(Default, PartialEq)]
struct RuleProblems {
    name: Option<&'static str>,
    happenings: Option<&'static str>,
    channels: Option<&'static str>,
}

/// A form for a rule that was not accepted.
struct RefusedRule {
    /// The rule that it was about, or `None` for a new one.
    rule: Option<i64>,
    typed: RuleTyped,
    problems: RuleProblems,
}

/// The fields of a rule.
#[derive(Template)]
#[template(path = "projects/rule_fields.html")]
struct RuleFields<'a> {
    suffix: String,
    name_id: String,
    name_problem: Option<&'static str>,
    typed: &'a RuleTyped,
    happenings_problem: Option<&'static str>,
    channels_problem: Option<&'static str>,
    channels: &'a [Channel],
}

impl HtmlSafe for RuleFields<'_> {}

impl RuleFields<'_> {
    fn name(&self) -> Field<'_> {
        Field::new("Name", "name", "text", "off")
            .id(&self.name_id)
            .value(&self.typed.name)
            .longest(LONGEST_NAME)
            .problem(self.name_problem)
    }

    fn happenings(&self) -> [(&'static str, &'static str, bool); 3] {
        let chosen = self.typed.happenings;
        [
            ("new_issues", "New Issues", chosen.new_issues),
            ("regressions", "Regressions", chosen.regressions),
            ("ended_mutes", "Ended Mutes", chosen.ended_mutes),
        ]
    }
}

/// What the page shows beside the list.
enum News {
    None,
    Done(Done),
    Refused(Refused),
    RefusedRule(RefusedRule),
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
    rules: Vec<AlertRule>,
    /// Since when the Operator has muted all Notifications, if they have.
    muted_since: Option<jiff::Timestamp>,
    /// What a new rule starts with.
    new_rule: RuleTyped,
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

    fn manage_rule(&self, rule: &AlertRule, action: &str) -> Link {
        self.to(&format!("alert-rules/{}/{action}", rule.id))
    }

    fn refused_rule(&self, rule: Option<i64>) -> Option<&RefusedRule> {
        match &self.news {
            News::RefusedRule(refused) if refused.rule == rule => Some(refused),
            _ => None,
        }
    }

    fn is_adding_rule(&self) -> bool {
        self.refused_rule(None).is_some()
    }

    fn is_changing_rule(&self, rule: &AlertRule) -> bool {
        self.refused_rule(Some(rule.id)).is_some()
    }

    /// The fields for `rule`, or for a new one.
    fn rule_fields<'a>(&'a self, rule: Option<&AlertRule>, typed: &'a RuleTyped) -> RuleFields<'a> {
        let id = rule.map(|rule| rule.id);
        let refused = self.refused_rule(id);
        let typed = refused.map_or(typed, |it| &it.typed);
        let problems = refused.map(|it| &it.problems);
        let suffix = id.map_or_else(String::new, |id| format!("-rule-{id}"));
        RuleFields {
            name_problem: problems.and_then(|it| it.name),
            typed,
            happenings_problem: problems.and_then(|it| it.happenings),
            channels_problem: problems.and_then(|it| it.channels),
            channels: &self.channels,
            name_id: format!("rule-name{suffix}"),
            suffix,
        }
    }

    /// Its Channels by name, as in "On call, Team chat".
    fn channels_of(&self, rule: &AlertRule) -> String {
        let chosen = self
            .channels
            .iter()
            .filter(|it| rule.channels.contains(&it.id));
        let names: Vec<_> = chosen.map(|it| it.name.as_str()).collect();
        names.join(", ")
    }

    /// What it notifies about, as in "New Issues and Regressions".
    fn happenings_of(rule: &AlertRule) -> String {
        let chosen = rule.happenings;
        let all = [
            (chosen.new_issues, "New Issues"),
            (chosen.regressions, "Regressions"),
            (chosen.ended_mutes, "ended Mutes"),
        ];
        let names: Vec<_> = all.iter().filter(|it| it.0).map(|it| it.1).collect();
        match names.split_last() {
            Some((last, [])) => (*last).to_owned(),
            Some((last, names)) => format!("{} and {last}", names.join(", ")),
            None => String::new(),
        }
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
        "rule-saved" => News::Done(Done::RuleSaved),
        "rule-deleted" => News::Done(Done::RuleDeleted),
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
    let is_refused = matches!(news, News::Refused(_) | News::RefusedRule(_));
    let channels = app.channels.all(project).await?;
    // A Project with one Channel probably wants it.
    let new_rule = RuleTyped {
        happenings: Happenings {
            new_issues: true,
            regressions: true,
            ended_mutes: true,
        },
        channels: match &channels[..] {
            [only] => vec![only.id],
            _ => Vec::new(),
        },
        ..RuleTyped::default()
    };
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
        channels,
        rules: app.channels.rules(project).await?,
        muted_since: app.channels.muted_since(),
        new_rule,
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
    // The page says why.
    if app.channels.muted_since().is_some() {
        return Ok(back(&app, &member, &open, ""));
    }
    let testing = app.channels.test(&member, &open.project, channel);
    let settled = testing.await?.ok_or(Failure::NotFound)?;
    wait_to_see(&app, settled).await;
    Ok(back(&app, &member, &open, ""))
}

pub async fn add_rule(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(fields): Form<Vec<(String, String)>>,
) -> Result<Response, Failure> {
    save_rule(&app, &visit, &member, &open, None, RuleTyped::read(&fields)).await
}

pub async fn change_rule(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    RuleId(rule): RuleId,
    Form(fields): Form<Vec<(String, String)>>,
) -> Result<Response, Failure> {
    let typed = RuleTyped::read(&fields);
    save_rule(&app, &visit, &member, &open, Some(rule), typed).await
}

/// Adds a rule if `rule` is `None`, and changes it if not.
async fn save_rule(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    rule: Option<i64>,
    mut typed: RuleTyped,
) -> Result<Response, Failure> {
    let mut problems = typed.problems();
    if problems == RuleProblems::default() {
        let (channels, project) = (&app.channels, &open.project);
        let settings = typed.settings();
        let saved = match rule {
            None => channels.add_rule(member, project, settings).await?,
            Some(rule) => {
                channels
                    .change_rule(member, project, rule, settings)
                    .await?
            }
        };
        match saved {
            Saved::Done => return Ok(back(app, member, open, "?done=rule-saved")),
            Saved::Gone => return Err(Failure::NotFound),
            // What else was typed is lost, which is rare enough.
            Saved::NoChannel => {
                typed = RuleTyped::default();
                problems.channels = Some("The Channels that were chosen are gone. Choose another.");
            }
        }
    }
    let refused = RefusedRule {
        rule,
        typed,
        problems,
    };
    draw(app, visit, member, open, News::RefusedRule(refused)).await
}

pub async fn turn_rule(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    RuleId(rule): RuleId,
    Form(Switch { on }): Form<Switch>,
) -> Result<Response, Failure> {
    let turning = app.channels.turn_rule(&member, &open.project, rule, on);
    found(turning.await?)?;
    Ok(back(&app, &member, &open, ""))
}

pub async fn delete_rule(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    RuleId(rule): RuleId,
) -> Result<Response, Failure> {
    let deleting = app.channels.delete_rule(&member, &open.project, rule);
    found(deleting.await?)?;
    Ok(back(&app, &member, &open, "?done=rule-deleted"))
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
