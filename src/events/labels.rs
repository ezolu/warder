//! Labels: names that people give to Issues to organise them. They belong to the Organisation, and have nothing to do
//! with the Tags that Events come with.
//!
//! To put one on an Issue or to take it off leaves the other Labels and the state as they are. So it needs no revision,
//! and does not raise it: nobody can undo by it what a colleague did.

use rusqlite::{OptionalExtension, Transaction};

use super::{
    Issues,
    lifecycle::{self, Happening, Outcome},
};
use crate::{
    people::{Member, Organisation, name_problem},
    projects::{NameError, Project},
    storage,
};

/// How many an Organisation can have. A filter offers all of them.
const MOST: i64 = 200;

/// How many an Issue can have. Each has a row that changes with every Event of the Issue.
const MOST_OF_ISSUE: i64 = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub id: i64,
    pub name: String,
}

/// A Label with how many Issues have it.
pub struct CountedLabel {
    pub label: Label,
    /// Issues of Projects that are neither archived nor pending deletion.
    pub open: i64,
    /// Issues of Archived Projects, which keep it when it is deleted.
    pub archived: i64,
}

impl Issues {
    /// Every Label of `organisation`, by name.
    pub async fn labels(&self, organisation: &Organisation) -> Result<Vec<Label>, storage::Error> {
        let organisation = organisation.id;
        let find = move |main: &Transaction<'_>| {
            let mut query = main.prepare_cached(
                "SELECT id, name FROM labels WHERE organisation_id = ?1 ORDER BY folded",
            )?;
            let labels = query.query_map([organisation], label)?;
            Ok(labels.collect::<Result<_, _>>()?)
        };
        self.storage.read(find).await
    }

    /// The same, each with how many Issues of open Projects have it, and how many of Archived Projects. Those of a
    /// Project that is pending deletion do not count, as nobody can open them.
    pub async fn counted_labels(
        &self,
        organisation: &Organisation,
    ) -> Result<Vec<CountedLabel>, storage::Error> {
        let organisation = organisation.id;
        let find = move |main: &Transaction<'_>| {
            let mut query = main.prepare_cached(
                "SELECT id, name,
                    (SELECT count(*) FROM issue_labels
                    JOIN projects ON projects.id = issue_labels.project_id
                    WHERE label_id = labels.id AND projects.deleted_at IS NULL
                        AND projects.archived_at IS NULL),
                    (SELECT count(*) FROM issue_labels
                    JOIN projects ON projects.id = issue_labels.project_id
                    WHERE label_id = labels.id AND projects.deleted_at IS NULL
                        AND projects.archived_at IS NOT NULL)
                FROM labels WHERE organisation_id = ?1 ORDER BY folded",
            )?;
            let labels = query.query_map([organisation], |row| {
                Ok(CountedLabel {
                    label: label(row)?,
                    open: row.get(2)?,
                    archived: row.get(3)?,
                })
            })?;
            Ok(labels.collect::<Result<_, _>>()?)
        };
        self.storage.read(find).await
    }

    /// Puts the Label called `name` on the Issue of `project` with the id `issue`. If there is none, this creates it.
    pub async fn add_label(
        &self,
        project: &Project,
        issue: i64,
        name: &str,
        member: &Member,
    ) -> Result<Outcome, NameError> {
        let (name, folded) = checked(name)?;
        let (project, organisation) = (project.id, project.organisation_id);
        let (member, now) = (member.clone(), self.clock.now());
        let add = move |main: &Transaction<'_>| {
            if !is_of_project(main, issue, project)? {
                return Ok(Outcome::Gone);
            }
            let found = find_by_name(main, organisation, &folded)?;
            let on_issue = of_issue(main, issue)?;
            if found.as_ref().is_some_and(|label| on_issue.contains(label)) {
                return Ok(Outcome::Unchanged);
            }
            if on_issue.len() as i64 >= MOST_OF_ISSUE {
                let problem = "This Issue has 20 Labels, which is the most. Remove one first.";
                return Err(NameError::Problem(problem));
            }
            let label = match found {
                Some(label) => label,
                None => create(main, organisation, name, &folded)?,
            };
            put_on(main, issue, label.id)?;
            let added = Happening::LabelAdded;
            lifecycle::record_label(main, issue, added, &label.name, &member, now)?;
            Ok(Outcome::Changed)
        };
        self.storage.write(add).await
    }

    /// Takes the Label with the id `label` off the Issue of `project` with the id `issue`.
    pub async fn remove_label(
        &self,
        project: &Project,
        issue: i64,
        label: i64,
        member: &Member,
    ) -> Result<Outcome, storage::Error> {
        let project = project.id;
        let (member, now) = (member.clone(), self.clock.now());
        let remove = move |main: &Transaction<'_>| {
            if !is_of_project(main, issue, project)? {
                return Ok(Outcome::Gone);
            }
            let on_issue = of_issue(main, issue)?;
            let Some(label) = on_issue.into_iter().find(|it| it.id == label) else {
                return Ok(Outcome::Unchanged);
            };
            let sql = "DELETE FROM issue_labels WHERE issue_id = ?1 AND label_id = ?2";
            main.execute(sql, (issue, label.id))?;
            let removed = Happening::LabelRemoved;
            lifecycle::record_label(main, issue, removed, &label.name, &member, now)?;
            Ok::<_, storage::Error>(Outcome::Changed)
        };
        self.storage.write(remove).await
    }

    /// Calls the Label with the id `label` `name`, which no other of `organisation` may have.
    pub async fn rename_label(
        &self,
        organisation: &Organisation,
        label: i64,
        name: &str,
    ) -> Result<Outcome, NameError> {
        let (organisation, typed) = (organisation.id, name.to_owned());
        let rename = move |main: &Transaction<'_>| {
            // First, because nobody can put right the name of one that is gone.
            if find(main, organisation, label)?.is_none() {
                return Ok(Outcome::Gone);
            }
            let (name, folded) = checked(&typed)?;
            let same = find_by_name(main, organisation, &folded)?;
            if same.is_some_and(|it| it.id != label) {
                return Err(NameError::Problem("Another Label has this name."));
            }
            let sql = "UPDATE labels SET name = ?2, folded = ?3 WHERE id = ?1";
            main.execute(sql, (label, name, folded))?;
            Ok(Outcome::Changed)
        };
        self.storage.write(rename).await
    }

    /// Takes the Label with the id `label` off all its Issues and deletes it, if the Organisation of `member` has it.
    ///
    /// Nobody can change an Archived Project (ADR 0012), so its Issues keep the Label, without a word in their history,
    /// and the Label stays as long as one of them has it.
    pub async fn delete_label(&self, label: i64, member: &Member) -> Result<(), storage::Error> {
        let (member, now) = (member.clone(), self.clock.now());
        let delete = move |main: &Transaction<'_>| {
            let Some(label) = find(main, member.organisation.id, label)? else {
                return Ok(());
            };
            let mut query = main.prepare(
                "SELECT issue_id FROM issue_labels
                JOIN projects ON projects.id = issue_labels.project_id
                WHERE label_id = ?1 AND projects.archived_at IS NULL",
            )?;
            let issues = query.query_map([label.id], |row| row.get(0))?;
            let issues: Vec<i64> = issues.collect::<Result<_, _>>()?;
            for issue in issues {
                let deleted = Happening::LabelDeleted;
                lifecycle::record_label(main, issue, deleted, &label.name, &member, now)?;
                let sql = "DELETE FROM issue_labels WHERE issue_id = ?1 AND label_id = ?2";
                main.execute(sql, (issue, label.id))?;
            }
            main.execute(
                "DELETE FROM labels WHERE id = ?1
                AND NOT EXISTS (SELECT 1 FROM issue_labels WHERE label_id = ?1)",
                [label.id],
            )?;
            Ok::<_, storage::Error>(())
        };
        self.storage.write(delete).await
    }
}

