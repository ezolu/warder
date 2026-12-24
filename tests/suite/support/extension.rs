//! A small Extension, as a binary built on the core passes one (ADR 0017).

use std::{
    collections::hash_map::RandomState,
    future::Future,
    hash::{BuildHasher, Hasher},
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
};

use askama::Template;
use jiff::{SignedDuration, Timestamp};
use tokio::sync::{oneshot, watch};
use warder::{
    extension::{
        AcceptError, Access, Answer, Argument, Asked, Banner, Category, Change, ClosedOrganisation,
        CommandAnswer, CommandInfo, Core, CreateError, Email, Extension, FoundOrganisation, Icon,
        Item, Job, Limits, LimitsAnswer, Member, Membership, Menu, Message, Migration, Next, Of,
        OpenInvitation, Organisations, Pages, Places, PlacesAnswer, Project, ProjectState, Ready,
        Reason, Refusal, Reply, Request, Role, Scope, Tables, To, Tone, TwoFactorUse, Unreadable,
        User, Viewing,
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
    /// These, valid for this long from the moment they are asked.
    HoldFor(Limits, SignedDuration),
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

/// Takes everything, leaves the Operators to the core's default and gives the installation's limits until it is told otherwise, and
/// keeps what it was asked.
pub struct TestExtension {
    rule: Mutex<Rule>,
    asked: Mutex<Vec<Asked>>,
    ready: Mutex<Option<oneshot::Receiver<()>>>,
    /// Who the Operators are, if it has been told; else the core's default decides.
    operators: Mutex<Option<Operators>>,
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
    log_disk_cap: bool,
    operators_use_2fa: bool,
    /// Whom it emails, in the Purge's transaction, that a Project is purged.
    emails_when_purged: Option<&'static str>,
}

impl TestExtension {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            rule: Mutex::new(Box::new(|_| Answer::Take)),
            asked: Mutex::default(),
            ready: Mutex::default(),
            operators: Mutex::default(),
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
            log_disk_cap: true,
            operators_use_2fa: false,
            emails_when_purged: None,
        })
    }

    /// One whose installation starts without the Log disk cap.
    pub fn without_log_disk_cap() -> Arc<Self> {
        let mut extension = Arc::into_inner(Self::new()).unwrap();
        extension.log_disk_cap = false;
        Arc::new(extension)
    }

    /// One that emails `to` in the Purge's transaction that a Project is purged.
    pub fn emailing_when_purged(to: &'static str) -> Arc<Self> {
        let mut extension = Arc::into_inner(Self::new()).unwrap();
        extension.emails_when_purged = Some(to);
        Arc::new(extension)
    }

    /// One that holds many Organisations, whose Operators have to use 2FA.
    pub fn of_many_whose_operators_use_2fa() -> Arc<Self> {
        let mut extension = Arc::into_inner(Self::of_many()).unwrap();
        extension.operators_use_2fa = true;
        Arc::new(extension)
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
        *lock(&self.operators) = Some(Box::new(rule));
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

    fn starts_with_log_disk_cap(&self) -> bool {
        self.log_disk_cap
    }

    fn operators_use_two_factor(&self) -> bool {
        self.operators_use_2fa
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
        match &*lock(&self.operators) {
            Some(rule) => rule(member),
            None => Defaults(self.organisations).is_operator(member),
        }
    }

    fn limits(&self, organisation_id: i64) -> LimitsAnswer {
        let rule = *lock(&self.limits);
        let asked = self.limits_asked.clone();
        let now = lock(&self.core).as_ref().map(|core| core.clock().now());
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
                LimitsRule::HoldFor(limits, held) => Ok(Limits {
                    valid_until: now.map(|now| now + held),
                    ..limits
                }),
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
        if let Some(to) = self.emails_when_purged {
            let email = Email {
                to: to.to_owned(),
                subject: format!("Project {project} is purged"),
                text: "Nothing is left of it.\n".to_owned(),
            };
            assert!(change.send_email(Of::User, email)?, "no mail server");
        }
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
                Item::button("Pay now", To::InOrganisation("/billing/pay".to_owned()))
                    .with_icon(Icon::Own("receipt".to_owned())),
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
<symbol id="receipt" viewBox="0 0 24 24"><path d="M4 2v20l4-2 4 2 4-2 4 2V2z"/></symbol>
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
            welcome(&request, None, 200).await
        })
        .post(
            "/welcome/organisations",
            Access::SignedIn,
            async |request: Request| create_organisation(request).await,
        )
        .post(
            "/welcome/invitations/{invitation}",
            Access::SignedIn,
            async |request: Request| accept(request).await,
        )
        .get("/sign-up", Access::Anyone, async |request: Request| {
            let middle = SignUp { request: &request }.render().unwrap();
            Reply::split("Sign up", "Start with your email address.", middle)
        })
        .post("/sign-up", Access::Anyone, async |request: Request| {
            ask_to_sign_up(request).await
        })
        .get(
            "/sign-up/{token}",
            Access::Anyone,
            async |request: Request| match sign_up_address(&request).await {
                Some(email) => sign_up_form(&request, &email, None, 200),
                None => link_ended(),
            },
        )
        .post(
            "/sign-up/{token}",
            Access::Anyone,
            async |request: Request| sign_up(request).await,
        )
        .get(
            "/installation/people",
            Access::Operator,
            async |request: Request| people(&request).await,
        )
        .post(
            "/installation/people/{user}/two-factor",
            Access::Operator,
            async |request: Request| turn_off_two_factor(request).await,
        )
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
        .get("/client", Access::Anyone, async |request: Request| {
            Reply::plain(200, "text/plain", request.client_address().to_string())
        })
        .post(
            "/hooks/client",
            Access::OutsideCall,
            async |request: Request| {
                Reply::plain(200, "text/plain", request.client_address().to_string())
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

/// The plan that an Organisation starts with.
pub const FIRST_PLAN: &str = "trial";

/// What can go wrong as it creates Users and Organisations.
enum Failed {
    Create(CreateError),
    /// The link to sign up was used meanwhile.
    Used,
    Storage(Error),
}

impl From<Error> for Failed {
    fn from(error: Error) -> Self {
        Self::Storage(error)
    }
}

impl From<CreateError> for Failed {
    fn from(error: CreateError) -> Self {
        Self::Create(error)
    }
}

/// The page for a User in no Organisation, or any: their open Invitations, each with a button to join, and a form to
/// create an Organisation of their own.
async fn welcome(request: &Request, problem: Option<&str>, status: u16) -> Reply {
    let user = request.user().unwrap();
    let id = user.id;
    let invitations = request
        .core()
        .read(move |reading| reading.invitations_to(id));
    let invitations = invitations.await.unwrap();
    let middle = Welcome {
        request,
        user: &user,
        invitations: &invitations,
        problem,
    };
    Reply::signed_in("Welcome", middle.render().unwrap()).with_status(status)
}

/// Creates an Organisation for the User who is signed in, with its plan in its own table, in one transaction.
async fn create_organisation(request: Request) -> Reply {
    let user = request.user().unwrap().id;
    let name = request.field("name").unwrap_or_default().to_owned();
    let create = move |change: &Change<'_>| {
        let created = change.create_organisation(&name, user)?;
        start_plan(change, created.organisation_id)
    };
    match request.core().write(create).await {
        Ok(organisation) => {
            email_owners(request.core(), &organisation);
            Reply::redirect(request.in_organisation_at(&organisation, "/"))
        }
        Err(Failed::Create(CreateError::Problem { problem, .. })) => {
            welcome(&request, Some(problem), 422).await
        }
        Err(Failed::Create(CreateError::OnlyOne)) => {
            let problem = "This installation holds one Organisation.";
            welcome(&request, Some(problem), 422).await
        }
        Err(Failed::Create(error)) => panic!("the Organisation was not created: {error}"),
        Err(Failed::Used) => unreachable!("it uses no link"),
        Err(Failed::Storage(error)) => panic!("the Organisation was not created: {error}"),
    }
}

/// Keeps the plan of the Organisation with the id `organisation`, which was just created, and returns it as it is found.
fn start_plan(change: &Change<'_>, organisation: i64) -> Result<FoundOrganisation, Failed> {
    let sql = "INSERT INTO test_accounts (organisation_id, plan) VALUES (?1, ?2)";
    change.execute(sql, (organisation, FIRST_PLAN))?;
    Ok(change.organisation(organisation)?.unwrap())
}

/// Tells the Owners of `organisation` by email that it was created, with a link into it.
fn email_owners(core: &Core, organisation: &FoundOrganisation) {
    let (id, name) = (organisation.id, organisation.name.clone());
    let link = core.email_link_in(organisation, "/projects");
    let reading = core.clone();
    core.send_email(Of::Organisation(id), async move {
        let owners = reading.read(move |reading| reading.owners_of(id)).await;
        let owner = owners.ok()?.into_iter().next()?;
        Some(Email {
            to: owner.email,
            subject: format!("Welcome to {name}"),
            text: format!("Create its first Project here:\n\n{link}\n"),
        })
    });
}

/// Accepts an Invitation for the User who is signed in.
async fn accept(request: Request) -> Reply {
    let user = request.user().unwrap().id;
    let Some(Ok(invitation)) = request.parameter("invitation").map(str::parse::<i64>) else {
        return Reply::not_found();
    };
    let join = move |change: &Change<'_>| change.accept_invitation(invitation, user);
    match request.core().write(join).await {
        Ok(Membership { organisation, .. }) => {
            Reply::redirect(request.in_organisation_at(&organisation, "/"))
        }
        Err(AcceptError::OtherUser) => Reply::forbidden(),
        Err(AcceptError::Ended) => {
            welcome(
                &request,
                Some("That Invitation can no longer be used."),
                410,
            )
            .await
        }
        Err(AcceptError::Storage(error)) => panic!("the Invitation was not accepted: {error}"),
    }
}

/// A token for a link, which nobody can guess.
fn random_token() -> String {
    let mut token = String::new();
    for _ in 0..4 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u8(0);
        token.push_str(&format!("{:016x}", hasher.finish()));
    }
    token
}

