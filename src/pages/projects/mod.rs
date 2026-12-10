//! The list of Projects, and each Project's settings with its DSN. Every Member can read them, and
//! Owners and Admins can change them.

mod snippets;
mod tabs;

use std::str::FromStr;

use askama::Template;
use axum::{
    Form,
    extract::{FromRequestParts, Query, RawPathParams, State},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use jiff::Timestamp;
use serde::Deserialize;

use self::snippets::Snippet;
pub use self::tabs::{Tab, Tabs};
use super::{
    App, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames::{self, Section},
    number, redirect,
    visit::Visit,
};
use crate::{
    events::{EventId, hex_id},
    links::{Link, Links},
    losses::{DAYS_OF_DROPS, Loss, Reason, SdkReason},
    mailer::{Email, Mailer, Of},
    people::{LONGEST_NAME, Member, Organisation, ProofError, Role, Typed, Unproved},
    projects::{DeleteError, Deletion, Key, NameError, PENDING_FOR, Project},
    storage::Day,
};

/// The Project in a page's address, as `{project}`. A handler that asks for it answers "not found"
/// if the Member's Organisation has no such Project. The route must ask for a Role.
pub struct OpenProject {
    pub project: Project,
    /// Every Project of the Organisation that is not archived, for the switcher.
    pub all: Vec<Project>,
    /// What Warder refused of it lately. The frame says so on each of its pages.
    pub refused: Vec<Loss<Reason>>,
}

impl FromRequestParts<App> for OpenProject {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        let id: i64 = id_in_address(parts, app, "project").await?;
        let member = Member::from_request_parts(parts, app).await?;
        let project = app.projects.find(&member.organisation, id).await?;
        let project = project.ok_or(Failure::NotFound)?;
        // The check in front of the route has drawn the closed page already, unless it was deleted just now.
        if project.deleted.is_some() {
            return Err(Failure::NotFound);
        }
        let all = app.projects.all(&member.organisation).await?;
        let refused = app.losses.refused_lately(&project).await?;
        Ok(Self {
            project,
            all,
            refused,
        })
    }
}

impl OpenProject {
    /// What a view across Projects shows from one of its pages, such as the Logs of a trace: those that are not archived,
    /// and this one, also if it is.
    pub fn and_others(&self) -> Vec<Project> {
        let mut all = self.all.clone();
        if self.project.archived.is_some() {
            all.push(self.project.clone());
        }
        all
    }
}

/// The id of a key in an address, as `{key}`. It can be any number.
pub struct KeyId(i64);

impl FromRequestParts<App> for KeyId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "key").await.map(Self)
    }
}

/// The id of an Issue in an address, as `{issue}`. It can be any number.
pub struct IssueId(pub i64);

impl FromRequestParts<App> for IssueId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "issue").await.map(Self)
    }
}

/// The id of an Event in an address, as `{event}`. There may be none with it.
pub struct OpenEventId(pub EventId);

impl FromRequestParts<App> for OpenEventId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        let id: String = id_in_address(parts, app, "event").await?;
        hex_id(&id).map(Self).ok_or(Failure::NotFound)
    }
}

/// The id of a Cron Monitor in an address, as `{monitor}`. It can be any number.
pub struct CronMonitorId(pub i64);

impl FromRequestParts<App> for CronMonitorId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "monitor").await.map(Self)
    }
}

/// The id of a saved search in an address, as `{saved}`. It can be any number.
pub struct SavedId(pub i64);

impl FromRequestParts<App> for SavedId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "saved").await.map(Self)
    }
}

/// The id of a Label in an address, as `{label}`. It can be any number.
pub struct LabelId(pub i64);

impl FromRequestParts<App> for LabelId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "label").await.map(Self)
    }
}

/// The id of an Invitation in an address, as `{invitation}`. It can be any number.
pub struct InvitationId(pub i64);

impl FromRequestParts<App> for InvitationId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "invitation").await.map(Self)
    }
}

