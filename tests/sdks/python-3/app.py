"""Sends what the test asks for on standard input. Versions 2 and 3 of the SDK both run it."""

import itertools
import os
import sys
import time

import sentry_sdk
from sentry_sdk import crons


def start():
    mode = os.environ["MODE"]
    if mode == "snippet":
        exec(os.environ["SNIPPET"], {})
        return
    options = {}
    if mode == "everything":
        options = {
            "traces_sample_rate": 1.0,
            "profile_session_sample_rate": 1.0,
            "profile_lifecycle": "manual",
        }
    sentry_sdk.init(
        dsn=os.environ["DSN"], release="shop@1.4.2", environment="staging", **options
    )


orders = itertools.count(17)


def find_price(order):
    prices = {}
    try:
        return prices[order]
    except KeyError as error:
        raise ValueError(f"order {order} has no price") from error


def event():
    sentry_sdk.set_user({"id": "42", "email": "ada@example.com"})
    sentry_sdk.set_tag("plan", "pro")
    sentry_sdk.add_breadcrumb(category="cart", message="Opened the cart")
    try:
        find_price(next(orders))
    except ValueError as error:
        sentry_sdk.capture_exception(error)


def logs():
    logger = sentry_sdk.logger
    logger.trace("Looking for the price")
    logger.debug("The cache is cold")
    logger.info("Order {order} took {seconds} s", order=17, seconds=0.25)
    values = {
        "shop.name": "Zoë’s ☕",
        "shop.open": True,
        "shop.orders": 3,
        "shop.largest": 2**63 - 1,
        "shop.rate": 0.5,
        "shop.tags": ["new", "sale"],
    }
    logger.warning("The price is old", attributes=values)
    logger.error("The price is missing")
    logger.fatal("The shop is closed")


def check_ins():
    config = {
        "schedule": {"type": "crontab", "value": "*/5 * * * *"},
        "timezone": "Europe/London",
        "checkin_margin": 2,
        "max_runtime": 10,
    }
    run = crons.capture_checkin("send-invoices", status="in_progress", monitor_config=config)
    crons.capture_checkin("send-invoices", run, status="ok", duration=1.5, monitor_config=config)


def stopped():
    """One of each that Warder does not store, and an Event with an attachment."""
    scope = sentry_sdk.get_isolation_scope()
    scope.start_session()
    sentry_sdk.profiler.start_profiler()
    with start_span():
        busy_until = time.monotonic() + 0.3
        while time.monotonic() < busy_until:
            sum(range(1000))
        sentry_sdk.metrics.count("orders", 1)
    sentry_sdk.profiler.stop_profiler()
    with sentry_sdk.new_scope() as own:
        own.add_attachment(bytes=b"total,0\n", filename="cart.csv")
        event()
    scope.end_session()


def start_span():
    if sentry_sdk.VERSION.startswith("2."):
        return sentry_sdk.start_transaction(name="GET /cart", op="http.server")
    return sentry_sdk.traces.start_span(name="GET /cart")


start()
print("ready", flush=True)
for step in sys.stdin:
    globals()[step.strip()]()
    sentry_sdk.flush(timeout=10)
    print("done", flush=True)
