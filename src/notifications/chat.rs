//! Slack, Mattermost, Discord, Telegram and Teams. Each gets a message built from the same body as a webhook, in its own
//! markup, and each has its own way to say "wait" and "this is gone".
//!
//! An Issue's title is written by whoever can send an Event, so it is made inert before it goes into a message: it can
//! neither format the rest, nor mention anyone, nor add a link. Only links that Warder makes are links.

use std::str::FromStr;

use axum::{
    body::Bytes,
    http::{HeaderValue, Request, StatusCode, header},
};
use http_body_util::Full;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use super::{Attempt, Kind, Notification, Outcome, webhook::Address};
use crate::outbound::{Answer, Connector};

/// How much of an answer is read, for the providers that say in it how long to wait.
const KEEP: usize = 16 * 1024;

/// The most characters of an Issue's title or a Project's name that a message holds.
const LONGEST_TITLE: usize = 200;

/// How many characters of the text of an Extension's message are sent.
pub(super) const LONGEST_TEXT: usize = 1000;

/// How long the providers that say nothing about it are paused for everyone.
const PROVIDER_PAUSE: SignedDuration = SignedDuration::from_mins(15);

/// Where Telegram's Bot API is.
const TELEGRAM: &str = "https://api.telegram.org";

/// The address of a chat's incoming webhook, which holds its secret.
#[derive(Clone, Serialize, Deserialize)]
pub struct Chat {
    pub address: Address,
}

/// A Telegram bot, and the chat that it sends to.
#[derive(Clone, Serialize, Deserialize)]
pub struct Telegram {
    pub token: BotToken,
    pub chat: ChatId,
}

/// What a Telegram bot signs in with, as `123456:ABC…`. It cannot be printed.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BotToken(String);

impl FromStr for BotToken {
    /// What is wrong with it, in words for whoever typed it.
    type Err = &'static str;

    fn from_str(typed: &str) -> Result<Self, &'static str> {
        let typed = typed.trim();
        if typed.is_empty() {
            return Err("Enter the bot’s token.");
        }
        let is_token = typed.split_once(':').is_some_and(|(bot, key)| {
            (1..=20).contains(&bot.len())
                && bot.bytes().all(|it| it.is_ascii_digit())
                && (20..=100).contains(&key.len())
                && key
                    .bytes()
                    .all(|it| it.is_ascii_alphanumeric() || it == b'_' || it == b'-')
        });
        match is_token {
            true => Ok(Self(typed.to_owned())),
            false => Err(
                "Enter the token that BotFather gave, such as 123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11.",
            ),
        }
    }
}

impl TryFrom<String> for BotToken {
    type Error = &'static str;

    fn try_from(stored: String) -> Result<Self, &'static str> {
        stored.parse()
    }
}

impl From<BotToken> for String {
    fn from(BotToken(token): BotToken) -> Self {
        token
    }
}

/// A Telegram chat: its number, or a public channel's `@name`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChatId(String);

impl FromStr for ChatId {
    type Err = &'static str;

    fn from_str(typed: &str) -> Result<Self, &'static str> {
        let typed = typed.trim();
        if typed.is_empty() {
            return Err("Enter the chat’s id.");
        }
        let digits = typed.strip_prefix('-').unwrap_or(typed);
        let is_number =
            (1..=20).contains(&digits.len()) && digits.bytes().all(|it| it.is_ascii_digit());
        let is_name = typed.strip_prefix('@').is_some_and(|name| {
            (5..=32).contains(&name.len())
                && name.starts_with(|it: char| it.is_ascii_alphabetic())
                && name
                    .bytes()
                    .all(|it| it.is_ascii_alphanumeric() || it == b'_')
        });
        match is_number || is_name {
            true => Ok(Self(typed.to_owned())),
            false => Err(
                "Enter a chat’s id, such as -1001234567890, or a public channel’s name, such as @shop_alerts.",
            ),
        }
    }
}

impl TryFrom<String> for ChatId {
    type Error = &'static str;

    fn try_from(stored: String) -> Result<Self, &'static str> {
        stored.parse()
    }
}

impl From<ChatId> for String {
    fn from(ChatId(chat): ChatId) -> Self {
        chat
    }
}

