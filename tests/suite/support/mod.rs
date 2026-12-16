pub mod authenticator;
pub mod authority;
pub mod captures;
pub mod container;
pub mod extension;
pub mod generated;
pub mod jobs;
pub mod leftovers;
pub mod linux;
pub mod live;
pub mod log_files;
pub mod logged;
pub mod once;
pub mod people;
pub mod process;
pub mod shop;

pub use warder::testing::{PATIENCE, browser, internet, mail, sdk, server, soon};

/// Sends a `GET` as a browser would, except that redirects are returned and not followed.
pub async fn get(url: String) -> reqwest::Response {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PATIENCE)
        .build()
        .unwrap()
        .get(&url)
        .send()
        .await
        .unwrap_or_else(|error| panic!("GET {url}: {error:?}"))
}
