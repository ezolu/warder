//! Chat Channels: Slack, Mattermost, Discord, Telegram and Teams, each with a receiver that stands in for the provider.

use std::time::Duration;

use serde_json::{Value, json};

use crate::{
    alerting::{MINUTE, PAGE, Team},
    self_health::{open_self_health, section},
    support::{browser::Page, internet::Receiver, sdk::open_until_it_shows, soon},
};

/// An Issue's title as a stranger could write it, to break out of the message, mention everyone and add a link.
const HOSTILE: &str =
    "<!channel> @everyone *Pay* `now` & [here](https://evil.example) <b>x</b>\u{202e}";

/// What a provider answers when it took the message.
const SLACK_OK: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 2\r\n\r\nok";

impl Team {
    /// Adds a Channel with the form whose button is `button`, and `fields`.
    async fn add_chat(&mut self, button: &str, fields: &[(&str, &str)]) -> Page {
        let page = self.browser.open(PAGE).await;
        let added = self.browser.submit(&page, button, fields).await;
        added.shows("The Channel was added.");
        added
    }

    /// Sends a test to the Channel called `name`, and waits until it was delivered.
    async fn test_chat(&mut self, name: &str) -> Page {
        let page = self.browser.open(PAGE).await;
        let tested = self
            .browser
            .submit(&page, &format!("Send test to {name}"), &[])
            .await;
        let row = channel_row(&tested.html, name);
        assert!(row.contains("The test was delivered"), "{row}");
        tested
    }

    /// Sends one Issue with `title` to the Channels with the ids `channels`, and lets its Notification be due.
    async fn notify(&mut self, title: &str, channels: &[&str]) {
        let fields: Vec<_> = channels.iter().map(|it| (*it, "on")).collect();
        let fields = [&[("channel-1", "")][..], &fields].concat();
        self.add_rule("Everything", &fields).await;
        self.send(title).await;
        open_until_it_shows(
            &mut self.browser,
            "/projects/1/issues?state=all",
            "Notified",
        )
        .await;
        self.until_due("00:01:00").await;
        self.server.clock.advance(MINUTE);
    }
}

/// The row of the Channel called `name` on the page of Channels.
fn channel_row(page: &str, name: &str) -> String {
    let rows = page.split("<li>").skip(1);
    let mut rows = rows.filter(|row| row.contains(&format!("<b>{name}</b>")));
    let row = rows.next().unwrap_or_else(|| panic!("no {name} in {page}"));
    row.split("</li>").next().unwrap().to_owned()
}

/// The body of the next request to `receiver`, with the line that says where it went.
async fn next(receiver: &mut Receiver) -> (String, Value) {
    let received = receiver.next().await;
    assert_eq!(received.header("content-type"), "application/json");
    (received.line.clone(), received.json())
}

#[tokio::test]
async fn slack_gets_tests_and_notifications_that_titles_cannot_break() {
    let mut team = Team::start().await;
    let mut slack = team
        .internet
        .receiver("hooks.slack.com", "54.230.1.10")
        .await;
    slack.reply(SLACK_OK);
    let address = "https://hooks.slack.com/services/T0/B0/s3cr3t";
    let added = team
        .add_chat(
            "Add Slack Channel",
            &[("name", "Team chat"), ("address", address)],
        )
        .await;
    let row = channel_row(&added.html, "Team chat");
    assert!(row.contains(">Slack</span>"), "{row}");
    assert!(!added.html.contains("s3cr3t"));

    team.test_chat("Team chat").await;
    let origin = team.server.origin().to_owned();
    let (line, body) = next(&mut slack).await;
    assert_eq!(line, "POST /services/T0/B0/s3cr3t HTTP/1.1");
    assert_eq!(
        body,
        json!({
            "text": format!(
                "*Test from Warder* · Notifications of `Shop` arrive here.\n<{origin}/projects/1/issues|Open the Issues>"
            ),
            "unfurl_links": false,
            "unfurl_media": false,
        })
    );

    team.notify(&format!("Notified {HOSTILE}"), &["channel-2"])
        .await;
    let (_, body) = next(&mut slack).await;
    assert_eq!(
        body["text"],
        format!(
            "*1 Issue* in `Shop`\n• <{origin}/projects/1/issues/1|New Issue> `Notified &lt;!channel&gt; @everyone *Pay* ˋnowˋ &amp; [here](https://evil.example) &lt;b&gt;x&lt;/b&gt;`"
        )
    );
}

