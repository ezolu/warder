# Cron Monitors take Check-ins from the SDKs

Warder watches scheduled jobs through Cron Monitors. A job's SDK sends a Check-in when a run starts and when it ends, as the envelope's `check_in` item, and may carry the Cron Monitor's schedule, which creates or updates it. A job with no SDK calls a plain URL that carries its Project's DSN key and the Cron Monitor's slug. Warder records each run, opens an Issue when runs are missed, failed or longer than allowed, and resolves it when runs succeed again (ADR 0022 says how each run is judged), through the same Alert rules, Channels and Notifications as errors. Every installation has it: an organisation running its own jobs needs to know when one dies silently, which is a failure an error tracker never sees, and a run costs Warder one small row.

A Cron Monitor learns of trouble only when an expected Check-in does not come, or comes as a failure. It cannot tell whether a site can be reached from outside; that needs a check from somewhere else, and is out of Warder's scope.

## Considered Options

- **Leave Check-ins out**, telling SDKs that Warder does not take them: the simplest, but a job that stops running raises no error at all.
- **Outside checks sent from the server** (HTTP requests to a site): a server cannot check itself, and an outside check is trusted only when it comes from several places.

## Consequences

- The rate-limit header Warder sends no longer lists the `monitor` category as unsupported.
- Warder never refuses Events or Logs with an empty category list, which would mean every category: refusals name their categories, so a busy Project's Check-ins keep arriving and its jobs are not reported missed.
- While Warder itself is not receiving, after a restart or during an ingest backlog, it holds back "missed" for that window, so its own outage pages nobody.
- One timer in the process holds every Cron Monitor's next deadline, so detection costs nothing between deadlines.
