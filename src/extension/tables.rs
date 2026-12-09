//! An Extension's tables (ADR 0017): they are in the main database under a prefix of their own, and SQLite itself keeps
//! its SQL to them.
//!
//! Every connection to the main database has an authorizer, which SQLite asks about each table, index and command as a
//! statement is prepared. It allows everything to the core. While an Extension's work runs on a thread, it allows only
//! what [`Rules`] say: reading and changing the Extension's own tables and, in its migrations, creating and changing them.
//! A core function that the Extension calls lifts the rules while it runs, as the core's own SQL is the core's.

use std::cell::Cell;

use rusqlite::{
    Connection, Transaction,
    hooks::{AuthAction, AuthContext, Authorization},
};

use crate::{Clock, storage};

/// What an Extension keeps in the main database: the prefix of every name it gives a table, index, trigger or view, and
/// the steps of its schema, in order.
#[derive(Clone, Copy)]
pub struct Tables {
    /// Such as `billing_`: 2 to 30 of `a` to `z`, `0` to `9` and `_`, beginning with a letter and ending with `_`. No
    /// table of the core may begin with it, or the server does not start.
    pub prefix: &'static str,
    /// Run in order after the core's own, each once, in a transaction of its own. A released one never changes; a
    /// change is a new one at the end. A table with `AUTOINCREMENT` cannot be dropped later, as that would change
    /// `sqlite_sequence`, which the core's tables share.
    pub migrations: &'static [Migration],
}

/// One step of an Extension's schema.
#[derive(Clone, Copy)]
pub struct Migration {
    /// Unique among the Extension's migrations.
    pub name: &'static str,
    pub sql: &'static str,
}

/// What SQL is allowed on the thread that runs an Extension's work.
#[derive(Clone, Copy)]
pub(crate) struct Rules {
    prefix: &'static str,
    /// Whether it may create, change and drop its tables, as its migrations do.
    changes_schema: bool,
}

thread_local! {
    /// The rules of the Extension whose work runs on this thread, if any does.
    static ENFORCED: Cell<Option<Rules>> = const { Cell::new(None) };
}

/// Gives every statement that is prepared on `connection` to the authorizer. Each connection to the main database has it.
pub(crate) fn guard(connection: &mut Connection) -> rusqlite::Result<()> {
    connection.authorizer(Some(|context: AuthContext<'_>| match ENFORCED.get() {
        None => Authorization::Allow,
        Some(rules) if rules.allow(&context) => Authorization::Allow,
        Some(_) => Authorization::Deny,
    }))
}

/// Has the rules apply on this thread until it is dropped, also if the work panics.
pub(crate) struct Enforced(Option<Rules>);

impl Enforced {
    pub fn start(rules: Option<Rules>) -> Self {
        Self(ENFORCED.replace(rules))
    }
}

impl Drop for Enforced {
    fn drop(&mut self) {
        ENFORCED.set(self.0);
    }
}

/// While the core does what an Extension asked of it, in the middle of the Extension's work.
pub(crate) fn as_the_core<T>(work: impl FnOnce() -> T) -> T {
    let _core = Enforced::start(None);
    work()
}

/// What the Extension that has none may do: nothing at all.
const NO_TABLES: Rules = Rules {
    prefix: "",
    changes_schema: false,
};

impl Rules {
    /// Those of an Extension with `tables`, or with none.
    pub fn of(tables: Option<&Tables>) -> Self {
        match tables {
            Some(tables) => Self {
                prefix: tables.prefix,
                changes_schema: false,
            },
            None => NO_TABLES,
        }
    }

