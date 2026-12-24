//! What people do with many Issues of a list at once: which are selected, and what came of each.

use std::{fmt, str::FromStr};

use askama::{Template, filters::HtmlSafe};
use axum::{
    Form,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{
    Deserialize,
    de::value::{Error, MapDeserializer},
};

use super::{
    acting::{
        Counts, Fields, MUTE, MUTE_UNTIL, MUTE_UNTIL_VOLUME, MuteForms, OPEN, RESOLVE,
        RESOLVE_IN_NEXT, WINDOWS,
    },
    list::{self, Asked, Said, place_after, row_with},
    span,
};
use crate::{
    events::{Action, Issue, MOST_TOGETHER, Named, Outcome, Status},
    links::Link,
    pages::{
        App,
        failure::Failure,
        field::{Field, focus_on_problem},
        projects::OpenProject,
        visit::{Visit, cookie, set_cookie},
    },
    people::Member,
    projects::Project,
};

/// The field of each box, which holds a [`Selected`].
const ISSUE: &str = "issue";
/// The field with the ids of all Issues in the list, from the top.
const LISTED: &str = "listed";

/// The action of whoever pressed Enter, and no button. They are asked to press one.
pub const ASK: &str = "ask";

/// Holds a [`Done`] from the form to the list that comes after it.
const COOKIE: &str = "warder_done";
/// In seconds. The list is asked for at once, and what is older would be a surprise.
const COOKIE_AGE: u64 = 60;

/// Where the form of the list at the address `page` is sent to.
pub fn address(page: &str) -> String {
    format!("{page}/state")
}

/// An Issue that is selected, as the person saw it. Written out, it is the value of its box.
#[derive(Clone, Copy)]
pub struct Selected {
    id: i64,
    revision: i64,
}

impl fmt::Display for Selected {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.id, self.revision)
    }
}

impl FromStr for Selected {
    type Err = Failure;

    fn from_str(text: &str) -> Result<Self, Failure> {
        let (id, revision) = text.split_once(':').ok_or(Failure::NotFound)?;
        Ok(Self {
            id: id.parse().map_err(|_| Failure::NotFound)?,
            revision: revision.parse().map_err(|_| Failure::NotFound)?,
        })
    }
}

/// A form with a mistake, which is shown again as it was sent.
pub struct Again {
    selected: Vec<Selected>,
    /// What is wrong with the selection, or that they have to say what to do with it.
    problem: Option<String>,
    fields: Fields,
    refused: Option<super::Refused>,
}

impl Again {
    async fn draw(
        &self,
        app: &App,
        visit: &Visit,
        member: &Member,
        open: Option<&OpenProject>,
        asked: &Asked,
    ) -> Result<Response, Failure> {
        let page = list::draw(app, visit, member, open, asked, Said::Again(self)).await?;
        Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
    }
}

/// The form around a list, and what it offers to do with the Issues that are selected.
#[derive(Template)]
#[template(path = "issues/selecting.html")]
pub struct Selecting {
    visit: Visit,
    pub to: Link,
    /// What the form sends along, to come back to the same place.
    pub fields: Vec<(&'static str, String)>,
    /// Those that are selected and that the list does not have any more, each with its title.
    pub elsewhere: Vec<(Selected, String)>,
    selected: Vec<Selected>,
    are_all_selected: bool,
    problem: Option<String>,
    mute: MuteForms,
}

impl HtmlSafe for Selecting {}

impl Selecting {
    /// For the list of `asked`, which has the Issues with the ids `listed`. Returns `None` if there is nothing to select.
    pub async fn new(
        app: &App,
        visit: &Visit,
        projects: &[Project],
        asked: &Asked,
        to: Link,
        listed: Vec<i64>,
        again: Option<&Again>,
    ) -> Result<Option<Self>, Failure> {
        let are_all_selected = asked.selects_all()?;
        let selected = again.map_or_else(Vec::new, |again| again.selected.clone());
        let elsewhere = selected.iter().filter(|it| !listed.contains(&it.id));
        let elsewhere: Vec<_> = elsewhere.copied().collect();
        if listed.is_empty() && elsewhere.is_empty() {
            return Ok(None);
        }
        let ids = elsewhere.iter().map(|it| it.id).collect();
        let named = app.issues.named(projects, ids).await?;
        let elsewhere = elsewhere.into_iter().map(|it| (it, title(&named, it.id)));
        let plain = asked.plain();
        let fields = plain.fields().map(|(name, value)| (name, value.to_owned()));
        let listed: Vec<_> = listed.iter().map(i64::to_string).collect();
        let refused = again.and_then(|again| again.refused.as_ref());
        let mute = MuteForms::new(&Status::Open, Counts::Either, refused, app.clock.now());
        Ok(Some(Self {
            visit: visit.clone(),
            to,
            fields: fields.chain([(LISTED, listed.join(" "))]).collect(),
            elsewhere: elsewhere.collect(),
            selected,
            are_all_selected,
            problem: again.and_then(|again| again.problem.clone()),
            mute: match again {
                Some(again) => mute.with_typed(&again.fields),
                None => mute,
            },
        }))
    }

