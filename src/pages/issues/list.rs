//! The Issues of one Project or of all, and the search for them.

use askama::Template;
use axum::{
    Form,
    extract::{Query, State as Extracted},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use jiff::Timestamp;
use serde::Deserialize;
use url::form_urlencoded;

use super::{
    acting::{Actions, BELOW, LIST, OF_ALL, OF_PROJECT, Refused},
    job::About,
    preview::Preview,
    selecting::{self, ASK, Again, Done, Results, Selecting},
};
use crate::{
    events::{
        self, Action, HOURS, Had, Hours, Issue, Label, Listed, Period, Position, Search, State,
        Wanted,
    },
    links::Link,
    pages::{
        App, allow_script, assets,
        bars::{most, readings},
        date,
        failure::Failure,
        field::{Field, focus_on_problem},
        frames::{self, Section},
        labels::PAGE,
        number,
        projects::OpenProject,
        visit::Visit,
    },
    people::Member,
    projects::Project,
};

/// The state in the address that asks for Issues in any. Without one, it is those that are open.
const ANY_STATE: &str = "all";

/// What someone asks of a list, as it was typed. All of it is in the address, so that a link shows the same to
/// others. An empty field is the same as none.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// The search.
    q: String,
    /// The name of a [`State`], or [`ANY_STATE`].
    state: String,
    environment: String,
    release: String,
    /// The id of a Label.
    label: String,
    /// What the Issues had from `start` until `end`: empty, or one of [`HAD`]. The figures of the Dashboard lead here with
    /// it. The times are fixed, so that a list stays what its figure counted.
    had: String,
    start: String,
    end: String,
    /// The page has the Issues after this [`Position`].
    after: String,
    /// The id of the Issue that was chosen, which shows beside the list. Another list starts without one.
    preview: String,
    /// Whether all Issues of the page are selected: empty, or [`ALL`]. Another list starts without that, too.
    select: String,
}

/// Each with its name in the address, and how the list says it.
const HAD: [(&str, &str, Had); 3] = [
    ("new", "New Issues, first seen", Had::Start),
    (
        "regression",
        "Regressed Issues, with a Regression",
        Had::Regression,
    ),
    ("events", "Issues with Events", Had::Event),
];

/// What selects all Issues of a page.
const ALL: &str = "all";

impl Asked {
    fn state(&self) -> Result<Option<State>, Failure> {
        match self.state.as_str() {
            "" => Ok(Some(State::Open)),
            ANY_STATE => Ok(None),
            name => State::named(name).map(Some).ok_or(Failure::NotFound),
        }
    }

    fn after(&self) -> Result<Option<Position>, Failure> {
        let after = Some(&self.after).filter(|it| !it.is_empty());
        let after = after.map(|position| position.parse()).transpose();
        after.map_err(|()| Failure::NotFound)
    }

    fn label(&self) -> Result<Option<i64>, Failure> {
        let label = Some(&self.label).filter(|it| !it.is_empty());
        let label = label.map(|id| id.parse()).transpose();
        label.map_err(|_| Failure::NotFound)
    }

    fn had(&self) -> Result<Option<(Had, Period)>, Failure> {
        if self.had.is_empty() {
            return Ok(None);
        }
        let mut all = HAD.iter();
        let (.., had) = all
            .find(|(name, ..)| *name == self.had)
            .ok_or(Failure::NotFound)?;
        let time = |text: &str| events::time(&text.into()).ok_or(Failure::NotFound);
        let period = Period {
            start: time(&self.start)?,
            end: time(&self.end)?,
        };
        Ok(Some((*had, period)))
    }

    /// The first page of the same list, whenever the Issues had anything.
    fn of_any_time(&self) -> Self {
        Self {
            had: String::new(),
            start: String::new(),
            end: String::new(),
            ..self.first()
        }
    }

    fn preview(&self) -> Result<Option<i64>, Failure> {
        let preview = Some(&self.preview).filter(|it| !it.is_empty());
        let preview = preview.map(|id| id.parse()).transpose();
        preview.map_err(|_| Failure::NotFound)
    }

