//! The settings of the Organisation, which its Owners change, and those of the installation, which its Operators change
//! (ADR 0018). Each sees only theirs.

use std::sync::Arc;

use askama::Template;
use axum::{
    Form,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    App, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames::{self, Section},
    members::PAGE as MEMBERS,
    organisation::{Tab, Tabs},
    redirect,
    visit::{Area, Visit},
};
use crate::{
    keeping::Settings as KeepingSettings,
    links::Link,
    mailer::{
        self, ChangeError, NotSent, Problems, Security, Server, Settings as Smtp, Step, Trouble,
        Typed,
    },
    people::{Member, Role},
};

/// The address of the page.
pub const PAGE: &str = "/organisation/settings";

/// Where the form about 2FA is sent to.
pub const TWO_FACTOR: &str = "/organisation/2fa";

/// Where the Operator mutes and resumes all Notifications.
pub const NOTIFICATIONS: &str = "/organisation/notifications";

/// Where the Operator sets the Retention periods.
pub const RETENTION: &str = "/organisation/retention";

/// Where the Operator sets the limits that protect the disk.
pub const DISK: &str = "/organisation/disk";

/// Where the Operator sets the mail server, and where they turn email off.
pub const SMTP: &str = "/organisation/smtp";
pub const SMTP_OFF: &str = "/organisation/smtp/off";

/// Where an Operator has a test email sent to themselves.
pub const SMTP_TEST: &str = "/organisation/smtp/test";

/// The part about email on the page, with the form for the mail server.
const EMAIL: &str = "/organisation/settings#email";

const GIB: f64 = (1u64 << 30) as f64;

/// How many of those without 2FA the page names.
const MOST_NAMED: usize = 5;

#[derive(Deserialize)]
pub struct Fields {
    required: bool,
}

#[derive(Deserialize)]
pub struct Muting {
    muted: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct RetentionFields {
    event_days: String,
    log_days: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct DiskFields {
    free_space_floor: String,
    log_disk_cap: String,
}

/// What the page shows once an Operator sent one of its forms.
enum News<'a> {
    /// What was typed into one and not saved, with what is wrong with each field.
    Retention(&'a RetentionFields, [Option<&'static str>; 2]),
    Disk(&'a DiskFields, [Option<&'static str>; 2]),
    Smtp(&'a Typed, Problems),
    /// What became of a test email.
    Tested(Result<(), NotSent>),
}

/// The mail server, for an Operator (ADR 0033).
struct Email<'a> {
    settings: Arc<Smtp>,
    is_on: bool,
    /// The form, unless there is no Installation key to encrypt a password with, or the environment sets it all.
    form: Option<SmtpForm<'a>>,
}

struct SmtpForm<'a> {
    server: [Field<'a>; 2],
    /// Its security is a choice, so it is no [`Field`].
    security: Security,
    security_problem: Option<&'static str>,
    rest: [Field<'a>; 3],
}

/// What the template uses.
impl Email<'_> {
    /// The mail server that the environment sets.
    fn fixed(&self) -> Option<&Server> {
        match &*self.settings {
            Smtp::Environment(server) => Some(server),
            _ => None,
        }
    }

    /// Whether there is something in Settings to delete.
    fn is_saved(&self) -> bool {
        matches!(&*self.settings, Smtp::Saved { .. })
    }
}

/// Where `member` turns email on, if they are an Operator, for a page that says that it is off (ADR 0033).
pub fn to_turn_on_email(app: &App, visit: &Visit, member: &Member) -> Option<Link> {
    let is_operator = visit.is_operator || app.people.is_operator(member);
    is_operator.then(|| visit.links.of_installation(EMAIL))
}

/// At which step a test email failed, with the codes of the mail server's answer. Never anything else of it, as it can
/// repeat the password (ADR 0033).
fn why_not_sent(why: &NotSent) -> String {
    let failure = match why {
        NotSent::TimeIsUp(Step::Connection) => {
            return "The connection to the mail server took longer than 10 seconds.".to_owned();
        }
        NotSent::TimeIsUp(step) => {
            return format!(
                "The mail server took longer than 10 seconds, at {}.",
                at(*step)
            );
        }
        NotSent::Failed(failure) => failure,
    };
    let asked = failure.step.asked();
    match (failure.code, failure.enhanced) {
        (Some(code), Some(more)) => format!("The mail server refused {asked}: {code} {more}."),
        (Some(code), None) => format!("The mail server refused {asked}: {code}."),
        (None, _) if failure.refused => {
            format!("The mail server offers nothing that Warder can use for {asked}.")
        }
        (None, _) if failure.step == Step::Connection => {
            "Warder could not connect to the mail server.".to_owned()
        }
        (None, _) => format!(
            "The mail server gave no answer that Warder could read, at {}.",
            at(failure.step)
        ),
    }
}

