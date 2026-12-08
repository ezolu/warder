//! A made-up shop that logs a lot, the way applications with Sentry's SDK for Python do: two thirds of it
//! through Python's own `logging`, for which the SDK adds where in the code it was.

mod events;

use serde_json::{Map, Value, json};

pub use self::events::{Application, application_event, event_size};

/// Messages with their severity, the logger and the line of code they come from, and how often they come.
/// `{order}` and the like are filled in, and sent as parameters too.
const TEMPLATES: [(&str, &str, &str, u32, u64); 34] = [
    (
        "info",
        "Order {order} placed by {email}",
        "shop.checkout",
        88,
        30,
    ),
    (
        "info",
        "Reserved {count} of {sku} in {place}",
        "shop.checkout",
        131,
        30,
    ),
    (
        "info",
        "Payment of order {order} authorised in {ms} ms",
        "shop.payments",
        64,
        25,
    ),
    (
        "warn",
        "Payment declined for order {order}: insufficient funds",
        "shop.payments",
        79,
        12,
    ),
    (
        "error",
        "Payment provider did not answer within {ms} ms",
        "shop.payments",
        97,
        6,
    ),
    ("info", "Sign-in of {email} from {ip}", "shop.auth", 41, 25),
    (
        "warn",
        "Wrong password for {email} from {ip}",
        "shop.auth",
        52,
        15,
    ),
    ("info", "Session {uuid} renewed", "shop.auth", 118, 20),
    ("warn", "Token {uuid} is expired", "shop.auth", 126, 8),
    (
        "info",
        "Stock of {sku} is now {count}",
        "shop.inventory",
        33,
        30,
    ),
    (
        "warn",
        "Stock of {sku} is low: {count} left in {place}",
        "shop.inventory",
        47,
        14,
    ),
    (
        "error",
        "Inventory of {place} is locked by job {uuid}",
        "shop.inventory",
        90,
        4,
    ),
    (
        "info",
        "Search for {sku} found {count} products in {ms} ms",
        "shop.search",
        25,
        35,
    ),
    (
        "warn",
        "Search took {ms} ms, over the limit",
        "shop.search",
        37,
        10,
    ),
    (
        "debug",
        "Search index {uuid} has {count} segments",
        "shop.search",
        160,
        6,
    ),
    (
        "info",
        "Sent receipt of order {order} to {email}",
        "shop.mail",
        58,
        20,
    ),
    ("warn", "Mail to {email} bounced", "shop.mail", 71, 6),
    (
        "error",
        "Cannot connect to mail server {host}: timeout",
        "shop.mail",
        83,
        4,
    ),
    ("info", "Job {uuid} started on {host}", "shop.jobs", 19, 25),
    (
        "info",
        "Job {uuid} finished in {ms} ms",
        "shop.jobs",
        44,
        25,
    ),
    (
        "error",
        "Job {uuid} failed after {count} tries",
        "shop.jobs",
        61,
        5,
    ),
    (
        "info",
        "GET /products/{sku} 200 in {ms} ms",
        "shop.http",
        102,
        60,
    ),
    ("info", "POST /orders 201 in {ms} ms", "shop.http", 102, 40),
    (
        "warn",
        "GET /orders/{order} 404 in {ms} ms",
        "shop.http",
        106,
        16,
    ),
    (
        "error",
        "POST /orders 503 in {ms} ms: upstream timeout",
        "shop.http",
        110,
        6,
    ),
    (
        "debug",
        "Cache miss for product {sku}",
        "shop.cache",
        22,
        14,
    ),
    (
        "warn",
        "Cache server {host} answered after {ms} ms",
        "shop.cache",
        49,
        12,
    ),
    (
        "info",
        "Cache of {place} rebuilt with {count} entries",
        "shop.cache",
        77,
        10,
    ),
    (
        "warn",
        "Slow query on orders: {ms} ms, {count} rows",
        "shop.database",
        140,
        18,
    ),
    (
        "error",
        "Deadlock on table stock, retried {count} times",
        "shop.database",
        152,
        3,
    ),
    (
        "info",
        "Database pool on {host} has {count} connections",
        "shop.database",
        28,
        12,
    ),
    (
        "info",
        "Invoice {uuid} for order {order} created",
        "shop.billing",
        66,
        18,
    ),
    (
        "warn",
        "Invoice {uuid} is overdue by {count} days",
        "shop.billing",
        85,
        9,
    ),
    (
        "debug",
        "Tax of order {order} computed in {ms} ms",
        "shop.billing",
        93,
        8,
    ),
];

/// Numbers that look random and are the same each time.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, end: u64) -> u64 {
        self.next() % end
    }

    /// Mostly small, and sometimes up to `most`.
    fn skewed(&mut self, most: u64) -> u64 {
        let part = (self.below(1_000_000) + 1) as f64 / 1_000_000.0;
        (most as f64).min(part.powf(-0.9)) as u64
    }

    /// Up to `most`.
    pub fn seconds(&mut self, most: f64) -> f64 {
        most * self.below(1_000_000) as f64 / 1_000_000.0
    }

    /// Up to 32 digits.
    pub fn hex(&mut self, digits: usize) -> String {
        let hex = format!("{:016x}{:016x}", self.next(), self.next());
        hex[..digits].to_owned()
    }
}