    /// Their ids are not those in the preview, which can stand beside the list.
    fn mute_fields(&self) -> [Field<'_>; 2] {
        focus_on_problem([
            self.mute.until().id("selected-until"),
            self.mute.events().id("selected-events"),
        ])
    }

    fn find(&self, issue: &Issue) -> Option<Selected> {
        let mut selected = self.selected.iter();
        selected.find(|it| it.id == issue.id).copied()
    }

    /// One that was selected before keeps the revision that the person saw then. If it has changed since, it is skipped.
    pub fn value(&self, issue: &Issue) -> Selected {
        self.find(issue).unwrap_or(Selected {
            id: issue.id,
            revision: issue.revision,
        })
    }

    pub fn is_selected(&self, issue: &Issue) -> bool {
        self.are_all_selected || self.find(issue).is_some()
    }
}

/// What to call the Issue with the id `id`, which may not exist any more.
fn title(named: &[Named], id: i64) -> String {
    let named = named.iter().find(|named| named.id == id);
    named.map_or_else(|| format!("Issue {id}"), |named| named.title.clone())
}

/// What someone did, and what came of each Issue, by its id.
pub struct Done {
    action: String,
    outcomes: Vec<(Outcome, i64)>,
}

/// Each with its letter in the cookie, in the order in which they are shown.
const OUTCOMES: [(Outcome, char); 5] = [
    (Outcome::Changed, 'c'),
    (Outcome::Unchanged, 'u'),
    (Outcome::Stale, 's'),
    (Outcome::HasNoReleases, 'r'),
    (Outcome::Gone, 'g'),
];

impl Done {
    /// What the browser was given to show in the next list, if there is anything.
    pub fn of(headers: &HeaderMap) -> Option<Self> {
        let mut parts = cookie(headers, COOKIE)?.split('.');
        let action = parts.next()?.to_owned();
        let outcomes = parts.map(|part| {
            let mut outcomes = OUTCOMES.into_iter();
            let (outcome, letter) = outcomes.find(|(_, letter)| part.starts_with(*letter))?;
            Some((outcome, part.strip_prefix(letter)?.parse().ok()?))
        });
        let outcomes: Vec<_> = outcomes.collect::<Option<_>>()?;
        (!outcomes.is_empty()).then_some(Self { action, outcomes })
    }

    /// The action must be one that [`Fields::action`] knows, because it goes into the cookie.
    fn keep(&self, visit: &Visit, response: &mut Response) {
        let mut value = self.action.clone();
        for (outcome, id) in &self.outcomes {
            let letter = OUTCOMES.iter().find(|(it, _)| it == outcome);
            value.extend(letter.map(|(_, letter)| format!(".{letter}{id}")));
        }
        set_cookie(&visit.links, response, COOKIE, &value, Some(COOKIE_AGE));
    }

    /// So that it is shown once.
    pub fn forget(visit: &Visit, response: &mut Response) {
        set_cookie(&visit.links, response, COOKIE, "", Some(0));
    }

