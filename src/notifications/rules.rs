//! Alert rules, which say which happenings of a Project's Issues notify which of its Channels.

use rusqlite::Transaction;

use super::Channels;
use crate::{people::Member, projects::Project, storage};

/// One rule, as the pages show it.
pub struct AlertRule {
    pub id: i64,
    pub name: String,
    pub happenings: Happenings,
    /// The ids of its Channels. Those that are deleted are gone from here too.
    pub channels: Vec<i64>,
    pub is_on: bool,
}

/// Which happenings a rule notifies about. A Mute that a person ended, or that ended because the Issue was resolved, is not
/// news to anyone.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Happenings {
    pub new_issues: bool,
    pub regressions: bool,
    /// Mutes that ended because their time had come, or so many Events arrived.
    pub ended_mutes: bool,
}

impl Happenings {
    pub fn is_none(self) -> bool {
        self == Self::default()
    }
}

/// What someone chose for a rule.
pub struct Settings {
    pub name: String,
    pub happenings: Happenings,
    /// The ids of Channels, which have to be the Project's. At least one has to be.
    pub channels: Vec<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Saved {
    Done,
    /// None of the Channels is the Project's any more. Nothing was saved.
    NoChannel,
    /// There is no such rule.
    Gone,
}

impl Channels {
    /// The Alert rules of `project`, by name.
    pub async fn rules(&self, project: &Project) -> Result<Vec<AlertRule>, storage::Error> {
        let project = project.id;
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT id, name, new_issues, regressions, ended_mutes, is_on,
                    (SELECT group_concat(channel_id) FROM alert_rule_channels WHERE rule_id = alert_rules.id)
                FROM alert_rules WHERE project_id = ?1 ORDER BY name COLLATE NOCASE, id",
            )?;
            let rules = query.query_map([project], |row| {
                let channels: Option<String> = row.get(6)?;
                let channels = channels.unwrap_or_default();
                let channels = channels.split(',').filter_map(|id| id.parse().ok());
                Ok(AlertRule {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    happenings: Happenings {
                        new_issues: row.get(2)?,
                        regressions: row.get(3)?,
                        ended_mutes: row.get(4)?,
                    },
                    is_on: row.get(5)?,
                    channels: channels.collect(),
                })
            })?;
            Ok::<_, storage::Error>(rules.collect::<Result<Vec<_>, _>>()?)
        };
        self.storage.read(find).await
    }

    /// Adds a rule that acts on what happens from now on.
    pub async fn add_rule(
        &self,
        by: &Member,
        project: &Project,
        settings: Settings,
    ) -> Result<Saved, storage::Error> {
        let (organisation, project) = (project.organisation_id, project.id);
        let add = move |transaction: &Transaction<'_>| {
            let Settings {
                name,
                happenings,
                channels,
            } = settings;
            transaction.execute(
                "INSERT INTO alert_rules (organisation_id, project_id, name, new_issues, regressions,
                    ended_mutes, after_history)
                SELECT ?1, ?2, ?3, ?4, ?5, ?6, coalesce(max(id), 0) FROM issue_history",
                (
                    organisation,
                    project,
                    name,
                    happenings.new_issues,
                    happenings.regressions,
                    happenings.ended_mutes,
                ),
            )?;
            let rule = transaction.last_insert_rowid();
            choose_channels(transaction, project, rule, &channels)?;
            Ok::<_, Refused>(rule)
        };
        let rule = match self.storage.write(add).await {
            Ok(rule) => rule,
            Err(refused) => return refused.saved(),
        };
        let by = &by.user.email;
        tracing::info!(project, rule, by, "added an Alert rule");
        Ok(Saved::Done)
    }

    /// Changes the rule with the id `rule`. What it put into Notifications that wait stays there.
    pub async fn change_rule(
        &self,
        by: &Member,
        project: &Project,
        rule: i64,
        settings: Settings,
    ) -> Result<Saved, storage::Error> {
        let project = project.id;
        let change = move |transaction: &Transaction<'_>| {
            let Settings {
                name,
                happenings,
                channels,
            } = settings;
            let found = transaction.execute(
                "UPDATE alert_rules SET name = ?3, new_issues = ?4, regressions = ?5, ended_mutes = ?6
                WHERE id = ?1 AND project_id = ?2",
                (
                    rule,
                    project,
                    name,
                    happenings.new_issues,
                    happenings.regressions,
                    happenings.ended_mutes,
                ),
            )?;
            if found == 0 {
                return Err(Refused::Not(Saved::Gone));
            }
            let sql = "DELETE FROM alert_rule_channels WHERE rule_id = ?1";
            transaction.execute(sql, [rule])?;
            choose_channels(transaction, project, rule, &channels)
        };
        if let Err(refused) = self.storage.write(change).await {
            return refused.saved();
        }
        let by = &by.user.email;
        tracing::info!(project, rule, by, "changed an Alert rule");
        Ok(Saved::Done)
    }

    /// Turns a rule on or off. While it is off, it notifies nobody, also not later about what happened meanwhile. Returns
    /// whether there is such a rule.
    pub async fn turn_rule(
        &self,
        by: &Member,
        project: &Project,
        rule: i64,
        on: bool,
    ) -> Result<bool, storage::Error> {
        let project = project.id;
        let turn = move |transaction: &Transaction<'_>| {
            let sql = "UPDATE alert_rules SET is_on = ?3 WHERE id = ?1 AND project_id = ?2";
            Ok::<_, storage::Error>(transaction.execute(sql, (rule, project, on))? == 1)
        };
        let found = self.storage.write(turn).await?;
        if found {
            let by = &by.user.email;
            tracing::info!(project, rule, on, by, "turned an Alert rule on or off");
        }
        Ok(found)
    }

    /// Returns whether there was such a rule. What it put into Notifications that wait stays there.
    pub async fn delete_rule(
        &self,
        by: &Member,
        project: &Project,
        rule: i64,
    ) -> Result<bool, storage::Error> {
        let project = project.id;
        let delete = move |transaction: &Transaction<'_>| {
            let sql = "DELETE FROM alert_rules WHERE id = ?1 AND project_id = ?2";
            Ok::<_, storage::Error>(transaction.execute(sql, (rule, project))? == 1)
        };
        let deleted = self.storage.write(delete).await?;
        if deleted {
            let by = &by.user.email;
            tracing::info!(project, rule, by, "deleted an Alert rule");
        }
        Ok(deleted)
    }
}

/// Why a rule was not saved. As an error, it rolls the transaction back.
enum Refused {
    Not(Saved),
    Storage(storage::Error),
}

impl From<storage::Error> for Refused {
    fn from(error: storage::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<rusqlite::Error> for Refused {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

impl Refused {
    fn saved(self) -> Result<Saved, storage::Error> {
        match self {
            Self::Not(saved) => Ok(saved),
            Self::Storage(error) => Err(error),
        }
    }
}

/// Gives `rule` those of `channels` that are Channels of `project`. It is refused if none is.
fn choose_channels(
    transaction: &Transaction<'_>,
    project: i64,
    rule: i64,
    channels: &[i64],
) -> Result<(), Refused> {
    let mut choose = transaction.prepare_cached(
        "INSERT OR IGNORE INTO alert_rule_channels (rule_id, channel_id, organisation_id)
        SELECT ?1, id, organisation_id FROM channels WHERE id = ?2 AND project_id = ?3",
    )?;
    let mut chosen = 0;
    for channel in channels {
        chosen += choose.execute((rule, channel, project))?;
    }
    if chosen == 0 {
        return Err(Refused::Not(Saved::NoChannel));
    }
    Ok(())
}
