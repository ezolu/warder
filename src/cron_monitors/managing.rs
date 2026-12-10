//! What an Owner or Admin does with a Cron Monitor on its page (ADR 0022).

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};

use super::{
    Changed, CronMonitor, CronMonitors, Schedule, SetByCode, Settings, find,
    judging::Expecting,
    storing::{self, expect_again},
};
use crate::{
    events::{self, Unwatched},
    people::Member,
    projects::Project,
    storage,
};

/// What came of changing the settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edited {
    Saved,
    /// Code sets one of them, so nothing was changed.
    SetByCode,
    Gone,
}

/// When something is done.
#[derive(Clone, Copy)]
struct Moment {
    now: Timestamp,
    /// Up to when everything that the Project sent is recorded, so that what was due by then can be judged.
    due_until: Timestamp,
}

impl CronMonitors {
    /// Creates one that waits for its first Check-in, and returns its id. `None` if the Project has one with that slug.
    /// Without a name, it is called by its slug.
    pub async fn create(
        &self,
        project: &Project,
        slug: String,
        name: String,
        schedule: Schedule,
        others: Settings,
    ) -> Result<Option<i64>, storage::Error> {
        let (project, now) = ((project.organisation_id, project.id), self.clock.now());
        let create = move |main: &Transaction<'_>| {
            let sql = "SELECT 1 FROM cron_monitors WHERE project_id = ?1 AND slug = ?2";
            if main.prepare_cached(sql)?.exists((project.1, &slug))? {
                return Ok(None);
            }
            let created = storing::create(main, project, &slug, &schedule, now)?;
            created.with(&others).save(main)?;
            created.rename(main, &name)?;
            Ok(Some(created.id))
        };
        self.storage.write(create).await
    }

    /// Changes those of `settings` that are there of the one with the id `id`, and its name if there is one. An empty one
    /// is no name.
    pub async fn edit(
        &self,
        project: &Project,
        id: i64,
        name: Option<String>,
        settings: Settings,
    ) -> Result<Edited, storage::Error> {
        let edit = move |main: &Transaction<'_>, monitor: &CronMonitor, moment: Moment| {
            if monitor.set_by_code.has(SetByCode::of(&settings)) {
                return Ok(Edited::SetByCode);
            }
            let changed = monitor.with(&settings);
            expect_again(main, monitor, &changed, (moment.now, moment.due_until))?;
            changed.save(main)?;
            if let Some(name) = name {
                let renamed = changed.rename(main, &name)?;
                events::rename_job(main, &renamed)?;
            }
            Ok(Edited::Saved)
        };
        let edited = self.manage(project, id, edit).await?;
        Ok(edited.unwrap_or(Edited::Gone))
    }

    /// Expects no more runs in `environment` until its next Check-in, and resolves its Issue if that is open. Returns
    /// whether there is such an Environment. If nothing is expected anyway, this changes nothing.
    pub async fn stop(
        &self,
        project: &Project,
        id: i64,
        environment: String,
        member: &Member,
    ) -> Result<bool, storage::Error> {
        let member = member.clone();
        let stop = move |main: &Transaction<'_>, monitor: &CronMonitor, moment: Moment| {
            let sql = "SELECT id FROM cron_environments WHERE cron_monitor_id = ?1 AND name = ?2";
            let mut find = main.prepare_cached(sql)?;
            let found = find.query_row((monitor.id, environment), |row| row.get(0));
            let Some(environment) = found.optional()? else {
                return Ok(false);
            };
            let mut environment = Expecting::read(main, environment)?;
            environment.catch_up(main, monitor, moment.due_until)?;
            if environment.next_at.is_some() {
                environment.stop(main, monitor, &member, moment.now)?;
                let by = (&member, moment.now);
                events::resolve_unwatched(main, environment.id, Unwatched::Stopped, by)?;
            }
            Ok(true)
        };
        let stopped = self.manage(project, id, stop).await?;
        Ok(stopped.unwrap_or(false))
    }

    /// Deletes the one with the id `id` and its runs, and resolves those of its Issues that are open. Returns whether
    /// there was one.
    pub async fn delete(
        &self,
        project: &Project,
        id: i64,
        member: &Member,
    ) -> Result<bool, storage::Error> {
        let member = member.clone();
        let delete = move |main: &Transaction<'_>, monitor: &CronMonitor, moment: Moment| {
            let sql = "SELECT id FROM cron_environments WHERE cron_monitor_id = ?1 ORDER BY id";
            let mut find = main.prepare_cached(sql)?;
            let environments = find.query_map([monitor.id], |row| row.get(0))?;
            for environment in environments.collect::<Result<Vec<_>, _>>()? {
                let by = (&member, moment.now);
                events::resolve_unwatched(main, environment, Unwatched::Deleted, by)?;
            }
            // The database deletes its Environments with it, and their runs.
            main.prepare_cached("DELETE FROM cron_monitors WHERE id = ?1")?
                .execute([monitor.id])?;
            Ok(())
        };
        Ok(self.manage(project, id, delete).await?.is_some())
    }

    /// Expects no more runs in any Environment of the Cron Monitors of `project`, and resolves their open Issues, as if
    /// `member` stopped each of them. This is a part of archiving the Project, in its transaction. After the commit,
    /// [`CronMonitors::changed`] has to be told what this returns.
    pub fn stop_all(
        &self,
        main: &Transaction<'_>,
        project: i64,
        member: &Member,
    ) -> Result<Changed, storage::Error> {
        let stop_all = |main: &Transaction<'_>| {
            let now = self.clock.now();
            let due_until = self.storage.listening().recorded_until(project).min(now);
            let sql = "SELECT cron_environments.id, cron_monitor_id FROM cron_environments
                JOIN cron_monitors ON cron_monitors.id = cron_monitor_id
                WHERE project_id = ?1 ORDER BY cron_environments.id";
            let mut query = main.prepare_cached(sql)?;
            let found = query.query_map([project], |row| Ok((row.get(0)?, row.get(1)?)))?;
            for (environment, monitor) in found.collect::<Result<Vec<(i64, i64)>, _>>()? {
                let Some(monitor) = find(main, project, monitor)? else {
                    continue;
                };
                let mut environment = Expecting::read(main, environment)?;
                environment.catch_up(main, &monitor, due_until)?;
                if environment.next_at.is_some() {
                    environment.stop(main, &monitor, member, now)?;
                    let by = (member, now);
                    events::resolve_unwatched(main, environment.id, Unwatched::Stopped, by)?;
                }
            }
            Ok(())
        };
        let ((), changed) = self.change(main, stop_all)?;
        Ok(changed)
    }

    /// Expects no more runs of any Cron Monitor of the Organisation with the id `organisation`, which is being closed
    /// (ADR 0018), after what was due until now has been judged. Each waits for its next Check-in, which is refused until
    /// the Organisation is open again. Nobody stopped them, and their Issues stay as they are. This is a part of closing
    /// it, in its transaction. After the commit, [`CronMonitors::changed`] has to follow.
    pub fn expect_nothing_in(
        &self,
        main: &Transaction<'_>,
        organisation: i64,
    ) -> Result<Changed, storage::Error> {
        let expect_nothing = |main: &Transaction<'_>| {
            let now = self.clock.now();
            let sql =
                "SELECT cron_environments.id, cron_monitor_id, project_id FROM cron_environments
                JOIN cron_monitors ON cron_monitors.id = cron_monitor_id
                WHERE cron_monitors.organisation_id = ?1 AND next_at IS NOT NULL
                ORDER BY cron_environments.id";
            let mut query = main.prepare_cached(sql)?;
            let found = query.query_map([organisation], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            for (environment, monitor, project) in
                found.collect::<Result<Vec<(i64, i64, i64)>, _>>()?
            {
                let Some(monitor) = find(main, project, monitor)? else {
                    continue;
                };
                let due_until = self.storage.listening().recorded_until(project).min(now);
                let mut environment = Expecting::read(main, environment)?;
                environment.catch_up(main, &monitor, due_until)?;
                environment.expect(main, &monitor, None)?;
            }
            Ok(())
        };
        let ((), changed) = self.change(main, expect_nothing)?;
        Ok(changed)
    }

    /// Does `work` with the one of `project` with the id `id`, and lets the timer follow. Returns `None` if there is none.
    async fn manage<T: Send + 'static>(
        &self,
        project: &Project,
        id: i64,
        work: impl FnOnce(&Transaction<'_>, &CronMonitor, Moment) -> Result<T, storage::Error>
        + Send
        + 'static,
    ) -> Result<Option<T>, storage::Error> {
        let (this, project) = (self.clone(), project.id);
        let manage = move |main: &Transaction<'_>| {
            this.change(main, |main| {
                let Some(monitor) = find(main, project, id)? else {
                    return Ok(None);
                };
                let now = this.clock.now();
                let recorded_until = this.storage.listening().recorded_until(project);
                let due_until = recorded_until.min(now);
                work(main, &monitor, Moment { now, due_until }).map(Some)
            })
        };
        let this = self.clone();
        let then = move |(_, changed): &(Option<T>, Changed)| this.changed(changed);
        let (done, _) = self.storage.write_then(manage, then).await?;
        Ok(done)
    }
}

