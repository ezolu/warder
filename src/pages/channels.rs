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
    extension::Limits,
    links::Link,
    mailer::Of,
    notifications::{
        AlertRule, BotToken, Channel, ChatId, ChatKind, Connect, Happenings, HeldBack, Kind,
        Recipient, Reconnect, Saved, Settings, TestState, To,
        email::{EmailSettings, LONGEST_SMTP},
        recipients::{
            Choosing, MOST_REQUESTS, NextRequest, Refused as NotAdmitted, Request, Unconfirmed,
        },
        webhook::{Address, LONGEST_ADDRESS, Secret},
    },
    people::{LONGEST_NAME, Member, email_problem, name_problem, normal_email},
    projects::Project,
};

/// The address of the page in its Project.
pub const PAGE: &str = "notifications";

/// What was just done.
enum Done {
    Added,
    /// An address was asked to confirm.
    Asked,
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
    /// For an email Channel: `member` or `address`.
    to: String,
    member: String,
    email: String,
    smtp: String,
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
    member: Option<&'static str>,
    email: Option<&'static str>,
    smtp: Option<&'static str>,
}

const MEMBER_GONE: &str = "This Member is no longer one. Choose another.";

/// The fields of an email Channel.
#[derive(Template)]
#[template(path = "projects/email_fields.html")]
struct EmailFields<'a> {
    suffix: String,
    ids: [String; 3],
    name: &'a str,
    name_problem: Option<&'static str>,
    is_address: bool,
    chosen: Option<i64>,
    members: &'a [Member],
    member_problem: Option<&'a str>,
    email: &'a str,
    email_problem: Option<&'a str>,
    smtp_problem: Option<&'static str>,
    /// Whether the installation can send email.
    can_email: bool,
    /// Whether it is about a Channel that has its own SMTP server.
    has_own_smtp: bool,
    /// Whether the first field with a problem is one of those three, and which.
    focus: Option<usize>,
}

impl HtmlSafe for EmailFields<'_> {}

