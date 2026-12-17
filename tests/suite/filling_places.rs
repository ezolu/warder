//! The five places in the core's own pages that an Extension fills (ADR 0019): a menu at the top of the side rail, a
//! banner, tabs and links. It answers with data, and the core draws it.

use warder::extension::{Icon, Item, Menu, PLACES_WAIT, Places, Reading, Role, To};

use crate::{
    apart::{create_acme_and_globex, of},
    support::{
        browser::{Browser, Page},
        extension::{DOCS_SITE, PAY_SITE, PlacesRule, TestExtension, every_place},
        logged::Logged,
        people::{join, set_up, sign_in},
        server::TestServer,
        soon,
    },
};

/// The rail at the side, which the drawer repeats.
fn rail(page: &Page) -> &str {
    let (_, rail) = page.html.split_once("<header class=\"app-rail\">").unwrap();
    rail.split_once("<div class=\"app-main\">").unwrap().0
}

/// What comes before the page's own heading.
fn above_heading(page: &Page) -> &str {
    page.html.split_once("<h1").unwrap().0
}

#[tokio::test]
async fn an_extension_fills_the_places_of_the_cores_pages_and_the_core_draws_and_escapes_it() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    extension.fill(PlacesRule::Are(every_place()));
    let (mut amira, _) = set_up(&server).await;
    extension.viewed();
    let members = amira.open("/members?filter=all").await;

    // It is told the page, the User, their Organisations, the current one and the Role.
    let viewed = extension.viewed();
    assert_eq!(viewed.len(), 1, "{viewed:?}");
    let viewing = &viewed[0];
    assert_eq!(viewing.address, "/members?filter=all");
    assert_eq!(viewing.user.as_ref().unwrap().name, "Amira Khan");
    let organisation = viewing.organisation.clone().unwrap();
    assert_eq!(organisation.name, "Acme & Sons");
    assert_eq!(viewing.organisations, [organisation]);
    assert_eq!(viewing.role, Some(Role::Owner));

    // The menu takes the place of Warder's name in the rail, and the logo stays.
    let rail = rail(&members);
    assert!(!rail.contains(">Warder</a>"), "{rail}");
    assert!(rail.contains("logo."), "{rail}");
    assert!(rail.contains("Acme &#60;b&#62;Cloud&#60;/b&#62;"), "{rail}");
    assert!(rail.contains("#folder\"/></svg>Plans</a>"), "{rail}");
    assert!(rail.contains("#receipt\"/></svg>Billing</a>"), "{rail}");
    assert_eq!(members.link_in_rail("Plans").unwrap(), "/plans");
    assert_eq!(members.link_in_rail("Billing").unwrap(), "/billing");
    // The bar at the top of a small screen still has the name.
    let bar = members
        .html
        .split_once("<header class=\"app-bar\">")
        .unwrap()
        .1;
    assert!(
        bar.split_once("</header>")
            .unwrap()
            .0
            .contains(">Warder</a>")
    );

    // The banner, above the content.
    let above = above_heading(&members);
    assert!(
        above.contains("The trial ends &#60;i&#62;soon&#60;/i&#62;."),
        "{above}"
    );
    assert!(above.contains("data-variant=\"warning\""), "{above}");
    let to_pay = format!("{PAY_SITE}/plans");
    assert_eq!(members.link("Choose a plan").unwrap(), to_pay);

    // The tabs, after the core's, and the link in the account menu.
    let tabs = members.html.split_once("<nav class=\"tabs\"").unwrap().1;
    let tabs = tabs.split_once("</nav>").unwrap().0;
    let order = [
        "Members",
        "Settings",
        "Self-health",
        "Billing",
        "Installation plans",
    ];
    let mut at = 0;
    for tab in order {
        let found = tabs[at..].find(&format!(">{tab}</a>"));
        at += found.unwrap_or_else(|| panic!("no tab {tab} after the others in {tabs}"));
    }
    assert!(rail.contains("#scroll-text\"/></svg>Help</a>"), "{rail}");
    assert_eq!(
        members.link_in_rail("Help").unwrap(),
        format!("{DOCS_SITE}/help")
    );

    // Under the form to sign in, and in the split frame the banner too.
    let mut visitor = Browser::new(&server);
    let sign_in = visitor.open("/sign-in").await;
    let after_form = sign_in.html.split_once("</form>").unwrap().1;
    assert!(
        after_form.contains(">Create an account</a>"),
        "{after_form}"
    );
    assert_eq!(sign_in.link("Create an account").unwrap(), "/plans");
    sign_in.shows("The trial ends &#60;i&#62;soon&#60;/i&#62;.");
    let viewing = &extension.viewed()[0];
    assert_eq!((viewing.user.as_ref(), viewing.role), (None, None));
    assert!(viewing.organisations.is_empty());

    // Only Operators see the tabs of the Operator area.
    let mut viewer = join(&server, &mut amira, ("Vera", "vera@example.com"), "viewer").await;
    let members = viewer.open("/members").await;
    assert!(members.link("Billing").is_some());
    assert!(members.link("Installation plans").is_none());
    let viewing = extension.viewed().pop().unwrap();
    assert_eq!(viewing.role, Some(Role::Viewer));
}

