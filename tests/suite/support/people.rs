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