impl EmailFields<'_> {
    fn name(&self) -> Field<'_> {
        let field = Field::new("Name", "name", "text", "off")
            .id(&self.ids[0])
            .value(self.name)
            .longest(LONGEST_NAME)
            .problem(self.name_problem);
        self.focused(field, 0)
    }

    fn address(&self) -> Field<'_> {
        let field = Field::new("Address", "email", "email", "off")
            .id(&self.ids[1])
            .value(self.email)
            .optional("oncall@example.com")
            .help("Such as a shared mailbox. If it is a Member’s, they are chosen.")
            .problem(self.email_problem);
        self.focused(field, 1)
    }

    fn smtp(&self) -> Field<'_> {
        let help = match (self.can_email, self.has_own_smtp) {
            (_, true) => {
                "Its own SMTP server is kept if this is left empty. It is not shown again."
            }
            (true, false) => {
                "Mail leaves from that server, such as smtps://name:password@smtp.example.com:465/?from=warder@example.com. \
                It is not shown again."
            }
            (false, false) => {
                "This server cannot send email itself, so enter an SMTP server for this Channel, such as \
                smtps://name:password@smtp.example.com:465/?from=warder@example.com. It is not shown again."
            }
        };
        let field = Field::new("SMTP server", "smtp", "password", "off")
            .id(&self.ids[2])
            .longest(LONGEST_SMTP)
            .help(help)
            .problem(self.smtp_problem);
        let field = match self.can_email || self.has_own_smtp {
            true => field.optional("smtps://…"),
            false => field,
        };
        self.focused(field, 2)
    }

    fn is_chosen(&self, member: &Member) -> bool {
        self.chosen == Some(member.id)
    }

    fn focused<'a>(&self, field: Field<'a>, which: usize) -> Field<'a> {
        match self.focus == Some(which) {
            true => field.focused(),
            false => field,
        }
    }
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
    /// About the recipient of an email Channel, beside the Member or the address that was chosen.
    recipient_problem: Option<String>,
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
    Refused(Box<Refused>),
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
    /// Whom an email Channel can send to.
    members: Vec<Member>,
    /// Whether the installation can send email.
    can_email: bool,
    /// Since when the Operator has muted all Notifications, if they have.
    muted_since: Option<jiff::Timestamp>,
    /// What a new rule starts with.
    new_rule: RuleTyped,
    news: News,
    /// Whether anything here can be changed: not while the Project is archived.
    may_change: bool,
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

    fn kinds() -> [Kind; 7] {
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
        if *kind == Kind::Email {
            return self.email_fields(None, refused, "-email", name).to_string();
        }
        draw_fields(*kind, refused, &format!("-{}", kind.key()), name, false)
    }

    fn fields_to_change(&self, channel: &Channel) -> String {
        let refused = self.refused(Some(channel.id));
        let name = refused.map_or(&channel.name, |it| &it.typed.name);
        let of_channel = format!("-{}", channel.id);
        if channel.kind == Kind::Email {
            return self
                .email_fields(Some(channel), refused, &of_channel, name)
                .to_string();
        }
        draw_fields(channel.kind, refused, &of_channel, name, true)
    }

    /// The fields of a new email Channel, or of `channel`, with what was typed if it was `refused`.
    fn email_fields<'a>(
        &'a self,
        channel: Option<&'a Channel>,
        refused: Option<&'a Refused>,
        suffix: &str,
        name: &'a str,
    ) -> EmailFields<'a> {
        let problems = refused.map(|it| &it.problems);
        let problem = |of: fn(&Problems) -> Option<&'static str>| problems.and_then(of);
        let (is_address, chosen, email) =
            match (refused, channel.and_then(|it| it.recipient.as_ref())) {
                (Some(refused), _) => {
                    let typed = &refused.typed;
                    (
                        typed.to == "address",
                        typed.member.parse().ok(),
                        typed.email.as_str(),
                    )
                }
                (None, Some(Recipient::Address(address))) => (true, None, address.as_str()),
                (None, Some(Recipient::Member { id, .. })) => (false, Some(*id), ""),
                (None, _) => (false, None, ""),
            };
        let recipient = refused.and_then(|it| it.recipient_problem.as_deref());
        let member_problem = problem(|it| it.member).or(recipient.filter(|_| !is_address));
        let email_problem = problem(|it| it.email).or(recipient.filter(|_| is_address));
        let all = [
            problem(|it| it.name),
            email_problem.filter(|_| is_address),
            problem(|it| it.smtp),
        ];
        EmailFields {
            ids: ["name", "email", "smtp"].map(|field| format!("{field}{suffix}")),
            suffix: suffix.to_owned(),
            name,
            name_problem: problem(|it| it.name),
            is_address,
            chosen,
            members: &self.members,
            member_problem,
            email,
            email_problem,
            smtp_problem: problem(|it| it.smtp),
            can_email: self.can_email,
            has_own_smtp: channel.is_some_and(|it| it.has_own_smtp),
            focus: all.iter().position(Option::is_some),
        }
    }

    /// Whether `channel` sends nothing because of its recipient.
    fn lacks_recipient(&self, channel: &Channel) -> bool {
        matches!(
            channel.held_back,
            Some(
                HeldBack::NeedsRecipient
                    | HeldBack::TurnedOff
                    | HeldBack::Unconfirmed(_)
                    | HeldBack::StoppedByRecipient { .. }
            )
        )
    }

    /// What a Channel that waits for its address to confirm says about it.
    fn waiting_for(&self, channel: &Channel, waiting: &Unconfirmed) -> String {
        let address = self.recipient_of(channel);
        let mut text = format!("Nothing is sent to {address} until its reader confirms.");
        if let Some((by, at)) = &waiting.asked {
            text.push_str(&format!(" {by} asked {}", date(at)));
            match waiting.link_until {
                Some(until) => {
                    text.push_str(&format!(", and the link works until {}.", date(&until)))
                }
                None => text.push_str(", and the link no longer works."),
            }
        }
        text
    }

    /// When the address of a Channel that waits can be asked again, if not now.
    fn next_request(waiting: &Unconfirmed) -> Option<String> {
        let most = MOST_REQUESTS;
        match waiting.next {
            NextRequest::Now => None,
            NextRequest::At(at) => Some(format!(
                "It can be asked again {}, up to {most} times in all until it confirms.",
                date(&at)
            )),
            NextRequest::Never => Some(format!(
                "It was asked {most} times, as often as it may be until it confirms. Its reader can still confirm from \
                a link that works."
            )),
        }
    }

    fn may_ask(waiting: &Unconfirmed) -> bool {
        matches!(waiting.next, NextRequest::Now)
    }

    /// Whether it was asked as often as it may be. Until then, the button to ask again is there, and it works once a day.
    fn asked_enough(waiting: &Unconfirmed) -> bool {
        matches!(waiting.next, NextRequest::Never)
    }

    fn needs_recipient(&self, channel: &Channel) -> bool {
        matches!(channel.held_back, Some(HeldBack::NeedsRecipient))
    }

    /// Who an email Channel sends to, as its row says it.
    fn recipient_of(&self, channel: &Channel) -> String {
        match &channel.recipient {
            Some(Recipient::Member { name, email, .. }) => format!("{name}, {email}"),
            Some(Recipient::Former { name }) => format!("{name}, former Member"),
            Some(Recipient::Address(address)) => address.clone(),
            None => String::new(),
        }
    }

    /// The name of the Member who was or is the recipient of `channel`.
    fn member_of(channel: &Channel) -> &str {
        match &channel.recipient {
            Some(Recipient::Member { name, .. } | Recipient::Former { name }) => name,
            _ => "",
        }
    }
}