/// `step`, as in "at {}".
fn at(step: Step) -> &'static str {
    match step {
        Step::Encryption => "the encryption of the connection",
        step => step.asked(),
    }
}

/// What to look at once a test email failed.
fn what_to_check(why: &NotSent) -> &'static str {
    let (NotSent::TimeIsUp(step) | NotSent::Failed(mailer::Failure { step, .. })) = why;
    match step {
        Step::Connection => {
            "Check the host, the port and the security, and that this server may connect to it."
        }
        Step::Encryption => {
            "Check the security, and that the mail server’s certificate is valid for the host."
        }
        Step::SignIn => "Check the user name and the password.",
        Step::Sender => "Check the sender, and that the mail server lets Warder send from it.",
        Step::Recipient => "Check that the mail server may send to your address.",
        Step::Message => "The mail server’s own log may say why.",
    }
}

/// What people call `security`.
fn security_name(security: &Security) -> &'static str {
    match security {
        Security::StartTls => "STARTTLS",
        Security::Tls => "TLS",
        Security::None => "None",
    }
}

/// What the form for the mail server shows: what was `typed` if it was refused, or else what is set now.
fn shown_smtp(settings: &Smtp) -> Typed {
    match settings {
        Smtp::Saved { server, .. } => Typed {
            host: server.host.clone(),
            port: server.port.to_string(),
            security: server.security.name().to_owned(),
            username: server.username.clone().unwrap_or_default(),
            password: String::new(),
            from: server.from.to_string(),
        },
        Smtp::Off | Smtp::Environment(_) => Typed {
            port: "587".to_owned(),
            ..Typed::default()
        },
    }
}

/// The form with what `shown` has, but never its password.
fn smtp_form<'a>(shown: &'a Typed, problems: Problems, has_password: bool) -> SmtpForm<'a> {
    let password_help = match has_password {
        true => "The saved one is kept if this is left empty. It is not shown again.",
        false => "It is stored encrypted, and not shown again.",
    };
    let [host, port, username, password, from] = focus_on_problem([
        Field::new("Host", "host", "text", "off")
            .value(&shown.host)
            .help("Such as smtp.example.com. One on your own network works too.")
            .problem(problems.host),
        Field::new("Port", "port", "text", "off")
            .value(&shown.port)
            .number()
            .help("Mostly 587 with STARTTLS, and 465 with TLS.")
            .problem(problems.port),
        Field::new("User name", "username", "text", "off")
            .value(&shown.username)
            .optional("None")
            .help("If the mail server asks for one.")
            .problem(problems.username),
        // Not "off", or a browser may fill in the Operator's own for Warder.
        Field::new("Password", "password", "password", "new-password")
            .optional("")
            .help(password_help)
            .problem(problems.password),
        Field::new("Sender", "from", "text", "off")
            .value(&shown.from)
            .help("The address that email comes from, such as warder@example.com.")
            .problem(problems.from),
    ]);
    SmtpForm {
        server: [host, port],
        security: Security::from_name(&shown.security).unwrap_or(Security::StartTls),
        security_problem: problems.security,
        rest: [username, password, from],
    }
}

#[derive(Template)]
#[template(path = "organisation/settings.html")]
struct Settings<'a> {
    visit: &'a Visit,
    member: &'a Member,
    tabs: Tabs<'a>,
    members: Vec<Member>,
    /// Whether the Member is an Owner, who changes what is the Organisation's.
    is_owner: bool,
    /// Whether the Member is an Operator, who changes what is the installation's.
    is_operator: bool,
    /// Since when all Notifications are muted, if they are.
    muted_since: Option<jiff::Timestamp>,
    /// For an Operator, the fields of the Retention periods and of the limits that protect the disk.
    keeping: Option<([Field<'a>; 2], [Field<'a>; 2])>,
    /// For an Operator.
    email: Option<Email<'a>>,
    is_email_on: bool,
    /// For an Operator, where to turn email on.
    to_turn_on_email: Option<Link>,
    /// What became of the test email that was just sent.
    tested: Option<Result<(), NotSent>>,
}

/// What the template uses.
impl Settings<'_> {
    fn to(&self, address: &str) -> Link {
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, address)
    }

    fn without_2fa(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|member| !member.user.uses_2fa)
    }

    /// Who has no 2FA, as in "Amira, Colin and 3 others".
    fn names_without_2fa(&self) -> String {
        let mut names: Vec<_> = self.without_2fa().map(|it| it.user.name.clone()).collect();
        if names.len() > MOST_NAMED {
            let others = names.len() - (MOST_NAMED - 1);
            names.truncate(MOST_NAMED - 1);
            names.push(format!("{others} others"));
        }
        match names.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, names)) => format!("{} and {last}", names.join(", ")),
            None => String::new(),
        }
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
) -> Result<Response, Failure> {
    draw(&app, &visit, &member, None).await
}

