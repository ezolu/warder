# A binary built on the core answers three questions

The core is a library crate that other binaries can build on without forking it (ADR 0002). Such a binary passes the core an **Extension** when it starts. An Extension can change only what is listed here and, for pages, in ADR 0019. Warder's own binary passes none, and gets the defaults.

**Three questions.** They are one trait, and each has a default answer.

| Question | When the core asks | Default |
| --- | --- | --- |
| May this data be taken? | For each envelope with Events or Logs | Yes |
| What are this Organisation's limits: the Retention periods of Events and of Logs, Invitations a day, and email recipients (ADR 0023)? | Each time expiry runs, at each Invitation or confirmation request, and when an email recipient is added | The installation's Retention periods (ADR 0008), and no limit on Invitations or recipients |
| Is this User an Operator? | On the Operator's pages (ADR 0018) | Yes, if they are an Owner |

**Taking data.** The core counts, and the Extension only compares. With the question, the core gives what the envelope carries, the Organisation's running totals, and the Project's totals for the current hour. The answer is to take it, or to refuse some of its categories, for the Project or for the whole Organisation, for a number of whole seconds and with a reason. The core writes the response by the rules of ADR 0005 and shows the reason where it shows its own refusals (ADR 0014).

- The question is an ordinary function call, answered from memory. It may not wait, use the disk or the network, or fail.
- It comes after the checks for an unknown DSN, a Closed Organisation (ADR 0018), an Archived Project and the Rate limit, and before the wait for room.
- It is never asked about Check-ins.

**Running totals.** For each Organisation the core counts the Events and the bytes of Logs it has answered `200` for. These totals only go up, whatever later expires, is set aside or is purged. After a restart they are the stored totals plus what is in the Backlog, so a crash loses nothing. The use over any period is the difference between two readings. For each Project the core also keeps Events and bytes of Logs by the hour, for 35 days, so that an Extension can show a month of them. They are read through a function of the core. A Log's size is the bytes of its message and of its Attributes' names and values, where a number counts as 8 bytes and a true or false as 1.

**One switch.** A binary can declare, in code, that it holds many Organisations. It is not a setting. Then:

- more than one Organisation can be created;
- the Organisation a page belongs to comes from its address, and first-run setup is off (ADR 0019);
- removing a Member leaves their User, even if it was their last Organisation;
- an Owner or Admin may turn off a Member's 2FA only if that User belongs to no other Organisation;
- `warder recover` restores a sign-in and never grants a Role;
- an address that is not a Member's confirms before the installation's SMTP sends it Notifications (ADR 0023).

**What an Extension can add** when it starts: database tables, pages (ADR 0019), commands and background jobs.

- Its tables are in the main database, under a prefix of their own, with their own list of migrations that runs after the core's. They are written through the one writer, so one transaction can cover a change to both.
- Its SQL touches only its own tables, which may refer to the core's ids. It reads and changes the core's data only through the core's public functions.
- Its commands go through the local socket, as `warder recover` does (ADR 0011).
- Its jobs wake only when something is due, and stop with the server.

**When an Extension cannot answer**, no data is lost because of it. Ingest opens only once the Extension says it is ready. If an Organisation's limits cannot be read, its expiry is skipped until the next run, never run with the defaults, and an Invitation, a confirmation request or a new email recipient is refused with "try again".

**No promise of stability.** The trait and the public functions may change in any release. The release notes list each change.

## Considered Options

- **A trait for each subject**: tenancy, usage, retention, mail, events. More to learn and keep working, when most of them need only a function to call.
- **Let the Extension keep its own counts.** Two sets of numbers would have to agree after every crash.
- **A mail seam.** SMTP settings already cover any sender, and an Extension can send through the core's mailer.
- **Publish events such as "Project archived".** Nothing needs them yet.
- **A question for each rule that changes with many Organisations.** They change together, so one switch keeps them consistent.
- **Let an Extension query the core's tables.** A change to a table would then break it at run time instead of when it is compiled.
- **A database file of the Extension's own.** The two files would not commit together.

## Consequences

- Data is taken while a total is below the Extension's limit, so the total can pass it by what was arriving at that moment.
- An Extension that needs something new from the core needs a core change first. One such function sends a Notification to a Project's Channels.
- The budget of ADR 0016 covers the core and its Extension together.
- How an Extension's pages fit into the core's layout and addresses is ADR 0019.
