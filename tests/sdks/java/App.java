// Sends what the test asks for on standard input.

import io.sentry.Attachment;
import io.sentry.CheckIn;
import io.sentry.CheckInStatus;
import io.sentry.ITransaction;
import io.sentry.MonitorConfig;
import io.sentry.MonitorSchedule;
import io.sentry.Sentry;
import io.sentry.SentryAttribute;
import io.sentry.SentryAttributes;
import io.sentry.SentryLogLevel;
import io.sentry.logger.SentryLogParameters;
import io.sentry.protocol.User;
import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.locks.LockSupport;

public class App {
  public static void main(String[] arguments) throws Exception {
    var mode = System.getenv("MODE");
    if (mode.equals("snippet")) {
      Snippet.run(App::steps);
      return;
    }
    Sentry.init(
        options -> {
          options.setDsn(System.getenv("DSN"));
          options.setRelease("shop@1.4.2");
          options.setEnvironment("staging");
          if (mode.equals("everything")) {
            options.setTracesSampleRate(1.0);
            options.setAttachStacktrace(true);
          }
        });
    steps();
  }

  static void steps() {
    System.out.println("ready");
    var input = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
    try {
      for (String step; (step = input.readLine()) != null; ) {
        switch (step) {
          case "event" -> event();
          case "logs" -> logs();
          case "check_ins" -> checkIns();
          case "stopped" -> stopped();
          default -> throw new IllegalArgumentException(step);
        }
        Sentry.flush(10_000);
        System.out.println("done");
      }
    } catch (java.io.IOException error) {
      throw new RuntimeException(error);
    }
    Sentry.close();
  }

  static int order = 17;

  static int findPrice(int order) {
    try {
      return Integer.parseInt("");
    } catch (NumberFormatException error) {
      throw new IllegalStateException("order " + order + " has no price", error);
    }
  }

  static void event() {
    var user = new User();
    user.setId("42");
    user.setEmail("ada@example.com");
    Sentry.setUser(user);
    Sentry.setTag("plan", "pro");
    Sentry.addBreadcrumb("Opened the cart", "cart");
    try {
      findPrice(order++);
    } catch (IllegalStateException error) {
      Sentry.captureException(error);
    }
  }

  static void logs() {
    var logger = Sentry.logger();
    logger.trace("Looking for the price");
    logger.debug("The cache is cold");
    logger.info("Order %d took %s s", 17, 0.25);
    var values =
        SentryAttributes.of(
            SentryAttribute.stringAttribute("shop.name", "Zoë’s ☕"),
            SentryAttribute.booleanAttribute("shop.open", true),
            SentryAttribute.integerAttribute("shop.orders", 3),
            SentryAttribute.named("shop.largest", Long.MAX_VALUE),
            SentryAttribute.doubleAttribute("shop.rate", 0.5),
            SentryAttribute.arrayAttribute("shop.tags", List.of("new", "sale")));
    logger.log(SentryLogLevel.WARN, SentryLogParameters.create(values), "The price is old");
    logger.error("The price is missing");
    logger.fatal("The shop is closed");
  }

  static void checkIns() {
    var config = new MonitorConfig(MonitorSchedule.crontab("*/5 * * * *"));
    config.setCheckinMargin(2L);
    config.setMaxRuntime(10L);
    config.setTimezone("Europe/London");
    var start = new CheckIn("send-invoices", CheckInStatus.IN_PROGRESS);
    start.setMonitorConfig(config);
    var run = Sentry.captureCheckIn(start);
    var end = new CheckIn(run, "send-invoices", CheckInStatus.OK);
    end.setDuration(1.5);
    end.setMonitorConfig(config);
    Sentry.captureCheckIn(end);
  }

  /** One of each that Warder does not store, and an Event with an attachment. */
  static void stopped() {
    Sentry.startSession();
    ITransaction transaction = Sentry.startTransaction("GET /cart", "http.server");
    LockSupport.parkNanos(10_000_000);
    Sentry.metrics().count("orders");
    transaction.finish();
    Sentry.withScope(
        scope -> {
          scope.addAttachment(new Attachment("total,0\n".getBytes(StandardCharsets.UTF_8), "cart.csv"));
          event();
        });
    Sentry.endSession();
  }
}
