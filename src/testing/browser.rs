//! A browser without JavaScript: it keeps cookies, follows redirects and sends forms.
//!
//! Some parts of a page are found by an older name of a class, too, such as `badge` beside `ink-badge`: a page of a
//! binary built on the core may not have moved to InkFrame yet.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use reqwest::{Method, header, redirect};
use serde::Deserialize;

use super::{PATIENCE, server::TestServer, soon};

/// One person's browser. A clone starts with the same cookies and then goes its own way.
#[derive(Clone)]
pub struct Browser {
    client: reqwest::Client,
    server: String,
    /// Where the browser believes the pages come from, as `Origin` says it.
    pub origin: String,
    /// What it says in `Sec-Fetch-Site`. Over plain HTTP, browsers leave that out.
    pub fetch_site: Option<&'static str>,
    pub cookies: BTreeMap<String, String>,
}

/// What the browser shows once it has followed every redirect.
pub struct Page {
    pub status: u16,
    /// The path and query in the address bar.
    pub address: String,
    pub headers: header::HeaderMap,
    pub html: String,
    /// Every `Set-Cookie` on the way here.
    pub set_cookies: Vec<String>,
}

/// One start tag, with its attributes unescaped.
#[derive(Debug)]
pub struct Tag {
    pub name: String,
    pub attributes: BTreeMap<String, String>,
}

/// One Log in a list.
#[derive(Clone, Debug)]
pub struct ListedLog {
    pub link: String,
    pub time: String,
    pub severity: String,
    pub message: String,
    /// Empty in the list of one Project.
    pub project: String,
}

/// One Issue in a list.
#[derive(Clone, Debug)]
pub struct ListedIssue {
    pub link: String,
    pub title: String,
    /// As the page writes it: "3 Events".
    pub events: String,
    pub project: String,
    pub first_seen: String,
    pub last_seen: String,
    /// The counts in the sparkline, earliest hour first.
    pub hours: Vec<u32>,
    /// What the sparkline says to whoever cannot see it.
    pub described: String,
    pub labels: Vec<String>,
    /// The box that selects it, if there is one.
    pub select: Option<SelectBox>,
}

/// The box that selects an Issue to act on it together with others.
#[derive(Clone, Debug)]
pub struct SelectBox {
    pub value: String,
    pub is_checked: bool,
}

/// What the script of the Stream view gets, as long as the view is open. Dropping it closes the connection.
pub struct Live {
    response: reqwest::Response,
    received: Vec<u8>,
}

/// One message to that script.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveMessage {
    rows: String,
    /// That Logs were left out.
    pub note: Option<String>,
    /// Whether the note is wrong if the view has any of the rows already.
    pub note_if_new: bool,
}

impl LiveMessage {
    /// From the top.
    pub fn logs(&self) -> Vec<ListedLog> {
        listed(&self.rows)
    }

    pub fn messages(&self) -> Vec<String> {
        self.logs().into_iter().map(|log| log.message).collect()
    }
}

impl Live {
    /// The next message, or `None` once Warder has ended it.
    pub async fn next(&mut self) -> Option<LiveMessage> {
        loop {
            let event = self.next_event().await?;
            if let Some(data) = event.strip_prefix("data: ") {
                return Some(serde_json::from_str(data).unwrap());
            }
        }
    }

    /// The next message as it is sent, or what is only there to keep the connection.
    pub async fn next_event(&mut self) -> Option<String> {
        loop {
            let end = self.received.windows(2).position(|it| it == b"\n\n");
            if let Some(end) = end {
                let event = self.received.drain(..end + 2).collect();
                return Some(String::from_utf8(event).unwrap().trim_end().to_owned());
            }
            let more = match soon(self.response.chunk()).await {
                Ok(more) => more?,
                Err(error) => {
                    assert!(!error.is_timeout(), "nothing came, and it did not end");
                    // Warder cut the connection.
                    return None;
                }
            };
            self.received.extend_from_slice(&more);
        }
    }
}

/// A link or a button in the menu at the side, or a tab.
#[derive(Clone, Debug)]
pub struct MenuItem {
    /// What it says. For a button that only has an icon, what it is called.
    pub text: String,
    /// The name of its icon, if it has one.
    pub icon: Option<String>,
    /// `None` for a button.
    pub link: Option<String>,
    /// Whether it is marked as the one that is open.
    pub is_here: bool,
}

/// What an Extension says above the content of a page.
#[derive(Clone, Debug)]
pub struct Banner {
    pub text: String,
    /// As the Extension chose it: "warning".
    pub tone: String,
}

/// An option of a list to choose from.
#[derive(Clone, Debug)]
pub struct Choice {
    pub value: String,
    pub text: String,
    pub is_chosen: bool,
}

/// An edit or a confirmation that opens in its place on the page.
pub struct Disclosure {
    pub is_open: bool,
    /// What is in it, without others that open within it.
    pub page: Page,
}

/// One entry in the history of an Issue.
#[derive(Clone, Debug)]
pub struct HistoryEntry {
    /// What happened: "Resolved".
    pub what: String,
    /// The same, with who did it: "Resolved by Amira Khan".
    pub said: String,
    /// Where the link to its Event leads, if it has one.
    pub event: Option<String>,
}

/// The line of the source that a page points out.
#[derive(Clone, Debug)]
pub struct PointedOut {
    pub text: String,
    /// Whether it is seen without opening anything.
    pub is_in_sight: bool,
}

/// One of the numbers on the Dashboard.
#[derive(Clone, Debug)]
pub struct Figure {
    /// `None` for all Projects together.
    pub project: Option<String>,
    /// What it counts: "new", "regressed" or "events".
    pub what: String,
    pub count: String,
    pub link: String,
}

/// One run in the table of a Cron Monitor's runs.
#[derive(Clone, Debug)]
pub struct ListedRun {
    pub expected: String,
    /// The result, and "Late" after it if it was: "Succeeded Late".
    pub result: String,
    pub started: String,
    pub took: String,
}

/// One Cron Monitor in a list.
#[derive(Clone, Debug)]
pub struct ListedMonitor {
    pub name: String,
    pub link: String,
    /// What the list says of it below its name.
    pub text: String,
    /// Its Environments, and last how many more there are.
    pub lanes: Vec<Lane>,
}

/// What the list of Cron Monitors says about one Environment.
#[derive(Clone, Debug)]
pub struct Lane {
    /// All of its text.
    pub text: String,
    /// The timeline in words, if there is one.
    pub described: Option<String>,
    /// The runs that are drawn there, from the left.
    pub marks: Vec<String>,
}

/// The QR code on a page.
pub struct QrCode {
    /// Where the drawing starts, from the left and from the top.
    pub start: [i32; 2],
    pub size: [i32; 2],
    /// The dark squares, each by its place from the left and from the top.
    pub dark: BTreeSet<(i32, i32)>,
}

/// One Log pattern in the Patterns view.
#[derive(Clone, Debug)]
pub struct ListedPattern {
    /// `None` if its Logs cannot be searched for.
    pub link: Option<String>,
    pub template: String,
    /// The hour from which on it has Logs. Empty if that is not shown.
    pub since: String,
    pub logs: String,
}

impl Browser {
    pub fn new(server: &TestServer) -> Self {
        Self::at(server.url(""), server.origin().to_owned())
    }

    /// A browser for the server at the address `server`, whose pages it believes to come from
    /// `origin`.
    pub fn at(server: String, origin: String) -> Self {
        Self {
            client: reqwest::Client::builder()
                .redirect(redirect::Policy::none())
                .timeout(PATIENCE)
                .build()
                .unwrap(),
            server,
            origin,
            fetch_site: None,
            cookies: BTreeMap::new(),
        }
    }

    /// The same browser after the server was started again, at another port.
    pub fn on(&self, server: &TestServer) -> Self {
        self.moved_to(server.url(""), server.origin().to_owned())
    }