#[tokio::test]
async fn a_link_leads_only_within_warder_or_to_a_site_that_the_extension_lists() {
    let extension = TestExtension::new();
    let base_url = "https://example.com/tools/warder";
    let server = TestServer::start_at_with_extension(base_url, extension.clone()).await;
    let (mut amira, _) =
        crate::support::people::set_up_in(Browser::new(&server), "/tools/warder").await;
    let links = [
        ("Within", To::InOrganisation("/billing?page=2".to_owned())),
        ("Plans", To::OfInstallation("/plans".to_owned())),
        ("Docs", To::Site(format!("{DOCS_SITE}/limits?a=1&b=2"))),
        ("Pay", To::Site(format!("{PAY_SITE}/plans"))),
        ("Script", To::Site("javascript:alert(1)".to_owned())),
        (
            "Script here",
            To::OfInstallation("javascript:alert(1)".to_owned()),
        ),
        ("Data", To::Site("data:text/html,hello".to_owned())),
        (
            "Unlisted",
            To::Site("https://elsewhere.example.com/".to_owned()),
        ),
        (
            "Other site",
            To::InOrganisation("//elsewhere.example.com/".to_owned()),
        ),
        (
            "Up and out",
            To::OfInstallation("/../../elsewhere".to_owned()),
        ),
        (
            "Backslash",
            To::OfInstallation("/\\elsewhere.example.com".to_owned()),
        ),
        ("Relative", To::OfInstallation("billing".to_owned())),
        ("   ", To::OfInstallation("/plans".to_owned())),
    ];
    let items = links.map(|(label, to)| Item::new(label, to)).to_vec();
    extension.fill(PlacesRule::Are(Places {
        account_links: items,
        ..Places::default()
    }));
    let page = amira.open("/tools/warder/projects").await;
    let rail = rail(&page);
    let drawn: Vec<_> = rail.split("<a ").skip(1).collect();
    let after_account = drawn
        .iter()
        .position(|it| it.contains(">Account</a>"))
        .unwrap();
    let added: Vec<_> = drawn[after_account + 1..]
        .iter()
        .map(|it| {
            let tag = crate::support::browser::tags(&format!("<a {it}"));
            let text = it.split_once('>').unwrap().1.split_once('<').unwrap().0;
            (text.to_owned(), tag[0].attributes["href"].clone())
        })
        .collect();
    assert_eq!(
        added,
        [
            (
                "Within".to_owned(),
                "/tools/warder/billing?page=2".to_owned()
            ),
            ("Plans".to_owned(), "/tools/warder/plans".to_owned()),
            ("Docs".to_owned(), format!("{DOCS_SITE}/limits?a=1&b=2")),
            ("Pay".to_owned(), format!("{PAY_SITE}/plans")),
        ]
    );
    // Escaped as they are drawn.
    assert!(rail.contains("limits?a=1&#38;b=2"), "{rail}");
}