/// The id of a Member in an address, as `{member}`. It can be any number.
pub struct MemberId(pub i64);

impl FromRequestParts<App> for MemberId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "member").await.map(Self)
    }
}

/// The id of a Channel in an address, as `{channel}`. It can be any number.
pub struct ChannelId(pub i64);

impl FromRequestParts<App> for ChannelId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "channel").await.map(Self)
    }
}

/// The Alert rule in an address, as `{rule}`. Whoever uses it has to check that it is the Project's.
pub struct RuleId(pub i64);

impl FromRequestParts<App> for RuleId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "rule").await.map(Self)
    }
}

/// Which Log an address means, as `{day}` and `{log}`. There may be none.
pub struct LogId {
    pub day: Day,
    pub id: i64,
}

impl FromRequestParts<App> for LogId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        Ok(Self {
            day: id_in_address(parts, app, "day").await?,
            id: id_in_address(parts, app, "log").await?,
        })
    }
}

async fn id_in_address<T: FromStr>(parts: &mut Parts, app: &App, name: &str) -> Result<T, Failure> {
    let parameters = RawPathParams::from_request_parts(parts, app).await;
    let parameters = parameters.map_err(|_| Failure::NotFound)?;
    let mut parameters = parameters.iter();
    let found = parameters.find(|(found, _)| *found == name);
    let id = found.and_then(|(_, id)| id.parse().ok());
    id.ok_or(Failure::NotFound)
}

/// What templates and redirects use.
impl Project {
    /// The address of one of its pages, for the functions that build links.
    pub fn address(&self, page: &str) -> String {
        format!("/projects/{}/{page}", self.id)
    }
}

impl<R> Loss<R> {
    /// How much it was: "1,234 Events".
    pub fn amount(&self) -> String {
        let (one, more) = self.kind.words();
        let kind = if self.quantity == 1 { one } else { more };
        format!("{} {kind}", number(self.quantity))
    }
}

impl Member {
    fn runs_projects(&self) -> bool {
        self.role >= Role::Admin
    }

    fn deletes_projects(&self) -> bool {
        self.role >= Role::Owner
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct LimitFields {
    rate_limit: String,
}

#[derive(Template)]
#[template(path = "projects/first.html")]
pub struct FirstProject<'a> {
    visit: &'a Visit,
    member: &'a Member,
    fields: [Field<'a>; 1],
}

impl askama::filters::HtmlSafe for FirstProject<'_> {}

/// What stands in for the Projects while there are none: how to create the first.
pub fn first<'a>(visit: &'a Visit, member: &'a Member) -> FirstProject<'a> {
    let fields = name_field("", None);
    FirstProject {
        visit,
        member,
        fields,
    }
}

/// Which Projects the list shows.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Active,
    Archived,
    PendingDeletion,
}

/// The same, as `show` in the address of the list: `archived` or `pending`. Anything else is the active ones.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Showing {
    show: String,
}

