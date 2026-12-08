# A missed run can still arrive late, and code locks what it sets

ADR 0001 gives Warder Cron Monitors. This decides what can be set on one, who sets it, and how each run is judged.

**Settings.**

| Setting | Default |
|---|---|
| Name | The slug |
| Slug, which the job sends | None; required, and fixed once created |
| Schedule: a crontab, or an interval such as every 15 minutes | None; required, at most once a minute |
| Time zone, for a crontab | UTC |
| How late a run may start | 1 minute |
| How long a run may take | 30 minutes |
| Failures in a row that open an Issue | 1 |
| Successes in a row that resolve it | 1 |

**Set by code.** A setting the SDK sends with a Check-in is locked on the page and marked "Set by your code". Every other setting can be edited, and the name always can. When a later run starts without sending settings, they unlock and keep their last values.

**Waiting.** A new Cron Monitor expects nothing until its first Check-in, as after unarchiving (ADR 0012).

**Missed, then late.** A run with no Check-in by the end of the time it may start late is **missed**, which is a failure. If the job then starts, that same run becomes **late** and shows how it ended. A late run that succeeds is a success.

**Too long.** A run that passes its time limit is a failure from that moment. It stays one even if the job then succeeds, and shows how long it took.

**Runs off the schedule.** For a crontab:

- A start up to 1 minute early counts as the scheduled run. When scheduled times are closer together than that allows, it counts for the nearest one.
- Any other start takes the place of the last scheduled run if that was missed. Otherwise it is an **extra** run: its result counts, but the next scheduled run is still expected.

An interval has no fixed times. Each start sets when the next run is expected, so no run is early or extra.

Runs may overlap. Each is recorded on its own, and overlapping is not a failure.

**Environments.** A Cron Monitor has one set of settings. Each Environment has its own runs, state and Issue, and appears at its first Check-in.

**Stopping.** There is no pause. An Owner or Admin can stop expecting runs in one Environment: its open Issue is resolved, and it waits for its next Check-in, which starts it again.

**Deleting.** The Cron Monitor and its runs are removed at once and cannot be restored. Its open Issues are resolved and kept. If code sets its schedule, the confirmation warns that the next run will create it again. A Check-in with an unknown slug and no schedule is accepted and ignored.

**Pages.** The list shows each Cron Monitor on a shared timeline of the last 24 hours. One with no run in that time shows its last and next runs in words. A Cron Monitor's page has a chart of how long its last 30 runs took against the limit, a table of runs, and the settings at the side, edited in place.

## Considered Options

- **Let people edit what code sets.** The next run would silently undo the edit.
- **Separate limits for late and for missed.** A second number to set and explain, when one already says when to worry.
- **Leave a missed run missed and record the late start as another run.** One scheduled run would show twice, as a failure and as a success.
- **Count a run that passes its limit and then succeeds as a success.** A job that is always too slow would open and resolve an Issue at every run.
- **A pause that someone must end.** A forgotten pause hides a dead job for good. Stopping ends by itself when the job runs.
- **Seven days to restore, as for a Project (ADR 0013).** A Cron Monitor is quick to create again, and only its run history is lost.

## Consequences

- A job that never checks in is never reported missed. Its Cron Monitor shows that it is waiting for its first Check-in.
- A job that stops for good after someone stops expecting runs is not reported either.
- A mistyped slug raises no error in the job. Its Cron Monitor keeps waiting, or reports a missed run.
- A run's result can change after it is recorded, from missed to late, so a Notification may already have been sent for it.