/// A Team with a Channel added with the form whose button is `button` and `fields`, to a receiver at `host`.
async fn team_with(button: &str, host: &str, fields: &[(&str, &str)]) -> (Team, Receiver) {
    let mut team = Team::start().await;
    let receiver = team.internet.receiver(host, "54.230.1.20").await;
    let fields = [&[("name", "Team chat")][..], fields].concat();
    let added = team.add_chat(button, &fields).await;
    for field in fields.iter().skip(1) {
        assert!(!added.html.contains(field.1), "{}", added.html);
    }
    (team, receiver)
}

#[tokio::test]
async fn mattermost_gets_tests_and_notifications_that_titles_cannot_break() {
    let address = "https://chat.example.com/hooks/s3cr3t";
    let (mut team, mut mattermost) = team_with(
        "Add Mattermost Channel",
        "chat.example.com",
        &[("address", address)],
    )
    .await;
    team.test_chat("Team chat").await;
    let origin = team.server.origin().to_owned();
    let (line, body) = next(&mut mattermost).await;
    assert_eq!(line, "POST /hooks/s3cr3t HTTP/1.1");
    assert_eq!(
        body,
        json!({
            "text": format!(
                "**Test from Warder** · Notifications of `Shop` arrive here.\n[Open the Issues]({origin}/projects/1/issues)"
            ),
        })
    );

    team.notify(&format!("Notified {HOSTILE}"), &["channel-2"])
        .await;
    let (_, body) = next(&mut mattermost).await;
    assert_eq!(
        body["text"],
        format!(
            "**1 Issue** in `Shop`\n• [New Issue]({origin}/projects/1/issues/1) `Notified ‹!channel› ＠everyone *Pay* ˋnowˋ & [here](https://evil.example) ‹b›x‹/b›`"
        )
    );
}

#[tokio::test]
async fn discord_gets_tests_and_notifications_that_titles_cannot_break() {
    let address = "https://discord.com/api/webhooks/1/s3cr3t?thread_id=7";
    let (mut team, mut discord) = team_with(
        "Add Discord Channel",
        "discord.com",
        &[("address", address)],
    )
    .await;
    team.test_chat("Team chat").await;
    let origin = team.server.origin().to_owned();
    let (line, body) = next(&mut discord).await;
    assert_eq!(
        line,
        "POST /api/webhooks/1/s3cr3t?thread_id=7&wait=true HTTP/1.1"
    );
    assert_eq!(
        body,
        json!({
            "embeds": [{
                "description": format!(
                    "**Test from Warder** · Notifications of `Shop` arrive here.\n[Open the Issues]({origin}/projects/1/issues)"
                ),
            }],
            "allowed_mentions": { "parse": [] },
        })
    );

    team.notify(&format!("Notified {HOSTILE}"), &["channel-2"])
        .await;
    let (_, body) = next(&mut discord).await;
    assert_eq!(
        body["embeds"][0]["description"],
        format!(
            "**1 Issue** in `Shop`\n• [New Issue]({origin}/projects/1/issues/1) `Notified <!channel> @everyone *Pay* ˋnowˋ & [here](https://evil.example) <b>x</b>`"
        )
    );
    assert_eq!(body["allowed_mentions"], json!({ "parse": [] }));
}

/// A token as BotFather makes them, made here so that no scanner takes it for a real one.
fn bot_token(bot: u32) -> String {
    format!("{bot}:{}", "AAbbCC-dd_EE".repeat(3))
}