    pub fn selects_all(&self) -> Result<bool, Failure> {
        match self.select.as_str() {
            "" => Ok(false),
            ALL => Ok(true),
            _ => Err(Failure::NotFound),
        }
    }

    /// Whether the list still has an Issue that `action` has changed.
    pub fn keeps(&self, action: Action) -> Result<bool, Failure> {
        let state = self.state()?;
        Ok(state.is_none_or(|state| state == action.leads_to()))
    }

    /// Whether the list still has an Issue that the Label with the id `label` was taken off.
    pub fn keeps_without(&self, label: i64) -> Result<bool, Failure> {
        Ok(self.label()? != Some(label))
    }

    /// The same page of the same list with a preview of the Issue with the id `id`.
    pub fn with_preview(&self, id: i64) -> Self {
        Self {
            preview: id.to_string(),
            ..self.plain()
        }
    }

    /// The same page of the same list with nothing chosen in it.
    pub fn plain(&self) -> Self {
        Self {
            preview: String::new(),
            select: String::new(),
            ..self.clone()
        }
    }

    fn with_all_selected(&self) -> Self {
        Self {
            select: ALL.to_owned(),
            ..self.plain()
        }
    }

    /// The first page of the same list, with Issues in this state.
    fn in_state(&self, state: Option<State>) -> Self {
        let state = match state {
            Some(State::Open) => "",
            Some(state) => state.name(),
            None => ANY_STATE,
        };
        Self {
            state: state.to_owned(),
            ..self.first()
        }
    }

    fn first(&self) -> Self {
        Self {
            after: String::new(),
            ..self.plain()
        }
    }

    fn next(&self, position: &Position) -> Self {
        Self {
            after: position.to_string(),
            ..self.plain()
        }
    }

    /// Whether it asks for something that an Event must have.
    fn is_search(&self) -> bool {
        [&self.q, &self.environment, &self.release]
            .iter()
            .any(|it| !it.trim().is_empty())
    }

    /// The address of `page` with all this in it.
    pub fn address(&self, page: &str) -> String {
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.extend_pairs(self.fields());
        match query.finish().as_str() {
            "" => page.to_owned(),
            query => format!("{page}?{query}"),
        }
    }

    /// Those that are not empty, by their names in the address.
    pub fn fields(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let fields = [
            ("q", self.q.trim()),
            ("state", &self.state),
            ("environment", self.environment.trim()),
            ("release", self.release.trim()),
            ("label", &self.label),
            ("had", &self.had),
            ("start", &self.start),
            ("end", &self.end),
            ("after", &self.after),
            ("preview", &self.preview),
            ("select", &self.select),
        ];
        fields.into_iter().filter(|(_, value)| !value.is_empty())
    }
}

#[derive(Template)]
#[template(path = "issues/list.html")]
struct List<'a> {
    visit: &'a Visit,
    member: &'a Member,
    title: &'a str,
    /// `None` if the list has those of all Projects.
    project: Option<&'a Project>,
    /// Those that the list can have Issues of.
    projects: &'a [Project],
    asked: &'a Asked,
    /// The address of this page without what is asked.
    page: &'a str,
    state: Option<State>,
    fields: [Field<'a>; 3],
    /// Those to filter by, and the id of the one that is chosen, which may be deleted.
    labels: &'a [Label],
    label: Option<i64>,
    /// What the Issues had and when, in words.
    had: Option<String>,
    /// `None` if the search has a mistake.
    listed: Option<&'a Listed>,
    preview: Option<&'a Preview>,
    /// `None` if there is nothing to select, or the Member may only read.
    selecting: Option<&'a Selecting>,
    /// What came of the Issues that someone has just acted on.
    results: Option<&'a Results>,
    script: Link,
    /// The keyboard shortcuts.
    keys: Link,
}