#[derive(Template)]
#[template(path = "projects/list.html")]
struct List<'a> {
    visit: &'a Visit,
    member: &'a Member,
    shown: Shown,
    /// Those that are shown.
    projects: &'a [Project],
    active: usize,
    archived: usize,
    pending: usize,
    now: Timestamp,
    fields: [Field<'a>; 1],
    /// Whether the form to create one is open from the start.
    is_creating: bool,
    /// For an Owner, those to delete each Project that can still be restored permanently now.
    purge_fields: Vec<(i64, Vec<Field<'a>>)>,
    /// The Project whose form for that is open from the start, because it was refused.
    purging: Option<i64>,
}

#[derive(Template)]
#[template(path = "projects/settings.html")]
struct Settings<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    tabs: Tabs<'a>,
    /// Whether the Member may change the settings now: not while the Project is archived.
    may_change: bool,
    fields: [Field<'a>; 1],
    limit_fields: [Field<'a>; 1],
    /// Those to delete it, for an Owner.
    delete_fields: Vec<Field<'a>>,
    /// Whether the form to delete it is open from the start, because it was refused.
    is_deleting: bool,
    /// When it would be purged if it were deleted now.
    purged_at: Timestamp,
    /// Whether the Owners are emailed when it is deleted.
    can_email: bool,
    /// `None` without an active key.
    dsn: Option<&'a str>,
    snippets: Vec<Snippet>,
    keys: &'a [Key],
    dropped: &'a [Loss<SdkReason>],
}

fn name_field<'a>(typed: &'a str, problem: Option<&'a str>) -> [Field<'a>; 1] {
    focus_on_problem([Field::new("Project name", "name", "text", "off")
        .value(typed)
        .longest(LONGEST_NAME)
        .problem(problem)])
}

fn limit_field<'a>(typed: &'a str, problem: Option<&'a str>) -> [Field<'a>; 1] {
    focus_on_problem([Field::new("Events a minute", "rate_limit", "text", "off")
        .value(typed)
        .optional("No limit")
        .number()
        .problem(problem)])
}

/// What was typed into a form of the settings and not saved, with what is wrong with it.
enum Refused<'a> {
    Name(&'a str, &'a str),
    RateLimit(&'a str, &'a str),
    /// The name typed to delete it, with what is wrong with it or with the proof.
    Delete(&'a str, Option<&'a str>, Option<Unproved>),
}

/// What was typed to delete a Project permanently and was refused: its id, the name, and what is wrong with it or with the
/// proof.
struct PurgeRefused<'a> {
    project: i64,
    typed: &'a str,
    wrong_name: Option<&'a str>,
    unproved: Option<Unproved>,
}

/// The fields to delete a Project: its name, the password, and a code if the Member uses 2FA. `ids` are theirs, in that
/// order.
fn delete_fields<'a>(
    member: &Member,
    (typed, wrong_name, unproved): (&'a str, Option<&'a str>, Option<Unproved>),
    ids: [&'a str; 3],
) -> Vec<Field<'a>> {
    let (wrong_password, wrong_code) = match unproved {
        Some(Unproved::WrongPassword) => (unproved, None),
        _ => (None, unproved),
    };
    let [name_id, password_id, code_id] = ids;
    let name = Field::new("Name of the Project", "name", "text", "off")
        .id(name_id)
        .value(typed)
        .help("Type it exactly as it is shown above.")
        .problem(wrong_name);
    let password = Field::new("Your password", "password", "password", "current-password")
        .id(password_id)
        .problem(wrong_password.map(Unproved::explained));
    let code = Field::new("2FA code", "code", "text", "one-time-code")
        .id(code_id)
        .help("From your app, or a recovery code.")
        .problem(wrong_code.map(Unproved::explained));
    let code = member.user.uses_2fa.then_some(code);
    focus_on_problem([name, password].into_iter().chain(code).collect())
}

impl List<'_> {
    /// The choices of what to show, each with its name, how many there are, its link, and whether it is shown.
    fn choices(&self) -> [(&'static str, usize, Link, bool); 3] {
        let link = |address| {
            let links = &self.visit.links;
            links.in_organisation(&self.member.organisation, address)
        };
        [
            (
                "Active",
                self.active,
                link("/projects"),
                self.shown == Shown::Active,
            ),
            (
                "Archived",
                self.archived,
                link("/projects?show=archived"),
                self.shown == Shown::Archived,
            ),
            (
                "Pending deletion",
                self.pending,
                link(PENDING),
                self.shown == Shown::PendingDeletion,
            ),
        ]
    }

    /// When a Project that is pending deletion is purged, and how many days are left until then: "8 Jan 2030, 00:00 UTC
    /// (7 days left)". `None` once it is being purged.
    fn purged(&self, project: &Project) -> Option<String> {
        let purged_at = project.purged_at?;
        let left = purged_at.duration_since(self.now).as_secs();
        if left <= 0 {
            return None;
        }
        let days = (left + DAY - 1) / DAY;
        let days = if days == 1 {
            "1 day left".to_owned()
        } else {
            format!("{days} days left")
        };
        Some(format!("{} ({days})", date(&purged_at)))
    }

    /// Whether the form to delete `project` permanently is open from the start.
    fn is_purging(&self, project: &Project) -> bool {
        self.purging == Some(project.id)
    }

    /// The fields to delete `project` permanently now, if the Member may.
    fn purge_fields(&self, project: &Project) -> Option<&[Field<'_>]> {
        let mut all = self.purge_fields.iter();
        let found = all.find(|(id, _)| *id == project.id);
        found.map(|(_, fields)| &fields[..])
    }
}

