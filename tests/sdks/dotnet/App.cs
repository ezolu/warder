// Sends what the test asks for on standard input.

using Sentry;

namespace Shop;

public static class App
{
    public static void Start()
    {
        var mode = Environment.GetEnvironmentVariable("MODE");
        SentrySdk.Init(options =>
        {
            options.Dsn = Environment.GetEnvironmentVariable("DSN");
            options.Release = "shop@1.4.2";
            options.Environment = "staging";
            // As many applications do. The SDK cuts it while answers name limits, which Pressure shows.
            options.SampleRate = 1.0f;
            Pressure.Watch(options);
            if (mode == "everything")
            {
                options.TracesSampleRate = 1.0;
                options.AttachStacktrace = true;
            }
        });
    }

    public static void Steps()
    {
        Machine.Describe();
        Console.WriteLine("ready");
        while (Console.ReadLine() is { } step)
        {
            switch (step)
            {
                case "event": Event(); break;
                case "logs": Logs(); break;
                case "check_ins": CheckIns(); break;
                case "stopped": Stopped(); break;
                default: throw new ArgumentException(step);
            }
            SentrySdk.Flush(TimeSpan.FromSeconds(10));
            Console.WriteLine("done");
        }
    }

    private static int _order = 17;

    private static int FindPrice(int order)
    {
        try
        {
            return int.Parse("");
        }
        catch (FormatException error)
        {
            throw new InvalidOperationException($"order {order} has no price", error);
        }
    }

    private static void Event()
    {
        SentrySdk.ConfigureScope(scope =>
        {
            scope.User = new SentryUser { Id = "42", Email = "ada@example.com" };
            scope.SetTag("plan", "pro");
        });
        SentrySdk.AddBreadcrumb("Opened the cart", "cart");
        try
        {
            FindPrice(_order++);
        }
        catch (InvalidOperationException error)
        {
            SentrySdk.CaptureException(error);
        }
    }

    private static void Logs()
    {
        var logger = SentrySdk.Logger;
        logger.LogTrace("Looking for the price");
        logger.LogDebug("The cache is cold");
        logger.LogInfo("Order {0} took {1} s", 17, 0.25);
        logger.LogWarning(log =>
        {
            log.SetAttribute("shop.name", "Zoë’s ☕");
            log.SetAttribute("shop.open", true);
            log.SetAttribute("shop.orders", 3);
            log.SetAttribute("shop.largest", long.MaxValue);
            log.SetAttribute("shop.rate", 0.5);
            log.SetAttribute("shop.tags", new[] { "new", "sale" });
        }, "The price is old");
        logger.LogError("The price is missing");
        logger.LogFatal("The shop is closed");
    }

    private static void CheckIns()
    {
        static void Configure(SentryMonitorOptions monitor)
        {
            monitor.Interval("*/5 * * * *");
            monitor.CheckInMargin = TimeSpan.FromMinutes(2);
            monitor.MaxRuntime = TimeSpan.FromMinutes(10);
            monitor.TimeZone = "Europe/London";
        }
        var run = SentrySdk.CaptureCheckIn("send-invoices", CheckInStatus.InProgress, configureMonitorOptions: Configure);
        SentrySdk.CaptureCheckIn("send-invoices", CheckInStatus.Ok, run, TimeSpan.FromSeconds(1.5), configureMonitorOptions: Configure);
    }

    /// One of each that Warder does not store, and an Event with an attachment.
    private static void Stopped()
    {
        SentrySdk.StartSession();
        var transaction = SentrySdk.StartTransaction("GET /cart", "http.server");
        SentrySdk.ConfigureScope(scope => scope.Transaction = transaction);
        Thread.Sleep(10);
        SentrySdk.Metrics.EmitCounter("orders", 1);
        transaction.Finish();
        SentrySdk.ConfigureScope(scope => scope.Transaction = null);
        using (SentrySdk.PushScope())
        {
            SentrySdk.ConfigureScope(scope => scope.AddAttachment("total,0\n"u8.ToArray(), "cart.csv"));
            Event();
        }
        SentrySdk.EndSession();
    }
}