/// Keeps a link to sign up with the address that was typed, and emails it there; or, if the address has a User, emails
/// that they can sign in. The page is the same either way, and as quick: the email is written when it is its turn.
async fn ask_to_sign_up(request: Request) -> Reply {
    let email = request
        .field("email")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if !email.contains('@') || !request.core().can_email() {
        let middle = SignUp { request: &request }.render().unwrap();
        return Reply::split("Sign up", "Enter an email address.", middle).with_status(422);
    }
    let token = random_token();
    let keep = {
        let (token, email) = (token.clone(), email.clone());
        move |change: &Change<'_>| {
            let sql = "INSERT INTO test_sign_ups (token, email) VALUES (?1, ?2)";
            change.execute(sql, (token, email))
        }
    };
    request.core().write(keep).await.unwrap();
    let core = request.core().clone();
    let (sign_up, sign_in) = (
        core.email_link_of_installation(&format!("/sign-up/{token}")),
        core.email_link_of_installation("/sign-in"),
    );
    let to = email.clone();
    request.core().send_email(Of::User, async move {
        let address = to.clone();
        let user = core
            .read(move |reading| reading.user_with_email(&address))
            .await;
        let text = match user.ok()? {
            Some(_) => format!(
                "You have a sign-in with this address already. Sign in here:\n\n{sign_in}\n"
            ),
            None => format!("Create your Organisation here:\n\n{sign_up}\n"),
        };
        Some(Email {
            to,
            subject: "Sign up for Warder".to_owned(),
            text,
        })
    });
    let middle = Text {
        text: &format!("We sent a link to {email}."),
    };
    Reply::split("Check your email", "", middle.render().unwrap())
}

