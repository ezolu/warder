# Bar charts start as tables of readings

This supersedes the rule in ADR 0029 that no page uses an InkFrame script. The Dashboard and the lists of Issues use the BarChart module from InkFrame 1.1.1. Warder serves it locally under the same content hash as the rest of the release. The Dashboard allows scripts only when there are Projects.

The earlier drawings gave a summary but no way to read an individual count. Warder now sends a named table with one row per interval, even when the count is zero. Each label gives the start of the interval in UTC. InkFrame draws the plot from that table and lets people inspect the same readings by keyboard, pointer or touch. Without the script the table remains visible. This keeps the counts in one place and avoids maintaining a second set of controls for the drawings.

The Dashboard overview has room for a scale and a table button. A Project or Issue row has room for a compact plot and its current reading. The timelines and durations of Cron Monitors show more than a single series of counts and keep their own drawings.
