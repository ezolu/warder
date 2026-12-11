/// The code that starts one of Sentry's SDKs with a Project's DSN.
pub struct Snippet {
    pub language: &'static str,
    pub code: String,
}

/// One for each language that Warder supports.
///
/// A DSN has no double quote, backslash, `#` or brace, because [`crate::BaseUrl`] is a parsed
/// address. So it can stand in double quotes everywhere but in PHP, where `$` has a meaning there.
pub fn all(dsn: &str) -> Vec<Snippet> {
    let in_single_quotes = dsn.replace('\'', "\\'");
    [
        (
            "JavaScript",
            format!(
                r#"// npm install @sentry/browser
// On a server, use @sentry/node instead.
import * as Sentry from "@sentry/browser";

Sentry.init({{
  dsn: "{dsn}",
}});"#
            ),
        ),
        (
            "Python",
            format!(
                r#"# pip install sentry-sdk
import sentry_sdk

sentry_sdk.init(
    dsn="{dsn}",
)"#
            ),
        ),
        (
            "PHP",
            format!(
                r"// composer require sentry/sentry
\Sentry\init([
    'dsn' => '{in_single_quotes}',
    'enable_logs' => true,
]);"
            ),
        ),
        (
            "Ruby",
            format!(
                r#"# gem install sentry-ruby
require "sentry-ruby"

Sentry.init do |config|
  config.dsn = "{dsn}"
end"#
            ),
        ),
        (
            "Rust",
            format!(
                r#"// cargo add sentry
// Keep the guard until the program ends: dropping it sends what is left.
let _guard = sentry::init("{dsn}");"#
            ),
        ),
        (
            "Java",
            format!(
                r#"// Add io.sentry:sentry to your build.
import io.sentry.Sentry;

Sentry.init(options -> {{
  options.setDsn("{dsn}");
}});"#
            ),
        ),
        (
            ".NET",
            format!(
                r#"// dotnet add package Sentry
using Sentry;

SentrySdk.Init(options =>
{{
    options.Dsn = "{dsn}";
}});"#
            ),
        ),
        (
            "Go",
            format!(
                r#"// go get github.com/getsentry/sentry-go
err := sentry.Init(sentry.ClientOptions{{
	Dsn: "{dsn}",
}})
if err != nil {{
	log.Fatal(err)
}}
defer sentry.Flush(2 * time.Second)"#
            ),
        ),
    ]
    .map(|(language, code)| Snippet { language, code })
    .into()
}
