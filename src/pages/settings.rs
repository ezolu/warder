//! The settings of the Organisation, which its Owners change, and those of the installation, which its Operators change
//! (ADR 0018). Each sees only theirs.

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

/// What was typed into a form of the Operator and not saved, with what is wrong with each field.
enum Refused<'a> {
    Retention(&'a RetentionFields, [Option<&'static str>; 2]),
    Disk(&'a DiskFields, [Option<&'static str>; 2]),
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
    refused: Option<Refused<'_>>,
) -> Result<Response, Failure> {
    let kept = app.keeping.settings();
    let shown = [
        kept.event_days.to_string(),
        kept.log_days.to_string(),
        in_gib(kept.free_space_floor),
        kept.log_disk_cap.map(in_gib).unwrap_or_default(),
    ];
    let (retention, retention_problems) = match &refused {
        Some(Refused::Retention(typed, problems)) => {
            ([&typed.event_days[..], &typed.log_days[..]], *problems)
        }
        _ => ([&shown[0][..], &shown[1][..]], [None; 2]),
    };
    let (disk, disk_problems) = match &refused {
        Some(Refused::Disk(typed, problems)) => (
            [&typed.free_space_floor[..], &typed.log_disk_cap[..]],
            *problems,
        ),
        _ => ([&shown[2][..], &shown[3][..]], [None; 2]),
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
    };
    let section = Some(Section::Organisation);
    let page = frames::signed_in(visit, member, section, "Settings", &middle)?;
    Ok(match refused {
        Some(_) => (StatusCode::UNPROCESSABLE_ENTITY, page).into_response(),
        None => page,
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
        let refused = Some(Refused::Retention(&fields, problems));
        return draw(&app, &visit, &member, refused).await;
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
        let refused = Some(Refused::Disk(&fields, problems));
        return draw(&app, &visit, &member, refused).await;
    };
    let settings = KeepingSettings {
        free_space_floor,
        log_disk_cap,
        ..app.keeping.settings()
    };
    app.keeping.change(settings).await?;
    Ok(redirect(&app.links.of_installation(PAGE)))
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
    let page = app.links.in_organisation(&member.organisation, PAGE);
    Ok(redirect(&page))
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