/// What the field of an address says, for each kind of Channel that has one.
fn address_help(chat: Option<ChatKind>) -> &'static str {
    match chat {
        Some(ChatKind::Slack) => {
            "The address of an incoming webhook of a Slack app, such as https://hooks.slack.com/services/…. It is \
            not shown again."
        }
        Some(ChatKind::Mattermost) => {
            "The address of an incoming webhook, from Integrations in Mattermost. It is not shown again."
        }
        Some(ChatKind::Discord) => {
            "The address of a webhook, from Integrations in the settings of a Discord channel. It is not shown again."
        }
        Some(ChatKind::Teams) => {
            "The address of a workflow in Teams that posts to a chat or channel when a webhook request is received, \
            and that anyone may start. It is not shown again."
        }
        None => {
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
                .help(address_help(kind.chat()))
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
                ..Problems::default()
            }),
        }
    }

    /// The name, recipient and SMTP server of an email Channel. The server may only be left out if it `may_lack_smtp`.
    fn read_email(&self, may_lack_smtp: bool) -> Result<EmailSettings, Problems> {
        let name = self.name.trim();
        let mut problems = Problems {
            name: name_problem(name),
            ..Problems::default()
        };
        let to = match self.to.as_str() {
            "address" => {
                let email = normal_email(&self.email);
                problems.email = email_problem(&email);
                Some(To::Address(email))
            }
            _ => match self.member.parse() {
                Ok(member) => Some(To::Member(member)),
                Err(_) => {
                    problems.member = Some("Choose a Member.");
                    None
                }
            },
        };
        let smtp = match self.smtp.trim() {
            "" if may_lack_smtp => Ok(None),
            "" => {
                Err("This server cannot send email itself. Enter an SMTP server for this Channel.")
            }
            typed => typed.parse().map(Some),
        };
        let smtp = smtp.map_err(|problem| problems.smtp = Some(problem)).ok();
        match (to, smtp) {
            (Some(to), Some(smtp)) if problems.name.is_none() && problems.email.is_none() => {
                Ok(EmailSettings {
                    name: name.to_owned(),
                    to,
                    smtp,
                })
            }
            _ => Err(problems),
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
        "asked" => News::Done(Done::Asked),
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
        members: app.people.members(&member.organisation).await?,
        can_email: app.mailer.is_some(),
        muted_since: app.channels.muted_since(),
        new_rule,
        news,
        may_change: project.archived.is_none(),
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
    if kind == Kind::Email {
        let (problems, recipient_problem) = match typed.read_email(app.mailer.is_some()) {
            Ok(read) => {
                let choosing = choosing(&app, &member, read.smtp.is_none()).await;
                let adding = channels.add_email(&member, project, read, choosing);
                match adding.await {
                    Ok(asked) => return Ok(saved(&app, &member, &open, asked, "?done=added")),
                    Err(refused) => (
                        Problems::default(),
                        Some(refused_problem(refused, &member)?),
                    ),
                }
            }
            Err(problems) => (problems, None),
        };
        let refused = Refused {
            channel: None,
            kind,
            typed,
            problems,
            recipient_problem,
        };
        let news = News::Refused(Box::new(refused));
        return draw(&app, &visit, &member, &open, news).await;
    }
    let news = match typed.read(kind, false) {
        Ok(read) => {
            let connect = match (kind, kind.chat(), read.address, read.token, read.chat) {
                (Kind::Webhook, _, Some(address), ..) => {
                    let adding = channels.add_webhook(&member, project, read.name, address);
                    let news = News::Secret(adding.await?, false);
                    return draw(&app, &visit, &member, &open, news).await;
                }
                (Kind::Telegram, _, _, Some(token), Some(chat)) => {
                    Connect::Telegram { token, chat }
                }
                (_, Some(chat), Some(address), ..) => Connect::Chat(chat, address),
                // Without them it was refused.
                _ => return Err(Failure::NotFound),
            };
            channels
                .add_chat(&member, project, read.name, connect)
                .await?;
            return Ok(back(&app, &member, &open, "?done=added"));
        }
        Err(problems) => News::Refused(Box::new(Refused {
            channel: None,
            kind,
            typed,
            problems,
            recipient_problem: None,
        })),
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
    if kind == Kind::Email {
        let (problems, recipient_problem) = match typed.read_email(true) {
            Ok(read) => {
                let choosing = choosing(&app, &member, read.smtp.is_none()).await;
                let changing =
                    app.channels
                        .change_email(&member, &open.project, channel, read, choosing);
                match changing.await {
                    Ok(None) => return Err(Failure::NotFound),
                    Ok(Some(asked)) => {
                        return Ok(saved(&app, &member, &open, asked, "?done=saved"));
                    }
                    Err(refused) => (
                        Problems::default(),
                        Some(refused_problem(refused, &member)?),
                    ),
                }
            }
            Err(problems) => (problems, None),
        };
        let refused = Refused {
            channel: Some(channel),
            kind,
            typed,
            problems,
            recipient_problem,
        };
        let news = News::Refused(Box::new(refused));
        return draw(&app, &visit, &member, &open, news).await;
    }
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
                recipient_problem: None,
            };
            let news = News::Refused(Box::new(refused));
            draw(&app, &visit, &member, &open, news).await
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

/// Asks the address of an email Channel to confirm again, if its Organisation may ask now. The page offers it only then.
pub async fn ask_again(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    ChannelId(channel): ChannelId,
) -> Result<Response, Failure> {
    let choosing = choosing(&app, &member, true).await;
    let asking = app
        .channels
        .ask_again(&member, &open.project, channel, choosing);
    match asking.await {
        Ok(request) => Ok(saved(&app, &member, &open, Some(request), "?done=asked")),
        Err(NotAdmitted::Storage(error)) => Err(error.into()),
        // The page says why, whatever changed meanwhile.
        Err(_) => Ok(back(&app, &member, &open, "")),
    }
}

/// What is known when `member` chooses a recipient for an email Channel. The Organisation's limits are only asked of the
/// Extension where they can matter: where there are many Organisations, for a Channel through the installation's mail
/// server, which it is if it is `through_installation` (ADR 0023).
async fn choosing(app: &App, member: &Member, through_installation: bool) -> Choosing {
    let limits = match app.links.holds_many() && through_installation {
        true => app.people.limits(&member.organisation).await,
        false => Ok(Limits::default()),
    };
    Choosing {
        by: member.user.email.clone(),
        limits,
        can_email: app.mailer.is_some(),
    }
}

/// Leads back to the page after an email Channel was saved, and sends the email of `asked` if an address was asked to
/// confirm.
fn saved(
    app: &App,
    member: &Member,
    open: &OpenProject,
    asked: Option<Request>,
    query: &str,
) -> Response {
    let Some(request) = asked else {
        return back(app, member, open, query);
    };
    if let Some(mailer) = &app.mailer {
        let email = request.email(&app.links);
        let of = Of::Organisation(member.organisation.id);
        mailer.send(of, async { Some(email) });
    }
    back(app, member, open, "?done=asked")
}

/// What to say beside the fields about a recipient that was `refused`.
fn refused_problem(refused: NotAdmitted, member: &Member) -> Result<String, Failure> {
    let problem: String = match refused {
        NotAdmitted::Storage(error) => return Err(error.into()),
        NotAdmitted::MemberGone => MEMBER_GONE.to_owned(),
        NotAdmitted::TooManyRecipients(most) => format!(
            "{} may email {}, and its Channels do. Choose one of those, or let a Channel send to someone else first.",
            member.organisation.name,
            match most {
                1 => "1 recipient".to_owned(),
                most => format!("{most} recipients"),
            }
        ),
        NotAdmitted::TryAgain => {
            "The limits of this Organisation could not be read. Try again in a minute.".to_owned()
        }
        NotAdmitted::Stopped => {
            "This address stopped every email of this Organisation. Only its reader can allow them again, from the \
            link in any earlier email."
                .to_owned()
        }
        NotAdmitted::OverInvitations(most) => format!(
            "This Organisation may make {} in 24 hours, and asking an address to confirm counts as one. It has made \
            them. Try again later.",
            match most {
                1 => "1 Invitation".to_owned(),
                most => format!("{most} Invitations"),
            }
        ),
        NotAdmitted::NoMailServer => {
            "This server cannot send email, so the address cannot be asked to confirm. Choose a Member, or send \
            through another SMTP server."
                .to_owned()
        }
        NotAdmitted::NotNow => "This address cannot be asked again now.".to_owned(),
    };
    Ok(problem)
}

fn found(found: bool) -> Result<(), Failure> {
    found.then_some(()).ok_or(Failure::NotFound)
}

fn back(app: &App, member: &Member, open: &OpenProject, query: &str) -> Response {
    let address = open.project.address(&format!("{PAGE}{query}"));
    redirect(&app.links.in_organisation(&member.organisation, &address))
}
