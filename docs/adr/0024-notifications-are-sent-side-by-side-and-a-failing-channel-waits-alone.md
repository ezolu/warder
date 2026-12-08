# Notifications are sent side by side, and a failing Channel waits alone

Warder sends each Notification to someone else's server, which may be slow, down or refusing. Sent one at a time, with up to 10 seconds for each, one dead webhook would delay every other Channel's Notifications. This matters between the Projects of one Organisation, and more where a binary built on the core holds many (ADR 0017).

**Places.** Up to 16 Notifications are sent at once, and only one at a time to each Channel. Each has 10 seconds to finish. The sharing rule is the one ingest uses (ADR 0014): an Organisation may start another send only while it holds fewer places than are still free, so one alone can hold at most 8. The same rule then applies to each Project against what is still free to its Organisation. There is nothing to configure.

**Turns.** A free place goes to each Organisation in turn, then to each of its Projects, and there to the Notification that has been due longest.

**A failing Channel pauses.** After a temporary failure, such as a timeout or a `5xx`, the whole Channel waits, not only the Notification that failed. The pause starts at 2 seconds and doubles up to 1 hour, with some randomness, and is never shorter than the receiver asks for. Then one Notification tests the Channel. A success ends the pause.

**When a Channel stops.** It stops at once on a permanent error, such as a deleted webhook, and after 24 hours of failures without a success. A stopped Channel sends nothing until an Owner or Admin resumes it. Email through the installation's SMTP keeps its own rule: only a permanent refusal of the recipient stops the Channel (ADR 0023).

**Telling people.** When an error stops a Channel, the Owners and Admins are emailed once, through the installation's SMTP, with the Project, the Channel and the reason. Without SMTP, only the Channel's row shows it. No email is sent for a pause, or when a person turned the Channel off. When a recipient stops their emails, ADR 0023 says who is told.

**After a pause**, everything that waited goes out as one digest, without the Issues muted since. A Notification that was already tried is sent again unchanged and with the same id, so that a receiver can recognise a duplicate. One that has waited 24 hours is dropped, and the Channel shows how many were.

**Send test** does not wait for a Channel's own pause. It is the next thing sent to that Channel, and if it succeeds the pause ends. It does wait when the receiver said how long to wait, and while the provider or the installation's SMTP is paused for everyone.

**Spacing belongs to the exact destination**: the webhook's address, or the Telegram bot and chat. Channels that send to the same destination share it, and no others do. The least time between two messages is 1 second for Slack and Mattermost, 2 for Discord, 4 for Telegram and 13 for Teams. Each Channel may also send 5 messages quickly, and then one every 10 seconds.

**When a provider limits the server itself.** A "too many requests" answer pauses only its destination, unless it clearly says that the limit is on the server's own IP address. Discord has such answers: its global limit, and a temporary block after too many bad requests. Then every Channel of that provider pauses, in every Organisation, for as long as the answer says, or for 15 minutes if it does not say. One Notification then tests it. This never counts as a failure of the Channel. The affected Channels say that the provider is limiting this server, and self-health shows it to the Operator.

**The installation's SMTP** is shared by everyone, so it may use at most 4 of the 16 places, shared by the same rule. When the server itself fails, all Notification emails through it pause together, and one email tests it. Emails that are not Notifications, such as password resets and Invitations, have one place of their own outside the 16 and never wait behind Notifications. A Channel with its own SMTP server is an ordinary Channel.

**The kinds of Channel** are Slack, Mattermost, Discord, Telegram, Teams, email and signed webhooks. ntfy is left out for now. The public ntfy.sh counts its 250 messages a day against the sender's IP address unless the account is a paid one, so every Organisation on a server would share them.

## Considered Options

- **One at a time.** The least to build, but the slowest receiver sets the pace for everyone.
- **A fixed number of places for each Organisation.** Most would sit unused, and a single Organisation would get only its own few.
- **Retry each Notification by itself.** A dead Channel with 50 waiting would be tried 50 times over and hold places others need.
- **Stop a Channel after a fixed number of failures.** Twelve tries pass in about an hour and a half, so an ordinary outage would need someone to resume the Channel by hand.
- **Send everything that waited, one by one.** A recovered Channel would get up to a day of old messages in a row.
- **Spacing across a whole provider.** Slack, Discord, Telegram and Teams limit the destination, the bot or the customer's own connection, so unrelated Channels would wait for each other for nothing.
- **Guess that the server is limited when several Organisations are refused together.** Anyone with a few Organisations could cause that on purpose and pause a provider for everyone.

## Consequences

- Pauses, spacing and waiting Notifications are stored, so a restart neither forgets a pause nor loses a Notification. A crash in the middle of a send can still send it twice.
- The writer is used to start and to finish a send, never while waiting for an answer.
- Nothing polls: sending wakes when a Notification or the end of a pause is due (ADR 0016).
- Sixteen receivers that all hang can delay the next Notification by up to 10 seconds. After that their Channels are paused.
- A block from a provider must be told apart from a refusal of one webhook, or it would stop every Channel of that provider.
- A release is tested with one Organisation's receivers hanging and others healthy: the healthy ones get their Notifications on time.
