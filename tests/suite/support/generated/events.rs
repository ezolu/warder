//! Errors of made-up applications, with what Sentry's SDKs put on them. They differ as real ones do: a few
//! errors come all the time and many come rarely, and the values around them are new each time.

use serde_json::{Map, Value, json};

use super::{Random, TEMPLATES, uuid};

const WORDS: [&str; 48] = [
    "order", "price", "cart", "invoice", "customer", "stock", "session", "token", "payment",
    "refund", "address", "country", "currency", "discount", "product", "variant", "supplier",
    "shipment", "parcel", "label", "queue", "worker", "retry", "cache", "index", "query", "cursor",
    "batch", "record", "schema", "field", "parser", "buffer", "socket", "request", "response",
    "header", "cookie", "locale", "template", "report", "export", "filter", "range", "limit",
    "offset", "total", "status",
];

const VERBS: [&str; 16] = [
    "find", "load", "save", "update", "check", "parse", "render", "send", "fetch", "apply",
    "merge", "build", "resolve", "validate", "collect", "reserve",
];

const ERRORS: [(&str, &str); 14] = [
    ("KeyError", "'{word}_id'"),
    ("ValueError", "invalid {word} '{uuid}' for {word}"),
    (
        "TypeError",
        "Cannot read properties of undefined (reading '{word}')",
    ),
    (
        "AttributeError",
        "'NoneType' object has no attribute '{word}'",
    ),
    (
        "IntegrityError",
        "duplicate key value violates unique constraint \"{word}_{word}_key\"\nDETAIL:  Key ({word}_id)=({number}) already exists.",
    ),
    ("TimeoutError", "{word} did not answer within {number} ms"),
    (
        "ConnectionError",
        "HTTPSConnectionPool(host='{word}.example.com', port=443): Max retries exceeded with url: /{word}/{number}",
    ),
    (
        "ValidationError",
        "{number} errors in {word}: {word} must be positive, {word} is required",
    ),
    (
        "OperationalError",
        "deadlock detected: process {number} waits for ShareLock on transaction {number}",
    ),
    ("RangeError", "Maximum call stack size exceeded"),
    (
        "PermissionError",
        "user{number}@example.com may not {verb} {word}",
    ),
    (
        "JSONDecodeError",
        "Expecting value: line 1 column {number} (char {number})",
    ),
    ("LockTimeout", "could not {verb} {word} {uuid}"),
    ("UnexpectedStatus", "{word} answered 502 after {number} ms"),
];

const LIBRARIES: [&str; 10] = [
    "django/core/handlers",
    "django/db/models",
    "django/db/backends",
    "requests/adapters",
    "urllib3/connectionpool",
    "celery/app",
    "redis/client",
    "psycopg/cursor",
    "jinja2/environment",
    "asyncio/tasks",
];

/// How many different errors an application has.
const ERRORS_OF_ONE: u64 = 2_000;

/// What every Event has at least, and what it has beyond that on average, in bytes.
const LEAST: f64 = 8_000.0;
const MORE: f64 = 32_000.0;

/// An application that reports its errors.
#[derive(Clone)]
pub struct Application {
    pub name: &'static str,
    /// `python`, `node` or `javascript`.
    pub platform: &'static str,
}