/// The page of a link to sign up that does not work, or not any more.
fn link_ended() -> Reply {
    let middle = Text {
        text: "Ask for another link to sign up.",
    };
    Reply::split(
        "This link does not work any more",
        "",
        middle.render().unwrap(),
    )
    .with_status(410)
}

/// The address that the link to sign up was sent to, if it still works.
async fn sign_up_address(request: &Request) -> Option<String> {
    let token = request.parameter("token")?.to_owned();
    let find = move |reading: &warder::extension::Reading<'_>| {
        let sql = "SELECT email FROM test_sign_ups WHERE token = ?1";
        let mut query = reading.prepare(sql)?;
        let mut rows = query.query_map([token], |row| row.get::<_, String>(0))?;
        Ok::<_, Error>(rows.next().transpose()?)
    };
    request.core().read(find).await.unwrap()
}

fn sign_up_form(request: &Request, email: &str, problem: Option<&str>, status: u16) -> Reply {
    let middle = SignUpForm {
        request,
        token: request.parameter("token").unwrap(),
        email,
        problem,
    };
    Reply::split("Create your Organisation", "", middle.render().unwrap()).with_status(status)
}

/// Creates the User with the address that the link proved, their Organisation, its plan, and their session, in one
/// transaction, which uses the link up.
async fn sign_up(request: Request) -> Reply {
    let Some(email) = sign_up_address(&request).await else {
        return link_ended();
    };
    let field = |name| request.field(name).unwrap_or_default().to_owned();
    let (name, password, organisation) = (field("name"), field("password"), field("organisation"));
    let core = request.core().clone();
    let new = match core.new_user(&name, &email, password).await {
        Ok(new) => new,
        Err(CreateError::Problem { problem, .. }) => {
            return sign_up_form(&request, &email, Some(problem), 422);
        }
        Err(error) => panic!("the User was not made: {error}"),
    };
    let (token, browser) = (
        request.parameter("token").unwrap().to_owned(),
        request.browser(),
    );
    let create = move |change: &Change<'_>| {
        let sql = "DELETE FROM test_sign_ups WHERE token = ?1";
        if change.execute(sql, [token])? == 0 {
            return Err(Failed::Used);
        }
        let user = change.create_user(new)?;
        let created = change.create_organisation(&organisation, user.id)?;
        let found = start_plan(change, created.organisation_id)?;
        let sign_in = change.sign_in(user, &browser)?;
        Ok((found, sign_in))
    };
    match core.write(create).await {
        Ok((organisation, sign_in)) => {
            email_owners(&core, &organisation);
            let to = request.in_organisation_at(&organisation, "/");
            Reply::redirect(to).signing_in(sign_in)
        }
        Err(Failed::Create(CreateError::Problem { problem, .. })) => {
            sign_up_form(&request, &email, Some(problem), 422)
        }
        Err(Failed::Create(CreateError::EmailTaken) | Failed::Used) => link_ended(),
        Err(Failed::Create(error)) => panic!("nobody signed up: {error}"),
        Err(Failed::Storage(error)) => panic!("nobody signed up: {error}"),
    }
}

