//! Makes the dictionary that Warder ships, from made-up Logs with what Sentry's SDKs put on real ones. To
//! make it again after a change here, run
//! `cargo test --locked logs::dictionary::first::make -- --ignored`.

use serde_json::{Map, Value, json};

use super::{Dictionary, FIRST, Reader};

type Values = &'static [(&'static str, &'static str)];

/// The SDKs, each with what else is on every Log of it.
const SDKS: &[(&str, &str, Values)] = &[
    ("sentry.javascript.browser", "11.23.0", &[]),
    ("sentry.javascript.react", "11.23.0", &[]),
    ("sentry.javascript.nextjs", "11.23.0", &[]),
    ("sentry.javascript.vue", "11.23.0", &[]),
    ("sentry.javascript.node", "11.23.0", &[]),
    ("sentry.python", "3.0.2", PYTHON),
    ("sentry.python.django", "3.0.2", PYTHON),
    ("sentry.python.flask", "2.76.0", PYTHON),
    ("sentry.python.fastapi", "3.0.2", PYTHON),
    ("sentry.php", "4.39.0", PHP),
    ("sentry.php.laravel", "4.31.0", PHP),
    ("sentry.ruby", "7.3.0", RUBY),
    ("sentry.ruby.rails", "7.3.0", RUBY),
    ("sentry.rust", "0.49.6", RUST),
    ("sentry.java", "8.67.0", &[]),
    ("sentry.java.spring-boot.jakarta", "8.67.0", &[]),
    ("sentry.dotnet", "7.1.0", &[]),
    ("sentry.dotnet.aspnetcore", "7.1.0", &[]),
    ("sentry.go", "0.50.0", &[]),
];

const PYTHON: Values = &[
    ("process.runtime.name", "CPython"),
    ("process.runtime.version", "3.13.7"),
];

/// What it sends without tracing.
const PHP: Values = &[("sentry.trace.parent_span_id", "null")];

/// It sends this as a list in text, which is empty if the parameters have names.
const RUBY: Values = &[("parameters", "[]")];

const RUST: Values = &[("os.name", "Linux"), ("os.version", "6.12.0")];

const MESSAGES: &[&str] = &[
    "Request started",
    "Request completed in {0} ms",
    "GET /api/{0} 200 OK in {1} ms",
    "POST /api/{0} 500 Internal Server Error in {1} ms",
    "Started GET \"/{0}\" for {1}",
    "Completed 200 OK in {0}ms",
    "User {0} signed in",
    "User {0} not found",
    "Failed to connect to {0}: connection refused",
    "Connection to database {0} timed out after {1} ms",
    "Retrying request {0}, attempt {1}",
    "Processing job {0}",
    "Job {0} finished in {1} seconds",
    "Job {0} failed: {1}",
    "Cache miss for key {0}",
    "Cannot read properties of undefined (reading '{0}')",
    "Unable to parse response from {0}",
    "Query took {0} ms: SELECT * FROM {1}",
    "Payment {0} was declined",
    "Email sent to {0}",
    "Deprecated method {0} is called from {1}",
    "Starting server on port {0}",
    "Shutting down",
    "Invalid token for session {0}",
    "Uploaded file {0} with {1} bytes",
];

/// Attributes that many applications set, or an SDK for them.
const COMMON: &[(&str, &[&str])] = &[
    ("http.request.method", &["GET", "POST", "PUT", "DELETE"]),
    ("http.response.status_code", &["200", "404", "500"]),
    ("http.route", &["/api/users", "/api/orders/{id}", "/login"]),
    ("url.full", &["https://www.example.com/api/"]),
    ("browser.name", &["Chrome", "Firefox", "Safari", "Edge"]),
    ("browser.version", &["141.0.0.0", "18.5"]),
    ("os.name", &["Linux", "Windows", "macOS", "iOS", "Android"]),
    ("device.family", &["iPhone", "Mac", "PC"]),
    (
        "logger.name",
        &["app", "root", "django.request", "uvicorn.access"],
    ),
    ("service.name", &["api", "web", "worker"]),
    ("user.email", &["user@example.com"]),
    ("user.name", &["admin"]),
];

/// Numbers that look random and are the same each time.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) as usize % end
    }

    fn one<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