impl Random {
    fn one<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len() as u64) as usize]
    }

    /// A name such as `stock_retry`.
    fn name(&mut self) -> String {
        format!("{}_{}", self.one(&WORDS), self.one(&WORDS))
    }

    fn fill(&mut self, template: &str) -> String {
        let mut text = template.to_owned();
        for place in ["{word}", "{verb}", "{number}", "{uuid}"] {
            while text.contains(place) {
                let value = match place {
                    "{word}" => self.one(&WORDS).to_owned(),
                    "{verb}" => self.one(&VERBS).to_owned(),
                    "{number}" => self.below(100_000).to_string(),
                    _ => uuid(self),
                };
                text = text.replacen(place, &value, 1);
            }
        }
        text
    }

    /// A line of source code.
    fn code(&mut self) -> String {
        let indent = " ".repeat(4 * (1 + self.below(3) as usize));
        let (a, b, c, verb) = (self.name(), self.name(), self.one(&WORDS), self.one(&VERBS));
        let line = match self.below(8) {
            0 => return String::new(),
            1 => format!("if {a} is None or {a}.{c} > {}:", self.below(500)),
            2 => format!("{a} = self.{verb}_{c}({b}, {c}={b}.{c})"),
            3 => format!("return {verb}_{a}({b})"),
            4 => format!("for {c} in {a}.{verb}({b}):"),
            5 => format!("logger.info(\"{verb} {c} %s\", {a}.id)"),
            6 => format!("raise {b}Error(f\"no {c} for {{{a}}}\")"),
            _ => format!("{a}[\"{c}\"] = {b}.get(\"{c}\", {})", self.below(100)),
        };
        indent + &line
    }

    /// The value of a variable, as an SDK writes it.
    fn value(&mut self) -> Value {
        match self.below(8) {
            0 => json!(self.below(1_000_000).to_string()),
            1 => json!(format!("'{}'", uuid(self))),
            2 => json!(format!("'user{}@example.com'", self.below(50_000))),
            3 => json!("None"),
            4 => json!(format!(
                "<{}: {} ({})>",
                self.one(&WORDS),
                self.name(),
                self.below(99_999)
            )),
            5 => json!({ self.name(): self.hex(12), self.name(): self.below(5_000).to_string() }),
            6 => json!([self.hex(8), self.hex(8), self.hex(8)]),
            _ => json!(format!(
                "<{}.{} object at 0x{}>",
                self.name(),
                self.one(&WORDS),
                self.hex(12)
            )),
        }
    }
}

/// A frame. `code` gives what is the same each time, and `random` what is not.
fn frame(code: &mut Random, random: &mut Random, app: &Application, in_app: bool) -> Value {
    let module = if in_app {
        format!("{}/{}/{}", app.name, code.one(&WORDS), code.one(&WORDS))
    } else {
        code.one(&LIBRARIES).to_owned()
    };
    let function = format!("{}_{}", code.one(&VERBS), code.one(&WORDS));
    let line = 20 + code.below(900);
    let lines = |code: &mut Random| (0..5).map(|_| code.code()).collect::<Vec<_>>();
    let mut frame = json!({
        "filename": format!("{module}.py"),
        "abs_path": format!("/srv/{}/{module}.py", if in_app { "app" } else { "venv/lib/site-packages" }),
        "module": module.replace('/', "."),
        "function": function,
        "lineno": line,
        "in_app": in_app,
        "pre_context": lines(code),
        "context_line": code.code(),
        "post_context": lines(code),
    });
    if app.platform == "javascript" {
        frame["abs_path"] = json!(format!("https://www.example.com/assets/{module}.js"));
        frame["colno"] = json!(code.below(120));
    } else {
        let count = code.below(9);
        let vars: Map<_, _> = (0..count).map(|_| (code.name(), random.value())).collect();
        frame["vars"] = vars.into();
    }
    frame
}

fn breadcrumb(random: &mut Random, at: f64) -> Value {
    let at = at - random.seconds(60.0);
    let duration = random.below(900);
    match random.below(4) {
        0 => json!({
            "timestamp": at, "type": "http", "category": "httplib", "level": "info",
            "data": {
                "url": format!("https://{}.example.com/{}/{}", random.one(&WORDS), random.one(&WORDS), uuid(random)),
                "method": random.one(&["GET", "POST", "PUT"]), "status_code": 200, "duration": duration,
            },
        }),
        1 | 2 => {
            let (a, b, c) = (random.one(&WORDS), random.one(&WORDS), random.one(&WORDS));
            json!({
                "timestamp": at, "type": "default", "category": "query", "level": "info",
                "message": format!(
                    "SELECT \"{a}\".\"id\", \"{a}\".\"{b}\", \"{a}\".\"{c}_id\" FROM \"{a}\" \
                    WHERE \"{a}\".\"{c}_id\" = {} LIMIT 21", random.below(1_000_000)
                ),
                "data": { "db.system": "postgresql" },
            })
        }
        _ => {
            let (level, template, logger, ..) = TEMPLATES[random.below(34) as usize];
            let mut message = template.to_owned();
            for name in [
                "order", "email", "ip", "sku", "uuid", "host", "place", "count", "ms",
            ] {
                message = message.replace(&format!("{{{name}}}"), &random.hex(8));
            }
            json!({
                "timestamp": at, "type": "log", "category": logger, "level": level,
                "message": message, "data": { "request_id": uuid(random) },
            })
        }
    }
}