/// An Organisation as the Operator's page shows it.
struct ShownOrganisation {
    organisation: FoundOrganisation,
    owners: Vec<User>,
    /// With the Events taken in the current hour.
    projects: Vec<(Project, i64)>,
}

/// A User as the Operator's page shows it.
struct ShownUser {
    user: User,
    memberships: Vec<Membership>,
    two_factor: Option<TwoFactorUse>,
}

/// The Operator's page that finds what its address asks for, as `?q=`: Organisations by name, id or the id in their
/// address, and Users by name, email address or id.
async fn people(request: &Request) -> Reply {
    let asked = request.query("q").unwrap_or_default().to_owned();
    let core = request.core().clone();
    let find = {
        let asked = asked.clone();
        move |reading: &warder::extension::Reading<'_>| {
            let id = asked.parse::<i64>().ok();
            let mut organisations = match id {
                Some(id) => reading.organisation(id)?.into_iter().collect(),
                None => reading.find_organisations(&asked)?,
            };
            if let Some(at) = reading.organisation_at(&asked)? {
                organisations.push(at);
            }
            let mut users = match id {
                Some(id) => reading.user(id)?.into_iter().collect(),
                None => reading.find_users(&asked)?,
            };
            if let Some(user) = reading.user_with_email(&asked)?
                && !users.contains(&user)
            {
                users.push(user);
            }
            let organisations = organisations.into_iter().map(|organisation| {
                let owners = reading.owners_of(organisation.id)?;
                let projects = reading.projects_of(organisation.id)?;
                Ok::<_, Error>((organisation, owners, projects))
            });
            let organisations: Vec<_> = organisations.collect::<Result<_, _>>()?;
            let users = users.into_iter().map(|user| {
                Ok::<_, Error>(ShownUser {
                    memberships: reading.organisations_of(user.id)?,
                    two_factor: reading.two_factor_of(user.id)?,
                    user,
                })
            });
            let users: Vec<_> = users.collect::<Result<_, _>>()?;
            Ok::<_, Error>((organisations, users))
        }
    };
    let (found, users) = core.read(find).await.unwrap();
    let now = core.clock().now();
    let hour = now - SignedDuration::from_secs(now.as_second().rem_euclid(3600));
    let (usage, mut organisations) = (core.usage(), Vec::new());
    for (organisation, owners, projects) in found {
        let mut counted = Vec::new();
        for project in projects {
            let hours = usage.hours(project.id, hour, now + SignedDuration::from_secs(1));
            let events = hours.await.unwrap().iter().map(|it| it.taken.events).sum();
            counted.push((project, events));
        }
        organisations.push(ShownOrganisation {
            organisation,
            owners,
            projects: counted,
        });
    }
    let middle = People {
        request,
        asked: &asked,
        organisations: &organisations,
        users: &users,
    };
    Reply::signed_in("People", middle.render().unwrap())
}