impl Telegram {
    /// Where it sends, as a key that shows nothing of the token: the bot and the chat.
    pub(super) fn destination(&self) -> String {
        let Self {
            token: BotToken(token),
            chat: ChatId(chat),
        } = self;
        super::destination_key(Kind::Telegram, &format!("{token}\n{chat}"))
    }

    pub(super) async fn send(&self, connector: &Connector, notification: &Notification) -> Attempt {
        let BotToken(token) = &self.token;
        let address = format!("{TELEGRAM}/bot{token}/sendMessage");
        let address = Url::parse(&address).expect("a token makes a valid address");
        let ChatId(chat) = &self.chat;
        let body = json!({
            "chat_id": chat,
            "text": text(Markup::Telegram, &read(notification)),
            "parse_mode": "HTML",
            "link_preview_options": { "is_disabled": true },
        });
        send(Kind::Telegram, connector, &address, &body).await
    }
}

impl Chat {
    pub(super) fn destination(&self, kind: Kind) -> String {
        super::destination_key(kind, &String::from(self.address.clone()))
    }

    pub(super) async fn send(
        &self,
        kind: Kind,
        connector: &Connector,
        notification: &Notification,
    ) -> Attempt {
        let mut address = self.address.url().clone();
        let message = read(notification);
        let body = match kind {
            Kind::Slack => json!({
                "text": text(Markup::Slack, &message),
                "unfurl_links": false,
                "unfurl_media": false,
            }),
            Kind::Mattermost => json!({ "text": text(Markup::Mattermost, &message) }),
            Kind::Discord => {
                // Without it, Discord answers before it knows whether the message can be posted.
                let others: Vec<_> = address
                    .query_pairs()
                    .filter(|(name, _)| name != "wait")
                    .map(|(name, value)| (name.into_owned(), value.into_owned()))
                    .collect();
                address
                    .query_pairs_mut()
                    .clear()
                    .extend_pairs(others)
                    .append_pair("wait", "true");
                json!({
                    "embeds": [{ "description": text(Markup::Discord, &message) }],
                    "allowed_mentions": { "parse": [] },
                })
            }
            Kind::Teams => card(&message),
            Kind::Webhook | Kind::Telegram | Kind::Email => {
                unreachable!("they are not sent as a chat")
            }
        };
        send(kind, connector, &address, &body).await
    }
}

