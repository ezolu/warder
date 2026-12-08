//! The people in the tests.

use super::{
    browser::{Browser, Page},
    server::TestServer,
};

pub const PASSWORD: &str = "correct horse battery";
/// What Amira types to set Warder up.
pub const AMIRA: [(&str, &str); 4] = [
    ("organisation", "Acme & Sons"),
    ("name", "Amira Khan"),
    ("email", "Amira@Example.com"),
    ("password", PASSWORD),
];

/// Sets the server up as Amira, and returns her browser and the Dashboard it shows.
pub async fn set_up(server: &TestServer) -> (Browser, Page) {
    set_up_in(Browser::new(server), server.base_path()).await
}

/// The same in `browser`, for a server whose base URL has the path `path`.
pub async fn set_up_in(mut browser: Browser, path: &str) -> (Browser, Page) {
    let setup = browser.open(&format!("{path}/setup")).await;
    let dashboard = browser.submit(&setup, "Create Organisation", &AMIRA).await;
    dashboard.shows("<h1>Dashboard</h1>");
    (browser, dashboard)
}

/// Has `inviter`, an Owner or Admin, invite `email` with `role`, such as "viewer", on a server without email. Returns
/// the page that shows the link.
pub async fn invite(inviter: &mut Browser, email: &str, role: &str) -> Page {
    let members = inviter.open("/members").await;
    let fields = [("email", email), ("role", role)];
    inviter.submit(&members, "Create Invitation", &fields).await
}

/// The address in the link that `page` shows to whoever invited someone.
#[track_caller]
pub fn shown_link(server: &TestServer, page: &Page) -> String {
    let start = format!("{}{}/invitations/", server.origin(), server.base_path());
    let mut links = page.code().into_iter().filter(|it| it.starts_with(&start));
    let link = links.next();
    let link = link.unwrap_or_else(|| panic!("no link on {}: {}", page.address, page.html));
    link.strip_prefix(server.origin()).unwrap().to_owned()
}

/// Accepts the Invitation at `address` as someone called `name`, and returns their browser and what it shows.
pub async fn accept(server: &TestServer, address: &str, name: &str) -> (Browser, Page) {
    let mut browser = Browser::new(server);
    let invitation = browser.open(address).await;
    let fields = [("name", name), ("password", PASSWORD)];
    let page = browser.submit(&invitation, "Join", &fields).await;
    (browser, page)
}

/// Lets someone join with `role` through an Invitation from `inviter`, on a server without email, and returns their
/// browser. Their password is [`PASSWORD`].
pub async fn join(
    server: &TestServer,
    inviter: &mut Browser,
    (name, email): (&str, &str),
    role: &str,
) -> Browser {
    let invited = invite(inviter, email, role).await;
    let (browser, dashboard) = accept(server, &shown_link(server, &invited), name).await;
    dashboard.shows("<h1>Dashboard</h1>");
    browser
}

/// The row of the Member with the address `email` in the list on `page`, which must be there.
#[track_caller]
pub fn row_of(page: &Page, email: &str) -> Page {
    let mut rows = page.html.split("<li>").skip(1);
    let row = rows.find(|row| row.contains(&format!("<p class=\"help\">{email}</p>")));
    let row = row.unwrap_or_else(|| panic!("no {email} on {}: {}", page.address, page.html));
    Page {
        status: page.status,
        address: page.address.clone(),
        headers: page.headers.clone(),
        html: row.split("</li>").next().unwrap().to_owned(),
        set_cookies: Vec::new(),
    }
}

/// Presses `button` in the row of the Member with the address `email`, and returns what `browser` shows then.
pub async fn manage(
    browser: &mut Browser,
    email: &str,
    button: &str,
    values: &[(&str, &str)],
) -> Page {
    let members = browser.open("/members").await;
    let row = row_of(&members, email);
    browser.submit(&row, button, values).await
}

/// Signs in with [`PASSWORD`], and returns the browser and what it shows then.
pub async fn sign_in(server: &TestServer, email: &str) -> (Browser, Page) {
    let mut browser = Browser::new(server);
    let page = browser.open("/sign-in").await;
    let fields = [("email", email), ("password", PASSWORD)];
    let page = browser.submit(&page, "Sign in", &fields).await;
    (browser, page)
}