    /// The same browser, with its cookies, for the server at the address `server`, as [`Browser::at`].
    pub fn moved_to(&self, server: String, origin: String) -> Self {
        let cookies = self.cookies.clone();
        Self {
            cookies,
            ..Self::at(server, origin)
        }
    }

    pub async fn open(&mut self, address: &str) -> Page {
        self.send(Method::GET, address, None).await
    }

    /// Fills in the form that has `button`, over what it already holds, and presses the button.
    pub async fn submit(&mut self, page: &Page, button: &str, values: &[(&str, &str)]) -> Page {
        let (action, mut fields) = page.form(button);
        for (name, value) in values {
            fields.insert((*name).to_owned(), (*value).to_owned());
        }
        self.post(&action, &fields).await
    }

    /// Selects exactly the Issues with these titles in the list on `page`, types `values` and presses `button`.
    pub async fn act_on(
        &mut self,
        page: &Page,
        titles: &[&str],
        button: &str,
        values: &[(&str, &str)],
    ) -> Page {
        let boxes = page.issues().into_iter().filter_map(|issue| {
            let select = issue.select.expect("it can be selected");
            let is_wanted = titles.contains(&issue.title.as_str());
            is_wanted.then_some(("issue", select.value))
        });
        let boxes: Vec<_> = boxes.collect();
        assert_eq!(boxes.len(), titles.len(), "{titles:?} on {}", page.address);
        let boxes = boxes.iter().map(|(name, value)| (*name, value.as_str()));
        let (action, fields) = page.form(button);
        let fields = fields.iter().map(|(name, value)| (&name[..], &value[..]));
        let fields = fields
            .filter(|(name, _)| *name != "issue" && values.iter().all(|(typed, _)| typed != name));
        let fields: Vec<_> = fields.chain(boxes).chain(values.iter().copied()).collect();
        self.post_all(&action, &fields).await
    }

    /// Sends `fields`, in which a name can be more than once.
    pub async fn post_all(&mut self, action: &str, fields: &[(&str, &str)]) -> Page {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        self.send(Method::POST, action, Some(body)).await
    }

    pub async fn post(&mut self, action: &str, fields: &BTreeMap<String, String>) -> Page {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        self.send(Method::POST, action, Some(body)).await
    }

    /// Does what the script of the Stream view does on `page`: it opens the address that is there for it.
    pub async fn watch(&self, page: &Page) -> Live {
        let address = page.live().expect("the page has a live view");
        let response = self.request_live(&address).await;
        assert_eq!(response.status(), 200, "{address}");
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        Live {
            response,
            received: Vec::new(),
        }
    }

    pub async fn request_live(&self, address: &str) -> reqwest::Response {
        let request = self.client.get(format!("{}{address}", self.server));
        request
            .header(header::COOKIE, self.cookie_header())
            .send()
            .await
            .unwrap()
    }

    /// What it sends as `Cookie`.
    pub fn cookie_header(&self) -> String {
        let cookies = self.cookies.iter();
        let cookies: Vec<_> = cookies
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        cookies.join("; ")
    }

    async fn send(&mut self, mut method: Method, address: &str, mut body: Option<String>) -> Page {
        let mut address = address.to_owned();
        let mut set_cookies = Vec::new();
        for _ in 0..10 {
            let url = format!("{}{address}", self.server);
            let mut request = self.client.request(method, &url);
            if !self.cookies.is_empty() {
                request = request.header(header::COOKIE, self.cookie_header());
            }
            if let Some(body) = body.take() {
                request = request
                    .header(header::ORIGIN, &self.origin)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(body);
                if let Some(site) = self.fetch_site {
                    request = request.header("sec-fetch-site", site);
                }
            }
            let response = request.send().await.unwrap();
            for cookie in response.headers().get_all(header::SET_COOKIE) {
                let cookie = cookie.to_str().unwrap().to_owned();
                let (name, value) = cookie.split(';').next().unwrap().split_once('=').unwrap();
                if cookie.contains("Max-Age=0") {
                    self.cookies.remove(name);
                } else {
                    self.cookies.insert(name.to_owned(), value.to_owned());
                }
                set_cookies.push(cookie);
            }
            if let Some(location) = response.headers().get(header::LOCATION) {
                assert_eq!(response.status(), 303, "{address}");
                location.to_str().unwrap().clone_into(&mut address);
                assert!(
                    address.starts_with('/') && !address.starts_with("//"),
                    "sent to another site: {address}"
                );
                method = Method::GET;
                continue;
            }
            return Page {
                status: response.status().as_u16(),
                address,
                headers: response.headers().clone(),
                html: response.text().await.unwrap(),
                set_cookies,
            };
        }
        panic!("too many redirects, the last to {address}");
    }
}

impl fmt::Display for Page {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.html)
    }
}

impl Page {
    /// Fails the test unless the page opened and shows `text`.
    #[track_caller]
    pub fn shows(&self, text: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        assert!(self.html.contains(text), "no {text:?} in {}", self.html);
    }

    pub fn tags(&self) -> Vec<Tag> {
        tags(&self.html)
    }

    /// A part of this page as a page of its own, to look at only that.
    fn part(&self, html: &str) -> Page {
        Page {
            status: self.status,
            address: self.address.clone(),
            headers: self.headers.clone(),
            html: html.to_owned(),
            set_cookies: Vec::new(),
        }
    }

    /// The name of the page in its tab of the browser.
    pub fn title(&self) -> Option<String> {
        first(&self.html, "<title").map(flat)
    }

    /// The heading of the page.
    pub fn heading(&self) -> Option<String> {
        first(&self.html, "<h1").map(|it| flat(it).trim().to_owned())
    }

    /// Fails the test unless the page opened and has exactly this heading.
    #[track_caller]
    pub fn shows_heading(&self, heading: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        assert_eq!(self.heading().as_deref(), Some(heading), "{}", self.html);
    }

    /// Everything that a person reads on the page, with one space between its parts.
    pub fn text(&self) -> String {
        let body = self.html.split_once("<body").map(|it| it.1);
        let body = body.and_then(|it| it.split_once('>')).map(|it| it.1);
        Self::text_of(body.unwrap_or(&self.html))
    }

    /// Whether a person reads `words` on the page, one after the other, however some of them are set apart.
    pub fn says(&self, words: &str) -> bool {
        let (text, words) = (words_of(&self.text()), words_of(words));
        assert!(!words.is_empty(), "no words to look for");
        text.windows(words.len()).any(|it| it == words)
    }

    /// Fails the test unless the page opened and a person reads `words` on it, as [`Page::says`].
    #[track_caller]
    pub fn shows_words(&self, words: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        assert!(self.says(words), "no {words:?} in {}", self.html);
    }

    /// The words that mark something on the page: its state, its kind or a Role, such as "Paused".
    pub fn marks(&self) -> Vec<String> {
        let starts = ["<span class=\"ink-badge\"", "<span class=\"badge\""];
        let marks = starts.iter().flat_map(|it| elements(&self.html, it));
        marks.map(Self::text_of).collect()
    }

    /// Whether something on the page is marked with exactly `word`.
    pub fn is_marked(&self, word: &str) -> bool {
        self.marks().iter().any(|it| it == word)
    }

    /// Fails the test unless the page opened and something on it is [marked](Page::is_marked) with `word`.
    #[track_caller]
    pub fn shows_mark(&self, word: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        assert!(self.is_marked(word), "no {word:?} in {}", self.html);
    }

    /// Whether `text` stands on its own on the page, with nothing before or after it in the same place.
    pub fn has_line(&self, text: &str) -> bool {
        let texts = self.html.split('<').filter_map(|it| it.split_once('>'));
        texts.into_iter().any(|it| unescape(it.1).trim() == text)
    }

    /// Whether the page shows the icon called `name`.
    pub fn has_icon(&self, name: &str) -> bool {
        let mut tags = self.tags().into_iter().filter(|tag| tag.name == "use");
        tags.any(|tag| {
            tag.attributes["href"]
                .split_once('#')
                .is_some_and(|it| it.1 == name)
        })
    }

