//! What a list shows of the Issue that was chosen in it: enough to decide what to do about it.

use askama::{Template, filters::HtmlSafe};

use super::{
    acting::Actions,
    carried::{Carried, Exception, Frame},
    job::About,
};
use crate::{
    events::{Event, Issue, OpenEvent},
    links::Link,
    pages::{date, visit::Visit},
};

/// How many frames of the stack trace it has, from the newest.
const FRAMES: usize = 5;

#[derive(Template)]
#[template(path = "issues/preview.html")]
pub struct Preview {
    visit: Visit,
    pub issue: Issue,
    project: String,
    actions: Actions,
    /// `None` if the Issue is about Events.
    about: Option<About>,
    /// The latest, or `None` if all are deleted.
    event: Option<Event>,
    /// `None` if the payload of the Event cannot be read.
    carried: Option<Carried>,
    /// The page of the Issue.
    page: Link,
    /// The list without this.
    close: Link,
}

impl HtmlSafe for Preview {}

impl Preview {
    /// `project` is the name of the one that the Issue belongs to.
    pub fn new(
        visit: &Visit,
        (issue, latest): (Issue, Option<OpenEvent>),
        project: String,
        (actions, about): (Actions, Option<About>),
        page: Link,
        close: Link,
    ) -> Self {
        let event = latest.map(|latest| latest.event);
        let carried = event
            .as_ref()
            .and_then(|event| Carried::read(event.payload.as_ref()?, event.happened_at, false));
        Self {
            visit: visit.clone(),
            issue,
            project,
            actions,
            about,
            event,
            carried,
            page,
            close,
        }
    }
}

/// What the template uses.
impl Exception {
    fn newest_frames(&self) -> &[Frame] {
        &self.frames[..self.frames.len().min(FRAMES)]
    }

    /// How many frames there are besides those.
    fn older_frames(&self) -> usize {
        self.left_out + self.frames.len().saturating_sub(FRAMES)
    }
}