async fn draw(
    app: &App,
    visit: &Visit,
    member: &Member,
    news: Option<News<'_>>,
) -> Result<Response, Failure> {
    let kept = app.keeping.settings();
    let shown = [
        kept.event_days.to_string(),
        kept.log_days.to_string(),
        in_gib(kept.free_space_floor),
        kept.log_disk_cap.map(in_gib).unwrap_or_default(),
    ];
    let (retention, retention_problems) = match &news {
        Some(News::Retention(typed, problems)) => {
            ([&typed.event_days[..], &typed.log_days[..]], *problems)
        }
        _ => ([&shown[0][..], &shown[1][..]], [None; 2]),
    };
    let (disk, disk_problems) = match &news {
        Some(News::Disk(typed, problems)) => (
            [&typed.free_space_floor[..], &typed.log_disk_cap[..]],
            *problems,
        ),
        _ => ([&shown[2][..], &shown[3][..]], [None; 2]),
    };
    let smtp = app.mailer.settings();
    let kept_smtp = shown_smtp(&smtp);
    let (shown_smtp, smtp_problems) = match &news {
        Some(News::Smtp(typed, problems)) => (*typed, *problems),
        _ => (&kept_smtp, Problems::default()),
    };
    // Where there are many Organisations, the Owners' part is in each, and the Operator's in the Operator area.
    let is_operator = visit.area != Area::Organisation && app.people.is_operator(member);
    let is_owner = visit.area != Area::Outside && member.role == Role::Owner;
    let keeping = is_operator.then(|| {
        let retention = focus_on_problem([
            Field::new("Events, in days", "event_days", "text", "off")
                .value(retention[0])
                .number()
                .help("Runs and the counts of what SDKs dropped follow them.")
                .problem(retention_problems[0]),
            Field::new("Logs, in days", "log_days", "text", "off")
                .value(retention[1])
                .number()
                .help("They go in whole days, with their counts.")
                .problem(retention_problems[1]),
        ]);
        let disk = focus_on_problem([
            Field::new("Free-space floor, in GiB", "free_space_floor", "text", "off")
                .value(disk[0])
                .help("With less free space, Events and Logs are refused. Check-ins are still taken.")
                .problem(disk_problems[0]),
            Field::new("Log disk cap, in GiB", "log_disk_cap", "text", "off")
                .value(disk[1])
                .optional("No cap")
                .help("Over it, the oldest whole days of Logs go first. Leave it empty to turn it off.")
                .problem(disk_problems[1]),
        ]);
        (retention, disk)
    });
    let email = is_operator.then(|| {
        let is_open = app.mailer.has_key() && !matches!(*smtp, Smtp::Environment(_));
        let is_on = app.mailer.is_on();
        let has_password = is_on && !kept_smtp.username.is_empty();
        Email {
            form: is_open.then(|| smtp_form(shown_smtp, smtp_problems, has_password)),
            is_on,
            settings: smtp.clone(),
        }
    });
    let middle = Settings {
        visit,
        member,
        tabs: Tabs {
            visit,
            member,
            is_operator,
            open: Some(Tab::Settings),
        },
        is_owner,
        is_operator,
        members: match is_owner {
            true => app.people.members(&member.organisation).await?,
            false => Vec::new(),
        },
        muted_since: app.channels.muted_since(),
        keeping,
        email,
        is_email_on: app.mailer.is_on(),
        to_turn_on_email: to_turn_on_email(app, visit, member),
        tested: match &news {
            Some(News::Tested(tested)) => Some(*tested),
            _ => None,
        },
    };
    let section = Some(Section::Organisation);
    let page = frames::signed_in(visit, member, section, "Settings", &middle)?;
    Ok(match news {
        None | Some(News::Tested(_)) => page,
        Some(_) => (StatusCode::UNPROCESSABLE_ENTITY, page).into_response(),
    })
}