    /// Whether the page runs a script.
    pub fn has_script(&self) -> bool {
        self.html.contains("<script")
    }

    /// What each button says, also those that open something in its place.
    pub fn buttons(&self) -> Vec<String> {
        let buttons = elements(&self.html, "<button").into_iter();
        buttons.map(Self::text_of).collect()
    }

    /// The row of what is called `name` in a list: a Channel, an Alert rule, a Member, an Invitation, a Cron Monitor or
    /// an Issue.
    pub fn row(&self, name: &str) -> Option<Page> {
        let mut rows = elements(&self.html, "<li").into_iter();
        let row = rows.find(|row| elements(row, "<b").into_iter().any(|it| flat(it) == name));
        row.map(|row| self.part(row))
    }

    /// Whether a list on the page has something called `name`.
    pub fn lists(&self, name: &str) -> bool {
        self.row(name).is_some()
    }

    /// Fails the test unless the page opened and [lists](Page::lists) `name`.
    #[track_caller]
    pub fn shows_row(&self, name: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        assert!(self.lists(name), "no {name:?} in {}", self.html);
    }

    /// Where the link leads that opens what is called `name` in a list.
    pub fn link_of_row(&self, name: &str) -> Option<String> {
        let mut links = elements(&self.html, "<a").into_iter();
        let link = links.find(|it| elements(it, "<b").into_iter().any(|it| flat(it) == name));
        tags(link?)[0].attributes.get("href").cloned()
    }

    /// The row of the Member with the address `email`.
    pub fn member(&self, email: &str) -> Option<Page> {
        let mut rows = elements(&self.html, "<li").into_iter();
        let row = rows.find(|row| {
            let addresses = elements(row, "<p class=\"ink-list-item-description\"");
            addresses.into_iter().any(|it| flat(it) == email)
        });
        row.map(|row| self.part(row))
    }

    /// What a person reads in each row of the list below the heading `title`, without what can be done with it.
    pub fn rows_below(&self, title: &str) -> Vec<String> {
        let rows = elements(self.below(title).unwrap_or(""), "<li");
        let rows = rows.into_iter().map(|row| {
            let actions = row.find("<div class=\"buttons ");
            let actions = actions.or_else(|| row.find("<div class=\"key-actions\""));
            Self::text_of(&row[..actions.unwrap_or(row.len())])
        });
        rows.collect()
    }

    /// What a person reads in each cell of the tables on the page, by row and without the headings.
    pub fn table(&self) -> Vec<Vec<String>> {
        let rows = table_rows(&self.html).into_iter();
        rows.map(|row| cells(row).into_iter().map(Self::text_of).collect())
            .collect()
    }

    /// What a User's Account says of `organisation` among their Organisations: their Role there, and the whole row.
    pub fn own_organisation(&self, organisation: &str) -> Option<(String, Page)> {
        let mut rows = table_rows(self.below("Your Organisations")?).into_iter();
        rows.find_map(|row| {
            let [name, role, ..] = cells(row)[..] else {
                return None;
            };
            (flat(name) == organisation).then(|| (flat(role), self.part(row)))
        })
    }

    /// Each fact that the page lists, as its name and its value: "Release" and "checkout@1.4.0".
    pub fn facts(&self) -> Vec<(String, String)> {
        facts(&self.html)
    }

    /// Those below the heading `title`.
    pub fn facts_below(&self, title: &str) -> Vec<(String, String)> {
        facts(self.below(title).unwrap_or(""))
    }

    /// Fails the test unless the page opened and lists the fact `name` with exactly this value.
    #[track_caller]
    pub fn shows_fact(&self, name: &str, value: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        let facts = self.facts();
        let has_it = facts.iter().any(|it| it.0 == name && it.1 == value);
        assert!(has_it, "no {name:?} that is {value:?} in {facts:#?}");
    }

    /// The section below the heading `title`, as a page of its own.
    pub fn part_below(&self, title: &str) -> Option<Page> {
        self.below(title).map(|section| self.part(section))
    }

    /// What [`Page::section`] has, without what explains the heading.
    pub fn section_without_help(&self, title: &str) -> Option<String> {
        let (_, content) = self.below(title)?.split_once("</div>")?;
        Some(Self::text_of(content))
    }

    /// The section below the heading `title`, from the end of that.
    fn below(&self, title: &str) -> Option<&str> {
        let below = |level| self.html.split_once(&format!(">{title}</{level}>"));
        let (_, section) = below("h3").or_else(|| below("h2"))?;
        section.split("</section>").next()
    }

    /// What a person reads in the section below the heading `title` only after opening something, and what is there
    /// after that.
    pub fn folded_below(&self, title: &str) -> Option<(String, String)> {
        let (folded, rest) = self.below(title)?.split_once("</details>")?;
        Some((Self::text_of(folded), Self::text_of(rest)))
    }

    /// What is in the middle of the page, without what the frame says about who it is.
    pub fn middle(&self) -> Page {
        self.part(first(&self.html, "<main").expect("every page has a middle"))
    }

    /// What is above the heading of the page.
    pub fn above_heading(&self) -> Page {
        self.part(self.html.split_once("<h1").expect("it has a heading").0)
    }

    /// What follows the first form on the page.
    pub fn below_form(&self) -> Page {
        self.part(self.html.split_once("</form>").expect("it has a form").1)
    }

    /// Whether the page came to its end, once.
    pub fn is_whole(&self) -> bool {
        let ends = |end| self.html.matches(end).count() == 1;
        ends("</main>") && ends("</html>") && self.html.trim_end().ends_with("</html>")
    }

    /// The theme that the page is drawn in: "system", "light" or "dark".
    pub fn theme(&self) -> String {
        let tags = self.tags();
        let chosen = tags[0].attributes.get("data-ink-appearance");
        chosen.map_or("system", String::as_str).to_owned()
    }

    /// The menu of whoever is signed in, at the side. A small screen has the same in its bar, its dock and behind
    /// "More".
    fn menu(&self) -> Option<&str> {
        first(&self.html, "<header class=\"ink-sidebar\"")
    }

    /// Whether the page stands beside the menu of whoever is signed in.
    pub fn has_menu(&self) -> bool {
        self.menu().is_some()
    }

    /// Whether the page stands beside what Warder is, as those for visitors do.
    pub fn is_for_visitors(&self) -> bool {
        first(&self.html, "<div class=\"split\"").is_some()
    }

    /// What a person reads in the menu.
    pub fn menu_text(&self) -> String {
        Self::text_of(self.menu().expect("it has a menu"))
    }

    /// The links and buttons in the menu, from the top.
    #[track_caller]
    pub fn menu_items(&self) -> Vec<MenuItem> {
        items(self.menu().expect("it has a menu"))
    }

    /// Whether Warder's logo is in the menu.
    pub fn menu_has_logo(&self) -> bool {
        first(self.menu().expect("it has a menu"), LOGO).is_some()
    }

    /// The bar at the top of a small screen.
    pub fn top_bar(&self) -> Page {
        let bar = first(&self.html, "<header class=\"ink-top-bar\"");
        self.part(bar.expect("it has a bar"))
    }

    /// Whether the dock of a small screen is there with what its "More" opens, both to their end.
    pub fn has_menu_of_a_phone(&self) -> bool {
        let dock = first(&self.html, "<nav class=\"ink-dock sections-dock\"");
        let more = first(&self.html, "<div class=\"ink-sidebar more-sections\"");
        dock.is_some_and(|it| it.ends_with("</nav>"))
            && more.is_some_and(|it| it.ends_with("</div>"))
    }

    /// The name of the User who is signed in, as the menu says it.
    pub fn user_name(&self) -> Option<String> {
        let account = first(self.menu()?, "<details class=\"menu up\"")?;
        first(account, "<span class=\"truncate\"").map(flat)
    }

    /// The Role of the User who is signed in, as the menu says it.
    pub fn role(&self) -> Option<String> {
        let who = first(self.menu()?, "<p class=\"menu-label\"")?;
        first(who, "<span>").map(flat)
    }