impl Expecting {
    /// Expects nothing from `now` on, as `member` wants.
    fn stop(
        &mut self,
        main: &Transaction<'_>,
        monitor: &CronMonitor,
        member: &Member,
        now: Timestamp,
    ) -> rusqlite::Result<()> {
        self.expect(main, monitor, None)?;
        self.stopped_at = Some(now);
        main.prepare_cached(
            "UPDATE cron_environments SET stopped_at = ?2, stopped_by = ?3, stopped_by_name = ?4
            WHERE id = ?1",
        )?
        .execute((self.id, now.as_millisecond(), member.id, &member.user.name))?;
        Ok(())
    }

    /// Runs are expected again, if someone had stopped that.
    pub fn start_again(&mut self, main: &Transaction<'_>) -> rusqlite::Result<()> {
        if self.stopped_at.take().is_some() {
            main.prepare_cached(
                "UPDATE cron_environments SET stopped_at = NULL, stopped_by = NULL, stopped_by_name = NULL
                WHERE id = ?1",
            )?
            .execute([self.id])?;
        }
        Ok(())
    }
}

impl CronMonitor {
    /// Stores `name`, and returns it with that. If it is empty, it is called by its slug.
    fn rename(&self, main: &Transaction<'_>, name: &str) -> rusqlite::Result<Self> {
        let name = Some(name).filter(|name| !name.is_empty());
        main.prepare_cached("UPDATE cron_monitors SET name = ?2 WHERE id = ?1")?
            .execute((self.id, name))?;
        Ok(Self {
            name: name.unwrap_or(&self.slug).to_owned(),
            ..self.clone()
        })
    }
}
