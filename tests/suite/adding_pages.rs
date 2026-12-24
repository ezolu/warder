//! The pages that an Extension adds (ADR 0019): it draws the middle of each, and the core puts the frame around it,
//! builds its links, serves its files and checks who may open it, as on its own pages.

use std::sync::Arc;

use warder::{StartError, extension::PagesError};

use crate::support::{
    browser::{Browser, Page},
    extension::{ICONS, PAY_SITE, SIGNATURE, STYLESHEET, TestExtension},
    people::{join, set_up, set_up_in},
    server::TestServer,
};

const POLICY: &str = "default-src 'none'; style-src 'self'; img-src 'self'; form-action 'self'; \
    frame-ancestors 'none'; base-uri 'none'";

/// The policy on the Extension's own pages, whose forms may lead to [`PAY_SITE`].
fn extensions_policy() -> String {
    POLICY.replace(
        "form-action 'self'",
        &format!("form-action 'self' {PAY_SITE}"),
    )
}

/// The address of each stylesheet that `page` loads.
fn stylesheets(page: &Page) -> Vec<String> {
    let tags = page.tags().into_iter();
    let links = tags.filter(|tag| {
        tag.name == "link"
            && tag
                .attributes
                .get("rel")
                .is_some_and(|it| it == "stylesheet")
    });
    links.map(|tag| tag.attributes["href"].clone()).collect()
}

async fn get(server: &TestServer, address: &str) -> reqwest::Response {
    reqwest::get(server.url(address)).await.unwrap()
}