/// Whether `page` has nothing of the Extension's in it.
#[track_caller]
fn has_nothing_added(page: &Page) {
    assert!(rail(page).contains(">Warder</a>"), "{}", page.html);
    assert!(!page.html.contains("trial ends"), "{}", page.html);
    assert!(page.link("Billing").is_none(), "{}", page.html);
}

#[tokio::test]
async fn if_the_extension_fails_the_page_opens_without_the_additions_and_that_is_logged() {
    let logged = Logged::start();
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut amira, _) = set_up(&server).await;
    let mut visitor = Browser::new(&server);
    let failures = [
        (
            PlacesRule::Unreadable,
            "the Extension could not say what to put into a page",
        ),
        (
            PlacesRule::Panics,
            "the Extension panicked as it was asked what to put into a page",
        ),
        (
            PlacesRule::PanicsLater,
            "the Extension panicked as it was asked what to put into a page",
        ),
    ];
    for (rule, message) in failures {
        extension.fill(rule);
        let before = logged.times(message);
        let members = amira.open("/members").await;
        assert_eq!(members.status, 200);
        has_nothing_added(&members);
        let unknown = amira.open("/nothing").await;
        assert_eq!(unknown.status, 404);
        has_nothing_added(&unknown);
        let sign_in = visitor.open("/sign-in").await;
        sign_in.shows("<h1>Sign in</h1>");
        assert!(sign_in.link("Create an account").is_none());
        assert_eq!(logged.times(message), before + 3, "{message}");
    }
    extension.fill(PlacesRule::Are(every_place()));
    amira.open("/members").await.shows("trial ends");
}

#[tokio::test]
async fn a_page_waits_for_the_extension_no_longer_than_its_time() {
    let logged = Logged::start();
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut amira, _) = set_up(&server).await;
    extension.fill(PlacesRule::Hang);
    let due = server.clock.now() + PLACES_WAIT;
    let opening = tokio::spawn(async move { amira.open("/members").await });
    soon(server.clock.until_sleeping_until(due)).await;
    assert!(!opening.is_finished());
    server.clock.advance(PLACES_WAIT);
    let members = soon(opening).await.unwrap();
    assert_eq!(members.status, 200);
    has_nothing_added(&members);
    let message = "the Extension did not say in time what to put into a page";
    assert_eq!(logged.times(message), 1);
}

/// Whether the link in `html` that ends with the words `text` is marked as the page that is open.
#[track_caller]
fn is_current(html: &str, text: &str) -> bool {
    let (before, _) = html
        .split_once(&format!("{text}</a>"))
        .unwrap_or_else(|| panic!("no {text} in {html}"));
    let (_, link) = before.rsplit_once("<a ").unwrap();
    link.contains("aria-current=\"page\"")
}

#[tokio::test]
async fn an_extensions_page_that_a_tab_leads_to_is_in_the_organisations_area() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut amira, _) = set_up(&server).await;
    extension.fill(PlacesRule::Are(every_place()));
    let billing = amira.open("/billing").await;
    let tabs = billing.html.split_once("<nav class=\"tabs\"").unwrap().1;
    let tabs = tabs.split_once("</nav>").unwrap().0;
    assert!(is_current(tabs, ">Billing"), "{tabs}");
    assert!(!is_current(tabs, ">Members"), "{tabs}");
    let rail = rail(&billing);
    assert!(is_current(rail, "</svg>Organisation"), "{rail}");
    // The menu marks it too.
    assert!(is_current(rail, "</svg>Billing"), "{rail}");
    assert!(!is_current(rail, "</svg>Plans"), "{rail}");

    // Without the tab, it is a page of its own, and the core's tabs are still there.
    extension.fill(PlacesRule::Are(Places::default()));
    let billing = amira.open("/billing").await;
    assert!(
        !billing.html.contains("aria-current=\"page\""),
        "{}",
        billing.html
    );
    assert!(billing.html.contains(">Members</a>"), "{}", billing.html);
}