    /// Fails the test unless the page opened for a User who is signed in with `role`.
    #[track_caller]
    pub fn shows_role(&self, role: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        assert_eq!(self.role().as_deref(), Some(role), "{}", self.html);
    }

    /// The tabs of the page, from the left.
    pub fn tabs(&self) -> Vec<MenuItem> {
        items(first(&self.html, "<nav class=\"tabs\"").unwrap_or(""))
    }

    /// The tab that says `text`.
    pub fn tab(&self, text: &str) -> Option<MenuItem> {
        self.tabs().into_iter().find(|it| it.text == text)
    }

    /// Whether the link with exactly `text` is marked as the choice that the page shows, such as a time.
    pub fn is_chosen(&self, text: &str) -> bool {
        let links = items(&self.html);
        links.iter().any(|it| it.is_here && it.text == text)
    }

    /// The Extension's banner above the content.
    pub fn banner(&self) -> Option<Banner> {
        let above = self.above_heading().html;
        let mut banners = elements(&above, BANNER).into_iter();
        // The core's own start with words in bold, which an Extension cannot write.
        let banner = banners.find(|it| !it.contains("<b>"))?;
        Some(Banner {
            text: Self::text_of(banner),
            tone: tags(banner)[0].attributes["data-status"].clone(),
        })
    }

    /// Why Self-health needs attention, on its own page or on another that warns of it: "Processing is stuck."
    pub fn attention(&self) -> Option<String> {
        let banners = elements(&self.html, BANNER).into_iter();
        // On its own page it is no banner of the frame.
        let banners = banners.chain(elements(&self.html, "<div class=\"ink-alert\""));
        let mut texts = banners.map(|it| Self::text_of(it.split("<a ").next().unwrap()));
        texts.find_map(|text| {
            let why = text.strip_prefix("Self-health needs attention.");
            let why = why.or_else(|| text.strip_prefix("Needs attention."))?;
            Some(why.trim().to_owned())
        })
    }

    /// Fails the test unless the page opened and gives exactly this for [`Page::attention`].
    #[track_caller]
    pub fn shows_attention(&self, why: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        assert_eq!(self.attention().as_deref(), Some(why), "{}", self.html);
    }

    /// What was refused of the Project in the last 24 hours, if anything was: "1 Event too large."
    pub fn refused(&self) -> Option<String> {
        let banners = elements(&self.html, BANNER).into_iter();
        let mut texts = banners.map(|it| flat(it).trim().to_owned());
        texts.find_map(|text| {
            let refused = text.strip_prefix("Refused in the last 24 hours:")?;
            Some(refused.trim().to_owned())
        })
    }

    /// Whether `button` is there but takes no click now.
    #[track_caller]
    pub fn is_disabled(&self, button: &str) -> bool {
        let mut buttons = elements(&self.html, "<button").into_iter();
        let found = buttons.find(|it| it.contains(button));
        let found = found.unwrap_or_else(|| panic!("no {button:?} in {}", self.html));
        tags(found)[0].attributes.contains_key("disabled")
    }

    /// The edits and confirmations that open in their place, also those within others.
    pub fn disclosures(&self) -> Vec<Disclosure> {
        const START: &str = "<details class=\"inline\"";
        let places = self.html.match_indices(START).map(|it| it.0);
        let disclosures = places.map(|place| {
            let whole = element(&self.html[place..]);
            let mut own = whole.to_owned();
            for inner in elements(&whole[START.len()..], START) {
                own = own.replace(inner, "");
            }
            Disclosure {
                is_open: tags(whole)[0].attributes.contains_key("open"),
                page: self.part(&own),
            }
        });
        disclosures.collect()
    }

    /// Whether a form with `button` is one that opens in its place, and is open.
    #[track_caller]
    pub fn is_open(&self, button: &str) -> bool {
        assert!(self.offers(button), "no {button:?} in {}", self.html);
        let mut open = Vec::new();
        for (place, _) in self.html.match_indices('<') {
            let rest = &self.html[place..];
            if starts(rest, "<details") {
                open.push(tags(element(rest))[0].attributes.contains_key("open"));
            } else if rest.starts_with("</details>") {
                open.pop();
            } else if starts(rest, "<button") && element(rest).contains(button) {
                let is_open = !open.is_empty() && open.iter().all(|it| *it);
                if is_open {
                    return true;
                }
            }
        }
        false
    }

    /// What Enter does in a field of the form with `button`: it presses the first button of the form, which says this.
    #[track_caller]
    pub fn enter_presses(&self, button: &str) -> String {
        let mut forms = self.forms().into_iter();
        let form = forms.find(|it| it.offers(button));
        let form = form.unwrap_or_else(|| panic!("no form with {button:?}: {}", self.html));
        Self::text_of(first(&form.html, "<button").unwrap())
    }

    /// Each form, as a page of its own. The first of its [`Page::tags`] is the form itself.
    pub fn forms(&self) -> Vec<Page> {
        let forms = elements(&self.html, "<form").into_iter();
        forms.map(|form| self.part(form)).collect()
    }

    /// The names of all fields on the page.
    pub fn field_names(&self) -> Vec<String> {
        let fields = self.tags().into_iter().filter(|tag| {
            let names = ["input", "select", "textarea"];
            names.contains(&&*tag.name)
        });
        fields
            .filter_map(|mut tag| tag.attributes.remove("name"))
            .collect()
    }

    /// Whether the page has a field called `name`.
    pub fn has_field(&self, name: &str) -> bool {
        self.field_names().iter().any(|it| it == name)
    }

    /// Whether the page asks for a password.
    pub fn asks_for_a_password(&self) -> bool {
        let mut tags = self.tags().into_iter();
        tags.any(|tag| {
            tag.attributes
                .get("type")
                .is_some_and(|it| it == "password")
        })
    }

    /// Whether the page marks what was typed into the field called `name` as wrong.
    pub fn is_wrong(&self, name: &str) -> bool {
        self.wrong(name).is_some()
    }

    /// What the page says is wrong with the field called `name`.
    pub fn problem(&self, name: &str) -> Option<String> {
        let mut wrong = self.wrong(name)?;
        let note = format!("id=\"{}\"", wrong.attributes.remove("aria-describedby")?);
        let mut problems = self.field_errors().into_iter();
        problems.find(|it| it.contains(&note)).map(Self::text_of)
    }

    /// Everything that the page says is wrong with one of its fields.
    pub fn problems(&self) -> Vec<String> {
        let problems = self.field_errors().into_iter();
        problems.map(Self::text_of).collect()
    }

    fn field_errors(&self) -> Vec<&str> {
        let texts = elements(&self.html, "<p").into_iter();
        let starts = ["<p class=\"ink-field-error\"", "<p class=\"field-error\""];
        texts
            .filter(|it| starts.iter().any(|start| self::starts(it, start)))
            .collect()
    }

    fn wrong(&self, name: &str) -> Option<Tag> {
        let mut tags = self.tags().into_iter();
        tags.find(|tag| {
            let is = |attribute, value| tag.attributes.get(attribute).is_some_and(|it| it == value);
            is("name", name) && is("aria-invalid", "true")
        })
    }

    /// The options of each list to choose from that is called `name`.
    pub fn choices(&self, name: &str) -> Vec<Choice> {
        let lists = elements(&self.html, "<select").into_iter();
        let lists = lists.filter(|it| {
            tags(it)[0]
                .attributes
                .get("name")
                .is_some_and(|it| it == name)
        });
        let options = lists.flat_map(|list| elements(list, "<option"));
        options
            .map(|option| {
                let tag = &tags(option)[0];
                Choice {
                    value: tag.attributes["value"].clone(),
                    text: flat(option),
                    is_chosen: tag.attributes.contains_key("selected"),
                }
            })
            .collect()
    }

