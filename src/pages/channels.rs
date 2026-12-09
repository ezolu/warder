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
        AlertRule, BotToken, Channel, ChatId, Connect, Happenings, HeldBack, Kind, Reconnect,
        Saved, Settings, TestState,
        webhook::{Address, LONGEST_ADDRESS, Secret},
    },
    people::{LONGEST_NAME, Member, name_problem},
    projects::Project,
};

/// The address of the page in its Project.
pub const PAGE: &str = "notifications";

/// What was just done.
enum Done {
    Added,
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
    kind: String,
    name: String,
    address: String,
    token: String,
    chat: String,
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
    token: Option<&'static str>,
    chat: Option<&'static str>,
}

/// What was read from a form for a Channel. What may be left out is `None`.
struct Read {
    name: String,
    address: Option<Address>,
    token: Option<BotToken>,
    chat: Option<ChatId>,
}

/// A form that was not accepted: what was typed, and what is wrong with it.
struct Refused {
    /// The Channel that it was about, or `None` for a new one.
    channel: Option<i64>,
    kind: Kind,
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

    fn is_adding(&self, kind: &Kind) -> bool {
        self.refused(None).is_some_and(|it| it.kind == *kind)
    }

    fn kinds() -> [Kind; 6] {
        Kind::ALL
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

    fn fields_to_add(&self, kind: &Kind) -> String {
        let refused = self.refused(None).filter(|it| it.kind == *kind);
        let name = refused.map_or("", |it| &it.typed.name);
        draw_fields(*kind, refused, &format!("-{}", kind.key()), name, false)
    }

    fn fields_to_change(&self, channel: &Channel) -> String {
        let refused = self.refused(Some(channel.id));
        let name = refused.map_or(&channel.name, |it| &it.typed.name);
        let of_channel = format!("-{}", channel.id);
        draw_fields(channel.kind, refused, &of_channel, name, true)
    }
}

/// What the field of an address says, for each kind of Channel that has one.
fn address_help(kind: Kind) -> &'static str {
    match kind {
        Kind::Slack => {
            "The address of an incoming webhook of a Slack app, such as https://hooks.slack.com/services/…. It is \
            not shown again."
        }
        Kind::Mattermost => {
            "The address of an incoming webhook, from Integrations in Mattermost. It is not shown again."
        }
        Kind::Discord => {
            "The address of a webhook, from Integrations in the settings of a Discord channel. It is not shown again."
        }
        Kind::Teams => {
            "The address of a workflow in Teams that posts to a chat or channel when a webhook request is received, \
            and that anyone may start. It is not shown again."
        }
        Kind::Webhook | Kind::Telegram => {
            "Where requests are sent, such as https://example.com/hooks/1. It is not shown again."
        }
    }
}

/// The fields for a Channel of the kind `kind`, whose ids end with `id`. What connects it is what was typed and not
/// saved, never a saved one. If it is `changing`, that may be left out.
fn draw_fields(
    kind: Kind,
    refused: Option<&Refused>,
    id: &str,
    name: &str,
    changing: bool,
) -> String {
    let problem = |of: fn(&Problems) -> Option<&'static str>| of(&refused?.problems);
    let typed = |of: fn(&Typed) -> &String| refused.map_or("", |it| of(&it.typed).as_str());
    let ids = ["name", "address", "token", "chat"].map(|field| format!("{field}{id}"));
    let name = Field::new("Name", "name", "text", "off")
        .id(&ids[0])
        .value(name)
        .longest(LONGEST_NAME)
        .problem(problem(|it| it.name));
    let fields = match kind {
        Kind::Telegram => {
            let token = Field::new("Bot token", "token", "text", "off")
                .id(&ids[2])
                .value(typed(|it| &it.token))
                .help("What BotFather gave when the bot was made. It is not shown again.")
                .problem(problem(|it| it.token));
            let chat = Field::new("Chat", "chat", "text", "off")
                .id(&ids[3])
                .value(typed(|it| &it.chat))
                .help(
                    "The id of the chat, group or channel, such as -1001234567890, or a public channel’s name, such \
                    as @shop_alerts. Add the bot there first.",
                )
                .problem(problem(|it| it.chat));
            let (token, chat) = match changing {
                true => (keep_field(token), keep_field(chat)),
                false => (token, chat),
            };
            vec![name, token, chat]
        }
        kind => {
            let address = Field::new("Address", "address", "url", "off")
                .id(&ids[1])
                .value(typed(|it| &it.address))
                .longest(LONGEST_ADDRESS)
                .help(address_help(kind))
                .problem(problem(|it| it.address));
            let address = match changing {
                true => keep_field(address),
                false => address,
            };
            vec![name, address]
        }
    };
    focus_on_problem(fields)
        .iter()
        .map(ToString::to_string)
        .collect()
}