#[tokio::test]
async fn the_core_puts_its_frame_around_what_an_extension_draws_and_serves_its_files() {
    let server = TestServer::start_with_extension(TestExtension::new()).await;
    let mut visitor = Browser::new(&server);
    let plans = visitor.open("/plans").await;
    plans.shows_heading("Plans");
    plans.shows("Choose how long Warder keeps what it is sent.");
    plans.shows("Not signed in.");
    assert!(plans.is_for_visitors());
    assert_eq!(plans.title().unwrap(), "Plans · Warder");

    let (mut amira, dashboard) = set_up(&server).await;
    let billing = amira.open("/billing").await;
    billing.shows_heading("Billing");
    assert!(billing.has_menu());
    assert_eq!(billing.title().unwrap(), "Billing · Warder");
    assert!(billing.link_in_rail("All Projects").is_some());
    // Its own icon, and one of the core's.
    for icon in ["receipt", "chevron-right"] {
        assert!(billing.has_icon(icon), "{icon}");
    }
    let plans = amira.open("/plans").await;
    plans.shows("Signed in as Amira Khan.");

    // Its stylesheet comes after the core's, on its own pages only.
    let own = stylesheets(&billing);
    assert_eq!(own.len(), 2, "{own:?}");
    assert_eq!(own[0], stylesheets(&dashboard)[0]);
    assert_eq!(stylesheets(&plans), own);
    assert_eq!(stylesheets(&dashboard).len(), 1);
    let file = get(&server, &own[1]).await;
    assert_eq!(file.headers()["content-type"], "text/css; charset=utf-8");
    assert_eq!(
        file.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(file.text().await.unwrap(), STYLESHEET);
    let icons = billing.tags().into_iter().filter(|tag| tag.name == "use");
    let mut icons = icons.map(|tag| tag.attributes["href"].clone());
    let icon = icons.find(|it| it.ends_with("#receipt")).unwrap();
    let (icons, _) = icon.split_once('#').unwrap();
    let file = get(&server, icons).await;
    assert_eq!(file.headers()["content-type"], "image/svg+xml");
    assert_eq!(
        file.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(file.text().await.unwrap(), ICONS);

    // A form leads back, through the core's redirect.
    let chosen = amira
        .submit(&billing, "Choose plan", &[("plan", "small")])
        .await;
    assert_eq!(chosen.address, "/billing?chosen=small");
    chosen.shows("You chose the small plan.");
    let wrong = amira
        .submit(&billing, "Choose plan", &[("plan", "huge")])
        .await;
    assert_eq!(wrong.status, 422);
    assert!(wrong.has_menu());
    amira.open("/billing/1").await.shows("Nothing to pay.");
    let unknown = amira.open("/billing/2").await;
    assert_eq!(unknown.status, 404);
    assert!(unknown.html.contains("Page not found"), "{}", unknown.html);
}

#[tokio::test]
async fn the_core_checks_who_opens_an_extensions_page_as_it_checks_its_own() {
    let server = TestServer::start_with_extension(TestExtension::new()).await;
    let (mut amira, _) = set_up(&server).await;
    let mut visitor = Browser::new(&server);
    for address in ["/welcome", "/billing", "/billing/1", "/installation/plans"] {
        let page = visitor.open(address).await;
        assert!(
            page.address.starts_with("/sign-in?"),
            "{address}: {}",
            page.address
        );
    }
    assert_eq!(visitor.open("/plans").await.status, 200);

    // Admins and above may open the billing, and only Operators, here the Owners, the installation's plans.
    for (role, billing, installation) in [
        ("viewer", 403, 403),
        ("contributor", 403, 403),
        ("admin", 200, 403),
        ("owner", 200, 200),
    ] {
        let email = format!("{role}@example.com");
        let mut browser = join(&server, &mut amira, (role, &email), role).await;
        let welcome = browser.open("/welcome").await;
        welcome.shows(&format!("Hello, {role}."));
        assert_eq!(browser.open("/billing").await.status, billing, "{role}");
        assert_eq!(browser.open("/billing/1").await.status, billing, "{role}");
        let page = browser.open("/installation/plans").await;
        assert_eq!(page.status, installation, "{role}");
        if billing == 403 {
            let own = browser.open("/welcome").await;
            let (action, fields) = amira.open("/billing").await.form("Choose plan");
            let mut fields = fields;
            fields.insert(
                "form_token".to_owned(),
                own.field("form_token").attributes["value"].clone(),
            );
            fields.insert("plan".to_owned(), "large".to_owned());
            let refused = browser.post(&action, &fields).await;
            assert_eq!(refused.status, 403, "{role}");
            assert!(refused.html.contains("Your Role does not allow this"));
        }
    }

    // A form from elsewhere, or without this browser's token, is refused.
    let billing = amira.open("/billing").await;
    let mut elsewhere = amira.clone();
    elsewhere.fetch_site = Some("cross-site");
    let refused = elsewhere
        .submit(&billing, "Choose plan", &[("plan", "small")])
        .await;
    assert_eq!(refused.status, 403);
    assert!(refused.html.contains("The form was not accepted"));
    let stale = [("plan", "small"), ("form_token", "made-up")];
    let refused = amira.submit(&billing, "Choose plan", &stale).await;
    assert_eq!(refused.status, 403);
    assert!(refused.html.contains("The form was not accepted"));

    // Once the Organisation requires 2FA, whoever has none sets it up first.
    let settings = amira.open("/organisation/settings").await;
    amira.submit(&settings, "Require 2FA", &[]).await;
    for address in ["/welcome", "/billing", "/installation/plans"] {
        let page = amira.open(address).await;
        page.shows("requires 2FA");
        assert!(
            page.address.starts_with("/account/2fa?"),
            "{}",
            page.address
        );
    }
    // To a page for anyone, they are not signed in yet.
    amira.open("/plans").await.shows("Not signed in.");
}

#[tokio::test]
async fn another_server_calls_an_extension_without_a_session_or_a_form_token() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (amira, _) = set_up(&server).await;
    let client = reqwest::Client::new();
    let call = |signature: &'static str, cookies: String| {
        client
            .post(server.url("/hooks/paid"))
            .header("x-signature", signature)
            .header("cookie", cookies)
            .header("origin", "https://pay.example.com")
            .body("{\"paid\":true}")
            .send()
    };
    let answer = call(SIGNATURE, amira.cookie_header()).await.unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.text().await.unwrap(), "ok\n");
    // Its session counts for nothing there.
    assert_eq!(extension.calls(), [(false, "{\"paid\":true}".to_owned())]);
    let answer = call("forged", String::new()).await.unwrap();
    assert_eq!(answer.status(), 401);
    assert!(extension.calls().is_empty());
}