    /// What the field called `name` suggests to whoever types into it.
    pub fn suggestions(&self, name: &str) -> Vec<String> {
        let Some(list) = self.field(name).attributes.remove("list") else {
            return Vec::new();
        };
        let lists = elements(&self.html, "<datalist").into_iter();
        let mut lists = lists.map(tags).filter(|it| it[0].attributes["id"] == list);
        let options = lists.next().expect("its suggestions").into_iter().skip(1);
        options
            .map(|mut it| it.attributes.remove("value").unwrap())
            .collect()
    }

    /// Whether an address that ends with `#place` leads to something on the page.
    pub fn has_place(&self, place: &str) -> bool {
        let mut tags = self.tags().into_iter();
        tags.any(|tag| tag.attributes.get("id").is_some_and(|it| it == place))
    }

    /// The first text to copy after what reads exactly `text`: a heading, a language or what opens more.
    #[track_caller]
    pub fn code_below(&self, text: &str) -> String {
        let mut place = 0;
        for part in self.html.split('<') {
            place += part.len() + 1;
            let read = part.split_once('>').map_or("", |it| it.1);
            if unescape(read).trim() == text {
                let code = first(&self.html[place - 1..], "<code>");
                return flat(code.expect("something to copy"));
            }
        }
        panic!("no {text:?} in {}", self.html)
    }

    /// The QR code on the page.
    #[track_caller]
    pub fn qr_code(&self) -> QrCode {
        let code = first(&self.html, "<svg class=\"qr\"");
        let code = code.unwrap_or_else(|| panic!("no QR code on {}: {}", self.address, self.html));
        let tags = tags(code);
        let view = tags[0].attributes["viewBox"].split(' ');
        let view: Vec<i32> = view.map(|it| it.parse().unwrap()).collect();
        let [left, top, width, height] = view[..] else {
            panic!("{view:?}");
        };
        // Each dark square is `M<x> <y>h1v1h-1z`.
        let squares = tags[1].attributes["d"].split('M').skip(1);
        let dark = squares.map(|square| {
            let place = square.strip_suffix("h1v1h-1z").unwrap();
            let (x, y) = place.split_once(' ').unwrap();
            (x.parse().unwrap(), y.parse().unwrap())
        });
        QrCode {
            start: [left, top],
            size: [width, height],
            dark: dark.collect(),
        }
    }

    /// The state of the Issue that the page is about: "Resolved".
    pub fn issue_state(&self) -> Option<String> {
        first(&self.html, "<span class=\"issue-state\"").map(flat)
    }

    /// How often the Issue that the page or its preview shows happened: "3 Events" or "2 failures".
    pub fn issue_events(&self) -> Option<String> {
        let below = self.html.split_once("id=\"preview-title\"");
        let (_, below) = below.or_else(|| self.html.split_once("<h1"))?;
        let lines = below.split("<p class=\"").skip(1);
        let mut events = lines.filter_map(|it| {
            let line = it.strip_prefix("ink-text\" data-tone=\"muted\"><b>");
            line.or_else(|| it.strip_prefix("muted\"><b>"))
        });
        Some(unescape(events.next()?.split('<').next().unwrap()))
    }

    /// Fails the test unless the page opened and says that its Issue happened this often.
    #[track_caller]
    pub fn shows_issue_events(&self, events: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        assert_eq!(self.issue_events().as_deref(), Some(events));
    }

    /// The tags of the page from the first section on that shows an Event.
    pub fn event_tags(&self) -> Vec<Tag> {
        let tags = self.tags().into_iter();
        tags.skip_while(|tag| tag.name != "h3").collect()
    }

    /// The preview of an Issue beside a list, as a page of its own.
    pub fn preview(&self) -> Option<Page> {
        first(&self.html, "<aside class=\"preview ink-card\"").map(|it| self.part(it))
    }

    /// The title of the Issue in the preview.
    pub fn previewed(&self) -> Option<String> {
        first(&self.html, "<h2 id=\"preview-title\"").map(flat)
    }

    /// Whether the page has a list of Issues beside which one can be previewed, even if none is in it.
    pub fn has_issue_list(&self) -> bool {
        first(&self.html, "<div class=\"issue-results\"").is_some()
    }

    /// The place in the page of the Issue in the list that is marked as the one that is previewed.
    pub fn chosen_issues(&self) -> Vec<String> {
        let rows = self.tags().into_iter().filter(|tag| {
            let id = tag.attributes.get("id");
            id.is_some_and(|it| it.starts_with("issue-"))
        });
        rows.filter(|tag| tag.attributes.contains_key("aria-current"))
            .map(|tag| tag.attributes["id"].clone())
            .collect()
    }

    /// What happened to the Issue, the last first.
    #[track_caller]
    pub fn history(&self) -> Vec<HistoryEntry> {
        let history = self.below("History");
        let history = history.unwrap_or_else(|| panic!("no history in {}", self.html));
        let rows = elements(history, "<li").into_iter();
        rows.map(|row| HistoryEntry {
            what: flat(first(row, "<b").unwrap()),
            said: flat(first(row, "<p").unwrap()).trim().to_owned(),
            event: first(row, "<a").map(|it| tags(it)[0].attributes["href"].clone()),
        })
        .collect()
    }

    /// The Issues in the trace of a Log, each with its title and "Shop · Open".
    pub fn trace_issues(&self) -> Vec<(String, String)> {
        let list = self.below("Issues in this trace").unwrap_or("");
        let rows = elements(list, "<li").into_iter();
        rows.map(|row| {
            let about = first(row, "<p class=\"ink-list-item-description\"").unwrap();
            (flat(first(row, "<a").unwrap()), flat(about))
        })
        .collect()
    }

    /// The lines of the source that the page points out.
    pub fn pointed_out(&self) -> Vec<PointedOut> {
        let lines = self.html.match_indices("<mark>").map(|(place, _)| {
            // Whatever began to fold before it and has not ended there holds it.
            let mut open = Vec::new();
            for (at, _) in self.html[..place].match_indices('<') {
                let rest = &self.html[at..];
                if starts(rest, "<details") {
                    open.push(tags(element(rest))[0].attributes.contains_key("open"));
                } else if rest.starts_with("</details>") {
                    open.pop();
                }
            }
            PointedOut {
                text: flat(element(&self.html[place..])),
                is_in_sight: open.iter().all(|it| *it),
            }
        });
        lines.collect()
    }

    /// What came of the Issues that someone acted on together, each with the titles: "2 Issues were resolved".
    pub fn results(&self) -> Vec<(String, Vec<String>)> {
        let results = first(&self.html, "<div class=\"results ink-alert\"");
        let groups = elements(results.unwrap_or(""), "<details").into_iter();
        groups
            .map(|group| {
                let titles = elements(group, "<li").into_iter().map(flat).collect();
                (flat(first(group, "<summary").unwrap()), titles)
            })
            .collect()
    }

    /// The Issues that are selected but not in the list on this page, each with its title.
    pub fn selected_elsewhere(&self) -> Vec<(String, SelectBox)> {
        let elsewhere = first(&self.html, "<fieldset class=\"elsewhere ink-field\"");
        let boxes = elements(elsewhere.unwrap_or(""), "<div class=\"ink-choice\"").into_iter();
        boxes
            .map(|label| {
                let input = &tags(label)[2];
                let select = SelectBox {
                    value: input.attributes["value"].clone(),
                    is_checked: input.attributes.contains_key("checked"),
                };
                (flat(label).trim().to_owned(), select)
            })
            .collect()
    }

    /// The Labels on the page where they are managed, each with how many Issues have it.
    pub fn managed_labels(&self) -> Vec<(String, String)> {
        let rows = elements(&self.html, "<li class=\"ink-list-item managed-label\"").into_iter();
        rows.map(|row| {
            let used = first(row, "<p class=\"ink-list-item-description\"").unwrap();
            (
                flat(first(row, "<span class=\"ink-chip\"").unwrap()),
                flat(used),
            )
        })
        .collect()
    }

