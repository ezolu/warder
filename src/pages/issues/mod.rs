//! The lists of Issues, and one Issue with one of its Events and its history.

pub mod acting;
mod breakdown;
mod carried;
mod job;
pub mod labels;
pub mod list;
mod preview;
pub mod selecting;

use std::slice;

use askama::Template;
use axum::{
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use self::{
    acting::{Actions, Refused},
    breakdown::Beside,
    carried::Carried,
    job::About,
};

use super::{
    App, date,
    failure::Failure,
    frames::{self, Section},
    logs::trace::Beside as LogsBeside,
    number,
    projects::{IssueId, OpenEventId, OpenProject},
    visit::Visit,
};
use crate::{
    cron_monitors::Judgement,
    events::{
        End, Entry, EventId, Happening, History, Issue, Mute, OpenEvent, Status, Steps, Unwatched,
        Volume,
    },
    links::Link,
    people::{Member, hex},
    projects::Project,
};

#[derive(Template)]
#[template(path = "issues/issue.html")]
struct OneIssue<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    issue: &'a Issue,
    actions: &'a Actions,
    /// `None` if the Issue is about Events.
    about: Option<&'a About>,
    history: &'a History,
    open: Option<&'a OpenEvent>,
    /// `None` if the payload of the Event cannot be read.
    carried: Option<&'a Carried>,
    asked: &'a Asked,
    /// `None` if no Event had a Tag.
    breakdown: Option<&'a Beside<'a>>,
    /// Whether the address is that of the Issue, which shows whatever Event is the latest.
    is_latest: bool,
}

/// What can be asked of the page of an Issue.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// Which frames of the stack traces to show: empty for all, or [`OWN`].
    frames: String,
    /// Where the part of the history ended that comes after the one to show. Empty for the last.
    before: String,
}

/// Closes what the template leaves open for the Logs of an Event with a trace.
const END_OF_LOGS: &str = "\n</section>\n</div>\n";

/// Only those of the application's own code.
const OWN: &str = "own";

impl Asked {
    fn only_own(&self) -> Result<bool, Failure> {
        match self.frames.as_str() {
            "" => Ok(false),
            OWN => Ok(true),
            _ => Err(Failure::NotFound),
        }
    }

    fn before(&self) -> Result<Option<i64>, Failure> {
        let before = Some(&self.before).filter(|it| !it.is_empty());
        let before = before.map(|id| id.parse()).transpose();
        before.map_err(|_| Failure::NotFound)
    }
}

/// What the template uses.
impl OneIssue<'_> {
    /// Whether the Event that is shown has one.
    fn has_trace(&self) -> bool {
        self.open.is_some_and(|open| open.event.trace_id.is_some())
    }

    fn count(&self, count: &usize) -> String {
        number(i64::try_from(*count).unwrap_or(i64::MAX))
    }

    /// The Event with the id `event`, with the same frames.
    fn event_link(&self, event: &str) -> Link {
        self.link(&format!("/events/{event}{}", query(&self.asked.frames)))
    }

    /// The same page with other frames.
    fn frames_link(&self, event: &str, frames: &str) -> Link {
        let event = match self.is_latest {
            true => String::new(),
            false => format!("/events/{event}"),
        };
        self.link(&format!("{event}{}#stack", query(frames)))
    }

    /// The page of the Issue with the part of its history that comes before `rest`, or else the last one.
    fn history_link(&self, rest: Option<&i64>) -> Link {
        let before = rest.map_or(String::new(), |rest| format!("?before={rest}"));
        self.link(&format!("{before}#history"))
    }

    fn payload_link(&self, event: &str) -> Link {
        self.link(&format!("/events/{event}/payload"))
    }

    /// An address below that of the Issue.
    fn link(&self, below: &str) -> Link {
        let page = format!("issues/{}{below}", self.issue.id);
        let address = self.project.address(&page);
        let organisation = &self.member.organisation;
        self.visit.links.in_organisation(organisation, &address)
    }
}

/// The part of an address that asks for `frames`, which must be one that [`Asked::only_own`] knows.
fn query(frames: &str) -> String {
    match frames {
        "" => String::new(),
        _ => format!("?frames={frames}"),
    }
}

impl Steps {
    fn named(&self) -> [(&'static str, &Option<String>); 4] {
        [
            ("First", &self.first),
            ("Older", &self.older),
            ("Newer", &self.newer),
            ("Latest", &self.latest),
        ]
    }
}

/// How much of the name of a Release is shown where there can be many, in characters.
const LONGEST_RELEASE: usize = 200;

/// The name of a Release, cut if it is long.
fn short(name: &str) -> String {
    match name.char_indices().nth(LONGEST_RELEASE) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name.to_owned(),
    }
}

