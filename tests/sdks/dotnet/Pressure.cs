using Sentry;
using Sentry.Extensibility;

namespace Shop;

/// The SDK counts an answer with X-Sentry-Rate-Limits as a hit, and cuts its sample rates while hits
/// keep coming. Its own log says when it does either, and the application prints those lines.
public class Pressure : IDiagnosticLogger
{
    public static void Watch(SentryOptions options)
    {
        options.Debug = true;
        options.DiagnosticLevel = SentryLevel.Debug;
        options.DiagnosticLogger = new Pressure();
    }

    public bool IsEnabled(SentryLevel level) => true;

    public void Log(SentryLevel level, string message, Exception? exception = null, params object?[] args)
    {
        if (message.Contains("rate limit headers") || message.Contains("downsample level"))
        {
            Console.WriteLine("sentry: " + string.Format(message, args));
        }
    }
}
