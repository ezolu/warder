//! A small Extension, as a binary built on the core passes one (ADR 0017).

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
};

use askama::Template;
use jiff::{SignedDuration, Timestamp};
use tokio::sync::{oneshot, watch};
use warder::{
    extension::{
        Access, Answer, Argument, Asked, Banner, Category, Change, ClosedOrganisation,
        CommandAnswer, CommandInfo, Core, Extension, Icon, Item, Job, Limits, LimitsAnswer, Member,
        Menu, Message, Migration, Next, Organisations, Pages, Places, PlacesAnswer, Ready, Reason,
        Refusal, Reply, Request, Role, Scope, Tables, To, Tone, Unreadable, Viewing,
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

/// What it answers when it is asked what to put into the places of a page.
#[derive(Clone)]
pub enum PlacesRule {
    /// These, after a moment.
    Are(Places),
    /// These, at once.
    AreNow(Places),
    /// That they cannot be read.
    Unreadable,
    /// It panics as it is asked.
    Panics,
    /// It panics as it works on the answer.
    PanicsLater,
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
    /// Where its form for paying leads.
    pay_site: String,
    /// What other servers called it with: who was signed in, and what was sent.
    calls: Arc<Mutex<Vec<(bool, String)>>>,
    places: Mutex<PlacesRule>,
    /// What it was asked to fill the places for, in order.
    viewed: Arc<watch::Sender<Vec<Viewing>>>,
    organisations: Organisations,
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
            pay_site: PAY_SITE.to_owned(),
            calls: Arc::default(),
            places: Mutex::new(PlacesRule::AreNow(Places::default())),
            viewed: Arc::default(),
            organisations: Organisations::One,
        })
    }

    /// One that holds many Organisations, and sends a User who belongs to none to its page `/welcome`.
    pub fn of_many() -> Arc<Self> {
        Self::of_many_sending_to("/welcome")
    }

    /// The same, sending a User who belongs to none to `without_any`.
    pub fn of_many_sending_to(without_any: &'static str) -> Arc<Self> {
        let mut extension = Arc::into_inner(Self::new()).unwrap();
        extension.organisations = Organisations::Many { without_any };
        Arc::new(extension)
    }

    /// One whose form for paying leads to `site`.
    pub fn paying_at(site: &str) -> Arc<Self> {
        let mut extension = Arc::into_inner(Self::new()).unwrap();
        extension.pay_site = site.to_owned();
        Arc::new(extension)
    }

    /// What other servers called it with, each as whether someone was signed in and what was sent, and forgets it.
    pub fn calls(&self) -> Vec<(bool, String)> {
        std::mem::take(&mut lock(&self.calls))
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

    /// From now on, it answers as `rule` says when it is asked what to put into the places of a page.
    pub fn fill(&self, rule: PlacesRule) {
        *lock(&self.places) = rule;
    }

    /// The pages that it was asked to fill the places of so far, and forgets them.
    pub fn viewed(&self) -> Vec<Viewing> {
        self.viewed.send_replace(Vec::new())
    }

    /// What it was asked so far, and forgets it.
    pub fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut lock(&self.asked))
    }
}

impl Extension for TestExtension {
    fn organisations(&self) -> Organisations {
        self.organisations
    }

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