/// Turns off the 2FA of a User, as the Operator asked.
async fn turn_off_two_factor(request: Request) -> Reply {
    let operator = request.operator().unwrap();
    let Some(Ok(user)) = request.parameter("user").map(str::parse::<i64>) else {
        return Reply::not_found();
    };
    let turn_off = move |change: &Change<'_>| {
        change.turn_off_two_factor(user, &operator)?;
        change.user(user)
    };
    match request.core().write(turn_off).await.unwrap() {
        Some(user) => {
            let address = format!("/installation/people?q={}", user.email);
            Reply::redirect(request.of_installation(&address))
        }
        None => Reply::not_found(),
    }
}

fn state(project: &Project) -> &'static str {
    match project.state {
        ProjectState::Active => "active",
        ProjectState::Archived => "archived",
        ProjectState::PendingDeletion => "pending deletion",
    }
}

#[derive(Template)]
#[template(
    ext = "html",
    source = r#"<div class="ink-stack" data-gap="6">
<h1 class="ink-heading">Welcome</h1>
<p class="ink-text">Hello, {{ user.name }}.</p>
{%- if let Some(problem) = problem %}
<div class="ink-alert" role="alert" data-status="error">{{ request.icon("circle-x") }}<div class="ink-alert-body"><div class="ink-alert-text">{{ problem }}</div></div></div>
{%- endif %}
{%- for invitation in invitations %}
<form class="ink-stack" data-align="start" method="post" action="{{ request.of_installation(&format!("/welcome/invitations/{}", invitation.id)) }}">
{{ request.form_token() }}
<p class="ink-text">{{ invitation.inviter }} invited you to {{ invitation.organisation.name }} as {{ invitation.role.name() }}.</p>
<button class="ink-button" type="submit">Join {{ invitation.organisation.name }}</button>
</form>
{%- endfor %}
<form class="ink-stack" data-align="start" method="post" action="{{ request.of_installation("/welcome/organisations") }}">
{{ request.form_token() }}
<div class="ink-field">
<label class="ink-field-label" for="name">Name of the Organisation</label>
<input class="ink-input" id="name" name="name" value="">
</div>
<button class="ink-button" type="submit">Create Organisation</button>
</form>
</div>"#
)]
struct Welcome<'a> {
    request: &'a Request,
    user: &'a User,
    invitations: &'a [OpenInvitation],
    problem: Option<&'a str>,
}