/// The ids of the fields to delete each of `projects` permanently now.
fn purge_ids(projects: &[Project]) -> Vec<(i64, [String; 3])> {
    let ids = projects.iter().map(|project| {
        let id = project.id;
        let ids = ["name", "password", "code"].map(|field| format!("{field}-to-purge-{id}"));
        (id, ids)
    });
    ids.collect()
}

/// In seconds.
const DAY: i64 = 24 * 60 * 60;

/// How many days a deleted Project is pending deletion.
const PENDING_DAYS: i64 = PENDING_FOR.as_hours() / 24;

/// The address of the list of the Projects that are pending deletion.
const PENDING: &str = "/projects?show=pending";

pub async fn list(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Query(Showing { show }): Query<Showing>,
) -> Result<Response, Failure> {
    let shown = match show.as_str() {
        "archived" => Shown::Archived,
        "pending" => Shown::PendingDeletion,
        _ => Shown::Active,
    };
    draw_list(&app, &visit, &member, shown, ("", None), None).await
}

pub async fn create(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(Fields { name }): Form<Fields>,
) -> Result<Response, Failure> {
    match app.projects.create(&member.organisation, &name).await {
        Ok(project) => {
            let address = format!("/projects/{project}/settings");
            let settings = app.links.in_organisation(&member.organisation, &address);
            Ok(redirect(&settings))
        }
        Err(NameError::Problem(problem)) => {
            let shown = Shown::Active;
            let refused = (name.as_str(), Some(problem));
            let page = draw_list(&app, &visit, &member, shown, refused, None).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(NameError::Storage(error)) => Err(error.into()),
    }
}

/// Draws the list, with what was typed to create a Project and what is wrong with it, and what was typed to delete one
/// permanently if that was refused.
async fn draw_list(
    app: &App,
    visit: &Visit,
    member: &Member,
    shown: Shown,
    (typed, problem): (&str, Option<&str>),
    purge_refused: Option<PurgeRefused<'_>>,
) -> Result<Response, Failure> {
    let all = app.projects.every(&member.organisation).await?;
    let (pending, rest): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|project| project.deleted.is_some());
    let (archived, active): (Vec<_>, Vec<_>) = rest
        .into_iter()
        .partition(|project| project.archived.is_some());
    let projects = match shown {
        Shown::Active => &active,
        Shown::Archived => &archived,
        Shown::PendingDeletion => &pending,
    };
    let now = app.clock.now();
    let may_purge = member.deletes_projects() && shown == Shown::PendingDeletion;
    let purgeable: Vec<_> = pending
        .iter()
        .filter(|project| may_purge && project.is_restorable(now))
        .cloned()
        .collect();
    let ids = purge_ids(&purgeable);
    let purging = purge_refused.as_ref().map(|refused| refused.project);
    let purge_fields = ids
        .iter()
        .map(|(id, [name, password, code])| {
            let typed = match &purge_refused {
                Some(refused) if refused.project == *id => {
                    (refused.typed, refused.wrong_name, refused.unproved)
                }
                _ => ("", None, None),
            };
            let fields = delete_fields(member, typed, [name, password, code]);
            (*id, fields)
        })
        .collect();
    let list = List {
        visit,
        member,
        shown,
        projects,
        active: active.len(),
        archived: archived.len(),
        pending: pending.len(),
        now,
        fields: name_field(typed, problem),
        is_creating: problem.is_some(),
        purge_fields,
        purging,
    };
    frames::signed_in(visit, member, Some(Section::Projects), "Projects", &list)
}

