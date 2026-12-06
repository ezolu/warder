# Errors, Logs and Check-ins; a Stop list for the rest

Warder stores three envelope items from Sentry SDKs: `event`, `log` and `check_in`. It also reads `client_report` and keeps its counts, so an organisation can see what its SDKs dropped. It does not store traces, transactions, spans, replays, profiles, metrics, sessions, attachments or feedback: they are what makes a self-hosted Sentry need many services and gigabytes of memory, and leaving them out keeps Warder on a small server.

An envelope that carries items Warder does not store is still answered `200`: SDKs drop the whole envelope on a `4xx`, errors included. The answer then carries `X-Sentry-Rate-Limits` naming the **Stop list**, the categories SDKs should stop sending: `transaction`, `span`, `replay`, `profile`, `profile_chunk`, `profile_chunk_ui`, `metric_bucket`, `metric`, `trace_metric`, `session`, `attachment` and `feedback`. The header goes only on an answer to a request that carried a stopped item, and on a refusal; never on every answer. The .NET SDK reads any such header as a rate-limit hit and keeps cutting its sample rates while hits continue, so a header on every `200` would make it drop nearly every Event.

Events and Logs keep their `trace_id` and `span_id`, so they can still be linked by trace.

## Rules for every ingest answer

- Success is exactly `200`; some SDKs treat any other 2xx as a failure.
- Durations are whole seconds; some SDKs fail to parse `60.0`.
- Every limit carries a scope; some SDKs ignore a limit without one.
- Never `Retry-After` without `X-Sentry-Rate-Limits`, never an empty category list, never a bare `429`: SDKs read each of these as "stop everything", Check-ins included.
- The Stop list never names `error`, `default`, `log_item`, `log_byte` or `monitor`.

## Considered Options

- **Store everything SDKs send.** That is the many-service design Warder exists to avoid.
- **Answer `4xx` to unsupported items.** SDKs would drop the errors sent beside them.
- **Send the Stop list on every answer**, as is simplest. It breaks the .NET SDK's sampling.

## Consequences

- Each supported SDK is tested with real captures from its real transport, including an envelope full of stopped items and a check that a refused Event leaves Check-ins flowing.
- Later items (sessions, user feedback) leave the Stop list when Warder starts storing them.