/// The message and the Attributes of a Log, as they are stored.
fn sample(random: &mut Random) -> (String, String) {
    let (sdk, version, more) = random.one(SDKS);
    let mut attributes = Map::new();
    let mut set = |key: &str, value: Value| attributes.insert(key.to_owned(), value);
    set("sentry.sdk.name", json!(sdk));
    set("sentry.sdk.version", json!(version));
    for (key, value) in more {
        set(key, json!(value));
    }
    let template = random.one(MESSAGES);
    let mut message = template.to_owned();
    for number in 0..2 {
        let place = format!("{{{number}}}");
        if message.contains(&place) {
            let value = random.below(100_000);
            message = message.replace(&place, &value.to_string());
            if sdk.starts_with("sentry.ruby") {
                // Its parameters have names, and each is also an Attribute of its own.
                let name = ["id", "duration"][number];
                set(name, json!(value));
                set(&format!("sentry.message.parameter.{name}"), json!(value));
            } else if sdk == "sentry.go" {
                // It names them in the plural, and sends each as text.
                let name = format!("sentry.message.parameters.{number}");
                set(&name, json!(value.to_string()));
            } else {
                set(&format!("sentry.message.parameter.{number}"), json!(value));
            }
        }
    }
    let is_browser = sdk.starts_with("sentry.javascript") && sdk != "sentry.javascript.node";
    let host = json!(format!("{:08x}", random.below(1 << 30)));
    // .NET does not say which host it runs on, and Go names it in its own way.
    if sdk == "sentry.go" {
        set("sentry.server.address", host);
    } else if !is_browser && !sdk.starts_with("sentry.dotnet") {
        set("server.address", host);
    }
    if sdk.starts_with("sentry.javascript") {
        set("sentry.timestamp.sequence", json!(random.below(10)));
        if random.below(3) == 0 {
            set("sentry.origin", json!("auto.log.console"));
        }
    }
    if sdk.starts_with("sentry.python") && random.below(3) > 0 {
        let module = random.one(&["views", "models", "tasks", "services", "utils"]);
        set("sentry.origin", json!("auto.logger.logging"));
        set("logger.name", json!(format!("app.{module}")));
        set("code.file.path", json!(format!("/app/app/{module}.py")));
        set(
            "code.function.name",
            json!(random.one(&["get", "post", "run", "handle"])),
        );
        set("code.line.number", json!(random.below(900)));
        set("process.executable.name", json!("/usr/local/bin/python"));
        set("process.pid", json!(random.below(40_000)));
        set(
            "thread.id",
            json!(140_000_000_000_000_u64 + random.below(1 << 30) as u64),
        );
        set(
            "thread.name",
            json!(random.one(&["MainThread", "ThreadPoolExecutor-0_0"])),
        );
    }
    if random.below(2) == 0 {
        set("user.id", json!(random.below(100_000).to_string()));
    }
    for (key, values) in COMMON {
        if random.below(5) == 0 {
            let value = random.one(values);
            let value = value.parse::<i64>().map_or(json!(value), Value::from);
            set(key, value);
        }
    }
    (message, Value::Object(attributes).to_string())
}

#[test]
#[ignore = "writes a file of the repository"]
fn make() {
    let mut random = Random(1);
    let (mut samples, mut sizes) = (String::new(), Vec::new());
    for _ in 0..4000 {
        let (message, attributes) = sample(&mut random);
        for text in [message, attributes] {
            sizes.push(text.len());
            samples += &text;
        }
    }
    // A larger one compresses no better, and every file of a quiet Project has it.
    let dictionary = zstd::dict::from_continuous(samples.as_bytes(), &sizes, 8 * 1024);
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/logs/first.dictionary");
    std::fs::write(path, dictionary.unwrap()).unwrap();
}

#[test]
fn the_first_dictionary_is_of_use() {
    let dictionary = Dictionary::new(FIRST);
    let mut writer = dictionary.writer().unwrap();
    let mut reader = Reader::new(FIRST).unwrap();
    let mut random = Random(2);
    let (mut before, mut after) = (0, 0);
    for _ in 0..100 {
        let (_, attributes) = sample(&mut random);
        let compressed = writer.compress(&attributes).unwrap().unwrap();
        assert_eq!(reader.text((&compressed[..]).into()).unwrap(), attributes);
        before += attributes.len();
        after += compressed.len();
    }
    assert!(after * 4 < before, "{before} bytes became {after}");
}