    /// The name of each saved search that is the one the page shows.
    pub fn saved_as(&self) -> Vec<String> {
        let lines = elements(&self.html, "<p class=\"saved-as ink-text\"").into_iter();
        lines.map(|it| flat(first(it, "<b").unwrap())).collect()
    }

    /// Fails the test unless the page opened and shows the search saved as `name`.
    #[track_caller]
    pub fn shows_saved_as(&self, name: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        let saved_as = self.saved_as();
        assert!(
            saved_as.iter().any(|it| it == name),
            "{name:?}, not {saved_as:?}"
        );
    }

    /// Where the link leads that adds the value of `name` to the search.
    #[track_caller]
    pub fn link_to_add(&self, name: &str) -> String {
        let label = format!("Add to search: {name}");
        let mut tags = self.tags().into_iter();
        let link = tags.find(|tag| tag.attributes.get("aria-label") == Some(&label));
        let link = link.unwrap_or_else(|| panic!("no {label:?} in {}", self.html));
        link.attributes["href"].clone()
    }

    /// The names of the groups that [`Page::counts`] reads.
    pub fn counted(&self) -> Vec<String> {
        let counts = first(&self.html, "<aside class=\"counts ink-stack\"");
        let counts = counts.or_else(|| first(&self.html, "<aside class=\"tag-counts ink-stack\""));
        let counts = counts.unwrap_or("");
        elements(counts, "<h3").into_iter().map(flat).collect()
    }

    /// The intervals and amounts in each bar chart, in reading order.
    pub fn readings(&self) -> Vec<Vec<(String, u64)>> {
        elements(&self.html, "<div class=\"ink-bar-chart-data\"")
            .into_iter()
            .map(readings_in)
            .collect()
    }

    /// The numbers on the Dashboard, those of all Projects together first.
    pub fn figures(&self) -> Vec<Figure> {
        let read = |project: Option<String>, html| {
            let links = elements(html, "<a data-figure=").into_iter();
            links.map(move |link| {
                let attributes = &tags(link)[0].attributes;
                Figure {
                    project: project.clone(),
                    what: attributes["data-figure"].clone(),
                    count: flat(first(link, "<b").unwrap()),
                    link: attributes["href"].clone(),
                }
            })
        };
        let all = first(&self.html, "<div class=\"figures\"").unwrap_or("");
        let projects = first(&self.html, "<table class=\"ink-table projects\"").unwrap_or("");
        let projects = table_rows(projects).into_iter().flat_map(|row| {
            let name = first(row, "<a").map(flat);
            read(Some(name.unwrap()), row)
        });
        read(None, all).chain(projects).collect()
    }

    /// The keys in the settings of a Project, each with whether it is revoked.
    pub fn keys(&self) -> Vec<(String, bool)> {
        let rows = elements(&self.html, "<li class=\"ink-list-item key\"").into_iter();
        rows.map(|row| {
            let row = self.part(row);
            let is_revoked = row.is_marked("Revoked");
            assert_ne!(is_revoked, row.is_marked("Active"), "{}", row.html);
            (row.code().remove(0), is_revoked)
        })
        .collect()
    }

    /// The Cron Monitors in a list, from the top.
    pub fn cron_monitors(&self) -> Vec<ListedMonitor> {
        let list = first(&self.html, "<div class=\"timelines\"").unwrap_or("");
        let rows = elements(
            first(list, "<ul class=\"monitors ink-list\"").unwrap_or(""),
            "<li",
        )
        .into_iter();
        rows.map(|row| {
            let link = first(row, "<a").unwrap();
            let (_, below) = row.split_once("</a>").unwrap();
            let lanes = elements(first(row, "<ul class=\"lanes ink-stack\"").unwrap(), "<li");
            ListedMonitor {
                name: flat(link),
                link: tags(link)[0].attributes["href"].clone(),
                text: Self::text_of(below),
                lanes: lanes.into_iter().map(lane).collect(),
            }
        })
        .collect()
    }

    /// What explains how the runs of Cron Monitors are drawn.
    pub fn run_legend(&self) -> Option<String> {
        first(&self.html, "<ul class=\"run-legend ink-text ink-stack\"").map(Self::text_of)
    }

    /// The runs that are drawn below the chart of how long they took, from the oldest.
    pub fn drawn_runs(&self) -> Vec<String> {
        drawn_runs(first(&self.html, "<div class=\"durations\"").unwrap_or(""))
    }

    /// The title of the chart of how long the runs took.
    pub fn durations_title(&self) -> Option<String> {
        let start = "<h2 class=\"ink-heading\" data-size=\"part\" id=\"durations\"";
        first(&self.html, start).map(flat)
    }

    /// How high each bar of that chart is, from the oldest run.
    pub fn durations(&self) -> Vec<f64> {
        let bars = elements(&self.html, "<line class=\"duration\"").into_iter();
        bars.map(|bar| {
            let bar = &tags(bar)[0];
            let place = |name: &str| bar.attributes[name].parse::<f64>().unwrap();
            place("y1") - place("y2")
        })
        .collect()
    }

    /// The runs of a Cron Monitor in `environment`, the last first. `None` if the page has no table of them.
    pub fn runs(&self, environment: &str) -> Option<Vec<ListedRun>> {
        let section = self.part_below(&format!("Runs in {environment}"))?;
        Some(section.listed_runs())
    }

    /// The runs of a Cron Monitor in the Environment that its page shows, the last first.
    pub fn listed_runs(&self) -> Vec<ListedRun> {
        let rows = self.table().into_iter().map(|row| {
            let [expected, result, started, took] = row.try_into().unwrap();
            ListedRun {
                expected,
                result,
                started,
                took,
            }
        });
        rows.collect()
    }

    /// The Environments that a Cron Monitor's page offers, each with whether it is marked for its failures.
    pub fn environments(&self) -> Vec<(String, bool)> {
        let choices = first(
            &self.html,
            "<nav class=\"segments\" aria-label=\"Environment\"",
        );
        let links = elements(choices.unwrap_or(""), "<a").into_iter();
        links
            .map(|link| {
                let has_failures = self.part(link).is_marked("Failures");
                let name = link.trim_end_matches("</a>").rsplit('>').next().unwrap();
                (unescape(name), has_failures)
            })
            .collect()
    }

    /// The settings on the page of a Cron Monitor, each with its name and value, without the forms to change them.
    pub fn cron_settings(&self) -> String {
        let list =
            first(&self.html, "<dl class=\"cron-settings ink-stack\"").expect("it has settings");
        let mut shown = list.to_owned();
        for form in elements(list, "<details") {
            shown = shown.replace(form, "");
        }
        Self::text_of(&shown)
    }

    /// Whether the page has a form with `button`.
    pub fn offers(&self, button: &str) -> bool {
        let mut buttons = self.html.split("<button").skip(1);
        buttons.any(|rest| rest.split("</button>").next().unwrap().contains(button))
    }

    /// The text of every `<code>`, as a person copies it.
    pub fn code(&self) -> Vec<String> {
        let code = self.html.split("<code>").skip(1);
        code.map(|rest| unescape(rest.split("</code>").next().unwrap()))
            .collect()
    }

    /// Fails the test unless the page opened and has exactly `text` to copy.
    #[track_caller]
    pub fn shows_code(&self, text: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        let code = self.code();
        assert!(code.iter().any(|it| it == text), "no {text:?} in {code:#?}");
    }

    /// The text of the first `<code>` after `html`.
    #[track_caller]
    pub fn code_after(&self, html: &str) -> String {
        let after = self.html.split_once(html);
        let (_, after) = after.unwrap_or_else(|| panic!("no {html:?} in {}", self.html));
        let (_, code) = after.split_once("<code>").unwrap();
        unescape(code.split("</code>").next().unwrap())
    }

    /// What a person reads in the section below the heading `title`, with one space between its parts. `None` if
    /// the page has no such section.
    pub fn section(&self, title: &str) -> Option<String> {
        self.below(title).map(Self::text_of)
    }