#[tokio::test]
async fn telegram_gets_tests_and_notifications_that_titles_cannot_break() {
    let token = bot_token(123_456);
    let fields = [("token", token.as_str()), ("chat", "-1009876543210")];
    let (mut team, mut telegram) =
        team_with("Add Telegram Channel", "api.telegram.org", &fields).await;
    telegram.reply(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 39\r\n\r\n{\"ok\":true,\"result\":{\"message_id\":1}}  ",
    );
    team.test_chat("Team chat").await;
    let origin = team.server.origin().to_owned();
    let (line, body) = next(&mut telegram).await;
    assert_eq!(line, format!("POST /bot{token}/sendMessage HTTP/1.1"));
    assert_eq!(
        body,
        json!({
            "chat_id": "-1009876543210",
            "text": format!(
                "<b>Test from Warder</b> · Notifications of <code>Shop</code> arrive here.\n<a href=\"{origin}/projects/1/issues\">Open the Issues</a>"
            ),
            "parse_mode": "HTML",
            "link_preview_options": { "is_disabled": true },
        })
    );

    team.notify(&format!("Notified {HOSTILE}"), &["channel-2"])
        .await;
    let (_, body) = next(&mut telegram).await;
    assert_eq!(
        body["text"],
        format!(
            "<b>1 Issue</b> in <code>Shop</code>\n• <a href=\"{origin}/projects/1/issues/1\">New Issue</a> <code>Notified &lt;!channel&gt; @everyone *Pay* `now` &amp; [here](https://evil.example) &lt;b&gt;x&lt;/b&gt;</code>"
        )
    );
}

#[tokio::test]
async fn teams_gets_tests_and_notifications_that_titles_cannot_break() {
    let address = "https://teams.example.com/workflows/1/invoke?sig=s3cr3t";
    let (mut team, mut teams) = team_with(
        "Add Teams Channel",
        "teams.example.com",
        &[("address", address)],
    )
    .await;
    teams.reply("HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n");
    team.test_chat("Team chat").await;
    let origin = team.server.origin().to_owned();
    let card = |body: Value| {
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
                    "actions": [{
                        "type": "Action.OpenUrl",
                        "title": "Open the Issues",
                        "url": format!("{origin}/projects/1/issues"),
                    }],
                },
            }],
        })
    };
    let (line, body) = next(&mut teams).await;
    assert_eq!(line, "POST /workflows/1/invoke?sig=s3cr3t HTTP/1.1");
    assert_eq!(
        body,
        card(json!([{
            "type": "RichTextBlock",
            "inlines": [
                { "type": "TextRun", "text": "Test from Warder", "weight": "Bolder" },
                { "type": "TextRun", "text": " · Notifications of " },
                { "type": "TextRun", "text": "Shop", "fontType": "Monospace" },
                { "type": "TextRun", "text": " arrive here." },
            ],
        }]))
    );

    team.notify(&format!("Notified {HOSTILE}"), &["channel-2"])
        .await;
    let (_, body) = next(&mut teams).await;
    let title = "Notified <!channel> @everyone *Pay* `now` & [here](https://evil.example) <b>x</b>";
    assert_eq!(
        body,
        card(json!([
            {
                "type": "RichTextBlock",
                "inlines": [
                    { "type": "TextRun", "text": "1 Issue", "weight": "Bolder" },
                    { "type": "TextRun", "text": " in " },
                    { "type": "TextRun", "text": "Shop", "fontType": "Monospace" },
                ],
            },
            {
                "type": "RichTextBlock",
                "inlines": [
                    {
                        "type": "TextRun",
                        "text": "New Issue",
                        "color": "Accent",
                        "selectAction": {
                            "type": "Action.OpenUrl",
                            "url": format!("{origin}/projects/1/issues/1"),
                        },
                    },
                    { "type": "TextRun", "text": " " },
                    { "type": "TextRun", "text": title, "fontType": "Monospace" },
                ],
            },
        ]))
    );
}

/// Where the next request to `receiver` goes: its address, and for Telegram the chat.
async fn whither(receiver: &mut Receiver) -> String {
    let received = receiver.next().await;
    format!("{} {}", received.line, received.json()["chat_id"])
}