/// Those of `issue`, by name.
pub(super) fn of_issue(main: &Transaction<'_>, issue: i64) -> rusqlite::Result<Vec<Label>> {
    let mut query = main.prepare_cached(
        "SELECT labels.id, name FROM issue_labels JOIN labels ON labels.id = label_id
        WHERE issue_id = ?1 ORDER BY folded",
    )?;
    let labels = query.query_map([issue], label)?;
    labels.collect()
}

fn label(row: &rusqlite::Row<'_>) -> rusqlite::Result<Label> {
    Ok(Label {
        id: row.get(0)?,
        name: row.get(1)?,
    })
}

/// A name as it is stored, and as it is compared. Pages show several spaces as one, so they are one.
fn checked(typed: &str) -> Result<(String, String), NameError> {
    let name = typed.split_whitespace().collect::<Vec<_>>().join(" ");
    match name_problem(&name) {
        Some(problem) => Err(NameError::Problem(problem)),
        None => {
            let folded = name.to_lowercase();
            Ok((name, folded))
        }
    }
}

fn is_of_project(main: &Transaction<'_>, issue: i64, project: i64) -> Result<bool, storage::Error> {
    let named = super::read_name(main, issue).optional()?;
    Ok(named.is_some_and(|named| named.project_id == project))
}

fn find(main: &Transaction<'_>, organisation: i64, id: i64) -> rusqlite::Result<Option<Label>> {
    let sql = "SELECT id, name FROM labels WHERE id = ?1 AND organisation_id = ?2";
    main.query_row(sql, (id, organisation), label).optional()
}

fn find_by_name(
    main: &Transaction<'_>,
    organisation: i64,
    folded: &str,
) -> rusqlite::Result<Option<Label>> {
    let sql = "SELECT id, name FROM labels WHERE organisation_id = ?1 AND folded = ?2";
    let found = main.query_row(sql, (organisation, folded), label);
    found.optional()
}

fn create(
    main: &Transaction<'_>,
    organisation: i64,
    name: String,
    folded: &str,
) -> Result<Label, NameError> {
    let sql = "SELECT count(*) FROM labels WHERE organisation_id = ?1";
    let count = main.query_row(sql, [organisation], |row| row.get::<_, i64>(0));
    if count? >= MOST {
        let problem = "There are 200 Labels, which is the most. Use one of them, or delete one.";
        return Err(NameError::Problem(problem));
    }
    let sql = "INSERT INTO labels (organisation_id, name, folded) VALUES (?1, ?2, ?3)";
    main.execute(sql, (organisation, &name, folded))?;
    let id = main.last_insert_rowid();
    Ok(Label { id, name })
}

fn put_on(main: &Transaction<'_>, issue: i64, label: i64) -> rusqlite::Result<()> {
    let sql = "INSERT INTO issue_labels
            (issue_id, label_id, organisation_id, project_id, state, last_seen_at, last_event)
        SELECT id, ?2, organisation_id, project_id, state, last_seen_at, last_event
        FROM issues WHERE id = ?1";
    main.execute(sql, (issue, label))?;
    Ok(())
}
