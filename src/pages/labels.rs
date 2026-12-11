//! The Labels of the Organisation. Every Member sees them, and whoever works on Issues can rename and delete them.
//! They are created on an Issue, in `issues/labels.rs`.

use askama::Template;
use axum::{
    Form,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    App,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames::{self, Section},
    issues::list,
    number,
    projects::LabelId,
    visit::Visit,
};
use crate::{
    events::{Label, Outcome},
    links::Link,
    people::{LONGEST_NAME, Member},
    projects::NameError,
};

/// The address of the page.
pub const PAGE: &str = "/labels";

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    name: String,
}

#[derive(Template)]
#[template(path = "labels.html")]
struct Labels<'a> {
    visit: &'a Visit,
    member: &'a Member,
    rows: Vec<Row<'a>>,
}

struct Row<'a> {
    label: Label,
    /// How many Issues of open Projects have it: "2 Issues".
    issues: String,
    is_used: bool,
    /// How many of Archived Projects, which keep it if it is deleted: "1 in an Archived Project".
    archived: Option<String>,
    /// The id of the field with its name.
    field: String,
    refused: Option<&'a Refused>,
}

/// A name that was typed and not saved, with what is wrong with it.
struct Refused {
    label: i64,
    typed: String,
    problem: &'static str,
}

/// What the template uses.
impl Row<'_> {
    fn name(&self) -> [Field<'_>; 1] {
        let typed = self.refused.map_or(&self.label.name, |it| &it.typed);
        let field = Field::new("Name", "name", "text", "off")
            .id(&self.field)
            .value(typed)
            .longest(LONGEST_NAME)
            .problem(self.refused.map(|it| it.problem));
        focus_on_problem([field])
    }
}

impl Labels<'_> {
    fn to(&self, address: &str) -> Link {
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, address)
    }

    fn rename(&self, label: &Label) -> Link {
        self.to(&format!("{PAGE}/{}", label.id))
    }

    fn delete(&self, label: &Label) -> Link {
        self.to(&format!("{PAGE}/{}/delete", label.id))
    }

    fn issues(&self, label: &Label) -> Link {
        self.to(&list::of_label(label))
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
) -> Result<Response, Failure> {
    draw(&app, &visit, &member, None).await
}

pub async fn rename(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    LabelId(label): LabelId,
    Form(Fields { name }): Form<Fields>,
) -> Result<Response, Failure> {
    let renaming = app.issues.rename_label(&member.organisation, label, &name);
    match renaming.await {
        Ok(Outcome::Gone) => Err(Failure::NotFound),
        Ok(_) => Ok(app.redirect_in(&member.organisation, PAGE)),
        Err(NameError::Problem(problem)) => {
            let refused = Refused {
                label,
                typed: name,
                problem,
            };
            let page = draw(&app, &visit, &member, Some(&refused)).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(NameError::Storage(error)) => Err(error.into()),
    }
}

pub async fn delete(
    State(app): State<App>,
    member: Member,
    LabelId(label): LabelId,
) -> Result<Response, Failure> {
    app.issues.delete_label(label, &member).await?;
    Ok(app.redirect_in(&member.organisation, PAGE))
}

async fn draw(
    app: &App,
    visit: &Visit,
    member: &Member,
    refused: Option<&Refused>,
) -> Result<Response, Failure> {
    let labels = app.issues.counted_labels(&member.organisation).await?;
    let rows = labels.into_iter().map(|counted| Row {
        is_used: counted.open > 0,
        issues: match counted.open {
            1 => "1 Issue".to_owned(),
            count => format!("{} Issues", number(count)),
        },
        archived: match counted.archived {
            0 => None,
            1 => Some("1 in an Archived Project".to_owned()),
            count => Some(format!("{} in Archived Projects", number(count))),
        },
        field: format!("name-{}", counted.label.id),
        refused: refused.filter(|it| it.label == counted.label.id),
        label: counted.label,
    });
    let middle = Labels {
        visit,
        member,
        rows: rows.collect(),
    };
    frames::signed_in(visit, member, Some(Section::Issues), "Labels", &middle)
}