/// What the template uses.
impl Entry {
    /// `issue` is the one whose history this is in.
    fn what(&self, issue: &Issue) -> String {
        let what = match self.happening {
            Happening::New => "New Issue",
            Happening::Regression => "Regression",
            Happening::Resolved | Happening::ResolvedUnwatched(_) => "Resolved",
            Happening::AwaitsRelease => "Set to be resolved in the next Release",
            Happening::Opened => "Opened again",
            Happening::Muted => {
                return match self.mute {
                    Some(Mute::Until(time)) => format!("Muted until {}", date(&time)),
                    Some(Mute::UntilVolume(volume)) => {
                        format!(
                            "Muted until {}",
                            volume.in_words(issue.job.is_some(), false)
                        )
                    }
                    Some(Mute::Forever) | None => "Muted forever".to_owned(),
                };
            }
            Happening::MuteEnded(_) => "Mute ended",
            Happening::LabelAdded => return self.about_label("added"),
            Happening::LabelRemoved => return self.about_label("removed"),
            Happening::LabelDeleted => return self.about_label("deleted"),
        };
        what.to_owned()
    }

    fn about_label(&self, what: &str) -> String {
        format!(
            "Label “{}” {what}",
            self.label.as_deref().unwrap_or_default()
        )
    }

    /// Why a Mute ended, unless someone just wanted it to.
    fn about_end(&self, issue: &Issue) -> Option<String> {
        match (self.happening, self.mute) {
            (Happening::MuteEnded(End::Resolved), _) => Some("The Issue was resolved".to_owned()),
            (Happening::MuteEnded(End::Time), _) => Some("Its time had come".to_owned()),
            (Happening::MuteEnded(End::Volume), Some(Mute::UntilVolume(volume))) => {
                Some(volume.in_words(issue.job.is_some(), true))
            }
            _ => None,
        }
    }

    /// Whether Warder itself resolved the Issue, because of the job that it is about.
    fn is_by_warder(&self) -> bool {
        match self.happening {
            Happening::Resolved => self.judgement.is_some(),
            Happening::ResolvedUnwatched(_) => self.member.is_none(),
            _ => false,
        }
    }

    /// Why nothing is expected of that job, if the Issue was resolved because of that.
    fn about_job(&self) -> Option<&'static str> {
        match self.happening {
            Happening::ResolvedUnwatched(Unwatched::Stopped) => {
                Some("Its runs are not expected for now")
            }
            Happening::ResolvedUnwatched(Unwatched::Deleted) => {
                Some("Its Cron Monitor was deleted")
            }
            _ => None,
        }
    }

    /// What was found out about a run of that job. Why a Mute ended is said already.
    fn about_run(&self) -> Option<&'static str> {
        match self.happening {
            Happening::MuteEnded(_) => None,
            _ => self.judgement.map(Judgement::in_words),
        }
    }

    /// What the Release has to do with it.
    fn about_release(&self) -> Option<String> {
        let name = short(self.release.as_ref()?);
        Some(match (self.happening, &self.member) {
            (Happening::Resolved, None) => format!("Release {name} was the next one"),
            (Happening::Resolved, Some(_)) => format!("Fixed in Release {name}"),
            _ => format!("From Release {name}"),
        })
    }
}

impl Judgement {
    fn in_words(self) -> &'static str {
        match self {
            Self::Missed => "A run was missed",
            Self::TooLong => "A run took too long",
            Self::Failed => "A run failed",
            Self::Succeeded => "The job is well again",
        }
    }
}

impl Volume {
    /// "100 Events arrive within 1 hour", or "5 runs fail within 1 hour" for an Issue that is about a job.
    fn in_words(&self, is_about_job: bool, is_past: bool) -> String {
        let (one, more, verbs) = match is_about_job {
            false => ("Event", "Events", ["arrives", "arrive", "arrived"]),
            true => ("run", "runs", ["fails", "fail", "failed"]),
        };
        let [does, do_, did] = verbs;
        let happened = match self.events {
            1 => format!("1 {one} {}", if is_past { did } else { does }),
            events => {
                let verb = if is_past { did } else { do_ };
                format!("{} {more} {verb}", number(events))
            }
        };
        format!("{happened} within {}", span(&self.seconds))
    }
}

