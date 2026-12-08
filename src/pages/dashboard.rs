use askama::Template;
use axum::{extract::State, response::Response};

use super::{
    App,
    failure::Failure,
    frames::{self, Section},
    projects::{self, FirstProject},
    visit::Visit,
};
use crate::people::Member;

#[derive(Template)]
#[template(path = "dashboard.html")]
struct Dashboard<'a> {
    organisation: &'a str,
    /// There if the Organisation has no Project.
    first_project: Option<FirstProject<'a>>,
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
) -> Result<Response, Failure> {
    let is_first = app.projects.all(&member.organisation).await?.is_empty();
    let middle = Dashboard {
        organisation: &member.organisation.name,
        first_project: is_first.then(|| projects::first(&visit, &member)),
    };
    frames::signed_in(
        &visit,
        &member,
        Some(Section::Dashboard),
        "Dashboard",
        &middle,
    )
}