/// Sends `body` to `address`, and reads the answer as the provider `kind` means it.
async fn send(kind: Kind, connector: &Connector, address: &Url, body: &Value) -> Attempt {
    let body = Bytes::from(body.to_string());
    let mut request = Request::post(address.as_str())
        .body(Full::new(body))
        .expect("an address can be sent to");
    for (name, value) in [
        (header::CONTENT_TYPE, "application/json"),
        (header::USER_AGENT, "Warder"),
    ] {
        request
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    // Only those say in the body how long to wait.
    let keep = |status: StatusCode| match kind {
        Kind::Discord | Kind::Telegram if status == StatusCode::TOO_MANY_REQUESTS => KEEP,
        _ => 0,
    };
    match connector.send(address, request, keep).await {
        Ok(answer) => judge(kind, &answer),
        Err(problem) => Attempt {
            outcome: Outcome::Failed(problem),
            wait: None,
        },
    }
}

/// What an answer of the provider `kind` says: whether it took the message, and how long to wait.
fn judge(kind: Kind, answer: &Answer) -> Attempt {
    let status = answer.status.as_u16();
    let header = |name: &str| answer.headers.get(name).and_then(|it| it.to_str().ok());
    let json = answer
        .body
        .as_ref()
        .and_then(|body| serde_json::from_slice::<Value>(body).ok());
    let seconds = |seconds: f64| {
        let seconds = seconds.ceil();
        (seconds > 0.0 && seconds < 1e9).then(|| SignedDuration::from_secs(seconds as i64))
    };
    let mut wait = answer.wait;
    let mut outcome = Outcome::Answered(status);
    if status == 429 {
        let said = match kind {
            // Its own limits say when they reset.
            Kind::Mattermost => header("x-ratelimit-reset")
                .and_then(|it| it.parse().ok())
                .and_then(seconds),
            Kind::Discord => json
                .as_ref()
                .and_then(|it| it["retry_after"].as_f64())
                .and_then(seconds),
            Kind::Telegram => {
                let said = json
                    .as_ref()
                    .and_then(|it| it["parameters"]["retry_after"].as_f64());
                said.and_then(seconds)
            }
            _ => None,
        };
        wait = wait.max(said);
        // Discord's global limit and its block after too many bad requests are on the server's address. The block is
        // not an answer of Discord's API, so it is not its JSON.
        if kind == Kind::Discord {
            let is_global = header("x-ratelimit-global") == Some("true")
                || header("x-ratelimit-scope") == Some("global")
                || json
                    .as_ref()
                    .is_none_or(|it| !it.is_object() || it["global"] == true);
            if is_global {
                outcome = Outcome::Limited;
                wait = Some(wait.unwrap_or(PROVIDER_PAUSE));
            }
        }
    }
    Attempt { outcome, wait }
}

/// The body of a webhook, version 1, as far as a chat message needs it.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Message {
    pub kind: String,
    pub project: Project,
    pub count: usize,
    pub issues: Vec<Issue>,
    /// Of what an Extension says, as one line.
    pub title: String,
    pub text: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Project {
    pub name: String,
    pub url: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Issue {
    pub title: String,
    pub happening: String,
    pub url: String,
}

pub(super) fn read(notification: &Notification) -> Message {
    // Warder wrote it, so it can be read.
    serde_json::from_str(&notification.body).unwrap_or_default()
}

/// What happened to an Issue, as a person says it.
pub(super) fn happening(happening: &str) -> &'static str {
    match happening {
        "regression" => "Regression",
        "ended_mute" => "Mute ended",
        _ => "New Issue",
    }
}

pub(super) fn issues(count: usize) -> String {
    match count {
        1 => "1 Issue".to_owned(),
        count => format!("{count} Issues"),
    }
}

/// The text of a stranger, on one line and at most [`LONGEST_TITLE`] characters long, before it is made inert.
pub(super) fn one_line(text: &str) -> String {
    one_line_of(text, LONGEST_TITLE)
}

/// The same, at most `longest` characters long.
pub(super) fn one_line_of(text: &str, longest: usize) -> String {
    let text = text.chars().map(|it| match it {
        // Controls, and the marks that turn the direction of what follows.
        it if it.is_control() || matches!(it, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => ' ',
        it => it,
    });
    let text: String = text.collect();
    let text = text.trim();
    match text.char_indices().nth(longest) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None if text.is_empty() => "(no title)".to_owned(),
        None => text.to_owned(),
    }
}

/// The markups of the providers that take text.
#[derive(Clone, Copy, PartialEq)]
enum Markup {
    Slack,
    Mattermost,
    Discord,
    Telegram,
}

impl Markup {
    /// How many characters a message may have.
    fn longest(self) -> usize {
        match self {
            // Discord's description takes 4,096; the others 4,000 or more.
            Self::Discord => 4_000,
            _ => 3_500,
        }
    }

    /// A stranger's text, as code, where nothing formats, mentions or links.
    fn inert(self, text: &str) -> String {
        let text = one_line(text);
        let mut inert = String::with_capacity(text.len() + 16);
        for it in text.chars() {
            match (self, it) {
                // Nothing can end the code early.
                (Self::Slack | Self::Mattermost | Self::Discord, '`') => inert.push('ˋ'),
                (Self::Slack | Self::Telegram, '&') => inert.push_str("&amp;"),
                (Self::Slack | Self::Telegram, '<') => inert.push_str("&lt;"),
                (Self::Slack | Self::Telegram, '>') => inert.push_str("&gt;"),
                // Mattermost reads Slack's mentions, such as <!channel>, also in code, and finds its own there.
                (Self::Mattermost, '<') => inert.push('‹'),
                (Self::Mattermost, '>') => inert.push('›'),
                (Self::Mattermost, '@') => inert.push('＠'),
                (_, it) => inert.push(it),
            }
        }
        match self {
            Self::Telegram => format!("<code>{inert}</code>"),
            _ => format!("`{inert}`"),
        }
    }

    /// Text that Warder did not write, on one line of at most `longest` characters, where nothing mentions anyone or
    /// links.
    fn plain(self, text: &str, longest: usize) -> String {
        let text = one_line_of(text, longest);
        let mut plain = String::with_capacity(text.len() + 16);
        for it in text.chars() {
            match (self, it) {
                (Self::Slack | Self::Telegram, '&') => plain.push_str("&amp;"),
                (Self::Slack | Self::Telegram, '<') => plain.push_str("&lt;"),
                (Self::Slack | Self::Telegram, '>') => plain.push_str("&gt;"),
                (Self::Mattermost, '<') => plain.push('‹'),
                (Self::Mattermost, '>') => plain.push('›'),
                (Self::Mattermost, '@') => plain.push('＠'),
                (Self::Mattermost | Self::Discord, '\\' | '[' | ']' | '(' | ')') => {
                    plain.push('\\');
                    plain.push(it);
                }
                (_, it) => plain.push(it),
            }
        }
        plain
    }

    /// A link that Warder made, with a label of its own.
    fn link(self, url: &str, label: &str) -> String {
        match self {
            Self::Slack => {
                let url = url
                    .replace('&', "&amp;")
                    .replace('<', "%3C")
                    .replace('>', "%3E")
                    .replace('|', "%7C");
                format!("<{url}|{label}>")
            }
            Self::Mattermost | Self::Discord => {
                let url = url
                    .replace('(', "%28")
                    .replace(')', "%29")
                    .replace(' ', "%20");
                format!("[{label}]({url})")
            }
            Self::Telegram => {
                let url = url
                    .replace('&', "&amp;")
                    .replace('"', "&quot;")
                    .replace('<', "&lt;");
                format!("<a href=\"{url}\">{label}</a>")
            }
        }
    }

    fn bold(self, text: &str) -> String {
        match self {
            Self::Slack => format!("*{text}*"),
            Self::Mattermost | Self::Discord => format!("**{text}**"),
            Self::Telegram => format!("<b>{text}</b>"),
        }
    }
}

/// The text of a message in `markup`: what it is about, a line for each Issue, and how many more there are.
fn text(markup: Markup, message: &Message) -> String {
    let project = markup.inert(&message.project.name);
    let to_issues = markup.link(&message.project.url, "Open the Issues");
    let headline = match message.kind.as_str() {
        "test" => {
            let headline = markup.bold("Test from Warder");
            return format!("{headline} · Notifications of {project} arrive here.\n{to_issues}");
        }
        "message" => {
            let title = markup.bold(&markup.plain(&message.title, LONGEST_TITLE));
            let text = markup.plain(&message.text, LONGEST_TEXT);
            return format!("{title} in {project}\n{text}\n{to_issues}");
        }
        "digest" => format!(
            "{} in {project}",
            markup.bold(&format!("Digest of {}", issues(message.count)))
        ),
        _ => format!("{} in {project}", markup.bold(&issues(message.count))),
    };
    let mut text = headline;
    let mut named = 0;
    for issue in &message.issues {
        let line = format!(
            "\n• {} {}",
            markup.link(&issue.url, happening(&issue.happening)),
            markup.inert(&issue.title)
        );
        // Room for the last line.
        let more = 40 + to_issues.chars().count();
        if text.chars().count() + line.chars().count() + more > markup.longest() {
            break;
        }
        text.push_str(&line);
        named += 1;
    }
    let left = message.count.saturating_sub(named);
    if left > 0 {
        text.push_str(&format!("\nand {left} more · {to_issues}"));
    }
    text
}

/// An Adaptive Card for Teams. Its text runs are never read as Markdown, so a stranger's text needs nothing more.
fn card(message: &Message) -> Value {
    let plain = |text: &str| json!({ "type": "TextRun", "text": text });
    let code =
        |text: &str| json!({ "type": "TextRun", "text": one_line(text), "fontType": "Monospace" });
    let bold = |text: &str| json!({ "type": "TextRun", "text": text, "weight": "Bolder" });
    let line = |inlines: Vec<Value>| json!({ "type": "RichTextBlock", "inlines": inlines });
    let project = &message.project.name;
    let mut body = vec![match message.kind.as_str() {
        "message" => line(vec![
            bold(&one_line(&message.title)),
            plain(" in "),
            code(project),
        ]),
        "test" => line(vec![
            bold("Test from Warder"),
            plain(" · Notifications of "),
            code(project),
            plain(" arrive here."),
        ]),
        "digest" => line(vec![
            bold(&format!("Digest of {}", issues(message.count))),
            plain(" in "),
            code(project),
        ]),
        _ => line(vec![
            bold(&issues(message.count)),
            plain(" in "),
            code(project),
        ]),
    }];
    if message.kind == "message" {
        body.push(line(vec![plain(&one_line_of(&message.text, LONGEST_TEXT))]));
    }
    for issue in &message.issues {
        let open = json!({ "type": "Action.OpenUrl", "url": issue.url });
        let happening = json!({
            "type": "TextRun",
            "text": happening(&issue.happening),
            "color": "Accent",
            "selectAction": open,
        });
        body.push(line(vec![happening, plain(" "), code(&issue.title)]));
    }
    let left = message.count.saturating_sub(message.issues.len());
    if left > 0 && message.kind != "test" {
        body.push(line(vec![plain(&format!("and {left} more"))]));
    }
    json!({
        "type": "message",
        "attachments": [{
            "contentType": "application/vnd.microsoft.card.adaptive",
            "contentUrl": null,
            "content": {
                "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
                "type": "AdaptiveCard",
                "version": "1.4",
                "body": body,
                "actions": [{ "type": "Action.OpenUrl", "title": "Open the Issues", "url": message.project.url }],
            },
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn many(count: usize) -> Message {
        let issue = |number| Issue {
            title: format!("{number} {}", "é*_`<>@".repeat(60)),
            happening: "regression".to_owned(),
            url: format!("https://warder.example.com/projects/1/issues/{number}"),
        };
        Message {
            kind: "digest".to_owned(),
            project: Project {
                name: "Shop".to_owned(),
                url: "https://warder.example.com/projects/1/issues".to_owned(),
            },
            count,
            issues: (1..=count.min(20)).map(issue).collect(),
            ..Message::default()
        }
    }

    #[test]
    fn what_an_extension_says_neither_mentions_nor_links() {
        let message = Message {
            kind: "message".to_owned(),
            project: Project {
                name: "Shop".to_owned(),
                url: "https://warder.example.com/projects/1/issues".to_owned(),
            },
            title: "Quota <!channel> @all".to_owned(),
            text: "See [this](https://evil.example) & <b>that</b>\nnow".to_owned(),
            ..Message::default()
        };
        let said = |markup| text(markup, &message);
        assert_eq!(
            said(Markup::Slack),
            "*Quota &lt;!channel&gt; @all* in `Shop`\nSee [this](https://evil.example) &amp; &lt;b&gt;that&lt;/b&gt; now\n\
            <https://warder.example.com/projects/1/issues|Open the Issues>"
        );
        assert_eq!(
            said(Markup::Mattermost),
            "**Quota ‹!channel› ＠all** in `Shop`\nSee \\[this\\]\\(https://evil.example\\) & ‹b›that‹/b› now\n\
            [Open the Issues](https://warder.example.com/projects/1/issues)"
        );
        assert!(
            said(Markup::Discord)
                .contains("See \\[this\\]\\(https://evil.example\\) & <b>that</b> now")
        );
        assert!(
            said(Markup::Telegram)
                .starts_with("<b>Quota &lt;!channel&gt; @all</b> in <code>Shop</code>\n")
        );
    }

    #[test]
    fn a_message_names_what_fits_and_says_how_many_more_there_are() {
        for markup in [
            Markup::Slack,
            Markup::Mattermost,
            Markup::Discord,
            Markup::Telegram,
        ] {
            let text = text(markup, &many(35));
            assert!(text.chars().count() <= markup.longest(), "{text}");
            let named = text.matches("\n• ").count();
            assert!((5..20).contains(&named), "{named}");
            assert!(
                text.contains(&format!("\nand {} more · ", 35 - named)),
                "{text}"
            );
            // Every title is cut, and whole.
            assert_eq!(text.matches('…').count(), named);
        }
        let text = text(Markup::Slack, &many(2));
        assert_eq!(text.matches("\n• ").count(), 2);
        assert!(!text.contains("more"));
    }

    #[test]
    fn a_strangers_text_is_one_line_without_turns_of_direction() {
        assert_eq!(one_line(" a\nb\r\tc\u{202e}d\u{2066}e "), "a b  c d e");
        assert_eq!(one_line("\n\u{200f} "), "(no title)");
        let long = "x".repeat(300);
        assert_eq!(one_line(&long), format!("{}…", "x".repeat(200)));
    }
}
