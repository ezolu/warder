# Every release fits one CPU and 512 MB

Warder uses as few resources as it can, and a release is tested against a fixed budget. On a machine with 1 CPU and 512 MB of memory it must take 10 Events a second, of about 40 KB each on average, together with 200 Logs a second, without refusing any or falling behind. Warder's own process stays under 100 MB.

When nothing arrives and nothing is due, Warder does nothing: no polling and no writes to disk. Arriving data wakes the work it needs, and timers wake only for something that is due.

A small server is the reason to choose Warder over trackers that need many services. Without a number to test, that is lost one feature at a time.

## Considered Options

- **No fixed budget, only an aim to stay small.** Nobody can say which change broke it.
- **A larger machine as the baseline.** Faster to build for, but it gives up the smallest servers.

## Consequences

- A feature that does not fit the budget is made smaller, made optional or left out.
- A release is held to the budget on amd64. On arm64 it is measured by hand, and does not hold a release up.
- The budget is a floor that every release must pass, not the most Warder can take on a larger machine.
