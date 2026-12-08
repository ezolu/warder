use askama::Template;
use axum::response::Response;

use super::{
    failure::Failure,
    frames::{self, Section},
    visit::Visit,
};
use crate::people::Member;

#[derive(Template)]
#[template(path = "dashboard.html")]
struct Dashboard<'a> {
    organisation: &'a str,
}

pub async fn page(visit: Visit, member: Member) -> Result<Response, Failure> {
    let middle = Dashboard {
        organisation: &member.organisation.name,
    };
    frames::signed_in(
        &visit,
        &member,
        Some(Section::Dashboard),
        "Dashboard",
        &middle,
    )
}