/// What the template uses.
impl List<'_> {
    fn to(&self, address: &str) -> Link {
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, address)
    }

    /// The choices of a state, each with its link and whether it is this one.
    fn states(&self) -> impl Iterator<Item = (&'static str, Link, bool)> {
        let states = State::ALL.map(Some).into_iter().chain([None]);
        states.map(|state| {
            let link = self.to(&self.asked.in_state(state).address(self.page));
            (state.map_or("All", State::shown), link, state == self.state)
        })
    }

    fn any_time(&self) -> Link {
        self.to(&self.asked.of_any_time().address(self.page))
    }

    /// Whether the list is filtered by `label`.
    fn is_label(&self, label: &Label) -> bool {
        self.label == Some(label.id)
    }

    /// Whether the Label that the list is filtered by does not exist.
    fn is_label_gone(&self) -> bool {
        self.label.is_some() && !self.labels.iter().any(|label| self.is_label(label))
    }

    /// The preview of `issue` beside this list. If the page has to be loaded for it, it opens at the same row.
    fn choose(&self, issue: &Issue) -> Link {
        let chosen = self.asked.with_preview(issue.id).address(self.page);
        self.to(&format!("{chosen}#{}", row_of(issue)))
    }

    /// This page with all its Issues selected, or with none if they are.
    fn select(&self) -> Link {
        let other = match self.asked.select.is_empty() {
            true => self.asked.with_all_selected(),
            false => self.asked.plain(),
        };
        self.to(&format!("{}#select", other.address(self.page)))
    }

    fn is_chosen(&self, issue: &Issue) -> bool {
        self.preview.is_some_and(|it| it.issue.id == issue.id)
    }

    fn project_name(&self, issue: &Issue) -> &str {
        project_of(self.projects, issue).map_or("", |project| &project.name)
    }
}

/// The id of the row of `issue` in the page.
fn row_of(issue: &Issue) -> String {
    row_with(issue.id)
}

/// Which row of a list to come back to once someone has acted on the Issues with the ids `acted`. It is the last of
/// those if the list keeps them, and otherwise the one below it, or else above. `listed` are the ids in the list as they
/// saw it.
pub fn place_after(listed: &[i64], acted: &[i64], are_kept: bool) -> Option<i64> {
    let last = listed.iter().rposition(|id| acted.contains(id))?;
    let (above, below) = (&listed[..last], &listed[last + 1..]);
    let others = below.iter().chain(above.iter().rev());
    match are_kept {
        true => Some(listed[last]),
        false => others.copied().find(|id| !acted.contains(id)),
    }
}

pub fn row_with(id: i64) -> String {
    format!("issue-{id}")
}

fn project_of<'a>(projects: &'a [Project], issue: &Issue) -> Option<&'a Project> {
    let mut projects = projects.iter();
    projects.find(|project| project.id == issue.project_id)
}

/// What templates use.
impl State {
    pub fn shown(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Resolved => "Resolved",
            Self::Muted => "Muted",
        }
    }
}

fn issue_period(issue: &Issue) -> Period {
    Period::last_hours(HOURS as i64, issue.last_seen_at).expect("an Issue has 24 hours")
}

impl Hours {
    fn counts(&self) -> [i64; HOURS] {
        self.0.map(i64::from)
    }

    /// The same in words.
    pub(super) fn described(&self) -> String {
        let counts = self.counts();
        let all = counts.iter().sum::<i64>();
        let most = most(&counts);
        format!(
            "{} in all, at most {} in an hour",
            number(all),
            number(most)
        )
    }
}

pub async fn of_project(
    Extracted(app): Extracted<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Query(asked): Query<Asked>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let said = Done::of(&headers).map_or(Said::Nothing, Said::Done);
    draw(&app, &visit, &member, Some(&open), &asked, said).await
}

pub async fn all(
    Extracted(app): Extracted<App>,
    visit: Visit,
    member: Member,
    Query(asked): Query<Asked>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let said = Done::of(&headers).map_or(Said::Nothing, Said::Done);
    draw(&app, &visit, &member, None, &asked, said).await
}

/// Puts what was typed into the address.
pub async fn search(
    Extracted(app): Extracted<App>,
    member: Member,
    open: OpenProject,
    Form(asked): Form<Asked>,
) -> Response {
    let address = asked.address(&page_of(Some(&open)));
    app.redirect_in(&member.organisation, &address)
}

