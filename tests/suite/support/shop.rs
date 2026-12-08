//! One Project whose Issues a test resolves and mutes.

use serde_json::json;

use super::{
    browser::{Browser, Page},
    people::set_up,
    sdk::{Sdk, create_project, event_id, until_processed},
    server::{Stopped, TestServer},
};

/// The page of the first Issue.
pub const ISSUE: &str = "/projects/1/issues/1";

/// One Project with its SDK. Each Event and each marker that it sends gets another id.
pub struct Shop {
    pub server: TestServer,
    pub browser: Browser,
    pub sdk: Sdk,
    sent: usize,
}

impl Shop {
    pub async fn open() -> Self {
        let server = TestServer::start().await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        Self {
            server,
            browser,
            sdk,
            sent: 0,
        }
    }

    /// Sends an Event of the Issue called `title`, from `release` unless that is empty.
    pub async fn send(&mut self, title: &str, release: &str) {
        self.sent += 1;
        let mut event = json!({ "message": title, "fingerprint": [title] });
        if !release.is_empty() {
            event["release"] = release.into();
        }
        self.sdk.capture(&event_id(self.sent), &event).await;
    }

    /// The page at `address`, once all that was sent is processed.
    pub async fn see(&mut self, address: &str) -> Page {
        self.sent += 1;
        until_processed(&mut self.browser, &self.sdk, self.sent).await;
        self.browser.open(address).await
    }

    /// Presses `button` on the page of the first Issue.
    pub async fn press(&mut self, button: &str) -> Page {
        let issue = self.see(ISSUE).await;
        let pressed = self.browser.submit(&issue, button, &[]).await;
        assert_eq!((pressed.status, pressed.address.as_str()), (200, ISSUE));
        pressed
    }

    /// Stops the server, lets `meanwhile` do something, and starts it again.
    pub async fn restart(self, meanwhile: impl FnOnce(&Stopped)) -> Self {
        let stopped = self.server.stop().await;
        meanwhile(&stopped);
        let server = stopped.start().await;
        let mut browser = self.browser.on(&server);
        let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
        Self {
            server,
            browser,
            sdk,
            ..self
        }
    }
}

/// What has become of an Issue, as its page says.
pub fn state(page: &Page) -> String {
    let (_, state) = page.html.split_once("class=\"issue-state\">").unwrap();
    state.split('<').next().unwrap().to_owned()
}

/// What happened to an Issue, the last first: "Resolved by Amira Khan".
pub fn history(page: &Page) -> Vec<String> {
    let (_, history) = page.html.split_once(">History</h2>").unwrap();
    let history = history.split("</section>").next().unwrap();
    let rows = history.split("<li>").skip(1);
    rows.map(|row| {
        let (what, _) = row.split_once("</p>").unwrap();
        what.replace("<p>", "")
            .replace("<b>", "")
            .replace("</b>", "")
    })
    .map(|row| row.trim().to_owned())
    .collect()
}
