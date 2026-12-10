//! The Alert rules on the Notifications tab, which say which Channels are told of what happens to a Project's Issues.

use askama::{Template, filters::HtmlSafe};
use axum::{Form, extract::State, response::Response};

use super::{News, Notifications, Switch, back, draw, found};
use crate::{
    links::Link,
    notifications::{AlertRule, Channel, Happenings, Saved, Settings},
    pages::{
        App,
        failure::Failure,
        field::Field,
        projects::{OpenProject, RuleId},
        visit::Visit,
    },
    people::{LONGEST_NAME, Member, name_problem},
};

/// What was chosen for an Alert rule.
#[derive(Default)]
pub(super) struct RuleTyped {
    name: String,
    happenings: Happenings,
    channels: Vec<i64>,
}

impl RuleTyped {
    /// What a new rule starts with, among `channels`: everything that can happen, and the Channel if there is only one,
    /// which a Project with one Channel probably wants.
    pub(super) fn new(channels: &[Channel]) -> Self {
        Self {
            happenings: Happenings {
                new_issues: true,
                regressions: true,
                ended_mutes: true,
            },
            channels: match channels {
                [only] => vec![only.id],
                _ => Vec::new(),
            },
            ..Self::default()
        }
    }

    /// From the fields of a form. A box that is ticked is sent as `on`.
    fn read(fields: &[(String, String)]) -> Self {
        let mut typed = Self::default();
        for (name, value) in fields {
            let is_on = value == "on";
            match name.as_str() {
                "name" => value.trim().clone_into(&mut typed.name),
                "new_issues" => typed.happenings.new_issues = is_on,
                "regressions" => typed.happenings.regressions = is_on,
                "ended_mutes" => typed.happenings.ended_mutes = is_on,
                other => {
                    let channel = other
                        .strip_prefix("channel-")
                        .and_then(|id| id.parse().ok());
                    if let Some(channel) = channel.filter(|_| is_on) {
                        typed.channels.push(channel);
                    }
                }
            }
        }
        typed
    }

    pub(super) fn of(rule: &AlertRule) -> Self {
        Self {
            name: rule.name.clone(),
            happenings: rule.happenings,
            channels: rule.channels.clone(),
        }
    }

    fn problems(&self) -> RuleProblems {
        RuleProblems {
            name: name_problem(&self.name),
            happenings: self.happenings.is_none().then_some(CHOOSE_HAPPENING),
            channels: self.channels.is_empty().then_some(CHOOSE_CHANNEL),
        }
    }

    fn settings(self) -> Settings {
        Settings {
            name: self.name,
            happenings: self.happenings,
            channels: self.channels,
        }
    }
}

const CHOOSE_HAPPENING: &str = "Choose at least one happening.";
const CHOOSE_CHANNEL: &str = "Choose at least one Channel.";

#[derive(Default, PartialEq)]
struct RuleProblems {
    name: Option<&'static str>,
    happenings: Option<&'static str>,
    channels: Option<&'static str>,
}

/// A form for a rule that was not accepted.
pub(super) struct RefusedRule {
    /// The rule that it was about, or `None` for a new one.
    rule: Option<i64>,
    typed: RuleTyped,
    problems: RuleProblems,
}

/// The fields of a rule.
#[derive(Template)]
#[template(path = "projects/rule_fields.html")]
pub(super) struct RuleFields<'a> {
    suffix: String,
    name_id: String,
    name_problem: Option<&'static str>,
    typed: &'a RuleTyped,
    happenings_problem: Option<&'static str>,
    channels_problem: Option<&'static str>,
    channels: &'a [Channel],
}

impl HtmlSafe for RuleFields<'_> {}

impl RuleFields<'_> {
    fn name(&self) -> Field<'_> {
        Field::new("Name", "name", "text", "off")
            .id(&self.name_id)
            .value(&self.typed.name)
            .longest(LONGEST_NAME)
            .problem(self.name_problem)
    }

    fn happenings(&self) -> [(&'static str, &'static str, bool); 3] {
        let chosen = self.typed.happenings;
        [
            ("new_issues", "New Issues", chosen.new_issues),
            ("regressions", "Regressions", chosen.regressions),
            ("ended_mutes", "Ended Mutes", chosen.ended_mutes),
        ]
    }
}