/// The Log that comes at the time `at`, which is `progress` from 0 to 1 through its day.
pub fn shop_log(random: &mut Random, at: f64, progress: f64) -> Value {
    let total: u64 = TEMPLATES.iter().map(|it| it.4).sum();
    let mut pick = random.below(total);
    let mut templates = TEMPLATES.iter();
    let (level, template, logger, line, _) = *templates
        .find(|it| match pick.checked_sub(it.4) {
            Some(rest) => {
                pick = rest;
                false
            }
            None => true,
        })
        .unwrap();
    let process = random.below(32);
    let host = format!("web-{}.eu.shop.example.com", process / 4);
    let mut attributes = Map::new();
    let mut set = |key: &str, value: Value| {
        let kind = match &value {
            Value::String(_) => "string",
            Value::Number(number) if number.is_f64() => "double",
            _ => "integer",
        };
        attributes.insert(key.to_owned(), json!({ "value": value, "type": kind }));
    };

    let mut message = template.to_owned();
    let mut milliseconds = None;
    for (name, value) in [
        ("order", json!(format!("ord_{}", random.hex(8)))),
        (
            "email",
            json!(format!("user{}@example.com", random.below(50_000))),
        ),
        ("ip", json!(format!("198.51.100.{}", random.below(256)))),
        (
            "sku",
            json!(format!("SKU-{:05}", random.skewed(20_000) * 7)),
        ),
        ("uuid", json!(uuid(random))),
        (
            "host",
            json!(format!("db-{}.eu.shop.example.com", random.below(4))),
        ),
        (
            "place",
            json!(["Leeds", "Lyon", "Ghent"][random.below(3) as usize]),
        ),
        ("count", json!(random.skewed(900))),
        ("ms", json!(random.below(3_000) + 1)),
    ] {
        let place = format!("{{{name}}}");
        if message.contains(&place) {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            message = message.replace(&place, &text);
            if name == "ms" {
                milliseconds = value.as_u64();
            }
            set(&format!("sentry.message.parameter.{name}"), value);
        }
    }
    set("sentry.message.template", json!(template));

    let number = match level {
        "debug" => 5,
        "info" => 9,
        "warn" => 13,
        _ => 17,
    };
    set("sentry.sdk.name", json!("sentry.python.django"));
    set("sentry.sdk.version", json!("3.0.2"));
    set("process.runtime.name", json!("CPython"));
    set("process.runtime.version", json!("3.14.10"));
    set("server.address", json!(host));
    set("sentry.environment", json!("production"));
    let release = if progress < 0.5 {
        "shop@4.18.0"
    } else {
        "shop@4.18.1"
    };
    set("sentry.release", json!(release));
    set("sentry.severity_number", json!(number));
    set("sentry.severity_text", json!(level));
    if random.below(3) < 2 {
        let module = logger.replace('.', "/");
        let function = template.split(' ').next().unwrap().to_lowercase();
        set("sentry.origin", json!("auto.logger.logging"));
        set("logger.name", json!(logger));
        set("code.line.number", json!(line));
        set(
            "code.file.path",
            json!(format!("/srv/app/{module}/handlers.py")),
        );
        set("code.function.name", json!(format!("handle_{function}")));
        set(
            "thread.id",
            json!(139_872_000_000_000 + process * 4096 + random.below(8)),
        );
        set("thread.name", json!(format!("worker-{}", random.below(8))));
        set("process.pid", json!(1200 + process * 13));
        set(
            "process.executable.name",
            json!("/srv/app/.venv/bin/gunicorn"),
        );
    }
    if random.below(10) < 6 {
        set("user.id", json!(random.skewed(50_000).to_string()));
    }
    if random.below(10) < 5 {
        set("request.id", json!(uuid(random)));
    }
    if random.below(10) < 4 {
        let route = ["/orders", "/orders/<id>", "/products/<sku>", "/search"];
        set("http.route", json!(route[random.below(4) as usize]));
        let status = [200, 200, 200, 201, 404, 503][random.below(6) as usize];
        set("http.status_code", json!(status));
    }
    if let Some(milliseconds) = milliseconds {
        set("duration_ms", json!(milliseconds));
    }
    json!({
        "timestamp": at,
        "level": level,
        "body": message,
        "attributes": attributes,
        "trace_id": random.hex(32),
        "span_id": random.hex(16),
    })
}

fn uuid(random: &mut Random) -> String {
    let hex = random.hex(32);
    let (a, b, c, d, e) = (
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    );
    format!("{a}-{b}-{c}-{d}-{e}")
}