#[tokio::test]
async fn an_item_of_a_menu_can_be_a_button_that_sends_a_form_such_as_one_that_accepts_an_invitation()
 {
    let logged = Logged::start();
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (acme, globex) = create_acme_and_globex(&extension).await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let members = bo.open(&of(&globex, "/members")).await;
    let fields = [("email", "amira@example.com"), ("role", "contributor")];
    bo.submit(&members, "Create Invitation", &fields).await;
    let amira_id = acme.user_id;
    let read = move |reading: &Reading<'_>| reading.invitations_to(amira_id);
    let invitations = extension.core().read(read).await.unwrap();
    let to_join = format!("/welcome/invitations/{}", invitations[0].id);
    let to_pay = || To::InOrganisation("/billing/pay".to_owned());
    extension.fill(PlacesRule::Are(Places {
        menu: Some(Menu {
            label: "Acme".to_owned(),
            items: vec![
                Item::button("Join Globex", To::OfInstallation(to_join.clone()))
                    .with_icon(Icon::Core("users".to_owned())),
                // A form of the core's pages goes only to Warder.
                Item::button("Pay elsewhere", To::Site(format!("{PAY_SITE}/checkout"))),
                // And only to a form of the Extension's own.
                Item::button("Leave", To::InOrganisation("/members".to_owned())),
                Item::button("Welcome", To::OfInstallation("/welcome".to_owned())),
                // Nor to one that a browser would take for another, such as the core's.
                Item::button("Dots", To::OfInstallation("/sign-up/..".to_owned())),
                Item::button("Dot", To::OfInstallation("/sign-up/.".to_owned())),
                Item::button("Escaped", To::OfInstallation("/sign-up/%2e%2e".to_owned())),
                Item::button(
                    "Backslash",
                    To::OfInstallation("/sign-up/..\\sign-out".to_owned()),
                ),
            ],
        }),
        account_links: vec![Item::button("Pay now", to_pay())],
        // Only the menus take buttons.
        organisation_tabs: vec![Item::button("Pay in a tab", to_pay())],
        ..Places::default()
    }));

    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let message = "the Extension gave a button that may not be drawn there, which was left out";
    let elsewhere =
        "the Extension gave a button to an address where it takes no form, which was left out";
    let before = (logged.times(message), logged.times(elsewhere));
    let dashboard = amira.open(&of(&acme, "/")).await;
    dashboard.shows("<h1>Dashboard</h1>");
    let rail = rail(&dashboard);
    assert!(
        rail.contains("#users\"/></svg>Join Globex</button>"),
        "{rail}"
    );
    let (action, fields) = dashboard.form("Join Globex");
    assert_eq!(action, to_join);
    assert!(fields.contains_key("form_token"), "{fields:?}");
    let (action, _) = dashboard.form("Pay now");
    assert_eq!(action, of(&acme, "/billing/pay"));
    assert!(!dashboard.html.contains("Pay elsewhere"));
    assert!(!dashboard.html.contains("Pay in a tab"));
    assert!(!dashboard.html.contains("Leave"));
    assert!(!dashboard.html.contains(">Welcome</button>"));
    for left_out in ["Dots", "Dot", "Escaped", "Backslash"] {
        let button = format!(">{left_out}</button>");
        assert!(!dashboard.html.contains(&button), "{left_out}");
    }
    assert_eq!(logged.times(message), before.0 + 2);
    assert_eq!(logged.times(elsewhere), before.1 + 6);

    // One click joins.
    let joined = amira.submit(&dashboard, "Join Globex", &[]).await;
    assert_eq!(joined.address, of(&globex, "/"));
    bo.open(&of(&globex, "/members"))
        .await
        .shows("amira@example.com");
}