    fn allow(&self, context: &AuthContext<'_>) -> bool {
        if context.database_name.is_some_and(|name| name != "main") {
            return false;
        }
        let own = |name: &str| !self.prefix.is_empty() && name.starts_with(self.prefix);
        // SQLite changes these as a table is created, changed or dropped.
        let schema =
            |name: &str| self.changes_schema && matches!(name, "sqlite_master" | "sqlite_schema");
        let ddl = self.changes_schema;
        match context.action {
            AuthAction::Select | AuthAction::Recursive | AuthAction::Function { .. } => true,
            AuthAction::Read { table_name, .. }
            | AuthAction::Insert { table_name }
            | AuthAction::Update { table_name, .. }
            | AuthAction::Delete { table_name } => own(table_name) || schema(table_name),
            AuthAction::CreateTable { table_name }
            | AuthAction::DropTable { table_name }
            | AuthAction::AlterTable { table_name, .. }
            | AuthAction::CreateVtable { table_name, .. }
            | AuthAction::DropVtable { table_name, .. } => ddl && own(table_name),
            AuthAction::CreateView { view_name } | AuthAction::DropView { view_name } => {
                ddl && own(view_name)
            }
            // SQLite asks about it as it creates an index.
            AuthAction::Reindex { index_name } => ddl && own(index_name),
            AuthAction::CreateIndex {
                index_name,
                table_name,
            }
            | AuthAction::DropIndex {
                index_name,
                table_name,
            } => ddl && own(index_name) && own(table_name),
            AuthAction::CreateTrigger {
                trigger_name,
                table_name,
            }
            | AuthAction::DropTrigger {
                trigger_name,
                table_name,
            } => ddl && own(trigger_name) && own(table_name),
            // Transactions, savepoints, pragmas, other databases, and anything temporary.
            _ => false,
        }
    }
}

/// Why an Extension's tables cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum TablesError {
    #[error(
        "the prefix {0:?} of the Extension's tables has to have 2 to 30 of a to z, 0 to 9 and _, begin with a letter and end with _"
    )]
    Prefix(&'static str),
    #[error("the Extension's prefix {prefix:?} is that of the core's {name:?}")]
    Clash { prefix: &'static str, name: String },
    #[error("the Extension has two migrations called {0:?}")]
    Twice(&'static str),
    #[error(transparent)]
    Storage(#[from] storage::Error),
}

/// Checks `tables`, and runs the migrations of the Extension that the database does not have yet, after the core's. A
/// database with one that the Extension does not know was last used by a newer version of it, and is refused before
/// anything is changed.
pub(crate) async fn migrate(
    storage: &storage::Storage,
    tables: Tables,
    clock: &Clock,
) -> Result<(), TablesError> {
    let Tables { prefix, migrations } = tables;
    let bytes = prefix.as_bytes();
    let is_valid = (3..=31).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.ends_with(b"_")
        && bytes
            .iter()
            .all(|it| it.is_ascii_lowercase() || it.is_ascii_digit() || *it == b'_')
        && !prefix.starts_with("sqlite");
    if !is_valid {
        return Err(TablesError::Prefix(prefix));
    }
    for (at, migration) in migrations.iter().enumerate() {
        if migrations[..at].iter().any(|it| it.name == migration.name) {
            return Err(TablesError::Twice(migration.name));
        }
    }
    let of_core = clock.clone();
    let core_names =
        tokio::task::spawn_blocking(move || storage::Storage::names_of_the_core(&of_core));
    let core_names = core_names
        .await
        .expect("listing the core's names panicked")?;
    if let Some(name) = core_names.into_iter().find(|name| name.starts_with(prefix)) {
        return Err(TablesError::Clash { prefix, name });
    }
    let applied = move |main: &Transaction<'_>| {
        let sql = "SELECT name FROM extension_migrations WHERE prefix = ?1 ORDER BY position";
        let mut query = main.prepare(sql)?;
        let names = query.query_map([prefix], |row| row.get(0))?;
        Ok::<_, storage::Error>(names.collect::<Result<Vec<String>, _>>()?)
    };
    let applied = storage.read(applied).await?;
    for (position, name) in applied.iter().enumerate() {
        if migrations
            .get(position)
            .is_none_or(|ours| ours.name != name)
        {
            return Err(storage::Error::UnknownMigration(name.clone()).into());
        }
    }
    for (position, migration) in migrations.iter().enumerate().skip(applied.len()) {
        let now = clock.now().as_millisecond();
        let Migration { name, sql } = *migration;
        let run = move |main: &Transaction<'_>| {
            {
                let _enforced = Enforced::start(Some(Rules {
                    prefix,
                    changes_schema: true,
                }));
                main.execute_batch(sql)?;
            }
            main.execute(
                "INSERT INTO extension_migrations (prefix, position, name, applied_at) VALUES (?1, ?2, ?3, ?4)",
                (prefix, position as i64, name, now),
            )?;
            Ok::<_, storage::Error>(())
        };
        storage.write(run).await?;
        tracing::info!(migration = name, "migrated the Extension's tables");
    }
    Ok(())
}
