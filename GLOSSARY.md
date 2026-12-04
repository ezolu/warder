# Warder glossary

The terms of Warder, one per entry, with the words to avoid for each. Added as they are settled.

## Scheduled jobs

**Cron Monitor**:
A scheduled job Warder expects to hear from, with its schedule and the record of its runs.
_Avoid_: Monitor, heartbeat, cron job (for the Cron Monitor itself)

**Check-in**:
One report from a run of a scheduled job to its Cron Monitor: started, succeeded or failed.
_Avoid_: ping, heartbeat