pub async fn search_all(
    Extracted(app): Extracted<App>,
    member: Member,
    Form(asked): Form<Asked>,
) -> Response {
    let address = asked.address(&page_of(None));
    app.redirect_in(&member.organisation, &address)
}

/// The address of the Issues of one Project or of all, without what is asked.
pub fn page_of(open: Option<&OpenProject>) -> String {
    let of_project = open.map(|open| open.project.address("issues"));
    of_project.unwrap_or_else(|| "/issues".to_owned())
}

/// The address of the Issues of `project` that `q` finds, in whatever state.
pub fn of_search(project: &Project, q: &str) -> String {
    let asked = Asked {
        q: q.to_owned(),
        state: ANY_STATE.to_owned(),
        ..Asked::default()
    };
    asked.address(&project.address("issues"))
}

/// The address of the Issues of all Projects that have `label`, in whatever state.
pub fn of_label(label: &Label) -> String {
    let asked = Asked {
        label: label.id.to_string(),
        state: ANY_STATE.to_owned(),
        ..Asked::default()
    };
    asked.address(&page_of(None))
}

/// The address of the Issues of `project`, or of all, that had `had` in `period`, in whatever state.
pub fn of_figure(project: Option<&Project>, had: Had, period: Period) -> String {
    let mut all = HAD.iter();
    let name = all.find(|(.., it)| *it == had).map(|(name, ..)| *name);
    let time = |time: Timestamp| time.strftime("%Y-%m-%dT%H:%M").to_string();
    let asked = Asked {
        state: ANY_STATE.to_owned(),
        had: name.unwrap_or_default().to_owned(),
        start: time(period.start),
        end: time(period.end),
        ..Asked::default()
    };
    let of_project = project.map(|project| project.address("issues"));
    asked.address(&of_project.unwrap_or_else(|| page_of(None)))
}

/// In words that start a sentence.
fn in_words((had, period): (Had, Period)) -> String {
    let mut all = HAD.iter();
    let shown = all.find(|(.., it)| *it == had).map(|(_, shown, _)| *shown);
    let (start, end) = (date(&period.start), date(&period.end));
    format!("{} from {start} to {end}", shown.unwrap_or_default())
}