pub async fn settings(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
) -> Result<Response, Failure> {
    draw_settings(&app, &visit, &member, &open, None).await
}

pub async fn rename(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(Fields { name }): Form<Fields>,
) -> Result<Response, Failure> {
    match app.projects.rename(&open.project, &name).await {
        Ok(()) => Ok(back_to_settings(&app, &member, &open)),
        Err(NameError::Problem(problem)) => {
            let refused = Some(Refused::Name(&name, problem));
            let page = draw_settings(&app, &visit, &member, &open, refused).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(NameError::Storage(error)) => Err(error.into()),
    }
}

pub async fn set_rate_limit(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(LimitFields { rate_limit }): Form<LimitFields>,
) -> Result<Response, Failure> {
    let limit = match rate_limit.trim() {
        "" => None,
        typed => match typed.parse() {
            Ok(limit @ 1..=1_000_000) => Some(limit),
            _ => {
                let problem = "Enter a whole number from 1 to 1,000,000, or nothing for no limit.";
                let refused = Some(Refused::RateLimit(&rate_limit, problem));
                let page = draw_settings(&app, &visit, &member, &open, refused).await?;
                return Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response());
            }
        },
    };
    app.projects.set_rate_limit(&open.project, limit).await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn create_key(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
) -> Result<Response, Failure> {
    app.projects.create_key(&open.project).await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn rotate_key(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    KeyId(key): KeyId,
) -> Result<Response, Failure> {
    app.projects.rotate_key(&open.project, key).await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn revoke_key(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    KeyId(key): KeyId,
) -> Result<Response, Failure> {
    app.projects.revoke_key(&open.project, key).await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn archive(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
) -> Result<Response, Failure> {
    let (cron_monitors, channels) = (&app.cron_monitors, &app.channels);
    let archiving = app
        .projects
        .archive(&open.project, &member, cron_monitors, channels);
    archiving.await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn unarchive(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
) -> Result<Response, Failure> {
    app.projects.unarchive(&open.project, &member).await?;
    Ok(back_to_settings(&app, &member, &open))
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct DeleteFields {
    name: String,
    password: String,
    code: String,
}

pub async fn delete(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(DeleteFields {
        name,
        password,
        code,
    }): Form<DeleteFields>,
) -> Result<Response, Failure> {
    let refuse = async |wrong_name, unproved| {
        let refused = Some(Refused::Delete(&name, wrong_name, unproved));
        let page = draw_settings(&app, &visit, &member, &open, refused).await?;
        Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
    };
    const WRONG_NAME: &str = "Type the name exactly as it is shown.";
    // Before the password is checked, which takes a while.
    if name.trim() != open.project.name {
        return refuse(Some(WRONG_NAME), None).await;
    }
    let proof = match app
        .people
        .prove_member(&member, Typed { password, code })
        .await
    {
        Ok(proof) => proof,
        Err(ProofError::Unproved(why)) => return refuse(None, Some(why)).await,
        Err(ProofError::Gone) => return Err(Failure::Forbidden),
        Err(ProofError::Storage(error)) => return Err(error.into()),
    };
    let (mailer, links) = (app.mailer.clone(), app.links.clone());
    let organisation = member.organisation.clone();
    let tell = move |deletion: &Deletion| {
        if let Some(mailer) = mailer {
            tell_owners(&mailer, &links, &organisation, deletion);
        }
    };
    let services = (&app.cron_monitors, &app.channels);
    let deleting = app
        .projects
        .delete(&open.project, &name, proof, services, tell);
    match deleting.await {
        Ok(_) => Ok(redirect(
            &app.links.in_organisation(&member.organisation, PENDING),
        )),
        Err(DeleteError::WrongName) => refuse(Some(WRONG_NAME), None).await,
        Err(DeleteError::Unproved(why)) => refuse(None, Some(why)).await,
        Err(DeleteError::Forbidden | DeleteError::Gone) => Err(Failure::Forbidden),
        Err(DeleteError::Storage(error)) => Err(error.into()),
    }
}

/// Emails every Owner who deleted the Project, and until when it can be restored.
fn tell_owners(mailer: &Mailer, links: &Links, organisation: &Organisation, deletion: &Deletion) {
    let Deletion { project, owners } = deletion;
    let (Some(deleted), Some(purged_at)) = (&project.deleted, project.purged_at) else {
        return;
    };
    let pending = links.with_origin(&links.in_organisation(organisation, PENDING));
    let (by, name, last_day) = (&deleted.by, &project.name, purged_at.strftime("%-d %b %Y"));
    let text = format!(
        "{by} deleted the Project {name} of {} on {}.\n\n\
        Its pages are closed, and it takes no new data. Any Owner can restore it as it was, with the same DSN, \
        until {}. That is the last day; then it is purged for good.\n\n\
        To restore it, open the Projects that are pending deletion:\n\
        {pending}\n",
        organisation.name,
        date(&deleted.at),
        date(&purged_at),
    );
    let subject = format!("{by} deleted the Project {name}; it can be restored until {last_day}");
    for to in owners {
        let email = Email {
            to: to.clone(),
            subject: subject.clone(),
            text: text.clone(),
        };
        mailer.send(Of::Organisation(organisation.id), async { Some(email) });
    }
}

/// The Project in the address, which must be pending deletion, and only an Owner restores it. Every other page of it
/// is closed (ADR 0013).
pub async fn restore(
    State(app): State<App>,
    member: Member,
    ProjectId(id): ProjectId,
) -> Result<Response, Failure> {
    let project = app.projects.find(&member.organisation, id).await?;
    let pending = app.links.in_organisation(&member.organisation, PENDING);
    // If it was restored meanwhile, or is being purged or purged, the list shows it.
    let Some(project) = project else {
        return Ok(redirect(&pending));
    };
    let shown = match app.projects.restore(&project, &member).await? {
        true if project.archived.is_some() => "/projects?show=archived",
        true => "/projects",
        false => PENDING,
    };
    Ok(redirect(
        &app.links.in_organisation(&member.organisation, shown),
    ))
}

/// Ends the days in which the Project in the address, which must be pending deletion, can be restored: it is purged now.
/// Only an Owner does it, with the same confirmation as deleting it.
pub async fn purge(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    ProjectId(id): ProjectId,
    Form(DeleteFields {
        name,
        password,
        code,
    }): Form<DeleteFields>,
) -> Result<Response, Failure> {
    let project = app.projects.find(&member.organisation, id).await?;
    let pending = app.links.in_organisation(&member.organisation, PENDING);
    // If it was restored meanwhile, or is being purged already, the list shows it.
    let Some(project) = project.filter(|it| it.is_restorable(app.clock.now())) else {
        return Ok(redirect(&pending));
    };
    let refuse = async |wrong_name, unproved| {
        let refused = PurgeRefused {
            project: id,
            typed: &name,
            wrong_name,
            unproved,
        };
        let shown = Shown::PendingDeletion;
        let page = draw_list(&app, &visit, &member, shown, ("", None), Some(refused)).await?;
        Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
    };
    const WRONG_NAME: &str = "Type the name exactly as it is shown.";
    // Before the password is checked, which takes a while.
    if name.trim() != project.name {
        return refuse(Some(WRONG_NAME), None).await;
    }
    let proof = match app
        .people
        .prove_member(&member, Typed { password, code })
        .await
    {
        Ok(proof) => proof,
        Err(ProofError::Unproved(why)) => return refuse(None, Some(why)).await,
        Err(ProofError::Gone) => return Err(Failure::Forbidden),
        Err(ProofError::Storage(error)) => return Err(error.into()),
    };
    match app.projects.purge_now(&project, &name, proof).await {
        Ok(_) => Ok(redirect(&pending)),
        Err(DeleteError::WrongName) => refuse(Some(WRONG_NAME), None).await,
        Err(DeleteError::Unproved(why)) => refuse(None, Some(why)).await,
        Err(DeleteError::Forbidden | DeleteError::Gone) => Err(Failure::Forbidden),
        Err(DeleteError::Storage(error)) => Err(error.into()),
    }
}

/// The id of a Project in an address, as `{project}`, for the routes that do not open it.
pub struct ProjectId(i64);

impl FromRequestParts<App> for ProjectId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "project").await.map(Self)
    }
}

#[derive(Template)]
#[template(path = "projects/closed.html")]
struct Closed<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    /// Whether an Owner can still restore it.
    is_restorable: bool,
}

/// What every address of a Project that is pending deletion answers, whoever opens it.
pub async fn closed(app: &App, visit: &Visit, member: &Member, id: i64) -> Response {
    let found = app.projects.find(&member.organisation, id).await;
    let project = match found {
        Ok(Some(project)) if project.deleted.is_some() => project,
        Ok(_) => return Failure::NotFound.into_response(),
        Err(error) => return Failure::from(error).into_response(),
    };
    let closed = Closed {
        visit,
        member,
        project: &project,
        is_restorable: project.is_restorable(app.clock.now()),
    };
    let title = format!("{} is pending deletion", project.name);
    match frames::signed_in(visit, member, None, &title, &closed) {
        Ok(page) => (StatusCode::NOT_FOUND, page).into_response(),
        Err(failure) => failure.into_response(),
    }
}

fn back_to_settings(app: &App, member: &Member, open: &OpenProject) -> Response {
    let address = open.project.address("settings");
    redirect(&app.links.in_organisation(&member.organisation, &address))
}

async fn draw_settings(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    refused: Option<Refused<'_>>,
) -> Result<Response, Failure> {
    let project = &open.project;
    let limit = project.rate_limit.map(|limit| limit.to_string());
    let mut fields = name_field(&project.name, None);
    let mut limit_fields = limit_field(limit.as_deref().unwrap_or_default(), None);
    const IDS: [&str; 3] = ["name-to-delete", "password-to-delete", "code-to-delete"];
    let mut delete = delete_fields(member, ("", None, None), IDS);
    let mut is_deleting = false;
    match refused {
        Some(Refused::Name(typed, problem)) => fields = name_field(typed, Some(problem)),
        Some(Refused::RateLimit(typed, problem)) => {
            limit_fields = limit_field(typed, Some(problem));
        }
        Some(Refused::Delete(typed, wrong_name, unproved)) => {
            delete = delete_fields(member, (typed, wrong_name, unproved), IDS);
            is_deleting = true;
        }
        None => {}
    }
    let keys = &app.projects.keys(project).await?;
    let active = keys.iter().find(|key| key.revoked_at.is_none());
    let dsn = active.map(|key| app.links.dsn(project.id, &key.public_key));
    let settings = Settings {
        visit,
        member,
        project,
        tabs: Tabs {
            visit,
            member,
            project,
            open: Tab::Settings,
        },
        may_change: member.runs_projects() && project.archived.is_none(),
        fields,
        limit_fields,
        delete_fields: delete,
        is_deleting,
        purged_at: app.clock.now() + PENDING_FOR,
        can_email: app.mailer.is_some(),
        dsn: dsn.as_deref(),
        snippets: dsn.as_deref().map(snippets::all).unwrap_or_default(),
        keys,
        dropped: &app.losses.dropped_lately(project).await?,
    };
    let title = format!("{} settings", project.name);
    let section = Some(Section::ProjectSettings(open));
    frames::signed_in(visit, member, section, &title, &settings)
}
