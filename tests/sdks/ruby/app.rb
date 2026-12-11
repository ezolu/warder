# Sends what the test asks for on standard input.

require "sentry-ruby"

def start
  mode = ENV.fetch("MODE")
  return eval(ENV.fetch("SNIPPET")) if mode == "snippet"

  require "stackprof" if mode == "everything"
  Sentry.init do |config|
    config.dsn = ENV.fetch("DSN")
    config.release = "shop@1.4.2"
    config.environment = "staging"
    if mode == "everything"
      config.traces_sample_rate = 1.0
      config.profiles_sample_rate = 1.0
    end
  end
end

def find_price(order)
  {}.fetch(order)
rescue KeyError
  raise "order #{order} has no price"
end

def event
  @order ||= 16
  Sentry.set_user(id: "42", email: "ada@example.com")
  Sentry.set_tags(plan: "pro")
  Sentry.add_breadcrumb(Sentry::Breadcrumb.new(category: "cart", message: "Opened the cart"))
  begin
    find_price(@order += 1)
  rescue RuntimeError => error
    Sentry.capture_exception(error)
  end
end

def logs
  logger = Sentry.logger
  logger.trace("Looking for the price")
  logger.debug("The cache is cold")
  logger.info("Order %{order} took %{seconds} s", order: 17, seconds: 0.25)
  logger.warn(
    "The price is old",
    "shop.name": "Zoë’s ☕",
    "shop.open": true,
    "shop.orders": 3,
    "shop.largest": 2**63 - 1,
    "shop.rate": 0.5,
    "shop.tags": ["new", "sale"],
  )
  logger.error("The price is missing")
  logger.fatal("The shop is closed")
end

def check_ins
  config = Sentry::Cron::MonitorConfig.from_crontab(
    "*/5 * * * *", checkin_margin: 2, max_runtime: 10, timezone: "Europe/London"
  )
  slug = "send-invoices"
  run = Sentry.capture_check_in(slug, :in_progress, monitor_config: config)
  # Threads of the SDK send them, and could do so in any order.
  flush
  Sentry.capture_check_in(slug, :ok, check_in_id: run, duration: 1.5, monitor_config: config)
end

# One of each that Warder does not store, and an Event with an attachment.
def stopped
  Sentry.with_session_tracking do
    Sentry.with_scope do |scope|
      transaction = Sentry.start_transaction(name: "GET /cart", op: "http.server")
      scope.set_span(transaction)
      busy_until = Process.clock_gettime(Process::CLOCK_MONOTONIC) + 0.3
      (1..1000).sum { |it| it } while Process.clock_gettime(Process::CLOCK_MONOTONIC) < busy_until
      Sentry.metrics.count("orders")
      transaction.finish
    end
    Sentry.with_scope do |scope|
      # So much that the SDK compresses the envelope.
      scope.add_attachment(filename: "cart.csv", bytes: "order,price\n17,\n" * 3000)
      event
    end
  end
  Sentry.session_flusher.flush
end

# The SDK has nothing that waits for its threads, but for what also ends it.
def flush
  executor = Sentry.background_worker.instance_variable_get(:@executor)
  sleep 0.01 until executor.completed_task_count == executor.scheduled_task_count
  Sentry.get_current_client.flush
end

$stdout.sync = true
start
puts "ready"
$stdin.each_line(chomp: true) do |step|
  send(step)
  flush
  puts "done"
end
# At its end, the SDK would send what it dropped last, when nobody listens any more.
exit!
