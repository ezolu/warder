# Email Notifications follow Members, and with many Organisations other addresses confirm

An email Channel sends through the installation's SMTP, or through an SMTP server whose settings are entered on the Channel. Issue titles can hold private data, so it matters who receives them. Where one installation holds many Organisations (ADR 0017), they also share one sender, and anyone with a DSN chooses the text of an Issue title. One of them could use Warder to send its own text to strangers.

**The recipient** of an email Channel is a Member or another address. Typing a Member's address picks that Member.

- A Member who changes their email address gets the emails at the new one.
- When a Member leaves or is removed, their emails stop at once. Whoever removes them is first shown the Channels that send to them. Each of those Channels then shows that it needs a new recipient.

**A Member's own choice.** Each Member can turn off "Email me this Organisation's Notifications" on their Account page. This is the notification preference of ADR 0010. It does not affect emails about security or the Organisation itself. A Channel whose recipient has turned it off says so.

**When the installation's SMTP fails**, only a permanent refusal of that recipient stops a Channel. After any other failure, such as a wrong password or a refused sender, Channels stay on, their emails wait and are tried again, and self-health shows the error to the Operator. An email still unsent after 24 hours is dropped, and its Channel shows how many were. A Channel with its own SMTP server stops on any permanent failure, because the settings at fault are its own.

## With many Organisations

With one Organisation, an email Channel sends to any address: the installation's mail server belongs to the people who choose the recipients. When the switch for many Organisations is on (ADR 0017), the rules below apply to email through the installation's SMTP. A Channel with its own SMTP server still sends to any address.

**Confirming.** A Member needs no confirmation, because their address is already proven. Any other address must confirm before anything else is sent to it, tests included.

- When an Owner or Admin enters the address, Warder emails it a link that works for 7 days. The Channel shows that it is waiting.
- The link opens a page with a button, and only the button confirms. Mail scanners open links by themselves.
- The email names the person who asked by their email address, which is proven. It holds no name or text that an Organisation chooses. The page shows the Organisation's name.
- A confirmation covers every Project of that Organisation, and no other Organisation. If the address belonged to a Member who leaves or is removed, it ends with their membership.

**Stopping.** Every email to an address that is not a Member's, the confirmation request included, has a link to stop. It needs no sign-in, and opens a page with a button. After that, the Organisation can neither send to the address nor ask it again, until the recipient allows it from the same link. The Channel shows that its recipient stopped the emails. If the address had confirmed, the Owners are emailed too.

**Limits.**

- Confirmation requests count with Invitations, against the Organisation's Invitations a day.
- On top of that, an Organisation can send an address one request a day, and three in all until it confirms.
- The Extension may limit how many recipients an Organisation has. A Member or an address counts once, however many Channels send to it. The limit is checked only when a recipient is added, so lowering it removes nobody.
- The hourly limit, after which Notifications are gathered into one digest, counts per recipient across the Organisation's Projects.

## The pages

- **Choosing a recipient** starts with a choice between a Member, picked from a list, and another address, which is typed.
- **A Channel that is not sending** says why in a banner in its own row: waiting for confirmation, stopped by its recipient, turned off by the Member, or needing a new recipient.
- **Removing a Member** lists the Channels that send to them, with their Projects, in the confirmation.
- **The Account page**, with many Organisations, has a table of the User's Organisations with the Role, the choice about emails and a way to leave each one.
- **The confirm and stop pages** are a plain card, without the description of Warder beside the sign-in form. Their readers may not use Warder.

## Considered Options

- **Any address, with sending limits only.** Strangers would still get unwanted email, only less of it, and the shared sender's reputation would suffer for every Organisation.
- **Members only**, as Sentry documents it. A shared mailbox for people on call would need a User of its own.
- **Confirmation in every installation.** It would slow down people who use their own mail server and protect nobody.
- **A setting, or a question for the Extension, to turn confirmation on.** The need comes only from many Organisations sharing a sender, so the existing switch covers it.
- **Keep only an address on the Channel.** Someone who left would go on receiving Issue titles.
- **A limit on emails a day.** It could run out during an outage, when they matter most.
- **Stop a Channel on any permanent SMTP error**, as Warder's predecessor did. One wrong password for the shared sender would stop Channels one after another, and each would have to be resumed by hand.

## Consequences

- Anyone who can read a shared mailbox, or is forwarded one of its emails, can stop that mailbox's Notifications. The email to the Owners is there for this.
- Warder acts only on a refusal it gets while sending. Bounces and complaints that arrive later are not handled.
