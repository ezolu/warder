//! A browser without JavaScript: it keeps cookies, follows redirects and sends forms.

use std::collections::BTreeMap;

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
    /// The height of each bar of the sparkline, from the left. The highest is 100.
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
        let below = |level| self.html.split_once(&format!(">{title}</{level}>"));
        let (_, section) = below("h3").or_else(|| below("h2"))?;
        let section = section.split("</section>").next().unwrap();
        Some(Self::text_of(section))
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

    /// The same for a link of the side rail, which has an icon in front.
    pub fn link_in_rail(&self, text: &str) -> Option<String> {
        self.link(&format!("</svg>{text}"))
    }

    /// The Issues in a list, from the top.
    pub fn issues(&self) -> Vec<ListedIssue> {
        let list = self.html.split_once("<ul class=\"rows issues\">");
        let list = list.map_or("", |(_, list)| list.split_once("</ul>").unwrap().0);
        let rows = list.split("<li>").skip(1);
        rows.map(|row| {
            let after = |start: &str| {
                let (_, rest) = row.split_once(start).unwrap();
                unescape(rest.split('<').next().unwrap())
            };
            let tags = tags(row);
            let first = |name| tags.iter().find(|tag| tag.name == name).unwrap();
            let mut hours = vec![0; 24];
            for bar in tags.iter().filter(|tag| tag.name == "rect") {
                let number = |name: &str| bar.attributes[name].parse::<u32>().unwrap();
                let height = number("height");
                assert_eq!(number("y") + height, 100);
                hours[number("x") as usize / 10] = height;
            }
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
                described: first("svg").attributes["aria-label"].clone(),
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
        let issue = self.html.split_once("class=\"issue-actions\"");
        labels(issue.map_or("", |(_, issue)| issue))
    }

    /// The Logs in a list, from the top.
    pub fn logs(&self) -> Vec<ListedLog> {
        let list = self.html.split_once("<ul class=\"logs\">");
        list.map_or(Vec::new(), |(_, list)| {
            listed(list.split_once("</ul>").unwrap().0)
        })
    }

    /// The address that the script of the Stream view opens, if the page has one.
    pub fn live(&self) -> Option<String> {
        let mut tags = self.tags().into_iter();
        tags.find_map(|mut tag| tag.attributes.remove("data-live"))
    }

    /// The Log patterns in the Patterns view, from the top.
    pub fn patterns(&self) -> Vec<ListedPattern> {
        let list = self.html.split_once("<ul class=\"logs patterns\">");
        let list = list.map_or("", |(_, list)| list.split_once("</ul>").unwrap().0);
        let rows = list.split("<li>").skip(1);
        rows.map(|row| {
            let mut texts = row
                .split("</span>")
                .map(|it| it.rsplit_once('>').unwrap().1);
            let mut next = || unescape(texts.next().unwrap());
            ListedPattern {
                link: tags(row)[0].attributes.get("href").cloned(),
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

/// The Labels in a part of a page.
fn labels(html: &str) -> Vec<String> {
    let labels = html.split("class=\"label\">").skip(1);
    labels
        .map(|rest| unescape(rest.split('<').next().unwrap()))
        .collect()
}

/// The Logs in the rows of a list.
fn listed(rows: &str) -> Vec<ListedLog> {
    let rows = rows.split("<li>").skip(1);
    rows.map(|row| {
        let link = tags(row)[0].attributes["href"].clone();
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
