//! Self-health: whether Warder itself is well. It is the Operator's (ADR 0018): one of the Organisation's tabs in
//! Warder's own binary, and in the Operator area where there are many Organisations, which shows Projects by their ids.

use askama::Template;
use axum::{extract::State, response::Response};
use jiff::Timestamp;

use super::{
    App, date,
    failure::Failure,
    frames::{self, Markup, Section},
    number,
    organisation::{Tab, Tabs},
    settings::PAGE as SETTINGS,
    visit::{Area, Visit},
};
use crate::{
    health::{Attention, Report, State as Processing},
    links::Link,
    mailer::Trouble,
    people::Member,
};

/// The address of the page.
pub const PAGE: &str = "/organisation/self-health";

#[derive(Template)]
#[template(path = "organisation/self_health.html")]
struct SelfHealth<'a> {
    visit: &'a Visit,
    tabs: Tabs<'a>,
    report: Report,
    now: Timestamp,
    /// Whether Projects show by their ids, where there are many Organisations, and the Operator is not to see what
    /// each calls its own (ADR 0018).
    by_id: bool,
}

/// What the template uses.
impl SelfHealth<'_> {
    /// A Project that has the id `project` and is called `name`.
    fn named(&self, project: &i64, name: &str) -> String {
        match self.by_id {
            true => format!("Project {project}"),
            false => name.to_owned(),
        }
    }

    /// How processing gets on, in words.
    fn processing(&self) -> String {
        match self.report.state {
            Processing::UpToDate => "Up to date. Nothing waits.".to_owned(),
            Processing::Working => "Working through what waits.".to_owned(),
            Processing::WaitsForTheDisk { since } => format!(
                "Stuck since {}: storing fails because of the disk, and is tried again every 10 seconds. The \
                server's log says why.",
                date(&since)
            ),
            Processing::Stuck { since } => format!(
                "Stuck since {}: nothing has left the Backlog since then. The server's log may say why.",
                date(&since)
            ),
        }
    }

    /// What the Backlog holds, of what it may.
    fn backlog(&self) -> String {
        let [(check_ins, of_check_ins), (rest, of_rest)] = self.report.backlog;
        format!(
            "{} of {}, and {} of {} for Check-ins.",
            size(rest as u64),
            size(of_rest as u64),
            size(check_ins as u64),
            size(of_check_ins as u64)
        )
    }

    /// What was taken in the last minute.
    fn taken(&self) -> String {
        let taken = self.report.taken;
        format!(
            "{}, {} and {}.",
            amount(taken.events, ("Event", "Events")),
            amount(taken.logs, ("Log", "Logs")),
            amount(taken.check_ins, ("Check-in", "Check-ins"))
        )
    }

    /// What was set aside, in all.
    fn set_aside(&self) -> String {
        let set_aside = &self.report.set_aside;
        let envelopes = amount(set_aside.envelopes, ("envelope", "envelopes"));
        format!("{envelopes}, {} in all.", size(set_aside.bytes as u64))
    }

    /// The name of a Project, or its id once it is purged.
    fn project_name(&self, project: &i64) -> String {
        if self.by_id {
            return format!("Project {project}");
        }
        let name = self.report.names.get(project).cloned();
        name.unwrap_or_else(|| format!("Project {project}, which is gone"))
    }

    fn free_space(&self) -> String {
        match self.report.free_space {
            Some(free) => format!("{}.", size(free)),
            None => "The system does not say.".to_owned(),
        }
    }

    fn floor(&self) -> String {
        let floor = self.report.floor;
        let reached = match (floor.since, floor.last) {
            (Some(since), _) => format!(
                "Reached since {}: Events and Logs are refused, and Check-ins still taken.",
                date(&since)
            ),
            (None, Some(last)) => format!("Last reached {}.", date(&last)),
            (None, None) => "Not reached since Warder started.".to_owned(),
        };
        format!("{}. {reached}", size(self.report.free_space_floor))
    }

    fn cap(&self) -> String {
        let Some(cap) = self.report.log_disk_cap else {
            return "Off. Only age removes Logs.".to_owned();
        };
        let reached = match self.report.cap_reached_at {
            Some(at) => format!(
                "Last reached {}: the oldest days of Logs went before their Retention period.",
                date(&at)
            ),
            None => "Never reached.".to_owned(),
        };
        format!("{}. {reached}", size(cap))
    }

    fn memory(&self) -> String {
        match self.report.memory {
            Some(memory) => format!("{}.", size(memory)),
            None => "This system does not say. On Linux, this page shows it.".to_owned(),
        }
    }

    /// Why Notifications do not go out, each in a sentence.
    fn notifications(&self) -> Vec<String> {
        let report = &self.report;
        let mut held = Vec::new();
        if let Some(since) = report.muted_since {
            held.push(format!(
                "All Notifications are muted since {}. Nothing leaves this server.",
                date(&since)
            ));
        }
        if let Some(trouble) = report.email_off {
            held.push(match trouble {
                Trouble::Password => "Email is off: the mail server’s password was encrypted with another \
                    Installation key. Enter it again in Settings, or put the right key back and restart Warder."
                    .to_owned(),
                Trouble::Encryption => "Email is off: encrypted connections to the mail server cannot be \
                    prepared. The server’s log may say why."
                    .to_owned(),
            });
        } else if let Some(fails) = &report.notifications.mail_server {
            let until = fails
                .until
                .map_or(String::new(), |until| format!(" until {}", date(&until)));
            let times = amount(fails.failures, ("time", "times"));
            held.push(format!(
                "The mail server failed {times} in a row, so every Notification email waits{until}. The last \
                time: {}",
                fails.after.explained()
            ));
        }
        for (kind, until) in &report.notifications.providers {
            let until = match until {
                Some(until) if *until > self.now => format!("until {}", date(until)),
                _ => "until a Notification tests whether it still does".to_owned(),
            };
            held.push(format!(
                "{} limits what this server sends, so all of its Channels wait {until}.",
                kind.name()
            ));
        }
        held
    }

    /// How backups are taken and how the last ones went, each in a sentence.
    fn backups(&self) -> Vec<String> {
        let backups = &self.report.backups;
        let directory = backups.directory.display();
        let mut lines = vec![match backups.daily {
            true => format!("One is taken every day into {directory}, and kept there for 30 days."),
            false => format!(
                "None is taken every day, as something else takes them. warder backup takes one into {directory}."
            ),
        }];
        lines.push(match backups.status.succeeded_at {
            Some(at) => format!("The last was taken {}.", date(&at)),
            None => "None was taken on this server yet.".to_owned(),
        });
        if let Some((at, failure)) = &backups.status.failed {
            lines.push(format!(
                "The last one failed {}, and earlier ones were kept: {failure}.",
                date(at)
            ));
        }
        lines
    }

    fn attention(&self) -> &[Attention] {
        &self.report.attention
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
) -> Result<Response, Failure> {
    let middle = SelfHealth {
        visit: &visit,
        tabs: Tabs {
            visit: &visit,
            member: &member,
            is_operator: app.people.is_operator(&member),
            open: Some(Tab::SelfHealth),
        },
        report: app.health.report().await?,
        now: app.clock.now(),
        by_id: visit.area != Area::One,
    };
    let section = Some(Section::Organisation);
    frames::signed_in(&visit, &member, section, "Self-health", &middle)
}

