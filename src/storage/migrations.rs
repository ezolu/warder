//! Brings a database up to this version of Warder.

use rusqlite::{Connection, functions::FunctionFlags};

use super::Error;
use crate::{Clock, events};

/// One step of a database's schema. A released one never changes; a change is a new one at the end.
pub(super) struct Migration {
    pub name: &'static str,
    pub sql: &'static str,
}

macro_rules! migrations {
    ($directory:literal: $($name:literal),* $(,)?) => {
        &[$(Migration {
            name: $name,
            sql: include_str!(concat!($directory, $name, ".sql")),
        }),*]
    };
}

/// The main database's.
pub(super) const MAIN: &[Migration] = migrations![
    "migrations/":
    "0001_organisations",
    "0002_people",
    "0003_projects",
    "0004_events",
    "0005_rate_limits",
    "0006_losses",
    "0007_password_links",
    "0008_certificates",
    "0009_log_counts",
    "0010_saved_searches",
    "0011_finding_issues",
    "0012_tag_breakdowns",
    "0013_events_by_trace",
    "0014_issue_lifecycle",
    "0015_mutes",
    "0016_labels",
    "0017_dashboard",
    "0018_invitations",
    "0019_address_changes",
    "0020_two_factor",
    "0021_cron_monitors",
    "0022_judging_runs",
    "0023_issues_of_cron_monitors",
    "0024_stopped_cron_monitors",
    "0025_timelines",
    "0026_channels",
    "0027_alert_rules",
    "0028_failing_channels",
    "0029_email_channels",
    "0030_archived_projects",
    "0031_deleted_projects",
    "0032_purged_projects",
    "0033_keeping_data",
    "0034_self_health",
    "0035_backups",
    "0036_taken",
    "0037_invitations_made",
    "0038_extensions",
    "0039_organisations_in_addresses",
    "0040_email_recipients",
    "0041_closed_organisations",
    "0042_two_factor_sign_ins",
    "0043_emails_due",
    "0044_smtp",
];

/// The Backlog's.
pub(super) const BACKLOG: &[Migration] = migrations![
    "migrations/backlog/":
    "0001_envelopes",
    "0002_turns",
    "0003_set_aside",
    "0004_check_ins",
    "0005_kept_while_updating",
    "0006_log_bytes",
];

/// Those of each day of Logs, which [`super::log_files`] runs.
pub(super) const LOGS: &[Migration] = migrations![
    "migrations/logs/":
    "0001_logs",
    "0002_batch_numbers",
];

/// Runs the migrations the database does not have yet, each in a transaction of its own.
///
/// A database with one that this binary does not know was last used by a newer version, and is
/// refused before anything is changed.
pub(super) fn run(
    database: &mut Connection,
    migrations: &[Migration],
    clock: &Clock,
) -> Result<(), Error> {
    database.execute_batch(
        "CREATE TABLE IF NOT EXISTS migrations (
            name TEXT PRIMARY KEY,
            applied_at INTEGER NOT NULL
        ) STRICT",
    )?;
    let applied: Vec<String> = database
        .prepare("SELECT name FROM migrations ORDER BY name")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for (position, name) in applied.iter().enumerate() {
        if migrations
            .get(position)
            .is_none_or(|ours| ours.name != name)
        {
            return Err(Error::UnknownMigration(name.clone()));
        }
    }
    let missing = &migrations[applied.len()..];
    if !missing.is_empty() {
        // What SQL cannot work out by itself. Only migrations may use it.
        let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
        database.create_scalar_function("semver_precedence", 1, flags, |context| {
            Ok(events::precedence(context.get_raw(0).as_str()?))
        })?;
    }
    for migration in missing {
        let transaction = database.transaction()?;
        transaction.execute_batch(migration.sql)?;
        transaction.execute(
            "INSERT INTO migrations (name, applied_at) VALUES (?1, ?2)",
            (migration.name, clock.now().as_millisecond()),
        )?;
        transaction.commit()?;
        tracing::info!(migration = migration.name, "migrated");
    }
    Ok(())
}