/// What a list says about what someone has just done there.
pub enum Said<'a> {
    Nothing,
    /// Why what they wanted to do with the Issue in the preview was not done.
    Refused(&'a Refused),
    /// Why nothing was done with those that they selected.
    Again(&'a Again),
    Done(Done),
}

pub async fn draw(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: Option<&OpenProject>,
    asked: &Asked,
    said: Said<'_>,
) -> Result<Response, Failure> {
    let project = open.map(|open| &open.project);
    let projects = match project {
        Some(project) => vec![project.clone()],
        None => app.projects.all(&member.organisation).await?,
    };
    let (title, section) = match open {
        Some(open) => (
            format!("{} Issues", open.project.name),
            Section::ProjectIssues(open),
        ),
        None => ("All Issues".to_owned(), Section::Issues),
    };
    let (state, label, after) = (asked.state()?, asked.label()?, asked.after()?);
    let had = asked.had()?;
    let labels = app.issues.labels(&member.organisation).await?;
    let names = app.issues.names(&projects).await?;
    let mut problem = None;
    let mut listed = None;
    match Search::parse(&asked.q) {
        Err(mistake) => problem = Some(mistake.0),
        Ok(mut search) => {
            // Each Event that has one has a Tag with it, too.
            for (key, name) in [
                ("environment", asked.environment.trim()),
                ("release", asked.release.trim()),
            ] {
                if !name.is_empty() {
                    search = search.with_tag(key, name);
                }
            }
            let wanted = Wanted {
                state,
                label,
                had,
                search,
                after,
            };
            listed = Some(app.issues.list(&projects, wanted).await?);
        }
    }
    let page = page_of(open);
    let issues = listed.as_ref().map_or(&[][..], |listed| &listed.issues);
    let ids: Vec<_> = issues.iter().map(|issue| issue.id).collect();
    let preview = match asked.preview()?.filter(|_| listed.is_some()) {
        Some(id) => {
            let around = Around {
                projects: &projects,
                of: if open.is_some() { OF_PROJECT } else { OF_ALL },
                asked,
                page: &page,
                below: place_after(&ids, &[id], false),
                refused: match said {
                    Said::Refused(refused) => Some(refused),
                    _ => None,
                },
            };
            Some(preview(app, visit, member, id, &around).await?)
        }
        None => None,
    };
    let results = match &said {
        Said::Done(done) => Some(Results::new(app, visit, member, &projects, done).await?),
        _ => None,
    };
    let is_archived = project.is_some_and(|project| project.archived.is_some());
    let selecting = match member.works_issues() && !is_archived {
        true => {
            let again = match said {
                Said::Again(again) => Some(again),
                _ => None,
            };
            let to = selecting::address(&page);
            let to = visit.links.in_organisation(&member.organisation, &to);
            Selecting::new(app, visit, &projects, asked, to, ids, again).await?
        }
        false => None,
    };
    let middle = List {
        visit,
        member,
        title: &title,
        project,
        projects: &projects,
        asked,
        page: &page,
        state,
        fields: focus_on_problem([
            Field::new("Search", "q", "search", "off")
                .value(&asked.q)
                .optional("timeout region:eu")
                .problem(problem.as_deref()),
            Field::new("Environment", "environment", "text", "off")
                .value(&asked.environment)
                .optional("Any")
                .offers(&names.environments),
            Field::new("Release", "release", "text", "off")
                .value(&asked.release)
                .optional("Any")
                .offers(&names.releases),
        ]),
        labels: &labels,
        label,
        had: had.map(in_words),
        listed: listed.as_ref(),
        preview: preview.as_ref(),
        selecting: selecting.as_ref(),
        results: results.as_ref(),
        script: visit.links.of_installation(assets::address("preview.js")),
        keys: visit.links.of_installation(assets::address("keys.js")),
    };
    let name = preview.as_ref().map_or(&title, |it| &it.issue.title);
    let mut drawn = frames::signed_in(visit, member, Some(section), name, &middle)?;
    if listed.is_some() {
        allow_script(&mut drawn);
    }
    if results.is_some() {
        Done::forget(visit, &mut drawn);
    }
    Ok(match listed {
        Some(_) => drawn,
        None => (StatusCode::UNPROCESSABLE_ENTITY, drawn).into_response(),
    })
}

/// The list that a preview stands beside.
struct Around<'a> {
    projects: &'a [Project],
    /// [`OF_PROJECT`] or [`OF_ALL`].
    of: &'static str,
    asked: &'a Asked,
    /// Its address without what is asked.
    page: &'a str,
    /// The id of the Issue that takes the place of this one if it leaves the list.
    below: Option<i64>,
    refused: Option<&'a Refused>,
}

/// The preview of the Issue with the id `id`.
async fn preview(
    app: &App,
    visit: &Visit,
    member: &Member,
    id: i64,
    around: &Around<'_>,
) -> Result<Preview, Failure> {
    let &Around {
        projects,
        asked,
        page,
        ..
    } = around;
    let found = app.issues.find(projects, id, None).await?;
    let found = found.ok_or(Failure::NotFound)?;
    let (issue, _) = &found;
    let project = project_of(projects, issue).ok_or(Failure::NotFound)?;
    // With these, whoever acts on it comes back to the same list.
    let fields = [(LIST, around.of)].into_iter().chain(asked.fields());
    let fields = fields.map(|(name, value)| (name, value.to_owned()));
    let fields = fields.chain(around.below.map(|id| (BELOW, id.to_string())));
    let actions = Actions::new(
        app,
        visit,
        member,
        project,
        issue,
        fields.collect(),
        around.refused,
    );
    let actions = actions.await?;
    let list = asked.plain().address(page);
    let to = |address: &str| app.links.in_organisation(&member.organisation, address);
    let close = to(&format!("{list}#{}", row_of(issue)));
    let page = to(&project.address(&format!("issues/{id}")));
    let about = About::new("h3", visit, member, project, issue);
    let project = project.name.clone();
    let preview = Preview::new(visit, found, project, (actions, about), page, close);
    Ok(preview)
}
