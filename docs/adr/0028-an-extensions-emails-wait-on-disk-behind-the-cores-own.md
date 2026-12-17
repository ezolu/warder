# An Extension's emails wait on disk, behind the core's own

The core's emails that are not Notifications wait in memory, one sending place for all (ADR 0024), because some carry a link that lets someone in, which is never stored, and whoever waits for one can ask again. An Extension also sends emails that nobody asks for again, such as a receipt, that must go once its own change is made and never twice, and sometimes thousands at a time. In memory, a crash would lose them, a rollback could not take them back, and a hundred of them would fill the queue that password resets wait in.

**A second lane, on disk.** `Change::send_email` keeps an email in `emails_due`, in the transaction of the Extension's own change: a rollback keeps nothing, and a commit keeps both.

**Behind the core's own.** The one sending place takes one from disk only when no email of the core's waits, one at a time, oldest first. However many there are, a password reset waits for one at most.

**Once.** A row is deleted as soon as the mail server has taken the email. A restart or a crash before that sends it again; only a crash between the mail server taking it and the delete can send it twice. If the delete fails, as on a full disk, the lane keeps the id in memory and reads no other row until the delete succeeds, which it tries again each minute, so that a running server never sends it twice.

**Failures.** An email that the mail server does not take, for a reason that may pass, such as a code that starts with 4, a timeout or a connection that fails, is tried again after a minute, then twice as long each time up to an hour, and dropped after 30 tries, more than a day. After each such failure the whole lane waits a minute, so that a mail server that is down is not asked again and again. One that the mail server refuses for good, its recipient or the email itself with a code that starts with 5, or that cannot be written, is dropped at once, and the next goes without waiting. One of an Organisation that is closed when it is its turn is dropped, as the core's are (ADR 0018).

**No link that lets someone in** is ever kept: such an email goes through `Core::send_email`, in memory.

## Considered Options

- **A bigger queue in memory.** Still lost in a crash, still sent after a rollback, and still a limit.
- **A lane of its own beside the core's**, with its own connection to the mail server. Thousands of an Extension's emails would compete with password resets for the mail server's limits.
- **Leave it to the Extension**, with its own table and job. Each Extension would build the same retries, and none could wait behind the core's own.

## Consequences

- The text is on disk, and in the backups, until it is sent.
- A restored backup brings back the emails due then, with the Extension's own state from then.
- While the server runs without a mail server, those kept earlier wait, and go out once one is set again, however old.
- Each email costs one row written and one deleted.
