# A day of Logs is compressed and kept in time order

This is the layout of the day file in ADR 0009. It takes about 0.3 times the bytes the SDK sent: about 430 bytes for a Log of 1,500, measured over 100,000 generated Logs shaped like a Sentry SDK's.

- **Time order.** A Log's row id is its time within the UTC day, plus a counter for Logs of the same microsecond. Lists, full-text search and live tail all read newest first and stop when the page is full, with no separate time index and no sorting.
- **Compression.** The message and the Attributes are compressed with zstd, using a dictionary kept in each day file. Most of a Log is the same SDK context repeated, which the dictionary removes.
- **Small columns.** Environment, Release and message template are stored once per file and referred to by a number.
- **Full-text search** on the message, by word and phrase.
- **An Attribute index** on the Attributes the application sets, such as `user.id`, for exact values and number ranges. Attributes that describe the SDK, process, thread, server or line of code (`sentry.*`, `process.*`, `thread.*`, `server.*`, `code.*`) are left out of it.
- **Two more indexes**, on the trace and on the Log pattern.

## Considered Options

- **Index every Attribute.** A Sentry SDK sets up to 22 on each Log, most of them the same on every Log. Indexing the process, server and code ones too takes about 180 more bytes per Log, and they are rarely what someone searches for.
- **No Attribute index, or no full-text index.** It saves about 90 bytes per Log for each, but searching for a rare value then reads every Log in range.
- **Substring search.** It takes about 270 more bytes per Log than word search.
- **Rows in order of arrival.** SDKs send Logs a few seconds late and out of order, so every search would have to find all its matches and sort them before showing the first page.

## Consequences

- Filters on Attributes outside the index still work, by reading Logs newest first. A rare value there can take several steps to find (ADR 0021).
- Search matches whole words: `timeout` does not find `TimeoutError`.
- A new Project has no earlier Logs to build a dictionary from, so Warder ships one to start with.
- A Log is identified by its Project, its day and its row id.
