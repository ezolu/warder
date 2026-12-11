import * as Sentry from "@sentry/browser";

function findPrice(order) {
  try {
    return JSON.parse(`<order ${order}>`);
  } catch (cause) {
    throw new Error(`order ${order} has no price`, { cause });
  }
}

// Another one each time, because the SDK drops an error with the same cause as the last.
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

  // One of each that Warder does not store, and an Event with an attachment.
  async stopped() {
    Sentry.startSession();
    Sentry.startSpan({ name: "Load the cart", op: "ui.load" }, () => {
      const busyUntil = performance.now() + 300;
      while (performance.now() < busyUntil);
      Sentry.metrics.count("orders", 1);
    });
    Sentry.captureFeedback({ message: "The cart is empty", email: "ada@example.com" });
    Sentry.withScope((scope) => {
      scope.addAttachment({ filename: "cart.csv", data: "order,price\n17,\n" });
      steps.event();
    });
    Sentry.endSession();
    // The profile ends with the span of the page, a second after the last one in it.
    await new Promise((resolve) => setTimeout(resolve, 2000));
    await Sentry.getReplay().flush();
  },
};

window.flush = () => Sentry.flush(10_000);
// In a task of its own, so that stack traces start in the page and not in what controls it.
window.take = async (step) => {
  await new Promise((resolve, reject) => {
    setTimeout(() => Promise.resolve(steps[step]()).then(resolve, reject));
  });
  await window.flush();
};