#[tokio::test]
async fn channels_with_the_same_destination_share_the_time_between_two_messages() {
    let telegram = |chat: &'static str| vec![("token", bot_token(42)), ("chat", chat.to_owned())];
    let address = |host: &str, path: &str| vec![("address", format!("https://{host}{path}"))];
    let cases = [
        (
            "Slack",
            "hooks.slack.com",
            address("hooks.slack.com", "/services/T0/B0/1"),
            address("hooks.slack.com", "/services/T0/B0/2"),
            1.0,
        ),
        (
            "Mattermost",
            "chat.example.com",
            address("chat.example.com", "/hooks/1"),
            address("chat.example.com", "/hooks/2"),
            1.0,
        ),
        (
            "Discord",
            "discord.com",
            address("discord.com", "/api/webhooks/1/a"),
            address("discord.com", "/api/webhooks/2/b"),
            2.0,
        ),
        (
            "Telegram",
            "api.telegram.org",
            telegram("-100111"),
            telegram("-100222"),
            4.0,
        ),
        (
            "Teams",
            "teams.example.com",
            address("teams.example.com", "/workflows/1"),
            address("teams.example.com", "/workflows/2"),
            13.0,
        ),
    ];
    for (kind, host, same, other, gap) in cases {
        let mut team = Team::start().await;
        let mut receiver = team.internet.receiver(host, "54.230.1.30").await;
        let button = format!("Add {kind} Channel");
        for (name, fields) in [("One", &same), ("Two", &same), ("Elsewhere", &other)] {
            let fields: Vec<_> = fields
                .iter()
                .map(|(name, value)| (*name, value.as_str()))
                .collect();
            let fields = [&[("name", name)][..], &fields].concat();
            team.add_chat(&button, &fields).await;
        }
        team.notify("Notified", &["channel-2", "channel-3", "channel-4"])
            .await;
        // The one elsewhere does not wait for the other two.
        let first = [whither(&mut receiver).await, whither(&mut receiver).await];
        assert_ne!(first[0], first[1], "{kind}");
        assert!(receiver.is_empty(), "{kind}");
        team.until_sleeps_for(gap, gap).await;
        team.server.clock.advance(Duration::from_secs_f64(gap));
        let second = whither(&mut receiver).await;
        assert!(first.contains(&second), "{kind}");
        team.until_idle().await;
        assert!(receiver.is_empty(), "{kind}");
    }
}