/// So many seconds, in words.
fn span(seconds: &i64) -> String {
    let units = [(24 * 60 * 60, "day"), (60 * 60, "hour"), (60, "minute")];
    let unit = units.into_iter().find(|(unit, _)| seconds % unit == 0);
    let (count, unit) = unit.map_or((*seconds, "second"), |(length, unit)| {
        (seconds / length, unit)
    });
    match count {
        1 => format!("1 {unit}"),
        count => format!("{count} {unit}s"),
    }
}

/// What templates use.
impl Issue {
    fn awaits_release(&self) -> bool {
        self.status == Status::AwaitsRelease
    }

    /// How many Events it has, or failures.
    fn events(&self) -> String {
        match (self.event_count, &self.job) {
            (1, None) => "1 Event".to_owned(),
            (count, None) => format!("{count} Events"),
            (1, Some(_)) => "1 failure".to_owned(),
            (count, Some(_)) => format!("{count} failures"),
        }
    }

    /// What its small chart shows, in words.
    fn hours_described(&self) -> String {
        let what = match self.job {
            Some(_) => "Failures",
            None => "Events",
        };
        let (last, hours) = (date(&self.last_seen_at), self.hours.described());
        format!("{what} in each of 24 hours, up to {last}: {hours}")
    }
}

pub async fn issue(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    IssueId(id): IssueId,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    show(&app, &visit, &member, &open, (id, None), &asked, None).await
}

pub async fn event(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    IssueId(id): IssueId,
    OpenEventId(event): OpenEventId,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    show(
        &app,
        &visit,
        &member,
        &open,
        (id, Some(event)),
        &asked,
        None,
    )
    .await
}

/// The page of an Issue, with its Event `event` or else the latest. `refused` says why what
/// someone wanted to do with the Issue was not done.
async fn show(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    (id, event): (i64, Option<EventId>),
    asked: &Asked,
    refused: Option<&Refused>,
) -> Result<Response, Failure> {
    let (only_own, before) = (asked.only_own()?, asked.before()?);
    let found = app
        .issues
        .find(slice::from_ref(&open.project), id, event)
        .await?;
    let (issue, found) = found.ok_or(Failure::NotFound)?;
    let carried = found.as_ref().and_then(|OpenEvent { event, .. }| {
        Carried::read(event.payload.as_ref()?, event.happened_at, only_own)
    });
    let mut fields = vec![("frames", asked.frames.clone())];
    if let Some(event) = event {
        fields.push(("event", hex(&event)));
    }
    let actions = Actions::new(app, visit, member, &open.project, &issue, fields, refused).await?;
    let history = app.issues.history(id, before).await?;
    let breakdown = app.issues.breakdown(id).await?;
    let breakdown = breakdown.and_then(|breakdown| {
        Beside::new(visit, &breakdown, |search| {
            let address = list::of_search(&open.project, search);
            visit.links.in_organisation(&member.organisation, &address)
        })
    });
    let about = About::new("h2", visit, member, &open.project, &issue);
    let middle = OneIssue {
        visit,
        member,
        project: &open.project,
        issue: &issue,
        actions: &actions,
        about: about.as_ref(),
        history: &history,
        open: found.as_ref(),
        carried: carried.as_ref(),
        asked,
        breakdown: breakdown.as_ref(),
        is_latest: event.is_none(),
    };
    let section = Some(Section::ProjectIssues(open));
    let title = &issue.title;
    let event = found.as_ref().map(|found| &found.event);
    let traced = event.and_then(|event| Some((event.trace_id?, event.happened_at)));
    match traced {
        None => frames::signed_in(visit, member, section, title, &middle),
        Some((trace, moment)) => {
            let logs = LogsBeside::new(app, visit, member, open, trace, moment)?;
            let last = async { logs.draw().await + END_OF_LOGS };
            frames::signed_in_with_last(visit, member, section, title, &middle, last)
        }
    }
}

/// What the SDK sent, byte for byte. It can hold anything, and is only ever JSON to a browser.
pub async fn payload(
    State(app): State<App>,
    open: OpenProject,
    IssueId(id): IssueId,
    OpenEventId(event): OpenEventId,
) -> Result<Response, Failure> {
    let found = app
        .issues
        .find(slice::from_ref(&open.project), id, Some(event))
        .await?;
    let found = found.and_then(|(_, found)| found?.event.payload);
    let payload = found.ok_or(Failure::NotFound)?;
    Ok(([(header::CONTENT_TYPE, "application/json")], payload).into_response())
}