/// The banner that an Operator sees on the Dashboard when something here needs attention.
#[derive(Template)]
#[template(path = "partials/health_warning.html")]
pub struct Warning {
    icon: Markup,
    attention: Vec<Attention>,
    link: Link,
}

impl askama::filters::HtmlSafe for Warning {}

/// The warning for `member`, if they are an Operator and something needs attention. Others are asked nothing.
pub async fn warning(
    app: &App,
    visit: &Visit,
    member: &Member,
) -> Result<Option<Warning>, Failure> {
    if !app.people.is_operator(member) {
        return Ok(None);
    }
    let attention = app.health.attention().await?;
    let link = app.links.of_installation(PAGE);
    Ok((!attention.is_empty()).then_some(Warning {
        icon: visit.icon_of_status("warning"),
        attention,
        link,
    }))
}

/// So many of something: "1 Event", "1,234 Events".
fn amount(count: i64, (one, more): (&str, &str)) -> String {
    let kind = if count == 1 { one } else { more };
    format!("{} {kind}", number(count))
}

/// So many bytes, as people read them: "512 bytes", "40 KB", "1.5 MB", "5 GB". A KB is 1,024 bytes, and so on.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return amount(bytes as i64, ("byte", "bytes"));
    }
    let mut shown = bytes as f64 / 1024.0;
    let mut unit = 0;
    while shown >= 1024.0 && unit < UNITS.len() - 1 {
        shown /= 1024.0;
        unit += 1;
    }
    let shown = format!("{shown:.1}");
    let shown = shown.trim_end_matches(".0");
    format!("{shown} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::size;

    #[test]
    fn sizes_are_shown_as_people_read_them() {
        for (bytes, shown) in [
            (0, "0 bytes"),
            (1, "1 byte"),
            (1023, "1,023 bytes"),
            (1024, "1 KB"),
            (1536, "1.5 KB"),
            (256 << 20, "256 MB"),
            (512 << 20, "512 MB"),
            (5 << 30, "5 GB"),
        ] {
            assert_eq!(size(bytes), shown, "{bytes}");
        }
    }
}