#[tokio::test]
async fn an_extension_is_told_the_address_of_the_client_and_behind_a_proxy_the_one_it_names() {
    let server = TestServer::start_with_extension(TestExtension::new()).await;
    let client = reqwest::Client::new();
    let ask = |forwarded: Option<&'static str>| {
        let mut page = client.get(server.url("/client"));
        let mut call = client.post(server.url("/hooks/client"));
        if let Some(forwarded) = forwarded {
            page = page.header("x-forwarded-for", forwarded);
            call = call.header("x-forwarded-for", forwarded);
        }
        async move {
            let page = page.send().await.unwrap().text().await.unwrap();
            let call = call.send().await.unwrap().text().await.unwrap();
            assert_eq!(page, call, "{forwarded:?}");
            page
        }
    };
    // The test connects from this computer, as a proxy in front would.
    assert_eq!(ask(None).await, "127.0.0.1");
    // The proxy adds the address it was called from at the end; what comes before, anyone could have sent.
    assert_eq!(ask(Some("198.51.100.1, 203.0.113.7")).await, "203.0.113.7");
    assert_eq!(ask(Some("2001:db8::7")).await, "2001:db8::7");
    assert_eq!(ask(Some("203.0.113.7, not an address")).await, "127.0.0.1");
}

#[tokio::test]
async fn forms_on_an_extensions_pages_lead_to_the_sites_that_it_lists() {
    let server = TestServer::start_with_extension(TestExtension::new()).await;
    let (mut amira, dashboard) = set_up(&server).await;
    let billing = amira.open("/billing").await;
    assert_eq!(
        billing.headers["content-security-policy"],
        extensions_policy()
    );
    let plans = amira.open("/plans").await;
    assert_eq!(
        plans.headers["content-security-policy"],
        extensions_policy()
    );
    // Nowhere else.
    assert_eq!(dashboard.headers["content-security-policy"], POLICY);
    let failure = amira.open("/billing/2").await;
    assert_eq!(failure.headers["content-security-policy"], POLICY);

    let (action, fields) = billing.form("Pay");
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(&fields)
        .finish();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let sent = client
        .post(server.url(&action))
        .header("cookie", amira.cookie_header())
        .header("origin", server.origin())
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(sent.status(), 303);
    let to = format!("{PAY_SITE}/checkout");
    assert_eq!(sent.headers()["location"], to.as_str());
}

#[tokio::test]
async fn an_extension_may_not_send_a_browser_to_a_site_that_it_did_not_list() {
    let server = TestServer::start_with_extension(TestExtension::new()).await;
    let (mut amira, _) = set_up(&server).await;
    let billing = amira.open("/billing").await;
    let refused = amira.submit(&billing, "Pay", &[("to", "elsewhere")]).await;
    assert_eq!(refused.status, 500);
    assert!(refused.html.contains("Something went wrong"));
}

#[tokio::test]
async fn behind_a_proxy_an_extensions_links_keep_the_path_of_the_base_url() {
    let base_url = "https://example.com/tools/warder";
    let server = TestServer::start_at_with_extension(base_url, TestExtension::new()).await;
    let browser = Browser::new(&server);
    let (mut amira, _) = set_up_in(browser, "/tools/warder").await;
    let billing = amira.open("/tools/warder/billing").await;
    let plans = amira.open("/tools/warder/plans").await;
    for page in [&billing, &plans] {
        for tag in page.tags() {
            for name in ["href", "action"] {
                if let Some(link) = tag.attributes.get(name).filter(|it| !it.starts_with('#')) {
                    assert!(
                        link.starts_with("/tools/warder/"),
                        "{link} on {}",
                        page.address
                    );
                }
            }
        }
    }
    let chosen = amira
        .submit(&billing, "Choose plan", &[("plan", "large")])
        .await;
    assert_eq!(chosen.address, "/tools/warder/billing?chosen=large");
}

#[tokio::test]
async fn a_server_does_not_start_with_an_address_of_the_core_or_a_site_that_is_not_one() {
    let stopped = TestServer::start().await.stop().await;
    let refused = stopped
        .refused_with(Arc::new(Taking("/projects/{id}/issues")))
        .await;
    assert!(
        matches!(&refused, StartError::Pages(PagesError::Clash { .. })),
        "{refused}"
    );
    assert_eq!(
        refused.to_string(),
        "the Extension's address GET /projects/{id}/issues is the core's GET /projects/{project}/issues"
    );
    let stopped = TestServer::start().await.stop().await;
    let refused = stopped
        .refused_with(TestExtension::paying_at("https://pay.example.com/checkout"))
        .await;
    assert!(
        matches!(&refused, StartError::Pages(PagesError::Site(_))),
        "{refused}"
    );
}

/// An Extension that adds a page at an address.
struct Taking(&'static str);

impl warder::extension::Extension for Taking {
    fn pages(&self) -> warder::extension::Pages {
        use warder::extension::{Access, Pages, Reply};
        Pages::new().get(self.0, Access::Anyone, async |_| Reply::not_found())
    }
}
