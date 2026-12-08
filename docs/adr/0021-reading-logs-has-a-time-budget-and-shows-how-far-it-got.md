# Reading Logs has a time budget and shows how far it got

A list of Logs stops when its page is full. A count cannot: Log patterns over 30 days, filtered by an Attribute, must visit every match. On one CPU (ADR 0016), neither may run for as long as it likes.

**One second.** A list, a search or a count of Log patterns reads for at most one second, from the newest Logs back. When time runs out, the page shows what was read and how far back it goes.

- A list or search says "Searched back to 3 Dec, 14:00" and links to **Search older Logs**, which continues from there.
- A count says "Counted back to 3 Dec, 14:00. Older Logs are not counted." It is made in slices of time, so it is exact for the time it covers.

**Counts kept by the hour.** The main database keeps the number of Logs per Project, hour and severity, in all and by Environment, Release and Log pattern. Counts filtered only by time, Project and severity read these for whole hours, and read Logs only for the part hours at either end. At most 1,000 Log patterns are kept per Project per day; the rest count together as "Other patterns".

**Counts beside the list.** With any other filter, the counts by severity, Environment, Release, Log pattern and Attribute value come from one read of the newest 10,000 matching Logs. The page says so when there are more.

**Apart from ingest.** Reading Logs never uses the writer. One count of Log patterns runs at a time in an installation, and others wait their turn. A count stops when the person who asked for it leaves the page.

**Text with an Attribute.** In each day file, a search for both starts from whichever is likely to be shorter. If the Attribute value has fewer than about 1,000 Logs that day, it starts from those and checks the text. Otherwise it follows the text matches, newest first, and checks the Attribute on each.

**Range.** The Logs explorer opens on the last hour, offers up to the last 30 days, and takes at most 31 days in one search. Lists and Log patterns have the same ranges.

## Considered Options

- **A limit on database operations.** Operations differ widely in cost, so a limit that suits a list stops a month's count that needs only a fraction of a second.
- **Show an error when the limit is reached.** It throws away work already done, and the person has to guess which narrower search will fit.
- **Counts kept by the hour for each Attribute value.** It adds a write for each Attribute of each Log, and values such as a request id are nearly all different.
- **A shorter range for counts.** Small Projects can count a month in full, so it would limit them for nothing.
- **Always start from the Attribute, or always from the text.** Over a day of 300,000 Logs, each took under a millisecond on some searches and from 70 to 400 on others.

## Consequences

- The same search can reach further back on a faster or quieter server. The page always says how far it got.
- In a partial count, a Log pattern seen only in older Logs is missing.
- Storing Logs also updates the hourly counts, and must be safe to repeat (ADR 0015). Expiring a day of Logs removes its counts too.
- A release is tested with a 30-day count running while ingest is at the load in ADR 0016.