/// What the template uses about rules.
impl Notifications<'_> {
    pub(super) fn manage_rule(&self, rule: &AlertRule, action: &str) -> Link {
        self.to(&format!("alert-rules/{}/{action}", rule.id))
    }

    pub(super) fn refused_rule(&self, rule: Option<i64>) -> Option<&RefusedRule> {
        match &self.news {
            News::RefusedRule(refused) if refused.rule == rule => Some(refused),
            _ => None,
        }
    }

    pub(super) fn is_adding_rule(&self) -> bool {
        self.refused_rule(None).is_some()
    }

    pub(super) fn is_changing_rule(&self, rule: &AlertRule) -> bool {
        self.refused_rule(Some(rule.id)).is_some()
    }

    /// The fields for `rule`, or for a new one.
    pub(super) fn rule_fields<'a>(
        &'a self,
        rule: Option<&AlertRule>,
        typed: &'a RuleTyped,
    ) -> RuleFields<'a> {
        let id = rule.map(|rule| rule.id);
        let refused = self.refused_rule(id);
        let typed = refused.map_or(typed, |it| &it.typed);
        let problems = refused.map(|it| &it.problems);
        let suffix = id.map_or_else(String::new, |id| format!("-rule-{id}"));
        RuleFields {
            name_problem: problems.and_then(|it| it.name),
            typed,
            happenings_problem: problems.and_then(|it| it.happenings),
            channels_problem: problems.and_then(|it| it.channels),
            channels: &self.channels,
            name_id: format!("rule-name{suffix}"),
            suffix,
        }
    }

    /// Its Channels by name, as in "On call, Team chat".
    pub(super) fn channels_of(&self, rule: &AlertRule) -> String {
        let chosen = self
            .channels
            .iter()
            .filter(|it| rule.channels.contains(&it.id));
        let names: Vec<_> = chosen.map(|it| it.name.as_str()).collect();
        names.join(", ")
    }

    /// What it notifies about, as in "New Issues and Regressions".
    pub(super) fn happenings_of(rule: &AlertRule) -> String {
        let chosen = rule.happenings;
        let all = [
            (chosen.new_issues, "New Issues"),
            (chosen.regressions, "Regressions"),
            (chosen.ended_mutes, "ended Mutes"),
        ];
        let names: Vec<_> = all.iter().filter(|it| it.0).map(|it| it.1).collect();
        match names.split_last() {
            Some((last, [])) => (*last).to_owned(),
            Some((last, names)) => format!("{} and {last}", names.join(", ")),
            None => String::new(),
        }
    }
}

pub async fn add(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(fields): Form<Vec<(String, String)>>,
) -> Result<Response, Failure> {
    save(&app, &visit, &member, &open, None, RuleTyped::read(&fields)).await
}

pub async fn change(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    RuleId(rule): RuleId,
    Form(fields): Form<Vec<(String, String)>>,
) -> Result<Response, Failure> {
    let typed = RuleTyped::read(&fields);
    save(&app, &visit, &member, &open, Some(rule), typed).await
}

/// Adds a rule if `rule` is `None`, and changes it if not.
async fn save(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    rule: Option<i64>,
    mut typed: RuleTyped,
) -> Result<Response, Failure> {
    let mut problems = typed.problems();
    if problems == RuleProblems::default() {
        let (channels, project) = (&app.channels, &open.project);
        let settings = typed.settings();
        let saved = match rule {
            None => channels.add_rule(member, project, settings).await?,
            Some(rule) => {
                channels
                    .change_rule(member, project, rule, settings)
                    .await?
            }
        };
        match saved {
            Saved::Done => return Ok(back(app, member, open, "?done=rule-saved")),
            Saved::Gone => return Err(Failure::NotFound),
            // What else was typed is lost, which is rare enough.
            Saved::NoChannel => {
                typed = RuleTyped::default();
                problems.channels = Some("The Channels that were chosen are gone. Choose another.");
            }
        }
    }
    let refused = RefusedRule {
        rule,
        typed,
        problems,
    };
    draw(app, visit, member, open, News::RefusedRule(refused)).await
}

pub async fn turn(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    RuleId(rule): RuleId,
    Form(Switch { on }): Form<Switch>,
) -> Result<Response, Failure> {
    let turning = app.channels.turn_rule(&member, &open.project, rule, on);
    found(turning.await?)?;
    Ok(back(&app, &member, &open, ""))
}

pub async fn delete(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    RuleId(rule): RuleId,
) -> Result<Response, Failure> {
    let deleting = app.channels.delete_rule(&member, &open.project, rule);
    found(deleting.await?)?;
    Ok(back(&app, &member, &open, "?done=rule-deleted"))
}
