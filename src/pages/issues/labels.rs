//! The Labels of an Issue, on its page and in the preview beside a list, and the forms to add and remove them.

use askama::{Template, filters::HtmlSafe};
use axum::{Form, extract::State, response::Response};

use super::acting::{Back, Fields, Refused};
use crate::{
    events::{Issue, Label, Outcome},
    links::Link,
    pages::{
        App,
        failure::Failure,
        field::{Field, focus_on_problem},
        projects::{IssueId, LabelId, OpenProject},
        visit::Visit,
    },
    people::{LONGEST_NAME, Member},
    projects::{NameError, Project},
};

#[derive(Template)]
#[template(path = "issues/labels.html")]
pub struct Labels {
    visit: Visit,
    /// Each with where the form to remove it is sent to.
    labels: Vec<(Label, Link)>,
    /// `None` if the Member may only read.
    adding: Option<Adding>,
    /// What each form sends along, to come back to the same page.
    fields: Vec<(&'static str, String)>,
}

impl HtmlSafe for Labels {}

/// The form to add one.
struct Adding {
    to: Link,
    /// The names of those that the Issue does not have.
    offers: Vec<String>,
    typed: String,
    problem: Option<&'static str>,
}

impl Adding {
    fn name(&self) -> [Field<'_>; 1] {
        // The page can have another field with an id like its name.
        let field = Field::new("Label", "name", "text", "off")
            .id("label-name")
            .value(&self.typed)
            .longest(LONGEST_NAME)
            .offers(&self.offers)
            .help("Choose one that exists, or type the name of a new one.")
            .problem(self.problem);
        focus_on_problem([field])
    }
}

impl Labels {
    /// Whether it has none, and the Member may add none.
    pub(super) fn is_empty(&self) -> bool {
        self.labels.is_empty() && self.adding.is_none()
    }

    pub async fn new(
        app: &App,
        visit: &Visit,
        member: &Member,
        project: &Project,
        issue: &Issue,
        fields: &[(&'static str, String)],
        refused: Option<&Refused>,
    ) -> Result<Self, Failure> {
        let to = |below: &str| {
            let address = project.address(&format!("issues/{}/labels{below}", issue.id));
            visit.links.in_organisation(&member.organisation, &address)
        };
        let adding = match member.works_issues_of(project) {
            true => {
                let all = app.issues.labels(&member.organisation).await?;
                let others = all.into_iter().filter(|it| !issue.labels.contains(it));
                let (typed, problem) = match refused {
                    Some(Refused::Label { typed, problem }) => (typed.clone(), Some(*problem)),
                    _ => (String::new(), None),
                };
                Some(Adding {
                    to: to(""),
                    offers: others.map(|label| label.name).collect(),
                    typed,
                    problem,
                })
            }
            false => None,
        };
        let labels = issue.labels.iter();
        let labels = labels.map(|label| (label.clone(), to(&format!("/{}/remove", label.id))));
        Ok(Self {
            visit: visit.clone(),
            labels: labels.collect(),
            adding,
            fields: fields.to_vec(),
        })
    }
}

pub async fn add(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    IssueId(id): IssueId,
    Form(fields): Form<Fields>,
) -> Result<Response, Failure> {
    let back = Back::new(&fields, &open, id)?;
    let adding = app
        .issues
        .add_label(&open.project, id, &fields.name, &member);
    match adding.await {
        Ok(Outcome::Gone) => Err(Failure::NotFound),
        Ok(_) => Ok(back.lead(&app, &member, true)),
        Err(NameError::Problem(problem)) => {
            let typed = fields.name;
            let refused = Refused::Label { typed, problem };
            back.refuse(&app, &visit, &member, &refused).await
        }
        Err(NameError::Storage(error)) => Err(error.into()),
    }
}

pub async fn remove(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    IssueId(id): IssueId,
    LabelId(label): LabelId,
    Form(fields): Form<Fields>,
) -> Result<Response, Failure> {
    let back = Back::new(&fields, &open, id)?;
    let is_kept = back.list.keeps_without(label)?;
    let removing = app.issues.remove_label(&open.project, id, label, &member);
    match removing.await? {
        Outcome::Gone => Err(Failure::NotFound),
        _ => Ok(back.lead(&app, &member, is_kept)),
    }
}
