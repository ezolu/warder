//! What SDKs send beside plain Events, and what they are answered.

use serde_json::json;

use crate::support::{
    people::set_up,
    sdk::{Sdk, create_project, event_id, open_until_it_shows},
    server::TestServer,
};

#[tokio::test]
async fn an_event_is_stored_although_some_text_in_it_was_cut_within_a_character() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    // JavaScript counts an emoji as two characters, and writes half of one as an escape.
    let header = r#"{"event_id":"ID","trace":{"transaction":"/\ud83d"}}"#;
    for (number, (sent, shown)) in [
        (&br#"cut \ud83d"#[..], "cut \u{fffd}"),
        (br#"\ude00 rest"#, "\u{fffd} rest"),
        (br#"\ud83d\ud83d\ude00"#, "\u{fffd}\u{1f600}"),
        (br#"\uD83D\n \\ud83d"#, "\u{fffd}\n \\ud83d"),
        (b"bytes \xf0\x9f", "bytes \u{fffd}"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut envelope = header.replace("ID", &event_id(number)).into_bytes();
        envelope.extend_from_slice(b"\n{\"type\":\"event\"}\n{\"message\":\"");
        envelope.extend_from_slice(sent);
        envelope.extend_from_slice(b"\"}\n");
        let answer = sdk.send(envelope).await;
        assert_eq!(answer.status, 200, "{shown:?}: {answer:?}");
        let address = format!("/projects/1/issues/{}", number + 1);
        let issue = open_until_it_shows(&mut browser, &address, "Event id").await;
        let payload = issue.code().pop().unwrap();
        let payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload, json!({ "message": shown }));
    }
}