    /// What came of `count` Issues.
    fn summary(&self, outcome: Outcome, count: usize) -> String {
        let (issues, were, them, exist) = match count {
            1 => ("1 Issue".to_owned(), "was", "it", "does not exist"),
            _ => (format!("{count} Issues"), "were", "them", "do not exist"),
        };
        match outcome {
            Outcome::Changed => match self.action.as_str() {
                RESOLVE => format!("{issues} {were} resolved"),
                RESOLVE_IN_NEXT => format!("{issues} will be resolved in the next Release"),
                OPEN => format!("{issues} {were} opened"),
                MUTE | MUTE_UNTIL | MUTE_UNTIL_VOLUME => format!("{issues} {were} muted"),
                _ => format!("{issues} {were} changed"),
            },
            Outcome::Unchanged => format!("{issues} {were} like that already"),
            Outcome::Stale => {
                format!("{issues} changed while you were looking at {them}, and {were} skipped")
            }
            Outcome::HasNoReleases => match count {
                1 => format!("{issues} of a Cron Monitor has no Releases, and was skipped"),
                _ => format!("{issues} of Cron Monitors have no Releases, and were skipped"),
            },
            Outcome::Gone => format!("{issues} {exist} any more"),
        }
    }
}

/// [`Done`], as a list shows it.
#[derive(Template)]
#[template(path = "issues/results.html")]
pub struct Results {
    visit: Visit,
    groups: Vec<Group>,
}

/// The Issues with the same outcome.
struct Group {
    summary: String,
    /// Whether the Issues are shown before someone asks for them.
    is_open: bool,
    /// Their titles, with the page of each that still exists.
    issues: Vec<(String, Option<Link>)>,
}

impl HtmlSafe for Results {}

impl Results {
    pub async fn new(
        app: &App,
        visit: &Visit,
        member: &Member,
        projects: &[Project],
        done: &Done,
    ) -> Result<Self, Failure> {
        let ids = done.outcomes.iter().map(|(_, id)| *id).collect();
        let named = app.issues.named(projects, ids).await?;
        let link = |id: i64| {
            let issue = named.iter().find(|named| named.id == id)?;
            let mut projects = projects.iter();
            let project = projects.find(|project| project.id == issue.project_id)?;
            let page = project.address(&format!("issues/{id}"));
            Some(app.links.in_organisation(&member.organisation, &page))
        };
        let groups = OUTCOMES.into_iter().filter_map(|(outcome, _)| {
            let issues = done.outcomes.iter().filter(|(it, _)| *it == outcome);
            let issues = issues.map(|(_, id)| (title(&named, *id), link(*id)));
            let issues: Vec<_> = issues.collect();
            (!issues.is_empty()).then(|| Group {
                summary: done.summary(outcome, issues.len()),
                is_open: outcome != Outcome::Changed,
                issues,
            })
        });
        Ok(Self {
            visit: visit.clone(),
            groups: groups.collect(),
        })
    }
}

pub async fn act_on_any(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(sent): Form<Vec<(String, String)>>,
) -> Result<Response, Failure> {
    act(&app, &visit, &member, None, sent).await
}

pub async fn act_on_those_of_project(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(sent): Form<Vec<(String, String)>>,
) -> Result<Response, Failure> {
    act(&app, &visit, &member, Some(&open), sent).await
}

/// Does what the form says with each Issue that is selected, and leads back to the same place in the list, which says
/// what came of each. If there is a mistake in the form, it changes nothing, and shows the form again.
async fn act(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: Option<&OpenProject>,
    sent: Vec<(String, String)>,
) -> Result<Response, Failure> {
    let mut selected = Vec::<Selected>::new();
    for (_, value) in sent.iter().filter(|(name, _)| name == ISSUE) {
        let one: Selected = value.parse()?;
        if selected.iter().all(|it| it.id != one.id) {
            selected.push(one);
        }
    }
    let listed = sent.iter().find(|(name, _)| name == LISTED);
    let listed = listed.map_or("", |(_, ids)| ids).split(' ');
    let listed: Vec<i64> = listed.filter_map(|id| id.parse().ok()).collect();
    let fields = MapDeserializer::<_, Error>::new(sent.into_iter());
    let fields = Fields::deserialize(fields).map_err(|_| Failure::NotFound)?;
    let asked = fields.asked.plain();

    let problem = match selected.len() {
        0 => Some("Select at least one Issue.".to_owned()),
        1..=MOST_TOGETHER => None,
        count => Some(format!(
            "Select at most {MOST_TOGETHER} Issues. Now it is {count}."
        )),
    };
    if fields.action == ASK {
        let problem = problem.unwrap_or_else(|| "Press the button for what to do.".to_owned());
        let again = Again {
            selected,
            problem: Some(problem),
            fields,
            refused: None,
        };
        return again.draw(app, visit, member, open, &asked).await;
    }
    let action = fields.action(app.clock.now()).ok_or(Failure::NotFound)?;
    // A Release belongs to one Project, so this is only for a single Issue.
    if let Ok(Action::ResolveIn(_)) = action {
        return Err(Failure::NotFound);
    }
    let action = match (action, problem) {
        (Ok(action), None) => action,
        (action, problem) => {
            let again = Again {
                selected,
                problem,
                fields,
                refused: action.err(),
            };
            return again.draw(app, visit, member, open, &asked).await;
        }
    };
    let are_kept = asked.keeps(action)?;
    let ids: Vec<_> = selected.iter().map(|it| it.id).collect();
    let mut address = asked.address(&list::page_of(open));
    if let Some(row) = place_after(&listed, &ids, are_kept) {
        address = format!("{address}#{}", row_with(row));
    }

    let projects = match open {
        Some(open) => vec![open.project.clone()],
        None => app.projects.all(&member.organisation).await?,
    };
    let seen = selected.iter().map(|it| (it.id, it.revision)).collect();
    let acting = app.issues.act_on_many(&projects, seen, action, member);
    let outcomes = acting.await?.into_iter().zip(ids).collect();
    let done = Done {
        action: fields.action,
        outcomes,
    };
    let mut response = app.redirect_in(&member.organisation, &address);
    done.keep(visit, &mut response);
    Ok(response)
}
