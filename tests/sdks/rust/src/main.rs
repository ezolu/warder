//! Sends what the test asks for on standard input.

mod machine;
mod snippet;

use std::{
    env,
    error::Error,
    fmt, io,
    num::ParseIntError,
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::Duration,
};

use sentry::{
    Breadcrumb, ClientOptions, Envelope, Hub, TransactionContext, User,
    protocol::{
        Attachment, EnvelopeItem, MonitorCheckIn, MonitorCheckInStatus, MonitorConfig,
        MonitorSchedule,
    },
};
use uuid::Uuid;

fn main() {
    let mode = env::var("MODE").unwrap();
    if mode == "snippet" {
        return snippet::run(steps);
    }
    let mut options = ClientOptions::new()
        .dsn(&env::var("DSN").unwrap())
        .release("shop@1.4.2")
        .environment("staging")
        .before_send(machine::without_kernel);
    if mode == "everything" {
        options = options.traces_sample_rate(1.0).attach_stacktrace(true);
    }
    let _guard = sentry::init(options);
    steps();
}

fn steps() {
    println!("ready");
    for step in io::stdin().lines() {
        match step.unwrap().as_str() {
            "event" => event(),
            "logs" => logs(),
            "check_ins" => check_ins(),
            "stopped" => stopped(),
            other => panic!("{other}"),
        }
        let client = Hub::current().client().unwrap();
        assert!(client.flush(Some(Duration::from_secs(10))));
        println!("done");
    }
}

#[derive(Debug)]
struct PriceError {
    order: u32,
    source: ParseIntError,
}

impl fmt::Display for PriceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "order {} has no price", self.order)
    }
}

impl Error for PriceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

fn find_price(order: u32) -> Result<u32, PriceError> {
    "".parse().map_err(|source| PriceError { order, source })
}

fn event() {
    static ORDER: AtomicU32 = AtomicU32::new(17);
    sentry::configure_scope(|scope| {
        scope.set_user(Some(User {
            id: Some("42".into()),
            email: Some("ada@example.com".into()),
            ..Default::default()
        }));
        scope.set_tag("plan", "pro");
    });
    sentry::add_breadcrumb(Breadcrumb {
        category: Some("cart".into()),
        message: Some("Opened the cart".into()),
        ..Default::default()
    });
    if let Err(error) = find_price(ORDER.fetch_add(1, Ordering::Relaxed)) {
        sentry::capture_error(&error);
    }
}

fn logs() {
    sentry::logger_trace!("Looking for the price");
    sentry::logger_debug!("The cache is cold");
    sentry::logger_info!("Order {} took {} s", 17, 0.25);
    sentry::logger_warn!(
        shop.name = "Zoë’s ☕",
        shop.open = true,
        shop.orders = 3,
        shop.largest = u64::MAX,
        shop.rate = 0.5,
        shop.tags = vec!["new", "sale"],
        "The price is old"
    );
    sentry::logger_error!("The price is missing");
    sentry::logger_fatal!("The shop is closed");
}

/// The SDK has the types for Check-ins, but no function that sends one. So these are built by hand.
fn check_ins() {
    let client = Hub::current().client().unwrap();
    let start = MonitorCheckIn {
        check_in_id: Uuid::new_v4(),
        monitor_slug: "send-invoices".into(),
        status: MonitorCheckInStatus::InProgress,
        environment: client.options().environment.as_deref().map(Into::into),
        duration: None,
        monitor_config: Some(MonitorConfig {
            schedule: MonitorSchedule::from_crontab("*/5 * * * *").unwrap(),
            checkin_margin: Some(2),
            max_runtime: Some(10),
            timezone: Some("Europe/London".into()),
            failure_issue_threshold: None,
            recovery_threshold: None,
        }),
    };
    let end = MonitorCheckIn {
        status: MonitorCheckInStatus::Ok,
        duration: Some(1.5),
        ..start.clone()
    };
    for check_in in [start, end] {
        let mut envelope = Envelope::new();
        envelope.add_item(EnvelopeItem::MonitorCheckIn(check_in));
        client.send_envelope(envelope);
    }
}

/// One of each that Warder does not store, and an Event with an attachment.
fn stopped() {
    sentry::start_session();
    let transaction =
        sentry::start_transaction(TransactionContext::new("GET /cart", "http.server"));
    thread::sleep(Duration::from_millis(10));
    sentry::metrics::counter("orders", 1).capture();
    transaction.finish();
    let attach = |scope: &mut sentry::Scope| {
        scope.add_attachment(Attachment {
            buffer: b"total,0\n".to_vec(),
            filename: "cart.csv".into(),
            ..Default::default()
        });
    };
    sentry::with_scope(attach, event);
    sentry::end_session();
}