    /// What a person reads in `html`, which starts in the text of an element, with one space between its parts.
    pub fn text_of(html: &str) -> String {
        let texts = format!(">{html}");
        let texts = texts.split('<').map(|it| it.split_once('>').unwrap().1);
        let text = unescape(&texts.collect::<Vec<_>>().join(" "));
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Where the link with exactly `text` leads, if there is one.
    pub fn link(&self, text: &str) -> Option<String> {
        let (before, _) = self.html.split_once(&format!(">{text}</a>"))?;
        let (_, link) = before.rsplit_once("<a ").unwrap();
        tags(&format!("<a {link}>"))[0]
            .attributes
            .get("href")
            .cloned()
    }

    /// Fails the test unless the page opened and has a link with exactly `text`.
    #[track_caller]
    pub fn shows_link(&self, text: &str) {
        assert_eq!(self.status, 200, "{}\n{}", self.address, self.html);
        assert!(self.link(text).is_some(), "no {text:?} in {}", self.html);
    }

    /// The same as [`Page::link`] for a link of the menu at the side, which has an icon in front.
    pub fn link_in_rail(&self, text: &str) -> Option<String> {
        self.link(&format!("</svg>{text}"))
    }

    /// The Issues in a list, from the top.
    pub fn issues(&self) -> Vec<ListedIssue> {
        let list = self.html.split_once("<ul class=\"ink-list issues\"");
        let list = list.map_or("", |(_, list)| list.split_once("</ul>").unwrap().0);
        let rows = list.split("<li ").skip(1);
        rows.map(|row| {
            let after = |start: &str| {
                let (_, rest) = row.split_once(start).unwrap();
                unescape(rest.split('<').next().unwrap())
            };
            let tags = tags(row);
            let readings = readings_in(first(row, "<div class=\"ink-bar-chart-data\"").unwrap());
            let hours = readings
                .iter()
                .map(|(_, count)| u32::try_from(*count).unwrap())
                .collect();
            let first = |name| tags.iter().find(|tag| tag.name == name).unwrap();
            let (_, after_title) = row.split_once("</a>").unwrap();
            ListedIssue {
                link: first("a").attributes["href"].clone(),
                title: after("<b>"),
                events: unescape(
                    after_title
                        .split("<b>")
                        .nth(1)
                        .unwrap()
                        .split('<')
                        .next()
                        .unwrap(),
                ),
                project: after("class=\"issue-project\">"),
                first_seen: after("First seen ").split(" · ").next().unwrap().to_owned(),
                last_seen: after("Last seen "),
                hours,
                described: after("<caption>"),
                labels: labels(row),
                select: tags
                    .iter()
                    .find(|tag| tag.name == "input")
                    .map(|tag| SelectBox {
                        value: tag.attributes["value"].clone(),
                        is_checked: tag.attributes.contains_key("checked"),
                    }),
            }
        })
        .collect()
    }

    /// The Labels of the Issue that the page or its preview shows.
    pub fn labels(&self) -> Vec<String> {
        let issue = self.html.split_once("class=\"issue-actions ink-stack\"");
        labels(issue.map_or("", |(_, issue)| issue))
    }

    /// The Logs in a list, from the top.
    pub fn logs(&self) -> Vec<ListedLog> {
        first(&self.html, "<ul class=\"logs\"").map_or(Vec::new(), listed)
    }

    /// The address that the script of the Stream view opens, if the page has one.
    pub fn live(&self) -> Option<String> {
        let mut tags = self.tags().into_iter();
        tags.find_map(|mut tag| tag.attributes.remove("data-live"))
    }

    /// The Log patterns in the Patterns view, from the top.
    pub fn patterns(&self) -> Vec<ListedPattern> {
        let table = first(&self.html, "<div class=\"log-patterns ink-table-scroll\"");
        let rows = table_rows(table.unwrap_or("")).into_iter();
        rows.map(|row| {
            let link = tags(row).into_iter().find(|tag| tag.name == "a");
            let mut texts = cells(row).into_iter().map(flat);
            let mut next = || texts.next().unwrap();
            ListedPattern {
                link: link.map(|it| it.attributes["href"].clone()),
                template: next(),
                since: next(),
                logs: next(),
            }
        })
        .collect()
    }

    /// The values in one group of the counts beside a list of Logs, as "production 3", or of the Tags of an Issue,
    /// as "eu 3 · 60%".
    pub fn counts(&self, group: &str) -> Vec<String> {
        let rows = self.group(group).split("<li>").skip(1);
        rows.map(|row| {
            let mut texts = row
                .split("</span>")
                .map(|it| it.rsplit_once('>').unwrap().1);
            let text = format!("{} {}", texts.next().unwrap(), texts.next().unwrap());
            unescape(&text)
        })
        .collect()
    }

    /// Where those that can be added to the search lead.
    pub fn count_links(&self, group: &str) -> Vec<String> {
        let links = tags(self.group(group));
        let links = links.into_iter().filter(|tag| tag.name == "a");
        links.map(|tag| tag.attributes["href"].clone()).collect()
    }

    /// The list below the heading `group` in the counts.
    fn group(&self, group: &str) -> &str {
        let counts = self.html.split_once("<aside").map_or("", |it| it.1);
        let heading = format!(">{group}</h3>");
        let list = counts.split_once(&heading).map_or("", |it| it.1);
        let list = list.split("</aside>").next().unwrap();
        list.split("<h3").next().unwrap()
    }

    /// The address and the fields of the form with `button`, as they are before anyone types. If the button has a
    /// name, pressing it sends that too.
    #[track_caller]
    pub fn form(&self, button: &str) -> (String, BTreeMap<String, String>) {
        let forms = self.html.split("<form").skip(1);
        let mut forms = forms.map(|rest| rest.split("</form>").next().unwrap());
        let form = forms
            .find(|form| {
                let mut buttons = form.split("<button").skip(1);
                buttons.any(|rest| rest.split("</button>").next().unwrap().contains(button))
            })
            .unwrap_or_else(|| {
                panic!("no form with {button:?} on {}: {}", self.address, self.html)
            });
        let tags = tags(&format!("<form{form}"));
        assert_eq!(tags[0].attributes["method"], "post");
        let has = |tag: &Tag, name| tag.attributes.contains_key(name);
        let inputs = tags.iter().filter(|tag| {
            let is_choice = tag
                .attributes
                .get("type")
                .is_some_and(|it| it == "checkbox" || it == "radio");
            tag.name == "input" && (!is_choice || has(tag, "checked"))
        });
        let selects = form.split("<select").skip(1).map(|rest| {
            let select = rest.split("</select>").next().unwrap();
            let select = self::tags(&format!("<select{select}"));
            let options = || select.iter().filter(|tag| tag.name == "option");
            let chosen = options().find(|tag| has(tag, "selected"));
            let chosen = chosen.or_else(|| options().next()).unwrap();
            let value = chosen.attributes["value"].clone();
            (select[0].attributes["name"].clone(), value)
        });
        let mut buttons = form.split("<button").skip(1);
        let pressed = buttons.find(|rest| rest.split("</button>").next().unwrap().contains(button));
        let pressed = self::tags(&format!("<button{}", pressed.unwrap()));
        let pressed = pressed.into_iter().take(1).filter(|tag| has(tag, "name"));
        let pressed: Vec<_> = pressed.collect();
        let fields = inputs.chain(&pressed).map(|tag| {
            let value = tag.attributes.get("value").cloned().unwrap_or_default();
            (tag.attributes["name"].clone(), value)
        });
        let fields = fields.chain(selects).collect();
        (tags[0].attributes["action"].clone(), fields)
    }

    /// What is typed into the field called `name`.
    #[track_caller]
    pub fn field(&self, name: &str) -> Tag {
        let mut tags = self.tags().into_iter();
        tags.find(|tag| tag.attributes.get("name").is_some_and(|it| it == name))
            .unwrap_or_else(|| panic!("no field {name} on {}", self.address))
    }
}

/// Whether `html` starts with the start tag of which `start` is the beginning, as [`elements`] takes it.
fn starts(html: &str, start: &str) -> bool {
    let rest = html.strip_prefix(start);
    let is_whole = |rest: &str| rest.starts_with([' ', '>', '/', '\n']);
    rest.is_some_and(|rest| start.ends_with(['>', '=']) || is_whole(rest))
}

const LOGO: &str = "<span class=\"ink-app-name-logo\"";

/// How a banner of the frame starts.
const BANNER: &str = "<div class=\"ink-banner\"";

/// The element that `html` starts with, to its end.
fn element(html: &str) -> &str {
    let name = html[1..].split([' ', '>', '/', '\n']).next().unwrap();
    let (start, end) = (format!("<{name}"), format!("</{name}>"));
    let mut depth = 0;
    for (place, _) in html.match_indices('<') {
        let rest = &html[place..];
        if rest.starts_with(&end) {
            depth -= 1;
            if depth == 0 {
                return &html[..place + end.len()];
            }
        } else if starts(rest, &start) {
            let is_closed = rest.split('>').next().unwrap().ends_with('/');
            if !is_closed {
                depth += 1;
            } else if depth == 0 {
                return &html[..=rest.find('>').unwrap()];
            }
        }
    }
    html
}

/// The elements in `html` whose start tag begins with `start`, such as `<li` or `<p class="help"`. One within another is
/// only a part of that.
fn elements<'a>(html: &'a str, start: &str) -> Vec<&'a str> {
    let (mut found, mut end) = (Vec::new(), 0);
    for (place, _) in html.match_indices(start) {
        if place >= end && starts(&html[place..], start) {
            let element = element(&html[place..]);
            end = place + element.len();
            found.push(element);
        }
    }
    found
}

