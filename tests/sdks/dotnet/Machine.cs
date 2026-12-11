using Sentry;

namespace Shop;

/// The SDK describes the computer in what it sends. Captures are public, so it sees a made-up one: the
/// Dockerfile gives the runtime two processors and 4 GB, and this the time when it started.
public static class Machine
{
    public static void Describe()
    {
        SentrySdk.ConfigureScope(scope => scope.Contexts.Device.BootTime = DateTimeOffset.UtcNow.AddHours(-1));
    }
}
