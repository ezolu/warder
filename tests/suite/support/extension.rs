//! A small Extension, as a binary built on the core passes one (ADR 0017).

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
};

use jiff::{SignedDuration, Timestamp};
use tokio::sync::{oneshot, watch};
use warder::{
    extension::{
        Answer, Argument, Asked, Category, Change, CommandAnswer, CommandInfo, Core, Extension,
        Job, Limits, LimitsAnswer, Member, Message, Migration, Next, Ready, Reason, Refusal, Role,
        Scope, Tables, Unreadable,
    },
    storage::Error,
};

/// Its reasons to refuse.
pub static REASONS: [Reason; 2] = [
    Reason::new("over_quota", "over the monthly quota"),
    // Text that a page must escape.
    Reason::new("paused", "while the plan was <b>paused</b>"),
];

pub fn over_quota() -> &'static Reason {
    &REASONS[0]
}

pub fn paused() -> &'static Reason {
    &REASONS[1]
}

type Rule = Box<dyn Fn(&Asked) -> Answer + Send>;

type Operators = Box<dyn Fn(&Member) -> bool + Send>;

/// What it answers when it is asked for an Organisation's limits.
#[derive(Clone, Copy)]
pub enum LimitsRule {
    /// These, after a moment.
    Are(Limits),
    /// That they cannot be read.
    Unreadable,
    /// Nothing, ever.
    Hang,
}

/// Takes everything, names every Owner an Operator and gives the installation's limits until it is told otherwise, and
/// keeps what it was asked.
pub struct TestExtension {
    rule: Mutex<Rule>,
    asked: Mutex<Vec<Asked>>,
    ready: Mutex<Option<oneshot::Receiver<()>>>,
    operators: Mutex<Operators>,
    limits: Mutex<LimitsRule>,
    /// How often it was asked for the limits of each Organisation, by its id.
    limits_asked: Arc<watch::Sender<Vec<i64>>>,
    prefix: &'static str,
    migrations: &'static [Migration],
    /// What the server that runs with it handed over.
    core: Mutex<Option<Core>>,
    reminders: Arc<Reminders>,
}

impl TestExtension {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            rule: Mutex::new(Box::new(|_| Answer::Take)),
            asked: Mutex::default(),
            ready: Mutex::default(),
            operators: Mutex::new(Box::new(|member| member.role == Role::Owner)),
            limits: Mutex::new(LimitsRule::Are(Limits::default())),
            limits_asked: Arc::default(),
            prefix: "test_",
            migrations: &MIGRATIONS,
            core: Mutex::default(),
            reminders: Arc::default(),
        })
    }

    /// One whose tables have `prefix` and `migrations`.
    pub fn with_tables(prefix: &'static str, migrations: &'static [Migration]) -> Arc<Self> {
        let mut extension = Arc::into_inner(Self::new()).unwrap();
        extension.prefix = prefix;
        extension.migrations = migrations;
        Arc::new(extension)
    }

    /// What the server that runs with it handed over.
    pub fn core(&self) -> Core {
        lock(&self.core).clone().expect("a server runs with it")
    }

    /// From now on, each run of the job that sends reminders waits, once it is under way, until what this returns is
    /// dropped.
    pub fn hold_reminders(&self) -> watch::Sender<bool> {
        let (release, held) = watch::channel(false);
        *lock(&self.reminders.held) = Some(held);
        release
    }

    /// Waits until a run of the job that sends reminders is under way and held.
    pub async fn until_reminders_held(&self) {
        let mut held = self.reminders.under_way.subscribe();
        let _ = held.wait_for(|held| *held).await;
    }

    /// From now on, those for whom `rule` is true are the Operators.
    pub fn name_operators(&self, rule: impl Fn(&Member) -> bool + Send + 'static) {
        *lock(&self.operators) = Box::new(rule);
    }

    /// From now on, it answers as `rule` says when it is asked for limits.
    pub fn limit(&self, rule: LimitsRule) {
        *lock(&self.limits) = rule;
    }

    /// The Organisations whose limits it was asked for so far, once for each time.
    pub fn limits_asked(&self) -> Vec<i64> {
        self.limits_asked.borrow().clone()
    }

    /// Waits until it was asked for limits `times` times in all.
    pub async fn until_limits_asked(&self, times: usize) {
        let mut asked = self.limits_asked.subscribe();
        let _ = asked.wait_for(|asked| asked.len() >= times).await;
    }

    /// One that is ready once the test sends to what this returns. After a restart, it is ready at once.
    pub fn not_ready() -> (Arc<Self>, oneshot::Sender<()>) {
        let (ready, is_ready) = oneshot::channel();
        let extension = Self::new();
        *lock(&extension.ready) = Some(is_ready);
        (extension, ready)
    }

    /// From now on, it answers as `rule` says.
    pub fn answer(&self, rule: impl Fn(&Asked) -> Answer + Send + 'static) {
        *lock(&self.rule) = Box::new(rule);
    }

    /// What it was asked so far, and forgets it.
    pub fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut lock(&self.asked))
    }
}

impl Extension for TestExtension {
    fn ready(&self) -> Ready {
        match lock(&self.ready).take() {
            Some(is_ready) => Ready::when(async {
                let _ = is_ready.await;
            }),
            None => Ready::now(),
        }
    }

    fn take(&self, asked: &Asked) -> Answer {
        lock(&self.asked).push(*asked);
        lock(&self.rule)(asked)
    }