#[derive(Template)]
#[template(
    ext = "html",
    source = r#"<form class="ink-stack" method="post" action="{{ request.of_installation("/sign-up") }}">
{{ request.form_token() }}
<div class="ink-field">
<label class="ink-field-label" for="email">Email</label>
<input class="ink-input" id="email" name="email" type="email" value="">
</div>
<button class="ink-button" type="submit">Email me a link</button>
</form>"#
)]
struct SignUp<'a> {
    request: &'a Request,
}

#[derive(Template)]
#[template(
    ext = "html",
    source = r#"{%- if let Some(problem) = problem %}
<div class="ink-alert" role="alert" data-status="error">{{ request.icon("circle-x") }}<div class="ink-alert-body"><div class="ink-alert-text">{{ problem }}</div></div></div>
{%- endif %}
<form class="ink-stack" method="post" action="{{ request.of_installation(&format!("/sign-up/{}", self.token)) }}">
{{ request.form_token() }}
<p class="ink-text">You sign in with {{ email }}.</p>
<div class="ink-field">
<label class="ink-field-label" for="name">Your name</label>
<input class="ink-input" id="name" name="name" value="">
</div>
<div class="ink-field">
<label class="ink-field-label" for="password">Password</label>
<input class="ink-input" id="password" name="password" type="password" value="">
</div>
<div class="ink-field">
<label class="ink-field-label" for="organisation">Name of the Organisation</label>
<input class="ink-input" id="organisation" name="organisation" value="">
</div>
<button class="ink-button" type="submit">Create Organisation</button>
</form>"#
)]
struct SignUpForm<'a> {
    request: &'a Request,
    token: &'a str,
    email: &'a str,
    problem: Option<&'a str>,
}

#[derive(Template)]
#[template(
    ext = "html",
    source = r#"<div class="ink-stack" data-gap="6">
<h1 class="ink-heading">People</h1>
<p class="ink-text">Found for “{{ asked }}”, by name, email address or id.</p>
<h2 class="ink-heading">Organisations</h2>
<div class="settings">
{%- for shown in organisations %}
<section>
<div>
<h3 class="ink-heading">{{ shown.organisation.name }}</h3>
<p class="ink-text">Id {{ shown.organisation.id }}, at /o/{{ shown.organisation.public_id }}{% if shown.organisation.is_closed %}, closed{% endif %}.</p>
</div>
<div class="ink-stack">
<p class="ink-text">Owners:{% for owner in shown.owners %} {{ owner.email }}{% endfor %}</p>
<ul class="ink-list" role="list">
{%- for (project, events) in shown.projects %}
<li class="ink-list-item">{{ project.id }} {{ project.name }} ({{ self::state(project) }}): {{ events }} Events this hour</li>
{%- endfor %}
</ul>
</div>
</section>
{%- endfor %}
</div>
<h2 class="ink-heading">Users</h2>
<div class="settings">
{%- for shown in users %}
<section>
<div>
<h3 class="ink-heading">{{ shown.user.name }}</h3>
<p class="ink-text">{{ shown.user.email }}, id {{ shown.user.id }}.</p>
</div>
<div class="ink-stack">
<p class="ink-text">Organisations:{% for membership in shown.memberships %} {{ membership.organisation.name }} as {{ membership.role.name() }}{% endfor %}</p>
{%- if let Some(two_factor) = shown.two_factor %}
<p class="ink-text">Uses 2FA since {{ two_factor.since }}{% if let Some(at) = two_factor.signed_in_at %}, last signed in with it at {{ at }}{% else %}, not signed in with it yet{% endif %}.</p>
<form class="ink-stack" data-align="start" method="post" action="{{ request.of_installation(&format!("/installation/people/{}/two-factor", shown.user.id)) }}">
{{ request.form_token() }}
<button class="ink-button" type="submit">Turn off 2FA of {{ shown.user.email }}</button>
</form>
{%- else %}
<p class="ink-text">Does not use 2FA.</p>
{%- endif %}
</div>
</section>
{%- endfor %}
</div>
</div>"#
)]
struct People<'a> {
    request: &'a Request,
    asked: &'a str,
    organisations: &'a [ShownOrganisation],
    users: &'a [ShownUser],
}