/// The size in bytes that so many of all Events do not reach, from 0 to 1. The average is 40 KB. Some have a
/// fifth of that, and a few have many times as much.
pub fn event_size(part: f64) -> usize {
    (LEAST - MORE * (1.0 - part).ln()) as usize
}

/// An error of `app` at the time `at`, of about `size` bytes.
pub fn application_event(random: &mut Random, app: &Application, at: f64, size: usize) -> Value {
    // Each has its own seed, which gives what is the same in all its Events.
    let error = random.skewed(ERRORS_OF_ONE);
    let seed = app
        .name
        .bytes()
        .fold(error, |seed, byte| seed * 31 + u64::from(byte));
    let mut code = Random::new(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
    let (kind, template) = ERRORS[code.below(ERRORS.len() as u64) as usize];
    let user = random.skewed(50_000);
    let (method, page) = (random.one(&["GET", "POST"]), code.name());
    let server = format!("{}-{}.example.com", app.name, random.below(8));

    let mut event = json!({
        "timestamp": at,
        "platform": app.platform,
        "level": "error",
        "server_name": server,
        "release": format!("{}@4.18.{}", app.name, random.below(3)),
        "environment": random.one(&["production", "production", "production", "staging"]),
        "transaction": format!("/{page}/{{id}}"),
        "sdk": { "name": format!("sentry.{}", app.platform), "version": "3.0.2" },
        "user": { "id": user.to_string(), "email": format!("user{user}@example.com"), "ip_address": format!("198.51.100.{}", random.below(256)) },
        "tags": {
            "plan": random.one(&["free", "pro", "team"]),
            "region": random.one(&["eu-west", "eu-north", "us-east"]),
            "feature": code.one(&WORDS),
            "request_id": uuid(random),
        },
        "request": {
            "url": format!("https://www.example.com/{page}/{}", random.below(1_000_000)),
            "method": method,
            "query_string": format!("page={}&sort={}", random.below(40), random.one(&WORDS)),
            "headers": {
                "Accept": "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                "Accept-Language": random.one(&["en-GB,en;q=0.9", "fr-FR,fr;q=0.8", "nl-BE,nl;q=0.7"]),
                "User-Agent": format!("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{}.0.0.0 Safari/537.36", 130 + random.below(12)),
                "X-Request-Id": uuid(random),
            },
        },
        "contexts": {
            "trace": { "trace_id": random.hex(32), "span_id": random.hex(16), "op": "http.server" },
            "runtime": { "name": "CPython", "version": "3.14.10" },
            "os": { "name": "Linux", "version": "6.12.57" },
            "browser": { "name": "Chrome", "version": format!("{}.0.0", 130 + random.below(12)) },
        },
        "extra": { "sys.argv": ["/srv/app/.venv/bin/gunicorn", "app.wsgi"], "job": random.hex(16) },
    });
    let mut has = event.to_string().len();
    // The newest first. The application's own ones decide the Issue, so they are always all there.
    let mut frames = Vec::new();
    for _ in 0..1 + code.below(5) {
        frames.push(frame(&mut code, random, app, true));
    }
    let mut breadcrumbs = Vec::new();
    has += frames.iter().map(|it| it.to_string().len()).sum::<usize>();
    while has < size {
        let part = if breadcrumbs.len() < 100 && random.below(4) > 0 {
            breadcrumbs.push(breadcrumb(random, at));
            breadcrumbs.last()
        } else {
            frames.push(frame(&mut code, random, app, false));
            frames.last()
        };
        has += part.unwrap().to_string().len() + 1;
    }
    frames.reverse();
    event["breadcrumbs"] = json!({ "values": breadcrumbs });
    event["exception"] = json!({ "values": [{
        "type": kind,
        "value": random.fill(template),
        "mechanism": { "type": "generic", "handled": false },
        "stacktrace": { "frames": frames },
    }] });
    event
}
