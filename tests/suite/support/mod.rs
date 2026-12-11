pub mod authenticator;
pub mod authority;
pub mod browser;
pub mod captures;
pub mod container;
pub mod extension;
pub mod generated;
pub mod internet;
pub mod jobs;
pub mod leftovers;
pub mod linux;
pub mod live;
pub mod log_files;
pub mod logged;
pub mod mail;
pub mod once;
pub mod people;
pub mod process;
pub mod sdk;
pub mod server;
pub mod shop;

use std::time::Duration;

/// How long a test waits for something that should happen at once, before it fails.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// Waits for something that should happen at once, and fails the test if it does not.
pub async fn soon<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, future)
        .await
        .expect("did not happen in time")
}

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
