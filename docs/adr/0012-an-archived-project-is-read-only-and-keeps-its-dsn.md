# An Archived Project is read-only and keeps its DSN

An Owner or Admin archives a Project whose application is retired or paused, and either may unarchive it.

**Ingest.** Every request to an Archived Project, Check-ins by plain URL included, is answered `429`, with `Retry-After: 3600` and an `X-Sentry-Rate-Limits` of one hour, scope `project`, reason `project_archived`. It names every category: `error`, `default`, `log_item`, `log_byte`, `monitor` and the Stop list (ADR 0005). The DSN is not revoked, so after unarchiving, applications resume within the hour with no new configuration.

**Reading.** Every Role can still read its Issues, Events, Logs and Cron Monitor history, and nobody can change them or the Project's settings. The only actions are unarchiving it and, for an Owner, deleting it (ADR 0013). It leaves the Dashboard, the Project switcher and every view across Projects. The Projects page lists it under an "Archived" filter, and direct links to its pages still work.

**Data** expires by age as in any Project (ADR 0008). The page that confirms archiving says so.

**Work in progress.** Data accepted before archiving is still processed and stored, because Warder already answered `200` for it. No Notification is sent after archiving: queued ones are dropped, and unarchiving does not send them late.

**Cron Monitors** stop expecting runs. After unarchiving, each one waits for its first Check-in before it expects runs on its schedule again.

## Considered Options

- **Answer `403`.** SDKs do not back off on a `403`, so a retired application would keep sending every Event.
- **Revoke the DSN.** Unarchiving would then mean a new DSN in every application.
- **Keep an Archived Project's data until it is unarchived.** Archived data would hold disk with no end date.
- **Expect Check-ins as soon as the Project is unarchived.** SDKs may stay quiet for up to an hour, so healthy jobs would be reported missed.

## Consequences

- An SDK that does not back off on one of the categories keeps sending it, and is refused each time.
- A job that died while its Project was archived is not reported missed. Its Cron Monitor shows that it is waiting for its first Check-in.
