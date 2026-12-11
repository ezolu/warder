// Sends what the test asks for on standard input.
import { writeFileSync } from "node:fs";
import { createInterface } from "node:readline";
import * as Sentry from "@sentry/node";

if (process.env.MODE === "snippet") {
  // As its comment says.
  const snippet = process.env.SNIPPET.replace('from "@sentry/browser"', 'from "@sentry/node"');
  writeFileSync("snippet.mjs", snippet);
  await import("./snippet.mjs");
} else {
  await import("./init.mjs");
}

function findPrice(order) {
  try {
    return JSON.parse(`<order ${order}>`);
  } catch (cause) {
    throw new Error(`order ${order} has no price`, { cause });
  }
}

let order = 17;

const steps = {
  event() {
    Sentry.setUser({ id: "42", email: "ada@example.com" });
    Sentry.setTag("plan", "pro");
    Sentry.addBreadcrumb({ category: "cart", message: "Opened the cart" });
    try {
      findPrice(order++);
    } catch (error) {
      Sentry.captureException(error);
    }
  },

  logs() {
    const { logger } = Sentry;
    logger.trace("Looking for the price");
    logger.debug("The cache is cold");
    logger.info(logger.fmt`Order ${17} took ${0.25} s`);
    logger.warn("The price is old", {
      "shop.name": "Zoë’s ☕",
      "shop.open": true,
      "shop.orders": 3,
      "shop.largest": Number.MAX_SAFE_INTEGER,
      "shop.rate": 0.5,
      "shop.tags": ["new", "sale"],
    });
    logger.error("The price is missing");
    logger.fatal("The shop is closed");
  },

  check_ins() {
    const config = {
      schedule: { type: "crontab", value: "*/5 * * * *" },
      timezone: "Europe/London",
      checkinMargin: 2,
      maxRuntime: 10,
    };
    const monitorSlug = "send-invoices";
    const checkInId = Sentry.captureCheckIn({ monitorSlug, status: "in_progress" }, config);
    Sentry.captureCheckIn({ monitorSlug, checkInId, status: "ok", duration: 1.5 }, config);
  },

  // One of each that Warder does not store, and an Event with an attachment.
  stopped() {
    Sentry.startSession();
    Sentry.startSpan({ name: "GET /cart", op: "http.server" }, () => {
      const busyUntil = performance.now() + 300;
      while (performance.now() < busyUntil);
      Sentry.metrics.count("orders", 1);
    });
    Sentry.captureFeedback({ message: "The cart is empty", email: "ada@example.com" });
    Sentry.withScope((scope) => {
      // So much that the SDK compresses the envelope.
      scope.addAttachment({ filename: "cart.csv", data: "order,price\n17,\n".repeat(3000) });
      steps.event();
    });
    Sentry.endSession();
  },
};

console.log("ready");
for await (const step of createInterface({ input: process.stdin })) {
  steps[step]();
  await Sentry.flush(10_000);
  console.log("done");
}