fn keep_field(field: Field<'_>) -> Field<'_> {
    field.optional("Keep the one it has")
}

impl Typed {
    /// The kind of Channel that the form is for.
    fn kind(&self) -> Option<Kind> {
        Kind::from_key(&self.kind)
    }

    /// The name, and what connects a Channel of the kind `kind`. That may only be left out if the Channel `has_one`.
    fn read(&self, kind: Kind, has_one: bool) -> Result<Read, Problems> {
        fn parse<T: std::str::FromStr<Err = &'static str>>(
            typed: &str,
            needed: bool,
        ) -> Result<Option<T>, &'static str> {
            match typed.trim() {
                "" if !needed => Ok(None),
                typed => typed.parse().map(Some),
            }
        }
        let name = self.name.trim();
        let is_telegram = kind == Kind::Telegram;
        let address = parse(&self.address, !is_telegram && !has_one);
        let token = parse(&self.token, is_telegram && !has_one);
        let chat = parse(&self.chat, is_telegram && !has_one);
        match (name_problem(name), address, token, chat) {
            (None, Ok(address), Ok(token), Ok(chat)) => Ok(Read {
                name: name.to_owned(),
                address,
                token,
                chat,
            }),
            (name, address, token, chat) => Err(Problems {
                name,
                address: address.err(),
                token: token.err(),
                chat: chat.err(),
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
        "added" => News::Done(Done::Added),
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
    let kind = typed.kind().ok_or(Failure::NotFound)?;
    let (channels, project) = (&app.channels, &open.project);
    let news = match typed.read(kind, false) {
        Ok(read) => {
            let connect = match (kind, read.address, read.token, read.chat) {
                (Kind::Webhook, Some(address), ..) => {
                    let adding = channels.add_webhook(&member, project, read.name, address);
                    let news = News::Secret(adding.await?, false);
                    return draw(&app, &visit, &member, &open, news).await;
                }
                (Kind::Telegram, _, Some(token), Some(chat)) => Connect::Telegram { token, chat },
                (kind, Some(address), ..) => Connect::Chat(kind, address),
                // Without them it was refused.
                _ => return Err(Failure::NotFound),
            };
            channels
                .add_chat(&member, project, read.name, connect)
                .await?;
            return Ok(back(&app, &member, &open, "?done=added"));
        }
        Err(problems) => News::Refused(Refused {
            channel: None,
            kind,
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
    let kind = typed.kind().ok_or(Failure::NotFound)?;
    match typed.read(kind, true) {
        Ok(read) => {
            let project = &open.project;
            let reconnect = match (read.address, read.token, read.chat) {
                (Some(address), ..) => Some(Reconnect::Address(address)),
                (None, None, None) => None,
                (None, token, chat) => Some(Reconnect::Telegram { token, chat }),
            };
            let changing = app
                .channels
                .change(&member, project, channel, read.name, reconnect);
            found(changing.await?)?;
            Ok(back(&app, &member, &open, "?done=saved"))
        }
        Err(problems) => {
            let refused = Refused {
                channel: Some(channel),
                kind,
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