    fn reasons(&self) -> &'static [Reason] {
        &REASONS
    }

    fn is_operator(&self, member: &Member) -> bool {
        lock(&self.operators)(member)
    }

    fn limits(&self, organisation_id: i64) -> LimitsAnswer {
        let rule = *lock(&self.limits);
        let asked = self.limits_asked.clone();
        // Counted once the core waits for the answer.
        LimitsAnswer::when(async move {
            asked.send_modify(|asked| asked.push(organisation_id));
            match rule {
                LimitsRule::Are(limits) => {
                    tokio::task::yield_now().await;
                    Ok(limits)
                }
                LimitsRule::Unreadable => Err(Unreadable),
                LimitsRule::Hang => std::future::pending().await,
            }
        })
    }

    fn tables(&self) -> Option<Tables> {
        Some(Tables {
            prefix: self.prefix,
            migrations: self.migrations,
        })
    }

    fn start(&self, core: &Core) {
        *lock(&self.core) = Some(core.clone());
    }

    fn jobs(&self) -> Vec<Arc<dyn Job>> {
        vec![self.reminders.clone()]
    }

    fn commands(&self) -> &'static [CommandInfo] {
        &COMMANDS
    }

    fn command(&self, core: Core, name: &str, arguments: Vec<String>) -> CommandAnswer {
        assert_eq!(name, "remind");
        Box::pin(remind(core, arguments))
    }

    fn purge_project(&self, change: &Change<'_>, project: i64) -> Result<(), Error> {
        change.execute(
            "DELETE FROM test_reminders WHERE project_id = ?1",
            [project],
        )?;
        change.execute("DELETE FROM test_notes WHERE project_id = ?1", [project])?;
        Ok(())
    }
}

/// Its tables, in which it keeps reminders and notes about Projects.
pub static MIGRATIONS: [Migration; 2] = [
    Migration {
        name: "reminders",
        sql: "CREATE TABLE test_reminders (
            id INTEGER PRIMARY KEY,
            project_id INTEGER NOT NULL,
            due_at INTEGER NOT NULL,
            title TEXT NOT NULL,
            text TEXT NOT NULL
        ) STRICT;
        CREATE INDEX test_reminders_by_time ON test_reminders (due_at);",
    },
    Migration {
        name: "notes",
        sql: "CREATE TABLE test_notes (project_id INTEGER NOT NULL, note TEXT NOT NULL) STRICT;",
    },
];

static COMMANDS: [CommandInfo; 1] = [CommandInfo {
    name: "remind",
    about: "Remind the Channels of a Project of something later",
    arguments: &[
        Argument {
            name: "project",
            help: "The id of the Project",
        },
        Argument {
            name: "minutes",
            help: "In how many minutes",
        },
        Argument {
            name: "title",
            help: "What to say",
        },
        Argument {
            name: "text",
            help: "And more",
        },
    ],
}];

/// `remind <project> <minutes> <title> <text>`: keeps a reminder, and has the job look when it is due.
async fn remind(core: Core, arguments: Vec<String>) -> Result<String, String> {
    let [project, minutes, title, text]: [String; 4] = arguments.try_into().unwrap();
    let project: i64 = project.parse().map_err(|_| "the project is a number")?;
    let minutes: i64 = minutes.parse().map_err(|_| "the minutes are a number")?;
    let due = core.clock().now() + SignedDuration::from_mins(minutes);
    let keep = move |change: &Change<'_>| {
        let sql =
            "INSERT INTO test_reminders (project_id, due_at, title, text) VALUES (?1, ?2, ?3, ?4)";
        change.execute(sql, (project, due.as_millisecond(), title, text))?;
        Ok(())
    };
    core.write(keep).await.map_err(|error| error.to_string())?;
    core.wake("reminders");
    Ok(format!("Reminds in {minutes} minutes."))
}

/// The job that sends each reminder to the Channels of its Project once it is due, and then deletes it, in one
/// transaction.
#[derive(Default)]
struct Reminders {
    /// If there is one, a run waits until it is dropped.
    held: Mutex<Option<watch::Receiver<bool>>>,
    under_way: watch::Sender<bool>,
}

impl Job for Reminders {
    fn name(&self) -> &'static str {
        "reminders"
    }

    fn run(&self, core: Core) -> Pin<Box<dyn Future<Output = Next> + Send>> {
        let held = lock(&self.held).clone();
        let under_way = self.under_way.clone();
        Box::pin(async move {
            let now = core.clock().now();
            if let Some(mut held) = held {
                under_way.send_replace(true);
                let _ = held.wait_for(|_| false).await;
            }
            let send = move |change: &Change<'_>| {
                let mut due = change.prepare(
                    "SELECT id, project_id, title, text FROM test_reminders WHERE due_at <= ?1 ORDER BY id",
                )?;
                let due = due.query_map([now.as_millisecond()], |row| {
                    let message = Message {
                        title: row.get(2)?,
                        text: row.get(3)?,
                    };
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, message))
                })?;
                for reminder in due.collect::<Result<Vec<_>, _>>()? {
                    let (id, project, message) = reminder;
                    change.notify(project, &message)?;
                    change.execute("DELETE FROM test_reminders WHERE id = ?1", [id])?;
                }
                let next: Option<i64> =
                    change.query_row("SELECT min(due_at) FROM test_reminders", [], |row| {
                        row.get(0)
                    })?;
                Ok(next)
            };
            match core.write(send).await {
                Ok(Some(next)) => Next::At(Timestamp::from_millisecond(next).unwrap()),
                Ok(None) => Next::WhenWoken,
                Err(error) => panic!("the reminders could not be sent: {error}"),
            }
        })
    }
}

/// Refuses `categories` for `seconds`.
pub fn refuse(
    categories: &'static [Category],
    scope: Scope,
    seconds: u32,
    reason: &'static Reason,
) -> Answer {
    Answer::Refuse(Refusal {
        categories,
        scope,
        seconds,
        reason,
    })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