/// So many bytes in GiB, as a person types them: `5`, or `0.5`.
fn in_gib(bytes: u64) -> String {
    let shown = format!("{:.3}", bytes as f64 / GIB);
    shown.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// What was typed as a number of GiB, in bytes, if it is one from `lowest` GiB to a million.
fn gib(typed: &str, lowest: f64) -> Option<u64> {
    let gib: f64 = typed.trim().parse().ok()?;
    (lowest..=1_000_000.0)
        .contains(&gib)
        .then(|| (gib * GIB).round() as u64)
}

/// What was typed as a number of days, if it is one that data may be kept for.
fn days(typed: &str) -> Option<u32> {
    let days = typed.trim().parse().ok()?;
    (1..=KeepingSettings::MOST_DAYS)
        .contains(&days)
        .then_some(days)
}

/// Only for an Operator, who runs the installation (ADR 0018).
pub async fn keep(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(fields): Form<RetentionFields>,
) -> Result<Response, Failure> {
    const WRONG: &str = "Enter a whole number of days from 1 to 3,650.";
    let (event_days, log_days) = (days(&fields.event_days), days(&fields.log_days));
    let (Some(event_days), Some(log_days)) = (event_days, log_days) else {
        let problems = [
            event_days.is_none().then_some(WRONG),
            log_days.is_none().then_some(WRONG),
        ];
        let news = Some(News::Retention(&fields, problems));
        return draw(&app, &visit, &member, news).await;
    };
    let settings = KeepingSettings {
        event_days,
        log_days,
        ..app.keeping.settings()
    };
    app.keeping.change(settings).await?;
    Ok(redirect(&app.links.of_installation(PAGE)))
}

/// Only for an Operator, who runs the installation (ADR 0018). They may turn the Log disk cap off.
pub async fn protect_disk(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(fields): Form<DiskFields>,
) -> Result<Response, Failure> {
    let floor = gib(&fields.free_space_floor, LOWEST_FLOOR);
    let cap = match fields.log_disk_cap.trim() {
        "" => Some(None),
        typed => gib(typed, LOWEST_CAP).map(Some),
    };
    let (Some(free_space_floor), Some(log_disk_cap)) = (floor, cap) else {
        let problems = [
            floor
                .is_none()
                .then_some("Enter a number of GiB of at least 0.1, such as 0.5."),
            cap.is_none().then_some(
                "Enter a number of GiB of at least 0.001, such as 5, or nothing for no cap.",
            ),
        ];
        let news = Some(News::Disk(&fields, problems));
        return draw(&app, &visit, &member, news).await;
    };
    let settings = KeepingSettings {
        free_space_floor,
        log_disk_cap,
        ..app.keeping.settings()
    };
    app.keeping.change(settings).await?;
    Ok(redirect(&app.links.of_installation(PAGE)))
}

/// Only for an Operator, who runs the installation (ADR 0033).
pub async fn set_smtp(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(typed): Form<Typed>,
) -> Result<Response, Failure> {
    let by = &member.user.email;
    let changed = app.mailer.change(by, &typed, &app.channels).await;
    if let Err(ChangeError::Wrong(problems)) = changed {
        let news = Some(News::Smtp(&typed, problems));
        return draw(&app, &visit, &member, news).await;
    }
    after_change(&app, changed)
}

/// Only for an Operator, who runs the installation (ADR 0033).
pub async fn turn_off_email(State(app): State<App>, member: Member) -> Result<Response, Failure> {
    let by = &member.user.email;
    after_change(&app, app.mailer.turn_off(by, &app.channels).await)
}

/// Only for an Operator, who runs the installation (ADR 0033). The email goes to the address of whoever is signed in, and
/// nothing in the request can say another. The answer is the page with what became of it, at the latest after the time
/// that an email may take.
pub async fn test_email(
    State(app): State<App>,
    visit: Visit,
    member: Member,
) -> Result<Response, Failure> {
    let warder = app.links.with_origin(&app.links.of_installation("/"));
    let text = format!(
        "This is the test email that you asked for on the Settings page of Warder at {warder}\n\n\
        Warder can send email.\n"
    );
    let email = mailer::Email {
        to: member.user.email.clone(),
        subject: "Test email from Warder".to_owned(),
        text,
    };
    match app.mailer.send_test(&email).await {
        Some(tested) => draw(&app, &visit, &member, Some(News::Tested(tested))).await,
        // The page says that email is off.
        None => Ok(redirect(&app.links.of_installation(PAGE))),
    }
}

fn after_change(app: &App, changed: Result<(), ChangeError>) -> Result<Response, Failure> {
    match changed {
        Err(ChangeError::Storage(error)) => Err(error.into()),
        // If it cannot be changed here, the page says why.
        Ok(()) | Err(ChangeError::Closed | ChangeError::Wrong(_)) => {
            Ok(redirect(&app.links.of_installation(PAGE)))
        }
    }
}

/// The lowest free-space floor, and the lowest Log disk cap, in GiB.
const LOWEST_FLOOR: f64 = 0.1;
const LOWEST_CAP: f64 = 0.001;

pub async fn require_2fa(
    State(app): State<App>,
    member: Member,
    Form(Fields { required }): Form<Fields>,
) -> Result<Response, Failure> {
    app.people.require_2fa(&member, required).await?;
    Ok(app.redirect_in(&member.organisation, PAGE))
}

/// Only for an Operator, who runs the installation (ADR 0018). In Warder's own binary, each Owner is one.
pub async fn mute_notifications(
    State(app): State<App>,
    member: Member,
    Form(Muting { muted }): Form<Muting>,
) -> Result<Response, Failure> {
    app.channels.mute(&member, muted).await?;
    Ok(redirect(&app.links.of_installation(PAGE)))
}
