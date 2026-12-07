# Accepted data waits in one SQLite file and is processed in turns

Warder answers `200` once an envelope is safely on disk, and groups and stores it afterwards. Until then it is in the **Backlog**: one SQLite file of its own in the data directory, apart from the main database, written only through the one writer. It holds at most 256 MB, shared as ADR 0014 says.

**Saving together.** The writer saves every envelope that is waiting in one transaction, up to a limit, and answers them all after that one sync to disk. It never waits for more to arrive, so a quiet installation sees no delay. Processing also takes several envelopes per transaction. The writer alternates between accepting and processing, so neither starves the other.

**Turns.** Processing takes from each Project in turn, not from the oldest envelope in the installation. Where there is more than one Organisation, it takes from each Organisation in turn, then from each of its Projects. Within a Project, Events and Logs keep their order. Check-ins go first.

**After a crash.** An envelope leaves the Backlog only after its data is stored. If Warder stops in between, the envelope is processed again, and what was already stored is recognised and not stored or counted twice.

**Setting aside.** An envelope that fails three times is set aside and the Project's next one is processed. Set-aside envelopes are kept for 7 days, up to 10 MB in all with the oldest going first, so that a fix can be tested on them. The self-health page shows how many there are. A failure of the disk is not a failure of the envelope: it stays in the Backlog and no try is counted. A damaged record never stops Warder from starting.

## Considered Options

- **One file per envelope.** Each needs its own syncs, for the file and for its directory, and syncs are what limits the writer.
- **Process before answering, with no Backlog.** It writes the least, but a burst has nowhere to wait and is refused.
- **The Backlog in the main database.** Large payloads would pass through the main database's log and backups only to be deleted seconds later.
- **Strict order across the installation.** A quiet Project's Event would wait behind a noisy Project's whole backlog.
- **Retry a failing envelope until it succeeds.** One bad envelope would hold up everything behind it.

## Consequences

- An envelope is written twice, once to the Backlog and once where it is kept.
- The main database and the Backlog do not commit together, so storing an envelope must be safe to repeat.
- Purging a Project (ADR 0013) also removes its envelopes from the Backlog and from those set aside.
- A backup includes the Backlog, because its data has been answered `200`.
