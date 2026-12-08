# Ingest waits briefly, shares its room and refuses from memory

Supersedes ADR 0008 in part: below the free-space floor, Events and Logs are refused, but Check-ins are still taken.

Every Project sends to one process with one writer (ADR 0002). One Project in a crash loop must not cost the others their Events, and refusing it must cost almost nothing.

**Room.** Ingest has two fixed amounts of room: 32 MB of memory for data being received, and 256 MB on disk for the Backlog (ADR 0015). Only data Warder stores counts; stopped items are dropped as they are read.

**Sharing.** A sender is refused once it holds more than what is still free. One noisy Project can then take at most about half the room, two about a third each, and some is always left for the rest. There is nothing to configure. Where a binary built on the core holds more than one Organisation (ADR 0002), the rule applies to each Organisation first, and then to each Project against what is still free to its Organisation.

**Waiting.** When there is no room, a request waits up to one second. After that it is answered `429` for the categories it carried, with a pause picked at random from 5 to 15 whole seconds, so SDKs do not all return at once. Ingest never answers `503` because it is busy.

**Refusing.** Whether to refuse is decided from memory, before the writer is involved. That covers unknown DSNs, Archived Projects, Rate limits and full shares. Refusals are counted in memory and saved together every 10 seconds, if any changed. A refusal names only the categories it refuses, so the rest of the envelope is still taken. Every answer follows the rules in ADR 0005.

**Check-ins.** They have a small room of their own and are processed ahead of Events and Logs. They are not refused because Warder is busy, because of a Rate limit, or below the free-space floor. One safety limit applies: 3,000 a minute per Project, past which that Project's Check-ins are refused for a minute. Whenever Warder refuses or cannot save Check-ins, it holds back "missed" for that time (ADR 0001). Archived Projects refuse them as ADR 0012 says.

**Telling people.** When a Project's data was refused in the last 24 hours, its pages show every Role one line with how much and why. The self-health page shows the size of the Backlog, the age of its oldest item, and refusals by Project and reason. No Notification is sent.

**Sizes.** A request may be 20 MB, an Event 1 MB and a batch of Logs 2 MB.

## Considered Options

- **A fixed number of requests at once, with `503` for the rest.** SDKs drop an Event on `503` and do not slow down, and one Project can hold every slot.
- **Wait as long as it takes.** Some SDKs give up after two seconds, and some hold up the application's own request while they wait.
- **An equal, fixed share for each Project.** Most of the room would sit unused while one Project is refused.
- **Save each refusal as it happens.** A Project over its limit would then load the writer as much as one within it.
- **Treat Check-ins like everything else.** Losing one can report a healthy job as missed.
- **A Notification when data is refused.** It adds work when Warder is busiest.

## Consequences

- An envelope refused after the wait is lost: SDKs do not send it again.
- A crash loses up to 10 seconds of refusal counts, never accepted data. The counts that SDKs send in `client_report` items (ADR 0005) are saved with them, and lost with them: writing each to the Backlog would let a refused Project load the writer. The minute counted for a Rate limit starts again after a restart.
- The keys of all DSNs are held in memory, and a key that is rotated or revoked takes effect there at once.
- A release is tested with one Project flooding and others quiet: the quiet ones lose nothing.