fn billing(request: &Request, chosen: Option<&str>, status: u16) -> Reply {
    let middle = Billing { request, chosen }.render().unwrap();
    Reply::signed_in("Billing", middle).with_status(status)
}

#[derive(Template)]
#[template(
    ext = "html",
    source = r#"<p class="ink-text">{% if let Some(user) = request.user() %}Signed in as {{ user.name }}.{% else %}Not signed in.{% endif %}</p>
<ul class="ink-list" role="list"><li class="ink-list-item plan">Small</li><li class="ink-list-item plan">Large</li></ul>
{%- if may_bill %}
<a class="ink-link" data-standalone href="{{ request.in_organisation("/billing") }}">Billing</a>
{%- endif %}"#
)]
struct Plans<'a> {
    request: &'a Request,
    /// Only those who may open the billing see the link to it.
    may_bill: bool,
}

#[derive(Template)]
#[template(ext = "html", source = r#"<p class="ink-text">{{ text }}</p>"#)]
struct Text<'a> {
    text: &'a str,
}

#[derive(Template)]
#[template(
    ext = "html",
    source = r#"<h1 class="ink-heading">{{ title }}</h1>
<p class="ink-text">{{ text }}</p>"#
)]
struct Heading<'a> {
    title: &'a str,
    text: &'a str,
}

#[derive(Template)]
#[template(
    ext = "html",
    source = r#"<div class="ink-stack" data-gap="6">
<h1 class="ink-heading">{{ request.own_icon("receipt") }} Billing</h1>
{{ request.tabs() }}
{%- if let Some(chosen) = chosen %}
<div class="ink-alert" role="status" data-status="success">{{ request.icon("circle-check") }}<div class="ink-alert-body"><div class="ink-alert-text">You chose the {{ chosen }} plan.</div></div></div>
{%- endif %}
<form class="ink-stack" data-align="start" method="post" action="{{ request.in_organisation("/billing") }}">
{{ request.form_token() }}
<div class="ink-field">
<label class="ink-field-label" for="plan">Plan</label>
<input class="ink-input" id="plan" name="plan" value="">
</div>
<button class="ink-button" type="submit">Choose plan</button>
</form>
<form class="ink-stack" data-align="start" method="post" action="{{ request.in_organisation("/billing/pay") }}">
{{ request.form_token() }}
<button class="ink-button" type="submit">{{ request.icon("chevron-right") }}Pay</button>
</form>
<p class="ink-text"><a class="ink-link" data-standalone href="{{ request.in_organisation("/billing/1") }}">Invoice 1</a></p>
</div>"#
)]
struct Billing<'a> {
    request: &'a Request,
    chosen: Option<&'a str>,
}

/// Its tables, in which it keeps reminders and notes about Projects, the links that it sent to sign up, and the plan of
/// each Organisation that it created.
pub static MIGRATIONS: [Migration; 3] = [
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
    Migration {
        name: "accounts",
        sql: "CREATE TABLE test_sign_ups (token TEXT NOT NULL, email TEXT NOT NULL) STRICT;
        CREATE UNIQUE INDEX test_sign_ups_by_token ON test_sign_ups (token);
        CREATE TABLE test_accounts (organisation_id INTEGER PRIMARY KEY, plan TEXT NOT NULL) STRICT;",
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
        Ok::<_, Error>(())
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
                Ok::<_, Error>(next)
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

/// An Extension that answers only how many Organisations there are, so that each other question gets the core's default.
struct Defaults(Organisations);

impl Extension for Defaults {
    fn organisations(&self) -> Organisations {
        self.0
    }
}
