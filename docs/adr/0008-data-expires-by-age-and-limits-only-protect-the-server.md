# Data expires by age, and limits only protect the server

Superseded in part by ADR 0014: Check-ins are still taken below the free-space floor, and have a safety limit of their own. ADR 0018 lets the Log disk cap be turned off.

**Retention.** Events are kept for a Retention period, 90 days by default; Logs for their own Retention period, 30 days by default, expired in whole days. Check-in runs and `client_report` counts follow the Events' Retention period. Expiry runs on a timer, never as part of handling an Event. An Issue whose Events have all expired keeps its row (title, counts, status), so a later Event still joins it and can regress it.

**Limits.** Warder's own limits exist to keep the server alive, not to ration use:

- a free-space floor: below it, ingest is refused rather than data deleted early;
- a cap on the bytes waiting to be processed;
- a Log disk cap, 5 GiB by default: when it is reached, the oldest whole days of Logs go first;
- an optional **Rate limit** per Project, a number of Events per minute, off by default.

There are no monthly or hourly windows for the installation. A refusal follows the rules for every ingest answer (ADR 0005).

## Considered Options

- **A cap on the number of Events per Project**, evicting by Issue rank. It keeps a busy Project's history short and a quiet one's forever, and says nothing a person can plan around. An age is what people ask: "how far back can I look?"
- **A cap and an age together.** Two settings to explain, and the free-space floor already protects the disk.
- **Windows per installation (five minutes, hour, month).** A self-hoster needs a runaway app stopped, which the per-Project Rate limit does; a monthly allowance rations use, which is not what limits in Warder are for.
- **No expiry for Logs by default.** Logs grow fast on disk; without expiry the Log disk cap would be the only thing deleting them, and it deletes without warning.

## Consequences

- The Retention periods and limits are settings an operator changes; the defaults suit a small server.
- Reaching the free-space floor or the Log disk cap shows on the self-health page.