    fn places(&self, viewing: &Viewing) -> PlacesAnswer {
        self.viewed
            .send_modify(|viewed| viewed.push(viewing.clone()));
        match lock(&self.places).clone() {
            PlacesRule::AreNow(places) => PlacesAnswer::now(Ok(places)),
            PlacesRule::Are(places) => PlacesAnswer::when(async move {
                tokio::task::yield_now().await;
                Ok(places)
            }),
            PlacesRule::Unreadable => PlacesAnswer::when(async { Err(Unreadable) }),
            PlacesRule::Panics => panic!("the test Extension panics as it is asked"),
            PlacesRule::PanicsLater => PlacesAnswer::when(async {
                tokio::task::yield_now().await;
                panic!("the test Extension panics as it answers")
            }),
            PlacesRule::Hang => PlacesAnswer::when(std::future::pending()),
        }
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

    fn pages(&self) -> Pages {
        pages(&self.pay_site, self.calls.clone())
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

/// Where it sends those who pay, unless it is told otherwise.
pub const PAY_SITE: &str = "https://pay.example.com";

/// Where links in the places may lead, besides [`PAY_SITE`].
pub const DOCS_SITE: &str = "https://docs.example.com";

/// Something in every place, with words that a page must escape, an icon of the core's and one of its own, and links
/// within Warder and to the sites that it lists.
pub fn every_place() -> Places {
    let to_billing = || To::InOrganisation("/billing".to_owned());
    Places {
        menu: Some(Menu {
            label: "Acme <b>Cloud</b>".to_owned(),
            items: vec![
                Item::new("Plans", To::OfInstallation("/plans".to_owned()))
                    .with_icon(Icon::Core("folder".to_owned())),
                Item::new("Billing", to_billing()).with_icon(Icon::Own("receipt".to_owned())),
            ],
        }),
        banner: Some(Banner {
            tone: Tone::Warning,
            text: "The trial ends <i>soon</i>.".to_owned(),
            link: Some(Item::new(
                "Choose a plan",
                To::Site(format!("{PAY_SITE}/plans")),
            )),
        }),
        organisation_tabs: vec![Item::new("Billing", to_billing())],
        operator_tabs: vec![Item::new(
            "Installation plans",
            To::OfInstallation("/installation/plans".to_owned()),
        )],
        account_links: vec![
            Item::new("Help", To::Site(format!("{DOCS_SITE}/help")))
                .with_icon(Icon::Core("scroll-text".to_owned())),
        ],
        sign_in_links: vec![Item::new(
            "Create an account",
            To::OfInstallation("/plans".to_owned()),
        )],
        closed_organisation: Some(ClosedOrganisation {
            text: "The trial is <i>over</i>.".to_owned(),
            link: Some(Item::new(
                "Choose a plan",
                To::Site(format!("{PAY_SITE}/plans")),
            )),
        }),
    }
}

/// What another server has to send along to call it.
pub const SIGNATURE: &str = "signed-by-the-provider";

/// Its stylesheet, which only its own pages load.
pub const STYLESHEET: &str = ".plan { font-weight: 600; }\n";

/// Its icons.
pub const ICONS: &str = r#"<svg xmlns="http://www.w3.org/2000/svg">
<symbol id="receipt" viewBox="0 0 24 24"><path d="M4 2v20l4-2 4 2 4-2 4 2V2"/></symbol>
</svg>
"#;

/// A page of each kind: one for anyone, for any User who is signed in, for an Admin and above, for an Operator, and one
/// that another server calls. The page of billing has a form that leads back to it, and one that leads to `pay_site`.
fn pages(pay_site: &str, calls: Arc<Mutex<Vec<(bool, String)>>>) -> Pages {
    let to_pay = format!("{pay_site}/checkout");
    Pages::new()
        .stylesheet(STYLESHEET)
        .icons(ICONS)
        .forms_lead_to(pay_site)
        .links_lead_to(DOCS_SITE)
        .get("/plans", Access::Anyone, async |request: Request| {
            let may_bill = request.member().is_some_and(|it| it.role >= Role::Admin);
            let middle = Plans {
                request: &request,
                may_bill,
            };
            let middle = middle.render().unwrap();
            Reply::split(
                "Plans",
                "Choose how long Warder keeps what it is sent.",
                middle,
            )
        })
        .get("/welcome", Access::SignedIn, async |request: Request| {
            let user = request.user().unwrap();
            let middle = Heading {
                title: "Welcome",
                text: &format!("Hello, {}.", user.name),
            };
            Reply::signed_in("Welcome", middle.render().unwrap())
        })
        .get(
            "/billing",
            Access::Member(Role::Admin),
            async |request: Request| billing(&request, request.query("chosen"), 200),
        )
        .post(
            "/billing",
            Access::Member(Role::Admin),
            async |request: Request| match request.field("plan") {
                Some(plan @ ("small" | "large")) => {
                    let address = format!("/billing?chosen={plan}");
                    Reply::redirect(request.in_organisation(&address))
                }
                _ => billing(&request, None, 422),
            },
        )
        .post(
            "/billing/pay",
            Access::Member(Role::Admin),
            move |request: Request| {
                // A site that it did not list, if it is asked for.
                let to_pay = match request.field("to") {
                    Some("elsewhere") => "https://elsewhere.example.com/checkout".to_owned(),
                    _ => to_pay.clone(),
                };
                async move { Reply::to_site(&to_pay) }
            },
        )
        .get(
            "/billing/{invoice}",
            Access::Member(Role::Admin),
            async |request: Request| {
                if request.parameter("invoice") != Some("1") {
                    return Reply::not_found();
                }
                let middle = Heading {
                    title: "Invoice 1",
                    text: "Nothing to pay.",
                };
                Reply::signed_in("Invoice 1", middle.render().unwrap())
            },
        )
        .get(
            "/installation/plans",
            Access::Operator,
            async |request: Request| {
                assert!(request.is_operator());
                let middle = Heading {
                    title: "Plans of the installation",
                    text: "Two plans.",
                };
                Reply::signed_in("Plans of the installation", middle.render().unwrap())
            },
        )
        .post(
            "/hooks/paid",
            Access::OutsideCall,
            move |request: Request| {
                let calls = calls.clone();
                async move {
                    if request.header("x-signature") != Some(SIGNATURE) {
                        return Reply::plain(401, "text/plain", "not signed\n");
                    }
                    let sent = String::from_utf8(request.body().to_vec()).unwrap();
                    lock(&calls).push((request.is_signed_in() || request.member().is_some(), sent));
                    Reply::plain(200, "text/plain", "ok\n")
                }
            },
        )
}

fn billing(request: &Request, chosen: Option<&str>, status: u16) -> Reply {
    let middle = Billing { request, chosen }.render().unwrap();
    Reply::signed_in("Billing", middle).with_status(status)
}

#[derive(Template)]
#[template(
    ext = "html",
    source = r#"<p>{% if let Some(user) = request.user() %}Signed in as {{ user.name }}.{% else %}Not signed in.{% endif %}</p>
<ul><li class="plan">Small</li><li class="plan">Large</li></ul>
{%- if may_bill %}
<a href="{{ request.in_organisation("/billing") }}">Billing</a>
{%- endif %}"#
)]
struct Plans<'a> {
    request: &'a Request,
    /// Only those who may open the billing see the link to it.
    may_bill: bool,
}

#[derive(Template)]
#[template(ext = "html", source = "<h1>{{ title }}</h1>\n<p>{{ text }}</p>")]
struct Heading<'a> {
    title: &'a str,
    text: &'a str,
}

#[derive(Template)]
#[template(
    ext = "html",
    source = r#"<h1>{{ request.own_icon("receipt") }}Billing</h1>
{{ request.tabs() }}
{%- if let Some(chosen) = chosen %}
<p class="banner" data-variant="success">You chose the {{ chosen }} plan.</p>
{%- endif %}
<form method="post" action="{{ request.in_organisation("/billing") }}">
{{ request.form_token() }}
<label for="plan">Plan</label>
<input id="plan" name="plan" value="">
<button type="submit">Choose plan</button>
</form>
<form method="post" action="{{ request.in_organisation("/billing/pay") }}">
{{ request.form_token() }}
<button type="submit">{{ request.icon("chevron-right") }}Pay</button>
</form>
<p><a href="{{ request.in_organisation("/billing/1") }}">Invoice 1</a></p>"#
)]
struct Billing<'a> {
    request: &'a Request,
    chosen: Option<&'a str>,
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