/// An answer with `status`, `headers` and `body`.
fn answer(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn each_provider_says_in_its_own_way_what_stops_a_channel_and_how_long_to_wait() {
    let json = "content-type: application/json\r\n";
    let cases = [
        (
            "Slack",
            "hooks.slack.com",
            vec![(
                "address",
                "https://hooks.slack.com/services/T0/B0/1".to_owned(),
            )],
            answer("404 Not Found", "", "no_service"),
            answer(
                "429 Too Many Requests",
                "retry-after: 30\r\n",
                "rate_limited",
            ),
        ),
        (
            "Mattermost",
            "chat.example.com",
            vec![("address", "https://chat.example.com/hooks/1".to_owned())],
            answer(
                "400 Bad Request",
                json,
                r#"{"id":"web.incoming_webhook.invalid.app_error"}"#,
            ),
            answer(
                "429 Too Many Requests",
                "x-ratelimit-reset: 30\r\n",
                "limit exceeded",
            ),
        ),
        (
            "Discord",
            "discord.com",
            vec![("address", "https://discord.com/api/webhooks/1/a".to_owned())],
            answer(
                "404 Not Found",
                json,
                r#"{"message": "Unknown Webhook", "code": 10015}"#,
            ),
            answer(
                "429 Too Many Requests",
                &format!("{json}x-ratelimit-scope: user\r\nvia: 1.1 google\r\n"),
                r#"{"message": "You are being rate limited.", "retry_after": 29.25, "global": false}"#,
            ),
        ),
        (
            "Telegram",
            "api.telegram.org",
            vec![("token", bot_token(7)), ("chat", "-100111".to_owned())],
            answer(
                "403 Forbidden",
                json,
                r#"{"ok":false,"error_code":403,"description":"Forbidden: bot was kicked from the group chat"}"#,
            ),
            answer(
                "429 Too Many Requests",
                json,
                r#"{"ok":false,"error_code":429,"description":"Too Many Requests: retry after 30","parameters":{"retry_after":30}}"#,
            ),
        ),
        (
            "Teams",
            "teams.example.com",
            vec![(
                "address",
                "https://teams.example.com/workflows/1".to_owned(),
            )],
            answer(
                "404 Not Found",
                json,
                r#"{"error":{"code":"WorkflowNotFound"}}"#,
            ),
            answer("429 Too Many Requests", "retry-after: 30\r\n", ""),
        ),
    ];
    for (kind, host, fields, gone, wait) in cases {
        let mut team = Team::start().await;
        let mut receiver = team.internet.receiver(host, "54.230.1.40").await;
        let fields: Vec<_> = fields
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let fields = [&[("name", "Team chat")][..], &fields].concat();
        team.add_chat(&format!("Add {kind} Channel"), &fields).await;

        // It waits for as long as the provider asked, and then sends what waited.
        receiver.reply(&wait);
        team.notify("Notified", &["channel-2"]).await;
        receiver.next().await;
        team.until_sleeps_for(30.0, 30.0).await;
        let page = team.browser.open(PAGE).await;
        let row = channel_row(&page.html, "Team chat");
        assert!(row.contains(">Paused</span>"), "{kind}: {row}");
        receiver.reply(&answer("200 OK", "", "ok"));
        team.server.clock.advance(Duration::from_secs(30));
        receiver.next().await;
        team.until_idle().await;

        // What says that it is gone stops the Channel.
        receiver.reply(&gone);
        team.send("Gone").await;
        open_until_it_shows(&mut team.browser, "/projects/1/issues?state=all", "Gone").await;
        team.server.clock.advance(MINUTE);
        receiver.next().await;
        let stopped = async {
            loop {
                let page = team.browser.open(PAGE).await;
                let row = channel_row(&page.html, "Team chat");
                if row.contains(">Stopped</span>") {
                    return row;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let row = soon(stopped).await;
        assert!(
            row.contains("The receiver refused it with the status"),
            "{kind}: {row}"
        );
        assert!(receiver.is_empty(), "{kind}");
    }
}

/// Discord's answer when its global limit is on the sender's address.
fn discord_global() -> String {
    answer(
        "429 Too Many Requests",
        "content-type: application/json\r\nretry-after: 600\r\nx-ratelimit-global: true\r\nx-ratelimit-scope: global\r\nvia: 1.1 google\r\n",
        r#"{"message": "You are being rate limited.", "retry_after": 600.0, "global": true}"#,
    )
}

#[tokio::test]
async fn a_limit_on_the_servers_own_address_pauses_the_provider_for_everyone_and_is_no_failure() {
    let mut team = Team::start().await;
    let mut discord = team.internet.receiver("discord.com", "54.230.1.50").await;
    let mut slack = team
        .internet
        .receiver("hooks.slack.com", "54.230.1.51")
        .await;
    for (button, name, address) in [
        (
            "Add Discord Channel",
            "Discord one",
            "https://discord.com/api/webhooks/1/a",
        ),
        (
            "Add Discord Channel",
            "Discord two",
            "https://discord.com/api/webhooks/2/b",
        ),
        (
            "Add Slack Channel",
            "Slack",
            "https://hooks.slack.com/services/T0/B0/1",
        ),
    ] {
        team.add_chat(button, &[("name", name), ("address", address)])
            .await;
    }

    // A test finds the limit, which is not the Channel's failure.
    discord.reply(&discord_global());
    let page = team.browser.open(PAGE).await;
    let tested = team
        .browser
        .submit(&page, "Send test to Discord one", &[])
        .await;
    discord.next().await;
    let limited = "The provider limits what this server sends, to every one of its Channels, so they all wait. \
        Nothing is wrong with this Channel.";
    let row = channel_row(&tested.html, "Discord one");
    assert!(row.contains(limited), "{row}");
    let says = "Waits until 1 Jan 2030, 00:10 UTC, as every Discord Channel on this server does.";
    for name in ["Discord one", "Discord two"] {
        let row = channel_row(&tested.html, name);
        assert!(
            row.contains(says) && row.contains(">Paused</span>"),
            "{row}"
        );
        assert!(!row.contains("failure.</b>"), "{row}");
    }
    let row = channel_row(&tested.html, "Slack");
    assert!(row.contains(">On</span>"), "{row}");
    let health = open_self_health(&mut team.browser).await;
    assert_eq!(
        section(&health, "Notifications"),
        "Discord limits what this server sends, so all of its Channels wait until 1 Jan 2030, 00:10 UTC."
    );
    let dashboard = team.browser.open("/").await;
    dashboard.shows("Self-health needs attention.</b> A provider limits this server.");

    // Meanwhile, only the others send.
    team.notify("Notified", &["channel-2", "channel-3", "channel-4"])
        .await;
    assert!(slack.next().await.line.starts_with("POST /services/"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(discord.is_empty());

    // Then one Notification tests it, and the other Channel waits for what comes of it.
    discord.reply("");
    let at = team.until_sleeps_for(540.0, 540.0).await;
    team.advance_to(at);
    let first = discord.next().await.line;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(discord.is_empty());
    // It took too long, which says nothing about the limit, so the other one tests it.
    discord.reply(&answer("200 OK", "", "{}"));
    team.server.clock.advance(Duration::from_secs(10));
    let second = discord.next().await.line;
    assert_ne!(first, second);
    // The one that took too long failed, and sends again after its pause.
    let at = team.until_sleeps_for(2.0, 2.5).await;
    team.advance_to(at);
    assert_eq!(discord.next().await.line, first);
    team.until_idle().await;
    let page = team.browser.open(PAGE).await;
    for name in ["Discord one", "Discord two"] {
        let row = channel_row(&page.html, name);
        assert!(row.contains(">On</span>"), "{row}");
    }
    let health = open_self_health(&mut team.browser).await;
    assert_eq!(
        section(&health, "Notifications"),
        "Nothing holds them back."
    );
}

#[tokio::test]
async fn discords_block_of_the_servers_address_pauses_it_for_15_minutes() {
    let mut team = Team::start().await;
    let mut discord = team.internet.receiver("discord.com", "54.230.1.50").await;
    let address = "https://discord.com/api/webhooks/1/a";
    team.add_chat(
        "Add Discord Channel",
        &[("name", "Discord"), ("address", address)],
    )
    .await;
    let blocked = answer(
        "429 Too Many Requests",
        "content-type: text/html\r\n",
        "<html><body>error code: 1015</body></html>",
    );
    discord.reply(&blocked);
    team.notify("Notified", &["channel-2"]).await;
    discord.next().await;
    team.until_sleeps_for(900.0, 900.0).await;
    let page = team.browser.open(PAGE).await;
    let row = channel_row(&page.html, "Discord");
    assert!(
        row.contains("Waits until 1 Jan 2030, 00:16 UTC, as every Discord Channel"),
        "{row}"
    );

    discord.reply(&answer("204 No Content", "", ""));
    team.server.clock.advance(Duration::from_secs(15 * 60));
    discord.next().await;
    team.until_idle().await;
    assert!(discord.is_empty());
}

#[tokio::test]
async fn a_telegram_channel_is_refused_what_is_wrong_and_changed_in_parts() {
    let mut team = Team::start().await;
    let mut telegram = team
        .internet
        .receiver("api.telegram.org", "54.230.1.60")
        .await;
    let page = team.browser.open(PAGE).await;
    let wrong = [
        (("", "-100111"), "Enter the bot’s token."),
        (("123456", "-100111"), "Enter the token that BotFather gave"),
        (
            ("12:short", "-100111"),
            "Enter the token that BotFather gave",
        ),
        (
            ("123456:ABC/../../x?y=AAAAAAAAAAAAAAAAAAA", "-100111"),
            "Enter the token that BotFather gave",
        ),
        ((&*bot_token(1), ""), "Enter the chat’s id."),
        ((&*bot_token(1), "shop"), "Enter a chat’s id, such as"),
        ((&*bot_token(1), "@ab"), "Enter a chat’s id, such as"),
        ((&*bot_token(1), "1&text=x"), "Enter a chat’s id, such as"),
    ];
    for ((token, chat), problem) in wrong {
        let fields = [("name", "Team chat"), ("token", token), ("chat", chat)];
        let refused = team
            .browser
            .submit(&page, "Add Telegram Channel", &fields)
            .await;
        assert_eq!(refused.status, 422, "{token} {chat}");
        assert!(refused.html.contains(problem), "{token} {chat}: {problem}");
        // The form that was sent is open again, with what was typed.
        let (_, typed) = refused.form("Add Telegram Channel");
        assert_eq!(
            (typed["token"].as_str(), typed["chat"].as_str()),
            (token, chat)
        );
    }
    let page = team.browser.open(PAGE).await;
    assert!(!page.html.contains("<b>Team chat</b>"));

    let first = bot_token(1);
    let fields = [
        ("name", "Team chat"),
        ("token", &*first),
        ("chat", "@warder_test_room"),
    ];
    let added = team.add_chat("Add Telegram Channel", &fields).await;
    assert!(!channel_row(&added.html, "Team chat").contains("Make new secret"));
    assert!(!added.html.contains(&first) && !added.html.contains("warder_test_room"));

    // Each part can be kept.
    let page = team.browser.open(PAGE).await;
    let fields = [("chat", "-100222")];
    let saved = team
        .browser
        .submit(&page, "Save Channel Team chat", &fields)
        .await;
    saved.shows("The Channel was saved.");
    team.test_chat("Team chat").await;
    let received = telegram.next().await;
    assert_eq!(
        received.line,
        format!("POST /bot{first}/sendMessage HTTP/1.1")
    );
    assert_eq!(received.json()["chat_id"], "-100222");

    let second = bot_token(2);
    let fields = [("name", "Renamed"), ("token", &*second)];
    let saved = team
        .browser
        .submit(&saved, "Save Channel Team chat", &fields)
        .await;
    saved.shows("<b>Renamed</b>");
    assert!(!saved.html.contains(&second));
    team.test_chat("Renamed").await;
    let received = telegram.next().await;
    assert_eq!(
        received.line,
        format!("POST /bot{second}/sendMessage HTTP/1.1")
    );
    assert_eq!(received.json()["chat_id"], "-100222");

    let fields = [("chat", "nobody")];
    let refused = team
        .browser
        .submit(&saved, "Save Channel Renamed", &fields)
        .await;
    assert_eq!(refused.status, 422);
    assert!(refused.html.contains("Enter a chat’s id, such as"));
}

#[tokio::test]
async fn a_chat_channel_needs_an_address_and_keeps_it_when_none_is_given() {
    let mut team = Team::start().await;
    let mut slack = team
        .internet
        .receiver("hooks.slack.com", "54.230.1.70")
        .await;
    let mut other = team
        .internet
        .receiver("other.slack.com", "54.230.1.71")
        .await;
    let page = team.browser.open(PAGE).await;
    let fields = [("name", "Team chat"), ("address", "")];
    let refused = team
        .browser
        .submit(&page, "Add Slack Channel", &fields)
        .await;
    assert_eq!(refused.status, 422);
    assert!(refused.html.contains("Enter the address of the receiver."));
    let fields = [
        ("name", "Team chat"),
        ("address", "https://hooks.slack.com/services/T0/B0/1"),
    ];
    team.add_chat("Add Slack Channel", &fields).await;

    let page = team.browser.open(PAGE).await;
    let saved = team
        .browser
        .submit(&page, "Save Channel Team chat", &[("name", "Ops")])
        .await;
    saved.shows("<b>Ops</b>");
    team.test_chat("Ops").await;
    assert_eq!(slack.next().await.line, "POST /services/T0/B0/1 HTTP/1.1");

    let fields = [("address", "https://other.slack.com/services/T0/B0/2")];
    let saved = team
        .browser
        .submit(&saved, "Save Channel Ops", &fields)
        .await;
    saved.shows("Not tested yet.");
    team.test_chat("Ops").await;
    assert_eq!(other.next().await.line, "POST /services/T0/B0/2 HTTP/1.1");
    assert!(slack.is_empty());

    // A form for another kind of Channel changes nothing.
    let (action, mut fields) = saved.form("Save Channel Ops");
    fields.insert("kind".to_owned(), "telegram".to_owned());
    fields.insert("chat".to_owned(), "-100111".to_owned());
    assert_eq!(team.browser.post(&action, &fields).await.status, 404);
    let (action, fields) = saved.form("Save Channel Ops");
    let secret = action.replace("/settings", "/secret");
    let renewed = team.browser.post(&secret, &fields).await;
    assert_eq!(renewed.status, 404);
}