fn first<'a>(html: &'a str, start: &str) -> Option<&'a str> {
    let places = html.match_indices(start).map(|it| &html[it.0..]);
    places.filter(|it| starts(it, start)).map(element).next()
}

/// The text of an element exactly as it is, however parts of it are set apart.
fn flat(element: &str) -> String {
    let texts = element.split('<').skip(1);
    let texts = texts.map(|it| it.split_once('>').map_or("", |it| it.1));
    unescape(&texts.collect::<String>())
}

/// The words of `text`, and each sign between them on its own, so that no space matters.
fn words_of(text: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut is_in_word = false;
    for letter in text.chars() {
        match (letter.is_alphanumeric(), is_in_word) {
            (true, true) => words.last_mut().unwrap().push(letter),
            _ if letter.is_whitespace() => {}
            _ => words.push(letter.to_string()),
        }
        is_in_word = letter.is_alphanumeric();
    }
    words
}

/// The links and buttons in a part of a page.
fn items(html: &str) -> Vec<MenuItem> {
    let places = html.match_indices('<').map(|it| &html[it.0..]);
    let found = places.filter(|it| starts(it, "<a") || starts(it, "<button"));
    let items = found.map(|it| {
        let element = element(it);
        let tags = tags(element);
        let attributes = &tags[0].attributes;
        let text = flat(element);
        let icon = tags.iter().find(|tag| tag.name == "use");
        let icon = icon.and_then(|it| it.attributes["href"].split_once('#'));
        MenuItem {
            text: match attributes.get("aria-label") {
                Some(called) if text.is_empty() => called.clone(),
                _ => text,
            },
            icon: icon.map(|it| it.1.to_owned()),
            link: attributes.get("href").cloned(),
            is_here: attributes.contains_key("aria-current"),
        }
    });
    items.collect()
}

fn facts(html: &str) -> Vec<(String, String)> {
    let names = html.match_indices("<dt").map(|it| &html[it.0..]);
    names
        .filter(|it| starts(it, "<dt"))
        .map(|it| (flat(element(it)), flat(first(it, "<dd").unwrap())))
        .collect()
}

/// The rows of the tables in `html`, without those of the headings.
fn table_rows(html: &str) -> Vec<&str> {
    let tables = elements(html, "<tbody").into_iter();
    tables.flat_map(|it| elements(it, "<tr")).collect()
}

fn readings_in(chart: &str) -> Vec<(String, u64)> {
    table_rows(chart)
        .into_iter()
        .map(|row| {
            let cells = cells(row);
            let count = tags(cells[1])[0].attributes["data-value"].parse().unwrap();
            (flat(cells[0]), count)
        })
        .collect()
}

fn cells(row: &str) -> Vec<&str> {
    let places = row.match_indices("<t").map(|it| &row[it.0..]);
    let cells = places.filter(|it| starts(it, "<td") || starts(it, "<th"));
    cells.map(element).collect()
}

/// One Environment in the list of Cron Monitors.
fn lane(html: &str) -> Lane {
    let chart = first(html, "<svg");
    Lane {
        text: Page::text_of(html.split("<svg").next().unwrap()),
        described: chart.map(|it| tags(it)[0].attributes["aria-label"].clone()),
        marks: drawn_runs(chart.unwrap_or("")),
    }
}

/// The runs in a chart, from the left, each by its result, such as "too long". The letters that stand below a run follow
/// it: "L" if it was late.
fn drawn_runs(chart: &str) -> Vec<String> {
    let mut runs = Vec::new();
    for (place, _) in chart.match_indices('<') {
        let rest = &chart[place..];
        if starts(rest, "<text class=\"run-timing\"") {
            runs.push(flat(element(rest)));
        } else if let Some((_, class)) = rest.split('>').next().unwrap().split_once(" class=\"run-")
        {
            runs.push(class.split('"').next().unwrap().replace('-', " "));
        }
    }
    runs
}

/// The Labels in a part of a page.
fn labels(html: &str) -> Vec<String> {
    let texts = html.split("class=\"").skip(1);
    let labels = texts.filter_map(|it| {
        let label = it.strip_prefix("ink-chip\">");
        label.or_else(|| it.strip_prefix("label\">"))
    });
    labels
        .map(|rest| unescape(rest.split('<').next().unwrap()))
        .collect()
}

/// The Logs in the rows of a list.
fn listed(rows: &str) -> Vec<ListedLog> {
    // One without a level is no Log, such as the moment of an Event.
    let rows = elements(rows, "<li data-level=").into_iter();
    rows.map(|row| {
        let link = tags(first(row, "<a").unwrap())[0].attributes["href"].clone();
        let mut texts = row.split("</").map(|it| it.rsplit_once('>').unwrap().1);
        let mut next = || unescape(texts.next().unwrap());
        ListedLog {
            link,
            time: next(),
            severity: next(),
            message: next(),
            // The end of the row follows if there is none.
            project: next().trim().to_owned(),
        }
    })
    .collect()
}

/// Every start tag in `html`, which must have its attributes in double quotes.
pub fn tags(html: &str) -> Vec<Tag> {
    let mut tags = Vec::new();
    for rest in html.split('<').skip(1) {
        if !rest.starts_with(|first: char| first.is_ascii_alphabetic()) {
            continue;
        }
        let name_end = rest.find([' ', '>', '/', '\n']).unwrap();
        let mut tag = Tag {
            name: rest[..name_end].to_owned(),
            attributes: BTreeMap::new(),
        };
        let mut rest = rest[name_end..].trim_start();
        while !rest.starts_with('>') && !rest.starts_with("/>") {
            let end = rest.find(['=', ' ', '>', '\n']).unwrap();
            let name = rest[..end].to_owned();
            let value;
            if let Some(quoted) = rest[end..].strip_prefix("=\"") {
                let (inside, after) = quoted.split_once('"').unwrap();
                value = unescape(inside);
                rest = after.trim_start();
            } else {
                value = String::new();
                rest = rest[end..].trim_start();
            }
            assert!(tag.attributes.insert(name, value).is_none(), "{tag:?}");
        }
        tags.push(tag);
    }
    tags
}

fn unescape(text: &str) -> String {
    text.replace("&#60;", "<")
        .replace("&#62;", ">")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#38;", "&")
}
